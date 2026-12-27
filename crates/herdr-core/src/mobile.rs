//! Per-viewer translation. The PTY and shared screen keep the original bytes.
mod cache;
pub(crate) use cache::Cache;
pub(crate) mod links;
#[cfg(test)]
mod tests;
use crate::wire::Conn;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::net::Ipv4Addr;
use std::sync::Arc;

/// The phone an SSH connection came from and the address it reached, which are both on Tailscale.
pub(crate) fn tailnet(ssh: &str) -> Option<[Ipv4Addr; 2]> {
    let mut fields = ssh.split_whitespace();
    let ends: [Ipv4Addr; 2] = [fields.next()?.parse().ok()?, fields.nth(1)?.parse().ok()?];
    // 100.64.0.0/10
    ends.iter().all(|ip| matches!(ip.octets(), [100, 64..=127, ..])).then_some(ends)
}

/// `hc connect` tells the core which SSH address its viewer came from.
pub(crate) fn mark(line: &mut Vec<u8>) {
    let Ok(ssh) = std::env::var("SSH_CONNECTION") else { return };
    let Ok(mut req) = serde_json::from_slice::<serde_json::Value>(line) else { return };
    if req["method"] == "hello" && req["params"]["framed"] == true && req["params"]["core"].is_null() {
        req["params"]["mobile_ssh"] = ssh.into();
        *line = req.to_string().into_bytes();
        line.push(b'\n');
    }
}

/// Makes a connection from a phone a mobile one. Its file links open only on that phone.
/// A config that cannot be read may turn this off, so it does.
pub(crate) async fn join(
    cfg: Result<crate::config::Config, crate::rpc::RpcError>,
    conn: &Conn,
    hello: &serde_json::Value,
) {
    // Other machines' cores also come in this way.
    if !hello["core"].is_null() {
        return;
    }
    let Some([phone, host]) = tailnet(hello["mobile_ssh"].as_str().unwrap_or_default()) else { return };
    match cfg {
        Ok(cfg) if cfg.mobile != Some(false) => {
            let _ = conn.mobile.set(links::Links::listen(phone, host).await);
        }
        Ok(_) => {}
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "core: {}; mobile support is off", error.message);
        }
    }
}

/// The phone app drops its line in the background and comes back when it is opened again. Its
/// viewer is then the one in use and sets the size, unlike a computer's after a dropped line.
pub(crate) fn returned(conn: Option<&Arc<Conn>>, method: &str, params: &mut serde_json::Value) {
    if method == "terminal.attach" && params["resumed"] == true && conn.is_some_and(|conn| conn.mobile.get().is_some())
    {
        params["resumed"] = false.into();
    }
}

/// Where relative paths of the agent in a terminal start: the folder it is in, or was started in.
/// None without an agent, which is a program that reports its status: only agents' files are linked.
pub(crate) fn folders(terminal: &crate::terminals::Terminal) -> Option<[&str; 2]> {
    terminal.status.as_ref()?;
    Some([terminal.last_cwd.as_ref().unwrap_or(&terminal.cwd), &terminal.cwd])
}

/// Live output as this viewer needs it, and whether it needs a repaint: it lost an
/// image, or a path came in pieces.
pub(crate) fn live<'a>(
    filter: &mut Option<Box<Filter>>,
    screen: &ghostty_vt::Terminal,
    folders: Option<[&str; 2]>,
    bytes: &'a [u8],
) -> (Cow<'a, [u8]>, bool) {
    let Some(filter) = filter else { return (Cow::Borrowed(bytes), false) };
    let out = filter.output(bytes);
    let out = match (filter.conn.mobile.get(), folders) {
        (Some(Some(links)), Some(folders)) => {
            filter.stale |=
                links::Links::split(&mut filter.line, &out) || links::Links::broken(&filter.wrapped, &out, screen);
            links.embed(out, "", 0, &folders, &mut filter.inside)
        }
        _ => out,
    };
    (Cow::Owned(out), filter.stale)
}

/// A whole-screen paint as this viewer needs it. Every paint that replaces a viewer's
/// screen goes through here, or a mobile viewer gets placeholders it cannot draw.
pub(crate) fn paint<'a>(
    filter: &mut Option<Box<Filter>>,
    screen: &ghostty_vt::Terminal,
    relay: Option<&crate::relay::Relay>,
    folders: Option<[&str; 2]>,
    paint: &'a [u8],
) -> Cow<'a, [u8]> {
    let Some(filter) = filter else { return Cow::Borrowed(paint) };
    **filter = Filter { conn: filter.conn.clone(), ..Default::default() };
    if let Some(relay) = relay {
        relay.images.seed(filter);
    }
    // A sequence the program has not finished comes last: nothing may go in between.
    let open = screen.continuation().filter(|open| paint.ends_with(open)).unwrap_or_default();
    let (paint, open) = paint.split_at(paint.len() - open.len());
    let out = filter.output(paint);
    filter.stale = false;
    let mut out = match (filter.conn.mobile.get(), folders) {
        (Some(Some(links)), Some(folders)) => {
            filter.wrapped = links::Links::wrapped(screen);
            let mut out = links.embed(out, &screen.visible_text(), screen.size().0, &folders, &mut filter.inside);
            out.extend(links.own(&screen.links()));
            out
        }
        _ => out,
    };
    out.extend(filter.output(open));
    Cow::Owned(out)
}

#[derive(Default)]
pub(crate) struct Filter {
    conn: Arc<Conn>,
    uploads: HashMap<u32, Arc<Vec<u8>>>,
    images: HashMap<u32, (u16, u16)>,
    drawn: HashSet<u32>,
    /// A drawn image is gone from the phone. A program's placeholders outlive a cleared screen
    /// and a new upload of their image; the direct placements made of them do not.
    stale: bool,
    /// Placeholders went out as they are: their image was not there yet.
    unknown: bool,
    line: Vec<u8>,
    /// Whether a link of the program's own is open.
    inside: bool,
    /// The paths broken over rows that the last repaint linked.
    wrapped: HashSet<String>,
    color: Option<u32>,
    pending: Vec<u8>,
}

const CELL: &[u8] = "\u{10eeee}".as_bytes();

impl Filter {
    /// None for a viewer that is not mobile.
    pub(crate) fn new(conn: &Arc<Conn>) -> Option<Box<Self>> {
        conn.mobile.get().map(|_| Box::new(Filter { conn: conn.clone(), ..Default::default() }))
    }

    fn graphics(&mut self, data: &[u8], out: &mut Vec<u8>) -> Option<()> {
        let end = data.iter().position(|b| *b == b';').unwrap_or(data.len());
        let header = std::str::from_utf8(&data[..end]).ok()?;
        let field = |key| header.split(',').find_map(|s| s.strip_prefix(key));
        let action = field("a=")?;
        if action == "d" {
            match field("d=").unwrap_or("a") {
                "a" | "A" => self.images.clear(),
                "i" | "I" => {
                    self.images.remove(&field("i=")?.parse::<u32>().ok()?);
                }
                _ => {}
            }
        }
        if field("U=") != Some("1") || !matches!(action, "p" | "T") {
            return None;
        }
        let id = field("i=")?.parse::<u32>().ok()?;
        let cols = field("c=")?.parse::<u16>().ok()?;
        let rows = field("r=")?.parse::<u16>().ok()?;
        if cols == 0 || rows == 0 || id == 0 {
            return None;
        }
        if self.images.len() >= 1024 {
            self.images.clear();
            self.drawn.clear();
        }
        self.stale |= self.unknown || self.drawn.contains(&id);
        self.uploads.remove(&id);
        self.images.insert(id, (cols, rows));
        if action == "T" {
            out.extend_from_slice(b"\x1b_Ga=t");
            for part in header.split(',') {
                if !matches!(part.split('=').next().unwrap_or_default(), "a" | "U" | "c" | "r" | "C" | "p" | "z") {
                    out.push(b',');
                    out.extend_from_slice(part.as_bytes());
                }
            }
            out.extend_from_slice(&data[end..]);
            out.extend_from_slice(b"\x1b\\");
        }
        Some(())
    }

    fn sgr(&mut self, bytes: &[u8]) {
        let Ok(s) = std::str::from_utf8(bytes) else { return };
        let id = |parts: &[&str]| parts.iter().try_fold(0, |id, v| Some((id << 8) | u32::from(v.parse::<u8>().ok()?)));
        let mut rest: Vec<_> = s.split(';').collect();
        while let Some(part) = rest.first() {
            let parts: Vec<_> = part.split(':').collect();
            // As one parameter, a color may name its color space first.
            let (of, color, len) = match (&parts[..], &rest[..]) {
                ([of @ ("38" | "48" | "58"), "2", _, rgb @ ..], _) if rgb.len() >= 3 => (*of, id(&rgb[..3]), 1),
                ([of @ ("38" | "48" | "58"), "2", rgb @ ..], _) => (*of, id(rgb), 1),
                ([of @ ("38" | "48" | "58"), "5", n], _) => (*of, id(&[n]), 1),
                (_, [of @ ("38" | "48" | "58"), "2", r, g, b, ..]) => (*of, id(&[r, g, b]), 5),
                (_, [of @ ("38" | "48" | "58"), "5", n, ..]) => (*of, id(&[n]), 3),
                (_, ["38" | "48" | "58", ..]) => return,
                (["" | "0" | "30" | "31" | "32" | "33" | "34" | "35" | "36" | "37" | "39"], _)
                | (["90" | "91" | "92" | "93" | "94" | "95" | "96" | "97"], _) => ("38", None, 1),
                _ => ("", None, 1),
            };
            if of == "38" {
                self.color = color
            }
            rest.drain(..len);
        }
    }

    // None asks for the rest of a split cell. Keep unrecognised cells unchanged.
    fn cell(&mut self, bytes: &[u8], out: &mut Vec<u8>) -> Option<usize> {
        let mut end = CELL.len();
        let mut id = self.color?;
        let mut first = true;
        for i in 0..3 {
            // The third mark is optional. Wait for it only if there is no such image without it.
            let known = i == 2 && self.images.contains_key(&id);
            if known && bytes.len() == end {
                break;
            }
            let b = *bytes.get(end)?;
            let n = match b {
                0xc0..=0xdf => 2,
                0xe0..=0xef => 3,
                _ => 0,
            };
            let mark = std::str::from_utf8(bytes.get(end..end + n)?).ok().and_then(|s| s.chars().next());
            let Some(index) = mark.and_then(|m| MARKS.binary_search(&(m as u32)).ok()) else {
                if known {
                    break;
                }
                out.extend_from_slice(&bytes[..end]);
                return Some(end);
            };
            if i == 2 {
                id |= (index as u32) << 24
            } else {
                first &= index == 0
            }
            end += n;
        }
        if let Some((cols, rows)) = self.images.get(&id) {
            if first {
                self.drawn.insert(id);
                if let Some(upload) = self.uploads.remove(&id) {
                    out.extend_from_slice(&upload);
                }
                out.extend_from_slice(format!("\x1b_Ga=p,i={id},c={cols},r={rows},C=1,q=2;\x1b\\").as_bytes());
            }
            out.push(b' ');
        } else {
            self.unknown = true;
            out.extend_from_slice(&bytes[..end])
        }
        Some(end)
    }

    fn output(&mut self, bytes: &[u8]) -> Vec<u8> {
        let mut buf = std::mem::take(&mut self.pending);
        buf.extend_from_slice(bytes);
        let mut input = buf.as_slice();
        let mut out = Vec::with_capacity(input.len());
        while !input.is_empty() {
            if input.starts_with(b"\x1b_G") {
                if let Some(i) = input.windows(2).position(|w| w == b"\x1b\\") {
                    if self.graphics(&input[3..i], &mut out).is_none() {
                        out.extend_from_slice(&input[..i + 2])
                    }
                    input = &input[i + 2..];
                    continue;
                }
                if input.len() < 65536 {
                    break;
                }
            } else if input.starts_with(b"\x1b[") {
                if let Some(i) = input[2..].iter().position(|b| (0x40..=0x7e).contains(b)) {
                    if input[i + 2] == b'm' {
                        self.sgr(&input[2..2 + i])
                    }
                    self.stale |= input.starts_with(b"\x1b[2J") && !self.drawn.is_empty();
                    out.extend_from_slice(&input[..i + 3]);
                    input = &input[i + 3..];
                    continue;
                }
                if input.len() < 256 {
                    break;
                }
            } else if let [0x1b, kind @ (b']' | b'P' | b'X' | b'^'), text @ ..] = input {
                // Whole, or the rest of a title would pass for text, and that of a link for another one.
                let end = text.iter().position(|b| *b == 0x1b || *b == 7 && *kind == b']');
                if end.is_none_or(|end| text[end..] == [0x1b]) && input.len() < 4096 {
                    break;
                }
            } else if b"\x1b_G".starts_with(input) {
                break;
            } else if self.color.is_some() && !self.images.is_empty() {
                if input.starts_with(CELL) {
                    let Some(n) = self.cell(input, &mut out) else { break };
                    input = &input[n..];
                    continue;
                }
                if CELL.starts_with(input) {
                    break;
                }
            }
            self.unknown |= input.starts_with(CELL);
            out.push(input[0]);
            input = &input[1..];
        }
        self.pending.extend_from_slice(input);
        out
    }
}
// First 256 entries of the Kitty graphics protocol row/column diacritic table.
const MARKS: &[u32] = &[
    0x0305, 0x030D, 0x030E, 0x0310, 0x0312, 0x033D, 0x033E, 0x033F, 0x0346, 0x034A, 0x034B, 0x034C, 0x0350, 0x0351,
    0x0352, 0x0357, 0x035B, 0x0363, 0x0364, 0x0365, 0x0366, 0x0367, 0x0368, 0x0369, 0x036A, 0x036B, 0x036C, 0x036D,
    0x036E, 0x036F, 0x0483, 0x0484, 0x0485, 0x0486, 0x0487, 0x0592, 0x0593, 0x0594, 0x0595, 0x0597, 0x0598, 0x0599,
    0x059C, 0x059D, 0x059E, 0x059F, 0x05A0, 0x05A1, 0x05A8, 0x05A9, 0x05AB, 0x05AC, 0x05AF, 0x05C4, 0x0610, 0x0611,
    0x0612, 0x0613, 0x0614, 0x0615, 0x0616, 0x0617, 0x0657, 0x0658, 0x0659, 0x065A, 0x065B, 0x065D, 0x065E, 0x06D6,
    0x06D7, 0x06D8, 0x06D9, 0x06DA, 0x06DB, 0x06DC, 0x06DF, 0x06E0, 0x06E1, 0x06E2, 0x06E4, 0x06E7, 0x06E8, 0x06EB,
    0x06EC, 0x0730, 0x0732, 0x0733, 0x0735, 0x0736, 0x073A, 0x073D, 0x073F, 0x0740, 0x0741, 0x0743, 0x0745, 0x0747,
    0x0749, 0x074A, 0x07EB, 0x07EC, 0x07ED, 0x07EE, 0x07EF, 0x07F0, 0x07F1, 0x07F3, 0x0816, 0x0817, 0x0818, 0x0819,
    0x081B, 0x081C, 0x081D, 0x081E, 0x081F, 0x0820, 0x0821, 0x0822, 0x0823, 0x0825, 0x0826, 0x0827, 0x0829, 0x082A,
    0x082B, 0x082C, 0x082D, 0x0951, 0x0953, 0x0954, 0x0F82, 0x0F83, 0x0F86, 0x0F87, 0x135D, 0x135E, 0x135F, 0x17DD,
    0x193A, 0x1A17, 0x1A75, 0x1A76, 0x1A77, 0x1A78, 0x1A79, 0x1A7A, 0x1A7B, 0x1A7C, 0x1B6B, 0x1B6D, 0x1B6E, 0x1B6F,
    0x1B70, 0x1B71, 0x1B72, 0x1B73, 0x1CD0, 0x1CD1, 0x1CD2, 0x1CDA, 0x1CDB, 0x1CE0, 0x1DC0, 0x1DC1, 0x1DC3, 0x1DC4,
    0x1DC5, 0x1DC6, 0x1DC7, 0x1DC8, 0x1DC9, 0x1DCB, 0x1DCC, 0x1DD1, 0x1DD2, 0x1DD3, 0x1DD4, 0x1DD5, 0x1DD6, 0x1DD7,
    0x1DD8, 0x1DD9, 0x1DDA, 0x1DDB, 0x1DDC, 0x1DDD, 0x1DDE, 0x1DDF, 0x1DE0, 0x1DE1, 0x1DE2, 0x1DE3, 0x1DE4, 0x1DE5,
    0x1DE6, 0x1DFE, 0x20D0, 0x20D1, 0x20D4, 0x20D5, 0x20D6, 0x20D7, 0x20DB, 0x20DC, 0x20E1, 0x20E7, 0x20E9, 0x20F0,
    0x2CEF, 0x2CF0, 0x2CF1, 0x2DE0, 0x2DE1, 0x2DE2, 0x2DE3, 0x2DE4, 0x2DE5, 0x2DE6, 0x2DE7, 0x2DE8, 0x2DE9, 0x2DEA,
    0x2DEB, 0x2DEC, 0x2DED, 0x2DEE, 0x2DEF, 0x2DF0, 0x2DF1, 0x2DF2, 0x2DF3, 0x2DF4, 0x2DF5, 0x2DF6, 0x2DF7, 0x2DF8,
    0x2DF9, 0x2DFA, 0x2DFB, 0x2DFC, 0x2DFD, 0x2DFE, 0x2DFF, 0xA66F, 0xA67C, 0xA67D, 0xA6F0, 0xA6F1, 0xA8E0, 0xA8E1,
    0xA8E2, 0xA8E3, 0xA8E4, 0xA8E5,
];
