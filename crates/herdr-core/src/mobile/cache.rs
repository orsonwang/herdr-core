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
        let mut buf = std::mem::take(&mut self.pending);
        let mut tail = bytes;
        if !buf.is_empty() {
            buf.extend_from_slice(bytes);
            tail = &buf;
        }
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
                "A" => self.saved.clear(),
                "I" => self.saved.retain(|entry| Some(entry.id) != id),
                // The image itself stays, and may be placed again.
                "a" => self.saved.iter_mut().for_each(|entry| entry.size = None),
                "i" => self.saved.iter_mut().filter(|entry| Some(entry.id) == id).for_each(|entry| entry.size = None),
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
            || !part.iter().all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(b))
        {
            self.partial = None;
            return;
        }
        // A later chunk may name its image too, but not say anew what it is.
        let more_of = |item: &Upload| id.is_none_or(|id| id == item.id && field("a=").or(field("f=")).is_none());
        let started = self.partial.take().filter(more_of);
        let mut item = if let Some(item) = started {
            item
        } else if let Some(id) = id.filter(|_| !part.is_empty()) {
            let mut bytes = format!("\x1b_Ga=t,i={id},q=2").into_bytes();
            for key in ["f=", "s=", "v=", "o=", "S="] {
                if let Some(v) = field(key)
                    && v.bytes().all(|b| b.is_ascii_alphanumeric())
                {
                    bytes.extend_from_slice(format!(",{key}{v}").as_bytes());
                }
            }
            Upload { id, size: if field("U=") == Some("1") { size() } else { None }, bytes: Arc::new(bytes) }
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
