//! Optional, connection-scoped exports. Only the selected peer can use the listener.
//! Keep disk access and HTTP off the terminal output path.
use std::collections::VecDeque;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

/// A file as a folder and its path below it, reached without following links. With no
/// folder it is one a program linked to itself, and may be anywhere.
type Source = (String, String);

/// What a URL opens: the first of `files` that is there.
struct Ticket {
    files: Vec<Source>,
    key: String,
}
type Tickets = Arc<Mutex<VecDeque<Ticket>>>;

pub(crate) struct Links {
    roots: Vec<String>,
    addr: SocketAddr,
    tickets: Tickets,
    task: JoinHandle<()>,
}

impl Drop for Links {
    fn drop(&mut self) {
        self.task.abort()
    }
}

fn mime(name: &str) -> Option<&'static str> {
    match name.rsplit_once('.')?.1.to_ascii_lowercase().as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "pdf" => Some("application/pdf"),
        "docx" => Some("application/vnd.openxmlformats-officedocument.wordprocessingml.document"),
        "pptx" => Some("application/vnd.openxmlformats-officedocument.presentationml.presentation"),
        "xlsx" => Some("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"),
        "txt" | "md" | "csv" | "log" | "json" => Some("text/plain; charset=utf-8"),
        _ => None,
    }
}

fn word(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-')
}

/// Where a file name in `part` ends: at the first extension that is shared, for names may hold
/// spaces. `text` starts with `part` and shows what follows it.
fn file_end(part: &str, text: &str) -> Option<usize> {
    part.match_indices('.').find_map(|(dot, _)| {
        let tail = &part[dot + 1..];
        let len = dot + 1 + tail.find(|c| !word(c)).unwrap_or(tail.len());
        let after = &text[len..];
        let goes_on = after.starts_with('/') || after.strip_prefix('.').is_some_and(|s| s.starts_with(word));
        (!goes_on && len <= 255 && mime(&part[..len]).is_some()).then_some(len)
    })
}

/// The exported files whose paths appear in `text`, which may go on right after a path.
/// Each is named by its path below `root`.
pub(super) fn names<'a>(root: &str, text: &'a str) -> Vec<&'a str> {
    let name = |at: usize| {
        // Part of a longer path or a URL is not this folder.
        if text[..at].ends_with(|c: char| word(c) || matches!(c, '/' | '.')) {
            return None;
        }
        let rest = text[at + root.len()..].strip_prefix('/')?;
        let end = |c: char| c.is_control() || matches!(c, '/' | '\\' | ':' | '"' | '\'' | '`' | '<' | '>');
        let mut from = 0;
        loop {
            let left = &rest[from..];
            let part = &left[..left.find(end).unwrap_or(left.len())];
            if part.is_empty() || part.starts_with('.') {
                return None;
            }
            if let Some(len) = file_end(part, left) {
                return Some(&rest[..from + len]);
            }
            // Folders may not hold spaces: there, another path begins.
            if part.contains(char::is_whitespace) || !left[part.len()..].starts_with('/') {
                return None;
            }
            from += part.len() + 1;
        }
    };
    text.match_indices(root).filter_map(|(at, _)| name(at)).collect()
}

/// Where `text` has paths: those into `dirs`, and relative ones, which hold no spaces.
fn mentions(dirs: &[(String, &str)], text: &str) -> Vec<(usize, usize)> {
    let offset = |part: &str| part.as_ptr() as usize - text.as_ptr() as usize;
    let mut found = Vec::new();
    for (dir, _) in dirs {
        let names = names(dir, text).into_iter();
        found.extend(names.map(|name| (offset(name) - 1 - dir.len(), offset(name) + name.len())));
    }
    let apart = |c: char| {
        c.is_whitespace() || c.is_control() || "\"'`<>|:*?()[]{}\\,;=@…，。、；：（）「」『』【】《》！？".contains(c)
    };
    for mut token in text.split(apart).filter(|token| !token.starts_with(['/', '~'])) {
        while let Some(end) = file_end(token, &text[offset(token)..]) {
            found.push((offset(token), offset(token) + end));
            token = &token[end..];
        }
    }
    found
}

/// The paths in `screen` that a program itself broke over rows, as agents do with long ones,
/// each with the piece on its last row. `screen` is `cols` wide.
fn wrapped(dirs: &[(String, &str)], screen: &str, cols: usize) -> Vec<(String, String)> {
    // Close enough to tell a full row from a short one.
    let width = |text: &str| text.chars().map(|c| if c < '\u{1100}' { 1 } else { 2 }).sum::<usize>();
    let rows: Vec<_> = screen.lines().map(str::trim_end).collect();
    let mut found = Vec::new();
    for (at, row) in rows.iter().enumerate() {
        let mut text = row.to_string();
        let mut last = *row;
        let mut pieces = Vec::new();
        for next in rows[at + 1..].iter().take(8) {
            let piece = next.trim_start();
            // A row goes on in the next one if what comes first there had no room left.
            let first = piece.find(['/', ' ']).map_or(piece, |end| &piece[..=end]);
            let used = width(last).saturating_sub(1) % cols.max(1) + 1;
            if piece.is_empty()
                || used + width(first) + 2 <= cols
                || dirs.iter().any(|(dir, _)| piece.starts_with(dir.as_str()))
            {
                break;
            }
            pieces.push(text.len());
            text.push_str(piece);
            last = next;
        }
        if pieces.is_empty() {
            continue;
        }
        let whole = mentions(dirs, row);
        for (start, end) in mentions(dirs, &text) {
            if start >= row.len() || end <= row.len() || whole.iter().any(|(at, _)| *at == start) {
                continue;
            }
            // Text that wraps between words looks the same: a relative path shows a slash first.
            if row[start..].contains('/') {
                let piece = pieces.iter().rfind(|at| **at < end).map_or(start, |at| *at);
                found.push((text[start..end].to_owned(), text[piece..end].to_owned()));
            }
        }
    }
    found
}

/// How much of `bytes` shows `path`, which may change color or go on in the next row on the way.
fn shown(path: &str, bytes: &[u8]) -> Option<usize> {
    let mut at = 0;
    for (i, b) in path.bytes().enumerate() {
        if i > 0 && bytes.get(at) != Some(&b) {
            let (mut spaces, mut row) = (false, false);
            loop {
                let rest = &bytes[at..];
                if rest.starts_with(b"\r\n") {
                    row = true;
                    at += 2;
                } else if rest.starts_with(b"\x1b[") {
                    let len = escape(rest)?;
                    (rest[len - 1] == b'm').then_some(())?;
                    at += len;
                } else if rest.first() == Some(&b' ') {
                    spaces = true;
                    at += 1;
                } else {
                    break;
                }
            }
            // Margins only: a space within a row is not part of the path.
            (row || !spaces).then_some(())?;
        }
        (bytes.get(at) == Some(&b)).then_some(())?;
        at += 1;
    }
    Some(at)
}

/// The length of the escape sequence `bytes` start with. Its text is not on screen.
fn escape(bytes: &[u8]) -> Option<usize> {
    let end = |from: usize, last: fn(&u8) -> bool| bytes.iter().skip(from).position(last).map(|at| from + at);
    let len = match bytes {
        [0x1b, b'[', ..] => end(2, |b| (0x40..=0x7e).contains(b)).map(|at| at + 1),
        [0x1b, b']' | b'P' | b'_' | b'^' | b'X', ..] => {
            end(2, |b| matches!(b, 7 | 0x1b)).map(|at| at + if bytes[at] == 7 { 1 } else { 2 })
        }
        [0x1b, b'(' | b')', ..] => Some(3),
        [0x1b, ..] => Some(2),
        _ => return None,
    };
    Some(len.unwrap_or(bytes.len()).min(bytes.len()))
}

/// The text `bytes` show. Only a change of color leaves it in one piece.
fn plain(bytes: &[u8]) -> Vec<u8> {
    let mut text = Vec::with_capacity(bytes.len());
    let mut rest = bytes;
    while let Some(&b) = rest.first() {
        let len = escape(rest);
        let (sequence, after) = rest.split_at(len.unwrap_or(1));
        match len {
            None => text.push(b),
            Some(_) if sequence.starts_with(b"\x1b[") && sequence.ends_with(b"m") => {}
            Some(_) => text.push(b'\n'),
        }
        rest = after;
    }
    text
}

/// The local path a program's own link (OSC 8) opens.
fn file_link(sequence: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(sequence.strip_prefix(b"\x1b]8;")?).ok()?;
    let uri = text.trim_end_matches(['\x07', '\x1b', '\\']).split_once(';')?.1.strip_prefix("file://")?;
    let (host, path) = uri.split_at(uri.find('/')?);
    let this = crate::platform::hostname();
    // A program on another machine links to that machine's files.
    if !["", "localhost", &this].iter().any(|name| host.eq_ignore_ascii_case(name)) {
        return None;
    }
    let mut rest = path.bytes();
    let mut path = Vec::new();
    while let Some(b) = rest.next() {
        path.push(if b == b'%' {
            let hex = [rest.next()?, rest.next()?];
            u8::from_str_radix(std::str::from_utf8(&hex).ok()?, 16).ok()?
        } else {
            b
        });
    }
    let path = String::from_utf8(path).ok()?;
    // Windows would take this for a share on another machine, or a device, and connect to it.
    if path[1..].starts_with(['/', '\\', '?']) {
        return None;
    }
    // There a path starts with its drive: `/C:/`.
    if cfg!(windows) && path.get(2..4) == Some(":/") { Some(path[1..].to_owned()) } else { Some(path) }
}

/// `path` without the place in the file that may follow it: `#L4`, `:4` or `:4:2`.
fn unplaced(path: &str) -> &str {
    let mut path = path.rsplit_once('#').map_or(path, |(path, _)| path);
    while let Some((rest, line)) = path.rsplit_once(':')
        && !line.is_empty()
        && line.bytes().all(|b| b.is_ascii_digit())
    {
        path = rest;
    }
    path
}

/// The programs' own links to files in `bytes`: the text shown, which ends the path or shortens
/// it with an ellipsis, and the path. A repaint has only the text.
pub(super) fn labels(bytes: &[u8]) -> Vec<(String, String)> {
    let mut found = Vec::new();
    let mut open: Option<(Vec<u8>, String)> = None;
    let mut rest = bytes;
    while !rest.is_empty() {
        let len = escape(rest).unwrap_or(1);
        if rest.starts_with(b"\x1b]8;") {
            if let Some((label, path)) = open.take()
                && let Ok(label) = String::from_utf8(label)
                && label.contains('.')
                && unplaced(&path).ends_with(unplaced(label.rsplit('…').next().unwrap_or_default()))
            {
                found.push((label, path));
            }
            open = file_link(&rest[..len]).map(|path| (Vec::new(), path));
        } else if rest[0] != 0x1b
            && let Some((label, _)) = &mut open
        {
            label.push(rest[0]);
        }
        rest = &rest[len..];
    }
    found
}

impl Links {
    pub(crate) async fn start(cfg: crate::config::Config) -> Option<Self> {
        let peer = cfg.mobile_peer?;
        let host = cfg.mobile_bind?;
        let tail = |ip: Ipv4Addr| u32::from(ip) >> 22 == u32::from(Ipv4Addr::new(100, 64, 0, 0)) >> 22;
        let roots: Vec<_> = cfg
            .mobile_share
            .iter()
            .filter(|root| root.is_absolute() && root.parent().is_some())
            .filter_map(|root| Some(root.to_str()?.trim_end_matches('/').to_owned()))
            .collect();
        if !tail(peer) || !tail(host) || roots.is_empty() {
            return None;
        }
        Self::listen(peer, host, roots).await
    }

    async fn listen(peer: Ipv4Addr, host: Ipv4Addr, roots: Vec<String>) -> Option<Self> {
        let socket = TcpListener::bind((host, 0)).await.ok()?;
        let addr = socket.local_addr().ok()?;
        let tickets = Tickets::default();
        let shared = tickets.clone();
        let task = tokio::spawn(async move {
            while let Ok((stream, remote)) = socket.accept().await {
                if remote.ip() != peer {
                    continue;
                }
                let _ = tokio::time::timeout(Duration::from_secs(20), respond(stream, &shared)).await;
            }
        });
        Some(Self { roots, addr, tickets, task })
    }

    /// How a path into a shared folder can begin, and that folder.
    fn dirs(&self) -> Vec<(String, &str)> {
        let home = std::env::var("HOME").unwrap_or_default();
        let short = |root: &str| {
            let rest = root.strip_prefix(&home).filter(|rest| !home.is_empty() && rest.starts_with('/'))?;
            Some(format!("~{rest}"))
        };
        self.roots
            .iter()
            .flat_map(|root| {
                [Some(root.clone()), short(root)].into_iter().flatten().map(move |dir| (dir, root.as_str()))
            })
            .collect()
    }

    /// The files the path `shown` may mean, best first, to a program that works in `folders`.
    fn files(&self, shown: &str, folders: &[&str]) -> Vec<Source> {
        if shown.starts_with(['/', '~']) {
            let below = |(dir, root): &(String, &str)| {
                Some((root.to_string(), shown.strip_prefix(dir.as_str())?.strip_prefix('/')?.to_owned()))
            };
            return self.dirs().iter().filter_map(below).collect();
        }
        // Chinese and Japanese put no space before a path, so it may start after any such letter.
        let starts = shown.char_indices().filter(|(_, c)| !c.is_ascii()).map(|(at, c)| at + c.len_utf8());
        let mut files = Vec::new();
        for start in std::iter::once(0).chain(starts).take(32) {
            for folder in folders {
                let mut parts: Vec<_> = folder.split('/').collect();
                for part in shown[start..].split('/') {
                    match part {
                        "." => {}
                        ".." => drop(parts.pop()),
                        part => parts.push(part),
                    }
                }
                let path = parts.join("/");
                files.extend(self.roots.iter().filter_map(|root| {
                    let name = path.strip_prefix(root.as_str())?.strip_prefix('/')?;
                    let plain = name.split('/').all(|part| !part.is_empty() && !part.starts_with('.'));
                    plain.then(|| (root.clone(), name.to_owned()))
                }));
            }
        }
        let mut seen = std::collections::HashSet::new();
        files.retain(|file| seen.insert(file.clone()));
        files
    }

    /// Whether `out` goes on with a path that the output before it began, so neither has all of it.
    /// `line` is the last line shown so far.
    pub(crate) fn split(&self, line: &mut Vec<u8>, out: &[u8]) -> bool {
        let before = String::from_utf8_lossy(line).len();
        line.extend(plain(out));
        let text = String::from_utf8_lossy(line);
        let split =
            before > 0 && mentions(&self.dirs(), &text).iter().any(|(start, end)| *start < before && before < *end);
        let last = line.iter().rposition(|b| *b == b'\n').map_or(0, |at| at + 1);
        line.drain(..last.max(line.len().saturating_sub(1024)));
        split
    }

    /// Whether `out` drew a path that only `screen` shows in one piece: it is broken over rows.
    pub(crate) fn broken(&self, out: &[u8], screen: &ghostty_vt::Terminal) -> bool {
        // Most output has no part of a path, and reading the screen takes longer.
        let text = plain(out);
        if !text.iter().any(|b| matches!(b, b'/' | b'.')) {
            return false;
        }
        // The program may move the cursor over spaces, or between wide characters.
        let squash = |text: &str| text.split_whitespace().collect::<String>();
        let text = squash(&String::from_utf8_lossy(&text));
        wrapped(&self.dirs(), &screen.visible_text(), screen.size().0.into())
            .iter()
            .any(|(_, piece)| text.contains(&squash(piece)))
    }

    /// Makes the files `out` mentions clickable (OSC 8) and leaves how it looks alone: the paths
    /// of exported ones, to a program that works in `folders`, and the program's own links to any
    /// file, which open nothing on the phone.
    /// For a repaint, `screen` is its text, where a wrapped path is still whole, `cols` its width, and
    /// `labels` are the links it lost.
    pub(crate) fn embed<'a>(
        &self,
        out: Vec<u8>,
        screen: &str,
        cols: u16,
        folders: &[&str],
        labels: impl IntoIterator<Item = &'a (String, String)>,
    ) -> Vec<u8> {
        let text = plain(&out);
        let text = String::from_utf8_lossy(&text);
        // What is shown, and the files it may mean. What the program itself linked goes first.
        let mut shows: Vec<(String, Vec<Source>)> =
            labels.into_iter().map(|(label, path)| (label.clone(), linked_files(path))).collect();
        shows.reverse();
        let dirs = self.dirs();
        for (path, piece) in wrapped(&dirs, screen, cols.into()) {
            let mut files = self.files(&path, folders);
            if !path.starts_with(['/', '~']) {
                files.extend(self.files(&piece, folders));
            }
            shows.push((path, files));
        }
        for text in [&*text, screen] {
            for (start, end) in mentions(&dirs, text) {
                shows.push((text[start..end].to_owned(), self.files(&text[start..end], folders)));
            }
        }
        let mut seen = std::collections::HashSet::new();
        shows.retain(|(show, files)| !files.is_empty() && seen.insert(show.clone()));
        if shows.is_empty() && !out.windows(8).any(|part| part == b";file://") {
            return out;
        }
        // The longest first: one can begin another.
        shows.sort_by_key(|(show, _)| std::cmp::Reverse(show.len()));
        let word = |b: Option<&u8>| b.is_some_and(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'-'));
        let mut linked = Vec::with_capacity(out.len() + 128);
        let mut rest = out.as_slice();
        let mut before = 0;
        let mut inside = false; // a link of the program's own
        while let Some(&b) = rest.first() {
            if let Some(len) = escape(rest) {
                let (sequence, after) = rest.split_at(len);
                let path = file_link(sequence);
                match path.and_then(|path| self.url(&linked_files(&path))) {
                    Some(url) => linked.extend_from_slice(format!("\x1b]8;;{url}\x1b\\").as_bytes()),
                    None => linked.extend_from_slice(sequence),
                }
                if let Some(link) = sequence.strip_prefix(b"\x1b]8;") {
                    let uri = link.iter().position(|b| *b == b';').map_or(&link[..0], |at| &link[at + 1..]);
                    inside = !matches!(uri.first(), None | Some(7 | 0x1b));
                }
                // Moving the cursor starts new text; a change of color does not.
                if sequence.starts_with(b"\x1b[") && !sequence.ends_with(b"m") {
                    before = 0;
                }
                rest = after;
                continue;
            }
            let hit =
                shows.iter().filter(|_| !inside && before != b'.' && !word(Some(&before))).find_map(|(show, files)| {
                    let len = shown(show, rest).filter(|len| !word(rest.get(*len)))?;
                    Some((len, self.url(files)?))
                });
            let len = hit.as_ref().map_or(1, |(len, _)| *len);
            if let Some((_, url)) = &hit {
                linked.extend_from_slice(format!("\x1b]8;;{url}\x1b\\").as_bytes());
            }
            linked.extend_from_slice(&rest[..len]);
            if hit.is_some() {
                linked.extend_from_slice(b"\x1b]8;;\x1b\\");
            }
            before = if hit.is_some() { 0 } else { b };
            rest = &rest[len..];
        }
        linked
    }

    /// The same files keep their URL for as long as the connection lasts.
    fn url(&self, files: &[Source]) -> Option<String> {
        let mut tickets = self.tickets.lock().ok()?;
        let key = match tickets.iter().find(|t| t.files == files) {
            Some(t) => t.key.clone(),
            None => {
                if tickets.len() >= 1024 {
                    tickets.pop_front();
                }
                let key = crate::platform::random_hex();
                tickets.push_back(Ticket { files: files.to_vec(), key: key.clone() });
                key
            }
        };
        Some(format!("http://{}/{key}", self.addr))
    }
}

/// The files a program's own link to `path` may mean.
fn linked_files(path: &str) -> Vec<Source> {
    let mut files = vec![(String::new(), path.to_owned())];
    if unplaced(path) != path {
        files.push((String::new(), unplaced(path).to_owned()));
    }
    files
}

fn read((root, name): &Source) -> Option<Vec<u8>> {
    use std::io::Read;
    const MAX: u64 = 16 << 20;
    let file = if root.is_empty() {
        let path = Path::new(name).canonicalize().ok()?;
        crate::platform::open_export(path.parent()?, path.file_name()?.to_str()?)
    } else {
        // Not following links: only what is in the folder itself is shared.
        crate::platform::open_export(Path::new(root), name)
    }
    .ok()?;
    if file.metadata().ok()?.len() > MAX {
        return None;
    }
    let mut data = vec![];
    file.take(MAX + 1).read_to_end(&mut data).ok()?;
    (data.len() <= MAX as usize).then_some(data)
}

async fn respond(mut stream: TcpStream, tickets: &Tickets) -> std::io::Result<()> {
    let mut buf = [0; 4096];
    let mut n = 0;
    while n < buf.len() {
        let count = stream.read(&mut buf[n..]).await?;
        if count == 0 {
            return Ok(());
        }
        n += count;
        if buf[..n].windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    let req = std::str::from_utf8(&buf[..n]).unwrap_or_default();
    let key = req.strip_prefix("GET /").and_then(|s| s.split_once(" HTTP/")).map(|(k, _)| k);
    let files = tickets
        .lock()
        .ok()
        .and_then(|ts| ts.iter().find(|t| Some(t.key.as_str()) == key).map(|t| t.files.clone()))
        .unwrap_or_default();
    let found = tokio::task::spawn_blocking(move || files.into_iter().find_map(|file| Some((read(&file)?, file.1))));
    if let Ok(Some((data, name))) = found.await {
        // A page of HTML or a script shows its text and does not run.
        let kind = mime(&name).unwrap_or(match std::str::from_utf8(&data) {
            Ok(_) => "text/plain; charset=utf-8",
            Err(_) => "application/octet-stream",
        });
        // RFC 8187, encoding every byte that is not plainly safe in a header.
        let saved_as: String = name[name.rfind('/').map_or(0, |at| at + 1)..]
            .bytes()
            .map(|b| match b {
                b'.' | b'-' | b'_' | b'0'..=b'9' | b'a'..=b'z' | b'A'..=b'Z' => char::from(b).to_string(),
                _ => format!("%{b:02X}"),
            })
            .collect();
        let headers = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Disposition: inline; filename*=UTF-8''{saved_as}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n",
            data.len()
        );
        stream.write_all(headers.as_bytes()).await?;
        return stream.write_all(&data).await;
    }
    let why = "Not found. The file is gone or over 16 MiB, its link has expired, or its path is relative to another folder.\n";
    let headers = format!(
        "HTTP/1.1 404 Not Found\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        why.len()
    );
    stream.write_all(headers.as_bytes()).await?;
    stream.write_all(why.as_bytes()).await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn only_valid_tickets_return_bytes() {
        let dir = crate::test_tmp().join(crate::platform::random_hex());
        std::fs::create_dir(&dir).unwrap();
        let file = dir.join("example file.png");
        std::fs::write(&file, b"\x89PNG\x00\xff").unwrap();
        let local = Ipv4Addr::LOCALHOST;
        let links = Links::listen(
            local,
            local,
            vec![dir.to_str().unwrap().into(), dir.with_extension("b").to_str().unwrap().into()],
        )
        .await
        .unwrap();
        let root = dir.to_str().unwrap();
        let embed = |out: &str, screen: &str| {
            String::from_utf8(links.embed(out.into(), screen, 80, &[root], &labels(out.as_bytes()))).unwrap()
        };
        let url = links.url(&[(root.into(), "example file.png".into())]).unwrap();
        let link = |shown: &str| format!("\x1b]8;;{url}\x1b\\{shown}\x1b]8;;\x1b\\");
        let path = format!("{root}/example file.png");
        // The text stays as it was, wherever the path is in it.
        assert_eq!(embed(&format!("見 {path} 和\r\n"), ""), format!("見 {} 和\r\n", link(&path)));
        assert_eq!(embed("no path", ""), "no path");
        // A repaint breaks a wrapped path into rows, and colors may change inside it.
        let (a, b) = path.split_at(root.len() + 4);
        let wrapped = format!("{a}\x1b[0m\r\n\x1b[34m{b}");
        assert_eq!(embed(&wrapped, &path), link(&wrapped));
        // Live output has no repaint's text to go by: a sequence ends in a letter, not a word.
        for before in ["\x1b[3;1H", "\x1b[0m", "\x1b[2K\x1b[3G"] {
            assert_eq!(embed(&format!("{before}{path}"), ""), format!("{before}{}", link(&path)));
        }
        // One read of the program's output can end inside a path, even inside a character.
        for (path, whole) in
            [(path.as_str(), true), (&format!("{root}/報告.pdf"), true), (&format!("{root}/a.exe"), false)]
        {
            let out = format!("\x1b[2;3H{path} ");
            for at in 7..out.len() - 1 {
                let mut line = Vec::new();
                assert!(!links.split(&mut line, &out.as_bytes()[..at]));
                assert_eq!(links.split(&mut line, &out.as_bytes()[at..]), whole, "{path} at {at}");
                assert!(!links.split(&mut line, b"\x1b[H more"));
            }
        }
        // An agent breaks a long path itself, at the edge or after a slash, and indents the rest.
        let long = format!("{root}/deep/report.pdf");
        for cut in [root.len() - 3, root.len() + 1, root.len() + 6, long.len() - 2] {
            let (a, b) = long.split_at(cut);
            let cols = 2 + cut as u16;
            let to = |paint: &str, screen: &str| {
                String::from_utf8(links.embed(paint.into(), screen, cols, &[], &labels(b""))).unwrap()
            };
            let url = links.url(&[(root.into(), "deep/report.pdf".into())]).unwrap();
            let rows = format!("{a}\x1b[0m \r\n\x1b[1m  {b}");
            let linked = format!("* \x1b]8;;{url}\x1b\\{rows}\x1b]8;;\x1b\\\r\nend");
            assert_eq!(to(&format!("* {rows}\r\nend"), &format!("* {a}\n  {b}\nend")), linked, "{cut}");
            // Live output has no rows to see: it asks for a repaint, whatever moves the cursor.
            let mut screen = ghostty_vt::Terminal::new(cols, 9, 0);
            let live = format!("* {a}\r\x1b[1B\x1b[2C{b}");
            screen.write(live.as_bytes());
            assert!(links.broken(live.as_bytes(), &screen), "{cut}");
            assert!(!links.broken(b"\x1b[9Hother/text.", &screen));
        }
        // A short row ends there, and a path in the next row is its own.
        let dirs = links.dirs();
        assert!(super::wrapped(&dirs, &format!("{root}/deep\nreport.pdf"), 200).is_empty());
        assert!(super::wrapped(&dirs, &format!("{root}/deep\n{root}/a.pdf"), 1).is_empty());
        assert!(super::wrapped(&dirs, &format!("{root}/a.pdf\nb.pdf"), 1).is_empty());
        // Text that wraps between words is not one path.
        assert!(super::wrapped(&dirs, "see the\nreport.pdf", 7).is_empty());
        assert_eq!(super::wrapped(&dirs, "see docs/a-\n  b.pdf", 11), [("docs/a-b.pdf".into(), "b.pdf".into())]);
        // A relative path is one in the folder the program works in, if that is shared.
        let shown = |text: &str| -> Vec<String> {
            mentions(&dirs, text).into_iter().map(|(start, end)| text[start..end].to_owned()).collect()
        };
        assert_eq!(shown("wrote ./docs/a.md:12, `b.pdf` and x.rs"), ["./docs/a.md", "b.pdf"]);
        assert_eq!(shown("已產生報告/a.png和b.pdf。"), ["已產生報告/a.png", "和b.pdf"]);
        assert!(shown("https://host/a.pdf /etc/a.txt ~/a.txt v1.2 a.pdf.bak").is_empty());
        let at = format!("{root}/work");
        let files =
            |shown: &str| -> Vec<String> { links.files(shown, &[&at]).into_iter().map(|(_, name)| name).collect() };
        assert_eq!(files("./docs/a.md"), ["work/docs/a.md"]);
        assert_eq!(files("../a.md"), ["a.md"]);
        assert_eq!(files("見a.md"), ["work/見a.md", "work/a.md"]);
        for bad in ["../../a.md", ".git/a.md", "x/../.env/a.md", "../../../../../../../../etc/a.md"] {
            assert!(files(bad).is_empty(), "{bad}");
        }
        // Titles and other links carry paths that are not on screen.
        let title = format!("\x1b]0;{path}\x07");
        assert_eq!(embed(&format!("{title}{path}"), ""), format!("{title}{}", link(&path)));
        // A program's own link opens on this machine only: the same text gets the phone's URL.
        let folder = dir.file_name().unwrap().to_str().unwrap();
        let label = format!("{folder}/example file.png");
        let own = |uri: &str| format!("\x1b]8;id=a;{uri}\x07{folder}/example \x1b[1mfile.png\x1b]8;;\x07");
        let local = own(&format!("file://{}", path.replace(' ', "%20")));
        let trusted = links.url(&linked_files(&path)).unwrap();
        assert_eq!(embed(&local, ""), own("").replace("\x1b]8;id=a;\x07", &format!("\x1b]8;;{trusted}\x1b\\")));
        let elsewhere = own("file://other-machine/etc/example%20file.png");
        assert_eq!(embed(&elsewhere, ""), elsewhere);
        for remote in
            ["file:////host/a.md", "file:///%5Chost/a.md", "file:///%5c%5chost/a.md", "file:///%3F%3F/UNC/a.md"]
        {
            assert_eq!(file_link(format!("\x1b]8;;{remote}\x07").as_bytes()), None, "{remote}");
        }
        // A repaint has lost that link, but not where it led.
        let known = labels(local.as_bytes());
        assert_eq!(known, [(label.clone(), path.clone())]);
        let repaint = |out: &str| String::from_utf8(links.embed(out.into(), "", 80, &[root], &known)).unwrap();
        assert_eq!(
            repaint(&format!("\x1b[2H{label}\r\n")),
            format!("\x1b[2H{}\r\n", link(&label).replace(&url, &trusted))
        );
        // Another path that ends the same is not that file; its last word may be one of its own.
        assert!(!repaint(&format!("other/{label}")).contains(&trusted));
        let key = url.rsplit('/').next().unwrap();
        async fn fetch(addr: SocketAddr, key: &str) -> Vec<u8> {
            let mut client = TcpStream::connect(addr).await.unwrap();
            client.write_all(format!("GET /{key} HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes()).await.unwrap();
            let mut bytes = vec![];
            client.read_to_end(&mut bytes).await.unwrap();
            bytes
        }
        let got = fetch(links.addr, key).await;
        assert!(got.ends_with(b"\x89PNG\x00\xff"));
        // The URL has no name, so a download needs one to open in the right app.
        assert!(String::from_utf8_lossy(&got).contains("filename*=UTF-8''example%20file.png\r\n"));
        assert!(fetch(links.addr, "example.png").await.starts_with(b"HTTP/1.1 404"));
        // The program's own links open any file, at the place in it they name, as text if it is.
        let far = dir.with_extension("far");
        std::fs::create_dir_all(far.join(".plans")).unwrap();
        std::fs::write(far.join(".plans/main.rs"), "fn main() {}").unwrap();
        std::fs::write(far.join("page.html"), "<script>").unwrap();
        std::fs::write(far.join("tool"), b"\xff\x00").unwrap();
        for (name, kind) in [
            (".plans/main.rs#L4", "text/plain"),
            (".plans/main.rs:4:2", "text/plain"),
            ("page.html", "text/plain"),
            ("tool", "application/octet-stream"),
        ] {
            let out = embed(&format!("\x1b]8;;file://{}/{name}\x1b\\it\x1b]8;;\x1b\\", far.display()), "");
            let key = out.split_once("\x1b\\").unwrap().0.rsplit('/').next().unwrap().to_owned();
            let got = String::from_utf8_lossy(&fetch(links.addr, &key).await).into_owned();
            assert!(got.starts_with("HTTP/1.1 200") && got.contains(&format!("Content-Type: {kind}")), "{name}: {got}");
        }
        // As plain text, the same path is not shared.
        assert_eq!(embed(&format!("{}/a.txt", far.display()), ""), format!("{}/a.txt", far.display()));
        let seen = labels("\x1b]8;;file:///x/lib/main.rs#L4\x07main.rs:4\x1b]8;;\x07 \x1b]8;;file:///x/lib/b.md\x07x…/b.md\x1b]8;;\x07".as_bytes());
        assert_eq!(seen.iter().map(|(label, _)| label.as_str()).collect::<Vec<_>>(), ["main.rs:4", "x…/b.md"]);
        std::fs::remove_dir_all(far).unwrap();
        // A file in a folder below, and in another shared folder, but nothing outside or hidden.
        #[cfg(unix)]
        {
            let other = dir.with_extension("b");
            std::fs::create_dir_all(other.join("docs/v1.2")).unwrap();
            std::fs::create_dir_all(other.join(".git")).unwrap();
            for name in ["docs/v1.2/a.txt", ".git/a.txt"] {
                std::fs::write(other.join(name), name).unwrap();
            }
            std::os::unix::fs::symlink(&dir, other.join("link")).unwrap();
            std::os::unix::fs::symlink(&file, other.join("link.png")).unwrap();
            let open = async |name: &str| {
                let out = embed(&format!("{}/{name}", other.display()), "");
                let key = out.split_once("\x1b\\")?.0.rsplit('/').next()?.to_owned();
                Some(String::from_utf8_lossy(&fetch(links.addr, &key).await).into_owned())
            };
            let got = open("docs/v1.2/a.txt").await.unwrap();
            assert!(got.ends_with("docs/v1.2/a.txt") && got.contains("filename*=UTF-8''a.txt\r\n"));
            assert_eq!(open(".git/a.txt").await, None);
            assert_eq!(open("docs/../.git/a.txt").await, None);
            for linked in ["link/example file.png", "link.png", "docs/none.txt"] {
                assert!(open(linked).await.unwrap().starts_with("HTTP/1.1 404"), "{linked}");
            }
            std::fs::remove_dir_all(other).unwrap();
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
