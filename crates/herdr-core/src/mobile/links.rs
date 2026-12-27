//! Optional, connection-scoped exports. Only the selected peer can use the listener.
//! Keep disk access and HTTP off the terminal output path.
use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

/// How many links a connection keeps.
const TICKETS: usize = 1024;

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
        self.close()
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
            let file = format!("{base}/{}", path.trim_start_matches("./"));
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
        [0x1b, b']', ..] => end(2, |b| matches!(b, 7 | 0x1b)).map(|at| at + if bytes[at] == 7 { 1 } else { 2 }),
        [0x1b, b'P' | b'_' | b'^' | b'X', ..] => end(2, |b| *b == 0x1b).map(|at| at + 2),
        [0x1b, b'(' | b')', ..] => Some(3),
        [0x1b, ..] => Some(2),
        _ => return None,
    };
    Some(len.unwrap_or(bytes.len()).min(bytes.len()))
}

/// `plain` as text of the same length.
fn plain_text(bytes: &[u8]) -> String {
    let mut text = plain(bytes);
    let mut from = 0;
    while let Err(e) = std::str::from_utf8(&text[from..]) {
        from += e.valid_up_to();
        text[from] = 0x1a;
    }
    String::from_utf8(text).unwrap_or_default()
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
    Some(crate::platform::uri_path(&path).to_owned())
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
    pub(crate) async fn listen(peer: Ipv4Addr, host: Ipv4Addr) -> Option<Self> {
        let socket = TcpListener::bind((host, 0)).await.ok()?;
        let addr = socket.local_addr().ok()?;
        let tickets = Tickets::default();
        let shared = tickets.clone();
        let task = tokio::spawn(async move {
            // Browsers also open connections ahead and leave them idle.
            let room = Arc::new(tokio::sync::Semaphore::new(8));
            while let Ok(turn) = room.clone().acquire_owned().await {
                let Ok((stream, remote)) = socket.accept().await else {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                };
                if remote.ip() != peer {
                    continue;
                }
                let shared = shared.clone();
                // On its own: a download that began goes on when the app drops its line in the background.
                tokio::spawn(async move {
                    let _ = tokio::time::timeout(Duration::from_secs(120), respond(stream, &shared)).await;
                    drop(turn);
                });
            }
        });
        Some(Self { addr, tickets, task })
    }

    /// Takes no more requests.
    pub(crate) fn close(&self) {
        self.task.abort()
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
    /// `linked` are those the last repaint linked. They need another once they are drawn again.
    pub(crate) fn broken(linked: &HashSet<String>, out: &[u8], screen: &ghostty_vt::Terminal) -> bool {
        let on_screen = Self::wrapped(screen);
        if on_screen.is_empty() {
            return false;
        }
        // The program may move the cursor over spaces, or between wide characters.
        let squash = |text: &str| text.split_whitespace().collect::<String>();
        let text = squash(&plain_text(out));
        on_screen.iter().any(|path| {
            // A few letters may be from anywhere: the end of the path has to be there.
            let end = path.char_indices().rev().nth(11).map_or(0, |(at, _)| at);
            !linked.contains(path) || text.contains(&squash(&path[end..]))
        })
    }

    /// The paths on `screen` that are broken over rows.
    pub(crate) fn wrapped(screen: &ghostty_vt::Terminal) -> HashSet<String> {
        wrapped(&screen.visible_text(), screen.size().0.into()).into_iter().map(|(path, _)| path).collect()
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
    /// `inside` is whether a link of the program's own is open, from one output to the next.
    pub(crate) fn embed(&self, out: Vec<u8>, screen: &str, cols: u16, folders: &[&str], inside: &mut bool) -> Vec<u8> {
        let text = plain_text(&out);
        // Where `text` has paths. More than there are tickets would only end the first ones' links.
        let mut found = mentions(&text);
        found.sort_unstable();
        let paths: HashMap<_, _> = found.into_iter().rev().take(TICKETS).rev().collect();
        // The paths only the screen may have in one piece, and the files they may mean.
        let mut shows: Vec<(String, Vec<String>)> = Vec::new();
        for (path, piece) in wrapped(screen, cols.into()) {
            // The last row may also hold a path of its own.
            let mut found = files(&path, folders);
            found.extend(files(&piece, folders));
            shows.push((path, found));
        }
        for (start, end) in mentions(screen) {
            shows.push((screen[start..end].to_owned(), files(&screen[start..end], folders)));
        }
        let mut seen = HashSet::new();
        shows.retain(|(show, files)| !files.is_empty() && seen.insert(show.clone()));
        if paths.is_empty() && shows.is_empty() && !out.windows(4).any(|part| part == b"\x1b]8;") {
            return out;
        }
        // The longest first: one can begin another.
        shows.sort_by_key(|(show, _)| std::cmp::Reverse(show.len()));
        let word = |b: Option<&u8>| b.is_some_and(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'-'));
        let mut linked = Vec::with_capacity(out.len() + 128);
        let mut rest = out.as_slice();
        let mut at = 0; // in `text`
        let mut before = 0;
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
                    *inside = !matches!(uri.first(), None | Some(7 | 0x1b));
                }
                at += plain(sequence).len();
                // Moving the cursor starts new text; a change of color does not.
                if sequence.starts_with(b"\x1b[") && !sequence.ends_with(b"m") {
                    before = 0;
                }
                rest = after;
                continue;
            }
            let hit = if *inside || before == b'.' || word(Some(&before)) {
                None
            } else {
                let whole = |show: &str| shown(show, rest).filter(|len| !word(rest.get(*len)));
                let here =
                    paths.get(&at).and_then(|end| Some((whole(&text[at..*end])?, files(&text[at..*end], folders))));
                let wide = shows.iter().find_map(|(show, files)| Some((whole(show)?, files.clone())));
                let longest = here.into_iter().chain(wide).max_by_key(|(len, _)| *len);
                longest.and_then(|(len, files)| Some((len, self.url(&files)?)))
            };
            let len = hit.as_ref().map_or(1, |(len, _)| *len);
            if let Some((_, url)) = &hit {
                linked.extend_from_slice(format!("\x1b]8;;{url}\x1b\\").as_bytes());
            }
            linked.extend_from_slice(&rest[..len]);
            if hit.is_some() {
                linked.extend_from_slice(b"\x1b]8;;\x1b\\");
            }
            at += if hit.is_some() { plain(&rest[..len]).len() } else { 1 };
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
                if tickets.len() >= TICKETS {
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

/// The file at `path`, and its name, which may differ from that of a symlink to it.
fn read(path: &str) -> Option<(Vec<u8>, String)> {
    use std::io::Read;
    const MAX: u64 = 16 << 20;
    let path = Path::new(path).canonicalize().ok()?;
    let name = path.file_name()?.to_str()?;
    mime(name)?;
    let file = crate::platform::open_regular(&path).ok()?;
    if file.metadata().ok()?.len() > MAX {
        return None;
    }
    let mut data = vec![];
    file.take(MAX + 1).read_to_end(&mut data).ok()?;
    (data.len() <= MAX as usize).then(|| (data, name.to_owned()))
}

async fn respond(mut stream: TcpStream, tickets: &Tickets) -> std::io::Result<()> {
    let mut buf = [0; 8192];
    let mut n = 0;
    let patience = tokio::time::Instant::now() + Duration::from_secs(5);
    while n < buf.len() {
        let count = tokio::time::timeout_at(patience, stream.read(&mut buf[n..])).await??;
        if count == 0 {
            return Ok(());
        }
        n += count;
        if buf[..n].windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    let req = std::str::from_utf8(&buf[..n]).unwrap_or_default();
    let body = !req.starts_with("HEAD ");
    let key =
        req.strip_prefix(if body { "GET /" } else { "HEAD /" }).and_then(|s| s.split_once(" HTTP/")).map(|(k, _)| k);
    let files = tickets
        .lock()
        .ok()
        .and_then(|ts| ts.iter().find(|t| Some(t.key.as_str()) == key).map(|t| t.files.clone()))
        .unwrap_or_default();
    let found = tokio::task::spawn_blocking(move || files.iter().find_map(|file| read(file)));
    if let Ok(Some((data, name))) = found.await
        && let Some(kind) = mime(&name)
    {
        // RFC 8187, encoding every byte that is not plainly safe in a header.
        let saved_as: String = name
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
        return stream.write_all(if body { &data } else { &[] }).await;
    }
    let why = "Not found. The file is gone or over 16 MiB, its link has expired, or its path is relative to another folder.\n";
    let headers = format!(
        "HTTP/1.1 404 Not Found\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        why.len()
    );
    stream.write_all(headers.as_bytes()).await?;
    stream.write_all(if body { why.as_bytes() } else { &[] }).await
}

#[cfg(test)]
mod tests;
