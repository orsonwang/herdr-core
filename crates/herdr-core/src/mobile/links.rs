//! Optional, connection-scoped exports. Only the selected peer can use the listener.
//! Keep disk access and HTTP off the terminal output path.
use std::collections::VecDeque;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

const TTL: Duration = Duration::from_secs(300);
struct Ticket {
    name: String,
    key: String,
    until: Instant,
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

pub(super) fn candidate<'a>(root: &Path, line: &'a str) -> Option<&'a str> {
    let (before, tail) = line.split_once(root.to_str()?)?;
    if before.ends_with(|c: char| c.is_alphanumeric() || matches!(c, '/' | '.' | '_' | '-')) {
        return None;
    }
    let name = tail
        .strip_prefix('/')?
        .split(['\r', '\n', '\t', '"', '\'', '`', '<', '>', ')', ']', '：'])
        .next()?
        .trim_end_matches([' ', '.', ',', ';', '。']);
    if name.len() > 255
        || name.starts_with('.')
        || name.contains(['/', '\\', ':'])
        || name.chars().any(char::is_control)
    {
        return None;
    }
    mime(name)?;
    Some(name)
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

    /// Appends links for the last three exported paths in `text` to a paint of `rows`.
    /// They go just below the content, where a phone showing part of a taller screen
    /// still sees them, or over the bottom rows of a full screen.
    pub(crate) fn restore(&self, text: &str, rows: &[String], paint: &mut Vec<u8>) {
        let limit = rows.len().saturating_sub(1).min(3);
        let names = text.lines().rev().filter_map(|line| candidate(&self.root, line));
        let mut urls: Vec<_> = names.filter_map(|name| self.issue(name, true)).take(limit).collect();
        urls.dedup();
        urls.reverse();
        let used = rows.iter().rposition(|r| !r.trim().is_empty()).map_or(0, |last| last + 1);
        // One blank row stays free: the cursor usually waits there.
        let above = (used + 1).min(rows.len() - urls.len());
        for (row, url) in (above + 1..).zip(&urls) {
            paint.extend_from_slice(format!("\x1b7\x1b[{row};1H\x1b[0m\x1b[2K{}\x1b8", url.trim_end()).as_bytes());
        }
    }

    pub(crate) fn link(&self, line: &str) -> Option<String> {
        self.issue(candidate(&self.root, line)?, false)
    }

    fn issue(&self, name: &str, reuse: bool) -> Option<String> {
        let mut tickets = self.tickets.lock().ok()?;
        let now = Instant::now();
        tickets.retain(|t| t.until > now);
        if let Some(t) = tickets.iter().find(|t| t.name == name) {
            return reuse.then(|| format!("http://{}/{}", self.addr, t.key));
        }
        if tickets.len() >= 32 {
            tickets.pop_front();
        }
        // Herdr Android stops recognising URLs at a visual line break.
        let prefix = format!("http://{}/", self.addr);
        let length = 41usize.saturating_sub(prefix.len()).clamp(12, 16);
        const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
        let mut bytes = [0u8; 16];
        crate::platform::random_bytes(&mut bytes);
        let key: String = bytes[..length].iter().map(|b| ALPHABET[*b as usize % ALPHABET.len()] as char).collect();
        let url = format!("{prefix}{key}\r\n");
        tickets.push_back(Ticket { name: name.into(), key, until: now + TTL });
        Some(url)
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
    let name = tickets.lock().ok().and_then(|ts| {
        ts.iter().find(|t| Some(t.key.as_str()) == key && t.until > Instant::now()).map(|t| t.name.clone())
    });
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
        let mut links = Links::listen(local, local, dir.clone()).await.unwrap();
        let listener = links.addr;
        links.addr = "100.100.100.100:65535".parse().unwrap();
        let display = format!("{}/example file.png", dir.display());
        let path = display.as_str();
        let url = links.link(path).unwrap();
        assert!(links.link(path).is_none());
        let key = url.trim().rsplit('/').next().unwrap();
        // Android stops link detection at the first visual line break.
        assert!(url.trim().len() <= 41);
        assert!(key.len() >= 12);
        // A phone may show only the part of a taller screen around the text.
        let restored = |used: usize| {
            let mut rows = vec!["  ".to_string(); 41];
            rows[..used].fill("x ".into());
            let mut paint = Vec::new();
            links.restore(path, &rows, &mut paint);
            String::from_utf8(paint).unwrap()
        };
        assert!(restored(5).contains(&format!("\x1b[7;1H\x1b[0m\x1b[2K{}", url.trim())));
        assert!(restored(41).contains("\x1b[41;1H"));
        links.addr = listener;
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
        links.tickets.lock().unwrap()[0].until = Instant::now();
        assert!(fetch(links.addr, key).await.starts_with(b"HTTP/1.1 404"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
