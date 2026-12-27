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

/// What a URL opens: the first of these paths that is there.
struct Ticket {
    files: Vec<String>,
    key: String,
}
type Tickets = Arc<Mutex<VecDeque<Ticket>>>;

pub(crate) struct Links {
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

/// Where `text` has paths that start with `/` or `~/`. More text may go on right after one.
fn absolute(text: &str) -> impl Iterator<Item = (usize, usize)> {
    text.match_indices('/').filter_map(|(slash, _)| {
        let home = text[..slash].ends_with('~');
        let start = slash - usize::from(home);
        // This is the rest of a longer path, a URL or a pattern.
        if text[..start].ends_with(|c: char| word(c) || "/.~…}>*@)]".contains(c)) {
            return None;
        }
        let end = |c: char| c.is_control() || matches!(c, '/' | '\\' | ':' | '"' | '\'' | '`' | '<' | '>');
        let mut from = slash + 1;
        loop {
            let left = &text[from..];
            let part = &left[..left.find(end).unwrap_or(left.len())];
            if part.is_empty() || part.starts_with('.') {
                return None;
            }
            // Right below `/` are folders. A name there is more likely a command, as in `/review a.md`.
            if (home || from > slash + 1)
                && let Some(len) = file_end(part, left)
            {
                return Some((start, from + len));
            }
            // Folders may not hold spaces: there, another path begins.
            if part.contains(char::is_whitespace) || !left[part.len()..].starts_with('/') {
                return None;
            }
            from += part.len() + 1;
        }
    })
}

/// Where `text` has paths: absolute ones, and relative ones, which hold no spaces.
fn mentions(text: &str) -> Vec<(usize, usize)> {
    let offset = |part: &str| part.as_ptr() as usize - text.as_ptr() as usize;
    let mut found: Vec<_> = absolute(text).collect();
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

/// The files the path `shown` may mean, best first, to a program that works in `folders`.
fn files(shown: &str, folders: &[&str]) -> Vec<String> {
    let home = std::env::var("HOME").unwrap_or_default();
    // Chinese and Japanese put no space before a path, so it may start after any such letter.
    let starts = shown.char_indices().filter(|(_, c)| !c.is_ascii()).map(|(at, c)| at + c.len_utf8());
    let mut files = Vec::new();
    for start in std::iter::once(0).chain(starts).take(32) {
        let path = &shown[start..];
        let (bases, path) = match (path.strip_prefix('/'), path.strip_prefix("~/")) {
            (Some(path), _) => (&[""][..], path),
            (_, Some(path)) => (&[home.as_str()][..], path),
            _ => (folders, path),
        };
        // Hidden files are not linked, nor `//host`, a share on another machine.
        if path.split('/').any(|part| part.is_empty() || part.starts_with('.') && !matches!(part, "." | "..")) {
            continue;
        }
        for base in bases {
            let mut parts: Vec<_> = base.split('/').collect();
            for part in path.split('/') {
                match part {
                    "." => {}
                    ".." => drop(parts.pop()),
                    part => parts.push(part),
                }
            }
            let file = parts.join("/");
            if !files.contains(&file) {
                files.push(file);
            }
        }
    }
    files
}

/// The paths in `screen` that a program itself broke over rows, as agents do with long ones,
/// each with the piece on its last row. `screen` is `cols` wide.
fn wrapped(screen: &str, cols: usize) -> Vec<(String, String)> {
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
            if piece.is_empty() || used + width(first) + 2 <= cols {
                break;
            }
            pieces.push(text.len());
            text.push_str(piece);
            last = next;
        }
        if pieces.is_empty() {
            continue;
        }
        let whole = mentions(row);
        for (start, end) in mentions(&text) {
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

/// The URI of a program's own link (OSC 8), which is empty where the link ends.
fn link_uri(sequence: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(sequence.strip_prefix(b"\x1b]8;")?).ok()?;
    Some(text.trim_end_matches(['\x07', '\x1b', '\\']).split_once(';')?.1)
}

/// The local path `uri` opens.
fn file_link(uri: &str) -> Option<String> {
    let uri = uri.strip_prefix("file://")?;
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

impl Links {
    pub(crate) async fn start(cfg: crate::config::Config, peer: Ipv4Addr) -> Option<Self> {
        let host = cfg.mobile_bind?;
        let tail = |ip: Ipv4Addr| u32::from(ip) >> 22 == u32::from(Ipv4Addr::new(100, 64, 0, 0)) >> 22;
        if !tail(peer) || !tail(host) {
            return None;
        }
        Self::listen(peer, host).await
    }

    async fn listen(peer: Ipv4Addr, host: Ipv4Addr) -> Option<Self> {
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
        Some(Self { addr, tickets, task })
    }

    /// Whether `out` goes on with a path that the output before it began, so neither has all of it.
    /// `line` is the last line shown so far.
    pub(crate) fn split(line: &mut Vec<u8>, out: &[u8]) -> bool {
        let before = String::from_utf8_lossy(line).len();
        line.extend(plain(out));
        let text = String::from_utf8_lossy(line);
        let split = before > 0 && mentions(&text).iter().any(|(start, end)| *start < before && before < *end);
        let last = line.iter().rposition(|b| *b == b'\n').map_or(0, |at| at + 1);
        line.drain(..last.max(line.len().saturating_sub(1024)));
        split
    }

    /// Whether `out` drew a path that only `screen` shows in one piece: it is broken over rows.
    pub(crate) fn broken(out: &[u8], screen: &ghostty_vt::Terminal) -> bool {
        // Most output has no part of a path, and reading the screen takes longer.
        let text = plain(out);
        if !text.iter().any(|b| matches!(b, b'/' | b'.')) {
            return false;
        }
        // The program may move the cursor over spaces, or between wide characters.
        let squash = |text: &str| text.split_whitespace().collect::<String>();
        let text = squash(&String::from_utf8_lossy(&text));
        wrapped(&screen.visible_text(), screen.size().0.into()).iter().any(|(_, piece)| text.contains(&squash(piece)))
    }

    /// Draws the program's `own` links to files, as `Terminal::links` gives them, over a repaint,
    /// which lost them.
    pub(crate) fn own(&self, own: &[(String, Vec<u8>)]) -> Vec<u8> {
        let mut out = Vec::new();
        for (uri, draw) in own {
            if let Some(url) = file_link(uri).and_then(|path| self.url(&linked_files(&path))) {
                out.extend_from_slice(format!("\x1b]8;;{url}\x1b\\").as_bytes());
                out.extend_from_slice(draw);
                out.extend_from_slice(b"\x1b]8;;\x1b\\");
            }
        }
        if !out.is_empty() {
            // The cursor, colors, character set and margins stay as the repaint left them.
            out.splice(..0, *b"\x1b7\x1b[?6l\x1b(B\x0f");
            out.extend_from_slice(b"\x1b8");
        }
        out
    }

    /// Makes the files `out` mentions clickable (OSC 8) and leaves how it looks alone: by their
    /// paths, to a program that works in `folders`, and by the program's own links to them, which
    /// open nothing on the phone.
    /// For a repaint, `screen` is its text, where a wrapped path is still whole, and `cols` its width.
    pub(crate) fn embed(&self, out: Vec<u8>, screen: &str, cols: u16, folders: &[&str]) -> Vec<u8> {
        let text = plain(&out);
        let text = String::from_utf8_lossy(&text);
        // What is shown, and the files it may mean.
        let mut shows: Vec<(String, Vec<String>)> = Vec::new();
        for (path, piece) in wrapped(screen, cols.into()) {
            // The last row may also hold a path of its own.
            let mut found = files(&path, folders);
            found.extend(files(&piece, folders));
            shows.push((path, found));
        }
        for text in [&*text, screen] {
            for (start, end) in mentions(text) {
                shows.push((text[start..end].to_owned(), files(&text[start..end], folders)));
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
                let path = link_uri(sequence).and_then(file_link);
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
    fn url(&self, files: &[String]) -> Option<String> {
        files.first()?;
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
fn linked_files(path: &str) -> Vec<String> {
    let mut paths = vec![path, unplaced(path)];
    paths.dedup();
    paths.into_iter().filter(|path| mime(path).is_some()).map(str::to_owned).collect()
}

fn read(path: &str) -> Option<Vec<u8>> {
    use std::io::Read;
    const MAX: u64 = 16 << 20;
    let path = Path::new(path).canonicalize().ok()?;
    let name = path.file_name()?.to_str()?;
    mime(name)?; // what a symlink leads to
    let file = crate::platform::open_export(path.parent()?, name).ok()?;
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
    let found = tokio::task::spawn_blocking(move || files.into_iter().find_map(|file| Some((read(&file)?, file))));
    if let Ok(Some((data, name))) = found.await
        && let Some(kind) = mime(&name)
    {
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

    #[test]
    fn finds_absolute_paths() {
        let paths = |text: &str| absolute(text).map(|(start, end)| text[start..end].to_owned()).collect::<Vec<_>>();
        assert_eq!(paths("see /tmp/a.png"), ["/tmp/a.png"]);
        assert_eq!(
            paths("/r/報告.docx，/r/a (1).pptx and `~/a b.xlsx`"),
            ["/r/報告.docx", "/r/a (1).pptx", "~/a b.xlsx"]
        );
        assert_eq!(paths("寫到/tmp/v1.2 final.pdf裡面。"), ["/tmp/v1.2 final.pdf"]);
        // Below, but not on into the next path.
        assert_eq!(paths("/tmp/v1.2/報告/a.txt:3"), ["/tmp/v1.2/報告/a.txt"]);
        assert_eq!(paths("/tmp/a.png和/tmp/b/c.pdf"), ["/tmp/a.png", "/tmp/b/c.pdf"]);
        assert_eq!(paths("/tmp/x and /tmp/b/c.pdf"), ["/tmp/b/c.pdf"]);
        for bad in [
            "/tmp/../a.png",
            "/tmp/.env",
            "/tmp/.git/a.txt",
            "/tmp//a.txt",
            "/tmp/nested and docs/a.txt",
            "/tmp/a.sh",
            "/tmp/a.md.bak",
            "file:///tmp/a.png",
            "https://host/tmp/a.png",
            "docs/tmp/a.png",
            "…/tmp/a.png",
            "${DIR}/tmp/a.png",
            "/review the plan in a.md",
            "this / that.md",
        ] {
            assert!(paths(bad).is_empty(), "{bad}");
        }
    }

    #[tokio::test]
    async fn only_valid_tickets_return_bytes() {
        let dir = crate::test_tmp().join(crate::platform::random_hex());
        std::fs::create_dir(&dir).unwrap();
        let file = dir.join("example file.png");
        std::fs::write(&file, b"\x89PNG\x00\xff").unwrap();
        let local = Ipv4Addr::LOCALHOST;
        let links = Links::listen(local, local).await.unwrap();
        let root = dir.to_str().unwrap();
        let embed = |out: &str, screen: &str| String::from_utf8(links.embed(out.into(), screen, 80, &[root])).unwrap();
        let url = links.url(&[format!("{root}/example file.png")]).unwrap();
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
                assert!(!Links::split(&mut line, &out.as_bytes()[..at]));
                assert_eq!(Links::split(&mut line, &out.as_bytes()[at..]), whole, "{path} at {at}");
                assert!(!Links::split(&mut line, b"\x1b[H more"));
            }
        }
        // An agent breaks a long path itself, at the edge or after a slash, and indents the rest.
        let long = format!("{root}/deep/report.pdf");
        for cut in [root.len() - 3, root.len() + 1, root.len() + 6, long.len() - 2] {
            let (a, b) = long.split_at(cut);
            let cols = 2 + cut as u16;
            let to =
                |paint: &str, screen: &str| String::from_utf8(links.embed(paint.into(), screen, cols, &[])).unwrap();
            let url = links.url(&files(&long, &[]).into_iter().chain(files(b, &[])).collect::<Vec<_>>()).unwrap();
            let rows = format!("{a}\x1b[0m \r\n\x1b[1m  {b}");
            let linked = format!("* \x1b]8;;{url}\x1b\\{rows}\x1b]8;;\x1b\\\r\nend");
            assert_eq!(to(&format!("* {rows}\r\nend"), &format!("* {a}\n  {b}\nend")), linked, "{cut}");
            // Live output has no rows to see: it asks for a repaint, whatever moves the cursor.
            let mut screen = ghostty_vt::Terminal::new(cols, 9, 0);
            let live = format!("* {a}\r\x1b[1B\x1b[2C{b}");
            screen.write(live.as_bytes());
            assert!(Links::broken(live.as_bytes(), &screen), "{cut}");
            assert!(!Links::broken(b"\x1b[9Hother/text.", &screen));
        }
        // A short row ends there, and a path in the next row is its own.
        assert!(super::wrapped(&format!("{root}/deep\nreport.pdf"), 200).is_empty());
        assert!(super::wrapped(&format!("{root}/a.pdf\nb.pdf"), 1).is_empty());
        // After a full row it may be either: the link opens the one that is there.
        assert_eq!(super::wrapped("/x/deep\n/x/a.pdf", 7), [("/x/deep/x/a.pdf".to_owned(), "/x/a.pdf".to_owned())]);
        // Text that wraps between words is not one path.
        assert!(super::wrapped("see the\nreport.pdf", 7).is_empty());
        assert_eq!(super::wrapped("see docs/a-\n  b.pdf", 11), [("docs/a-b.pdf".into(), "b.pdf".into())]);
        // A relative path is one in the folder the program works in.
        let shown = |text: &str| -> Vec<String> {
            mentions(text).into_iter().map(|(start, end)| text[start..end].to_owned()).collect()
        };
        assert_eq!(shown("wrote ./docs/a.md:12, `b.pdf` and x.rs"), ["./docs/a.md", "b.pdf"]);
        assert_eq!(shown("已產生報告/a.png和b.pdf。"), ["已產生報告/a.png", "和b.pdf"]);
        assert!(shown("https://host/a.pdf v1.2 a.pdf.bak").is_empty());
        let files = |shown: &str| files(shown, &["/r/.work/a", "/b"]);
        assert_eq!(files("./docs/a.md"), ["/r/.work/a/docs/a.md", "/b/docs/a.md"]);
        assert_eq!(files("../a.md"), ["/r/.work/a.md", "/a.md"]);
        assert_eq!(files("見a.md"), ["/r/.work/a/見a.md", "/b/見a.md", "/r/.work/a/a.md", "/b/a.md"]);
        assert_eq!(files("見/etc/a.md")[2..], ["/etc/a.md"]);
        assert_eq!(files("/etc/a.md"), ["/etc/a.md"]);
        assert_eq!(files("~/a.md"), [format!("{}/a.md", std::env::var("HOME").unwrap_or_default())]);
        for bad in [".git/a.md", "x/../.env/a.md", "/etc/.x/a.md", "~/.x/a.md", "//host/a.md"] {
            assert!(files(bad).is_empty(), "{bad}");
        }
        // Titles and other links carry paths that are not on screen.
        let title = format!("\x1b]0;{path}\x07");
        assert_eq!(embed(&format!("{title}{path}"), ""), format!("{title}{}", link(&path)));
        // A program's own link opens on this machine only: the same text gets the phone's URL.
        let folder = dir.file_name().unwrap().to_str().unwrap();
        let own = |uri: &str| format!("\x1b]8;id=a;{uri}\x07{folder}/example \x1b[1mfile.png\x1b]8;;\x07");
        let local = own(&format!("file://{}", path.replace(' ', "%20")));
        let trusted = links.url(&linked_files(&path)).unwrap();
        assert_eq!(embed(&local, ""), own("").replace("\x1b]8;id=a;\x07", &format!("\x1b]8;;{trusted}\x1b\\")));
        let elsewhere = own("file://other-machine/etc/example%20file.png");
        assert_eq!(embed(&elsewhere, ""), elsewhere);
        for remote in
            ["file:////host/a.md", "file:///%5Chost/a.md", "file:///%5c%5chost/a.md", "file:///%3F%3F/UNC/a.md"]
        {
            assert_eq!(file_link(remote), None, "{remote}");
        }
        // A repaint has lost that link, whatever its text, but the screen has not.
        let mut screen = ghostty_vt::Terminal::new(20, 3, 0);
        screen.write(format!("\r\n\x1b]8;;file://{}\x07報告\x1b]8;;\x07 報告", path.replace(' ', "%20")).as_bytes());
        let again = String::from_utf8(links.own(&screen.links())).unwrap();
        assert!(again.contains(&format!("\x1b]8;;{trusted}\x1b\\\x1b[2;1H")), "{again:?}");
        assert_eq!(again.matches("報告").count(), 1);
        assert!(links.own(&[("https://host/a.md".into(), vec![]), ("file:///x/a.rs".into(), vec![])]).is_empty());
        // Another path that ends the same is not that file; its last word may be one of its own.
        let other = format!("other/{folder}/example file.png");
        assert!(!embed(&other, "").contains(&url));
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
        // The program's own links open a shared format in any folder, at the place in it they name.
        let far = dir.with_extension("far");
        std::fs::create_dir_all(far.join(".plans")).unwrap();
        std::fs::write(far.join(".plans/plan.md"), "plan").unwrap();
        let own = |name: &str| format!("\x1b]8;;file://{}/{name}\x1b\\it\x1b]8;;\x1b\\", far.display());
        for name in [".plans/plan.md", ".plans/plan.md#L4", ".plans/plan.md:4:2"] {
            let out = embed(&own(name), "");
            let key = out.split_once("\x1b\\").unwrap().0.rsplit('/').next().unwrap().to_owned();
            let got = String::from_utf8_lossy(&fetch(links.addr, &key).await).into_owned();
            assert!(got.starts_with("HTTP/1.1 200") && got.ends_with("plan"), "{name}: {got}");
        }
        for other in ["main.rs", "main.rs#L4", "page.html", "id_ed25519"] {
            assert_eq!(embed(&own(other), ""), own(other));
        }
        // Not even by a name that looks like one.
        #[cfg(unix)]
        {
            std::fs::write(far.join("key"), "secret").unwrap();
            std::os::unix::fs::symlink(far.join("key"), far.join("key.md")).unwrap();
            assert!(read(far.join("key.md").to_str().unwrap()).is_none());
        }
        std::fs::remove_dir_all(far).unwrap();
        // A path in plain text opens in any folder too, through symlinks, but not a hidden one.
        #[cfg(unix)]
        {
            let other = dir.with_extension("b");
            std::fs::create_dir_all(other.join("docs/v1.2")).unwrap();
            std::fs::create_dir_all(other.join(".git")).unwrap();
            for name in ["docs/v1.2/a.txt", ".git/a.txt"] {
                std::fs::write(other.join(name), name).unwrap();
            }
            std::os::unix::fs::symlink(&dir, other.join("link")).unwrap();
            let open = async |name: &str| {
                let out = embed(&format!("{}/{name}", other.display()), "");
                let key = out.split_once("\x1b\\")?.0.rsplit('/').next()?.to_owned();
                Some(String::from_utf8_lossy(&fetch(links.addr, &key).await).into_owned())
            };
            let got = open("docs/v1.2/a.txt").await.unwrap();
            assert!(got.ends_with("docs/v1.2/a.txt") && got.contains("filename*=UTF-8''a.txt\r\n"));
            assert_eq!(open(".git/a.txt").await, None);
            assert!(open("link/example file.png").await.unwrap().starts_with("HTTP/1.1 200"));
            assert!(open("docs/none.txt").await.unwrap().starts_with("HTTP/1.1 404"));
            std::fs::remove_dir_all(other).unwrap();
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
