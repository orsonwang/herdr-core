//! Optional, connection-scoped exports. Only the selected peer can use the listener.
//! Keep disk access and HTTP off the terminal output path.
use std::collections::VecDeque;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

struct Ticket {
    name: String,
    key: String,
}
type Tickets = Arc<Mutex<VecDeque<Ticket>>>;

pub(crate) struct Links {
    root: PathBuf,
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

/// The exported files whose paths appear in `text`, which may go on right after a path.
pub(super) fn names<'a>(root: &str, text: &'a str) -> Vec<&'a str> {
    let word = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-');
    let name = |at: usize| {
        // Part of a longer path or a URL is not this folder.
        if text[..at].ends_with(|c: char| c.is_alphanumeric() || matches!(c, '/' | '.' | '_' | '-')) {
            return None;
        }
        let rest = text[at + root.len()..].strip_prefix('/')?;
        let end = |c: char| c.is_control() || matches!(c, '/' | '\\' | ':' | '"' | '\'' | '`' | '<' | '>');
        let part = &rest[..rest.find(end).unwrap_or(rest.len())];
        if part.starts_with('.') {
            return None;
        }
        // Names may hold spaces, so a name ends at the first extension that is shared.
        part.match_indices('.').find_map(|(dot, _)| {
            let tail = &part[dot + 1..];
            let len = tail.find(|c| !word(c)).unwrap_or(tail.len());
            let after = &rest[dot + 1 + len..];
            let goes_on = after.starts_with('/') || after.strip_prefix('.').is_some_and(|s| s.starts_with(word));
            let name = &part[..dot + 1 + len];
            (!goes_on && name.len() <= 255 && mime(name).is_some()).then_some(name)
        })
    };
    text.match_indices(root).filter_map(|(at, _)| name(at)).collect()
}

/// How much of `bytes` shows `path`, which may change color or wrap on the way.
fn shown(path: &str, bytes: &[u8]) -> Option<usize> {
    let mut at = 0;
    for (i, b) in path.bytes().enumerate() {
        while i > 0 && bytes.get(at) != Some(&b) {
            let rest = &bytes[at..];
            at += if rest.starts_with(b"\r\n") {
                2
            } else {
                let end = rest.strip_prefix(b"\x1b[")?.iter().position(|b| (0x40..=0x7e).contains(b))?;
                (rest[end + 2] == b'm').then_some(end + 3)?
            };
        }
        (bytes.get(at) == Some(&b)).then_some(())?;
        at += 1;
    }
    Some(at)
}

/// The length of the OSC, DCS or APC string `bytes` start with. Its text is not on screen.
fn string(bytes: &[u8]) -> Option<usize> {
    if !matches!(bytes, [0x1b, b']' | b'P' | b'_' | b'^' | b'X', ..]) {
        return None;
    }
    let end = bytes.iter().skip(2).position(|b| matches!(b, 7 | 0x1b)).map_or(bytes.len(), |at| at + 2);
    Some(end)
}

impl Links {
    pub(crate) async fn start(cfg: crate::config::Config) -> Option<Self> {
        let peer = cfg.mobile_peer?;
        let host = cfg.mobile_bind?;
        let root = cfg.mobile_share?;
        let tail = |ip: Ipv4Addr| u32::from(ip) >> 22 == u32::from(Ipv4Addr::new(100, 64, 0, 0)) >> 22;
        if !tail(peer) || !tail(host) || !root.is_absolute() || root.parent().is_none() {
            return None;
        }
        Self::listen(peer, host, root).await
    }

    async fn listen(peer: Ipv4Addr, host: Ipv4Addr, root: PathBuf) -> Option<Self> {
        let socket = TcpListener::bind((host, 0)).await.ok()?;
        let addr = socket.local_addr().ok()?;
        let tickets = Tickets::default();
        let shared = tickets.clone();
        let dir = root.clone();
        let task = tokio::spawn(async move {
            while let Ok((stream, remote)) = socket.accept().await {
                if remote.ip() != peer {
                    continue;
                }
                let _ = tokio::time::timeout(Duration::from_secs(20), respond(stream, &shared, &dir)).await;
            }
        });
        Some(Self { root, addr, tickets, task })
    }

    /// Makes the exported paths in `out` clickable (OSC 8) and leaves how they look alone.
    /// `screen` is the text `out` paints, where a wrapped path is still whole.
    pub(crate) fn embed(&self, out: Vec<u8>, screen: &str) -> Vec<u8> {
        let Some(root) = self.root.to_str() else { return out };
        let text = String::from_utf8_lossy(&out);
        let mut paths: Vec<_> = names(root, &text).into_iter().chain(names(root, screen)).collect();
        if paths.is_empty() {
            return out;
        }
        // The longest first: one name can begin another.
        paths.sort_unstable_by_key(|name| (std::cmp::Reverse(name.len()), *name));
        paths.dedup();
        let paths: Vec<_> = paths.into_iter().map(|name| (format!("{root}/{name}"), name)).collect();
        let mut linked = Vec::with_capacity(out.len() + 128);
        let mut rest = out.as_slice();
        while let Some(&b) = rest.first() {
            let mut len = string(rest).unwrap_or(1);
            let hit = paths.iter().filter(|_| b == b'/').find_map(|(path, name)| Some((shown(path, rest)?, name)));
            if let Some((n, name)) = hit
                && let Some(url) = self.url(name)
            {
                len = n;
                linked.extend_from_slice(format!("\x1b]8;;{url}\x1b\\").as_bytes());
                linked.extend_from_slice(&rest[..n]);
                linked.extend_from_slice(b"\x1b]8;;\x1b\\");
            } else {
                linked.extend_from_slice(&rest[..len]);
            }
            rest = &rest[len..];
        }
        linked
    }

    /// A file keeps its URL for as long as the connection lasts.
    fn url(&self, name: &str) -> Option<String> {
        let mut tickets = self.tickets.lock().ok()?;
        let key = match tickets.iter().find(|t| t.name == name) {
            Some(t) => t.key.clone(),
            None => {
                if tickets.len() >= 256 {
                    tickets.pop_front();
                }
                let key = crate::platform::random_hex();
                tickets.push_back(Ticket { name: name.into(), key: key.clone() });
                key
            }
        };
        Some(format!("http://{}/{key}", self.addr))
    }
}

fn read(root: &Path, name: &str) -> Option<Vec<u8>> {
    use std::io::Read;
    const MAX: u64 = 16 << 20;
    let file = root.join(name);
    // Not following links: only what is in the folder itself is shared.
    let meta = file.symlink_metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX {
        return None;
    }
    // The file may have been swapped since: the opened handle is checked again.
    let mut data = vec![];
    crate::platform::open_export(&file).ok()?.take(MAX + 1).read_to_end(&mut data).ok()?;
    (data.len() <= MAX as usize).then_some(data)
}

async fn respond(mut stream: TcpStream, tickets: &Tickets, root: &Path) -> std::io::Result<()> {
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
    let name =
        tickets.lock().ok().and_then(|ts| ts.iter().find(|t| Some(t.key.as_str()) == key).map(|t| t.name.clone()));
    if let Some(name) = name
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
        let dir = root.to_owned();
        if let Ok(Some(data)) = tokio::task::spawn_blocking(move || read(&dir, &name)).await {
            let headers = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Disposition: inline; filename*=UTF-8''{saved_as}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n",
                data.len()
            );
            stream.write_all(headers.as_bytes()).await?;
            return stream.write_all(&data).await;
        }
    }
    stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await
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
        let links = Links::listen(local, local, dir.clone()).await.unwrap();
        let root = dir.to_str().unwrap();
        let embed = |out: &str, screen: &str| String::from_utf8(links.embed(out.into(), screen)).unwrap();
        let url = links.url("example file.png").unwrap();
        let link = |shown: &str| format!("\x1b]8;;{url}\x1b\\{shown}\x1b]8;;\x1b\\");
        let path = format!("{root}/example file.png");
        // The text stays as it was, wherever the path is in it.
        assert_eq!(embed(&format!("見 {path} 和\r\n"), ""), format!("見 {} 和\r\n", link(&path)));
        assert_eq!(embed("no path", ""), "no path");
        // A repaint breaks a wrapped path into rows, and colors may change inside it.
        let (a, b) = path.split_at(root.len() + 4);
        let wrapped = format!("{a}\x1b[0m\r\n\x1b[34m{b}");
        assert_eq!(embed(&wrapped, &path), link(&wrapped));
        // Titles and other links carry paths that are not on screen.
        let title = format!("\x1b]0;{path}\x07");
        assert_eq!(embed(&format!("{title}{path}"), ""), format!("{title}{}", link(&path)));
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
        std::fs::remove_dir_all(dir).unwrap();
    }
}
