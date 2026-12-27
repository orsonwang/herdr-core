//! Retain only complete inline Kitty uploads, never paths, arbitrary terminal
//! commands or PTY transcripts. Images live no longer than their terminal.
use std::collections::VecDeque;
use std::sync::Arc;

const LIMIT: usize = 2 << 20;
const START: &[u8] = b"\x1b_G";
const END: &[u8] = b"\x1b\\";

#[derive(Default)]
pub(crate) struct Cache {
    pending: Vec<u8>,
    partial: Option<Upload>,
    saved: VecDeque<Upload>,
    /// Links to files the program made, which a repaint loses.
    pub(super) labels: VecDeque<(String, String)>,
}
struct Upload {
    id: u32,
    size: Option<(u16, u16)>,
    bytes: Arc<Vec<u8>>,
}

impl Cache {
    pub fn seed(&self, filter: &mut super::Filter) {
        for item in &self.saved {
            if let Some(size) = item.size {
                filter.images.insert(item.id, size);
                filter.uploads.insert(item.id, item.bytes.clone());
            }
        }
    }
    pub fn observe(&mut self, bytes: &[u8]) {
        if self.pending.is_empty() && !bytes.contains(&27) {
            return;
        }
        for link in super::links::labels(bytes) {
            if !self.labels.contains(&link) {
                self.labels.push_back(link);
            }
        }
        while self.labels.len() > 64 {
            self.labels.pop_front();
        }
        let mut buf = std::mem::take(&mut self.pending);
        buf.extend_from_slice(bytes);
        let mut tail = buf.as_slice();
        while let Some(i) = tail.windows(3).position(|s| s == START) {
            let rest = &tail[i + 3..];
            let Some(n) = rest.windows(2).position(|s| s == END) else {
                if rest.len() < 65536 {
                    self.pending.extend_from_slice(&tail[i..]);
                }
                return;
            };
            self.command(&rest[..n]);
            tail = &rest[n + 2..];
        }
        for n in [2, 1] {
            if tail.ends_with(&START[..n]) {
                self.pending.extend_from_slice(&START[..n]);
                break;
            }
        }
    }
    fn command(&mut self, data: &[u8]) {
        let end = data.iter().position(|b| *b == b';').unwrap_or(data.len());
        let Ok(header) = std::str::from_utf8(&data[..end]) else { return };
        let field = |key| header.split(',').find_map(|s| s.strip_prefix(key));
        let id = field("i=").and_then(|v| v.parse::<u32>().ok());
        let size = || Some((field("c=")?.parse().ok()?, field("r=")?.parse().ok()?));
        let action = field("a=").unwrap_or("t");
        if action == "d" {
            self.partial = None;
            match field("d=").unwrap_or("a") {
                "a" | "A" => self.saved.clear(),
                "i" | "I" => self.saved.retain(|entry| Some(entry.id) != id),
                _ => {}
            }
            return;
        }
        if action == "p" && field("U=") == Some("1") {
            if let Some(old) = self.saved.iter_mut().find(|v| Some(v.id) == id) {
                old.size = size()
            }
            return;
        }
        let part = data.get(end + 1..).unwrap_or_default();
        if !matches!(action, "T" | "t")
            || field("t=").is_some_and(|t| t != "d")
            || part.is_empty()
            || !part.iter().all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(b))
        {
            self.partial = None;
            return;
        }
        let mut item = if let Some(id) = id {
            self.partial = None;
            let mut bytes = format!("\x1b_Ga=t,i={id},q=2").into_bytes();
            for key in ["f=", "s=", "v=", "o=", "S="] {
                if let Some(v) = field(key)
                    && v.bytes().all(|b| b.is_ascii_alphanumeric())
                {
                    bytes.extend_from_slice(format!(",{key}{v}").as_bytes());
                }
            }
            Upload { id, size: if field("U=") == Some("1") { size() } else { None }, bytes: Arc::new(bytes) }
        } else if let Some(item) = self.partial.take() {
            item
        } else {
            return;
        };
        let bytes = Arc::make_mut(&mut item.bytes);
        let more = field("m=") == Some("1");
        if bytes.ends_with(END) {
            bytes.extend_from_slice(b"\x1b_Gm=")
        } else {
            bytes.extend_from_slice(b",m=")
        }
        bytes.extend_from_slice(if more { b"1;" } else { b"0;" });
        bytes.extend_from_slice(part);
        bytes.extend_from_slice(END);
        if bytes.len() > LIMIT {
            self.saved.retain(|entry| entry.id != item.id);
            return;
        }
        if more {
            self.partial = Some(item);
            return;
        }
        // A repaint during the upload still has the old image, and the new one its place.
        if let Some(old) = self.saved.iter().position(|entry| entry.id == item.id) {
            let old = self.saved.remove(old);
            item.size = item.size.or(old.and_then(|old| old.size));
        }
        self.saved.push_back(item);
        while self.saved.len() > 32 || self.saved.iter().map(|e| e.bytes.len()).sum::<usize>() > LIMIT {
            self.saved.pop_front();
        }
    }
}
