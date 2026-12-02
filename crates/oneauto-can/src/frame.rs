// SPDX-License-Identifier: GPL-3.0-or-later
//! A classic CAN frame, the candump log format (`candump -L`: what SavvyCAN, cantools and can-utils read and write),
//! and the recorded-log player, the simulator's car. Everything read here is untrusted: bounded, never a panic.

/// A classic CAN frame: an 11-bit or 29-bit identifier and up to 8 bytes. CAN FD is not handled (a car of 2016 has none).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Frame {
    pub id: u32,
    pub ext: bool,
    pub rtr: bool,
    pub len: u8,
    pub data: [u8; 8],
}

impl Frame {
    /// A data frame; `None` for more than 8 bytes or an identifier too wide for its format.
    pub fn new(id: u32, ext: bool, data: &[u8]) -> Option<Frame> {
        if data.len() > 8 || id > if ext { 0x1FFF_FFFF } else { 0x7FF } {
            return None;
        }
        let mut d = [0u8; 8];
        d[..data.len()].copy_from_slice(data);
        Some(Frame { id, ext, rtr: false, len: data.len() as u8, data: d })
    }

    /// A standard (11-bit) data frame, for the tests and the simulator.
    pub fn std(id: u16, data: &[u8]) -> Frame {
        Frame::new(u32::from(id) & 0x7FF, false, &data[..data.len().min(8)]).unwrap_or(Frame { id: 0, ext: false, rtr: false, len: 0, data: [0; 8] })
    }

    pub fn bytes(&self) -> &[u8] {
        &self.data[..usize::from(self.len.min(8))]
    }

    /// The identifier as candump writes it: three hex digits, or eight for an extended one.
    pub fn id_hex(&self) -> String {
        if self.ext { format!("{:08X}", self.id) } else { format!("{:03X}", self.id) }
    }

    /// Roughly the frame's bits on the wire (header, CRC, gaps and a fifth for bit stuffing): for the bus load.
    pub fn bits(&self) -> u32 {
        let raw = if self.ext { 67 } else { 47 } + 8 * u32::from(self.len);
        raw + raw / 5
    }
}

/// The longest candump line read; longer is refused.
pub const LOG_LINE: usize = 96;

/// A CAN interface's name as Linux has it (`can0`, `vcan0`, `slcan0`), or the simulator's (`sim0`): at most 15
/// lowercase letters and digits, with one of those beginnings.
pub fn iface_ok(name: &str) -> bool {
    name.len() <= 15 && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()) && ["can", "vcan", "slcan", "sim"].iter().any(|p| name.strip_prefix(p).is_some_and(|n| !n.is_empty()))
}

fn hex_bytes(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) || s.len() > 16 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

/// One `candump -L` line, `(1700000000.123456) can0 123#DEADBEEF`: the time, the interface and the frame. `123#R` is a
/// remote frame; eight hex digits make an extended identifier; CAN FD (`##`) and anything else is `None`.
pub fn parse_log(line: &str) -> Option<(f64, String, Frame)> {
    let line = line.trim_end_matches(['\r', '\n']);
    if line.len() > LOG_LINE || !line.is_ascii() {
        return None;
    }
    let mut p = line.split(' ');
    let t = p.next()?.strip_prefix('(')?.strip_suffix(')')?.parse::<f64>().ok().filter(|t| t.is_finite() && *t >= 0.0)?;
    let iface = p.next().filter(|i| iface_ok(i))?.to_string();
    let (id, data) = p.next()?.split_once('#')?;
    if p.next().is_some() || data.starts_with('#') {
        return None;
    }
    let ext = match id.len() {
        3 => false,
        8 => true,
        _ => return None,
    };
    let id = u32::from_str_radix(id, 16).ok()?;
    let mut f = if let Some(r) = data.strip_prefix('R') {
        let mut f = Frame::new(id, ext, &[])?;
        f.rtr = true;
        f.len = if r.is_empty() { 0 } else { r.parse::<u8>().ok().filter(|n| *n <= 8)? };
        f
    } else {
        Frame::new(id, ext, &hex_bytes(data)?)?
    };
    f.data[usize::from(f.len)..].fill(0);
    Some((t, iface, f))
}

/// A frame as a `candump -L` line (no newline).
pub fn log_line(t: f64, iface: &str, f: &Frame) -> String {
    let data: String = if f.rtr { format!("R{}", if f.len > 0 { f.len.to_string() } else { String::new() }) } else { f.bytes().iter().map(|b| format!("{b:02X}")).collect() };
    format!("({t:.6}) {iface} {}#{data}", f.id_hex())
}

/// The recorded-log player: a candump log's frames again, at their recorded pace from `start`, in a loop. At most
/// `MAX_FRAMES` frames are kept; unreadable lines are skipped.
#[derive(Clone, Debug, Default)]
pub struct Player {
    frames: Vec<(f64, String, Frame)>,
    at: usize,
    /// The log's length, and how far the current loop is into it.
    span: f64,
    base: f64,
}

pub const MAX_FRAMES: usize = 200_000;

impl Player {
    pub fn new(text: &str) -> Player {
        let mut frames: Vec<(f64, String, Frame)> = text.lines().filter_map(parse_log).take(MAX_FRAMES).collect();
        let t0 = frames.first().map_or(0.0, |f| f.0);
        for f in &mut frames {
            f.0 = (f.0 - t0).max(0.0);
        }
        frames.sort_by(|a, b| a.0.total_cmp(&b.0));
        // A loop is the log's length and one gap more, so its last frame and the first again aren't on top of each other.
        let span = frames.last().map_or(0.0, |f| f.0) + 0.1;
        Player { frames, at: 0, span, base: 0.0 }
    }

    pub fn len(&self) -> usize {
        self.frames.len()
    }

    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    /// The frames due by `elapsed` seconds since the start (at most `max` a call), each with its interface.
    pub fn due(&mut self, elapsed: f64, max: usize) -> Vec<(String, Frame)> {
        let mut out = Vec::new();
        while !self.frames.is_empty() && out.len() < max {
            if self.at >= self.frames.len() {
                (self.at, self.base) = (0, self.base + self.span);
            }
            let (t, i, f) = &self.frames[self.at];
            if self.base + t > elapsed {
                break;
            }
            out.push((i.clone(), *f));
            self.at += 1;
        }
        out
    }
}

/// A small deterministic generator (xorshift) for the simulator and the random-bytes tests: no dependency.
#[derive(Clone, Debug)]
pub struct Rng(pub u64);

impl Rng {
    #[allow(clippy::should_implement_trait)] // a generator, not an iterator: it never ends
    pub fn next(&mut self) -> u64 {
        let mut x = self.0.max(1);
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    pub fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| self.next() as u8).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candump_lines_round_trip_and_junk_is_refused() {
        for l in ["(1700000000.123456) can0 123#DEADBEEF", "(0.000000) vcan0 7FF#", "(12.500000) can1 1234ABCD#0102030405060708", "(1.000000) can0 100#R", "(1.000000) can0 100#R4"] {
            let (t, i, f) = parse_log(l).unwrap_or_else(|| panic!("{l}"));
            assert_eq!(log_line(t, &i, &f), l);
        }
        let (_, _, f) = parse_log("(1.0) can0 3B3#0011").unwrap();
        assert_eq!((f.id, f.len, f.bytes()), (0x3B3, 2, &[0x00, 0x11][..]));
        for bad in ["", "can0 123#00", "(x) can0 123#00", "(1.0) CAN0 123#00", "(1.0) can0 1234#00", "(1.0) can0 800#00", "(1.0) can0 123#0", "(1.0) can0 123#001122334455667788", "(1.0) can0 123##100", "(1.0) can0 123#00 x", "(-1.0) can0 123#00", "(1.0) can0 123#R9", "(inf) can0 123#00"] {
            assert_eq!(parse_log(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn random_bytes_never_panic() {
        let mut r = Rng(7);
        for _ in 0..20_000 {
            let n = (r.next() % 120) as usize;
            let s = String::from_utf8_lossy(&r.bytes(n)).into_owned();
            let _ = parse_log(&s);
            let _ = parse_log(&format!("(1.0) can0 {s}"));
        }
    }

    #[test]
    fn the_player_keeps_the_pace_and_loops() {
        let mut p = Player::new("(100.0) can0 100#01\n(100.5) can0 101#02\njunk\n(101.0) can1 102#03\n");
        assert_eq!(p.len(), 3);
        assert_eq!(p.due(0.0, 10).len(), 1);
        assert_eq!(p.due(0.4, 10).len(), 0);
        let v = p.due(1.0, 10);
        assert_eq!(v.iter().map(|x| x.1.id).collect::<Vec<_>>(), [0x101, 0x102]);
        assert_eq!(v[1].0, "can1");
        // The next loop starts 1.1 s in.
        assert_eq!(p.due(1.05, 10).len(), 0);
        assert_eq!(p.due(1.1, 10)[0].1.id, 0x100);
        assert!(Player::new("").due(5.0, 10).is_empty());
    }
}
