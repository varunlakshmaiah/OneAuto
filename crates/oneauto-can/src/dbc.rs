// SPDX-License-Identifier: GPL-3.0-or-later
//! The signal database: a bounded parser for the part of the DBC format OneAuto needs (`BO_` messages and their `SG_`
//! signals: start bit, length, byte order, sign, scale, offset, unit, and simple multiplexing), the decoding of a
//! frame's signals, and the mapping file that binds DBC signals to OneAuto's normalised channels.
//!
//! OneAuto ships no car's DBC. The maintainer's go on the data partition's `dbc/` (root copies them for the process); the
//! image's in /usr/share/oneauto/dbc. A file named `<interface>-*.dbc` (`can1-ms.dbc`) is that interface's alone;
//! any other is every car interface's. The mapping files (`*.map`) hold lines `<Message>.<Signal> <channel>
//! [<factor>]`; `#` starts a comment. `fixtures/sim.dbc` and `sim.map` are the invented test car's.

use std::collections::HashMap;

use oneauto_sensors::chan::Chan;

use crate::frame::Frame;

/// The bounds: a file, a line, the messages in a file, the signals in a message.
pub const MAX_FILE: usize = 1 << 20;

/// `text` cut to at most `max` bytes, at a character boundary (a multibyte character straddling the cut must not drop the whole file).
pub fn cut(text: &str, max: usize) -> &str {
    let mut n = text.len().min(max);
    while !text.is_char_boundary(n) {
        n -= 1;
    }
    &text[..n]
}
pub const MAX_LINE: usize = 512;
pub const MAX_MESSAGES: usize = 1024;
pub const MAX_SIGNALS: usize = 128;

#[derive(Clone, Debug, PartialEq)]
pub enum Mux {
    None,
    /// The message's multiplexor (`M`).
    Selector,
    /// Decoded only when the multiplexor reads this (`m3`).
    When(u64),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Signal {
    pub name: String,
    pub start: u16,
    pub len: u16,
    /// Intel (`@1`, least significant byte first) or Motorola (`@0`).
    pub little: bool,
    pub signed: bool,
    pub scale: f64,
    pub offset: f64,
    pub unit: String,
    pub mux: Mux,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub id: u32,
    pub ext: bool,
    pub name: String,
    pub len: u8,
    pub signals: Vec<Signal>,
}

fn ident_ok(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// `SG_ Name [M|mN] : 0|16@1- (0.1,0) [-900|900] "deg" Receivers`.
fn parse_signal(l: &str) -> Option<Signal> {
    let rest = l.strip_prefix("SG_ ")?.trim_start();
    let (head, body) = rest.split_once(':')?;
    let mut h = head.split_whitespace();
    let name = h.next().filter(|n| ident_ok(n))?.to_string();
    let mux = match h.next() {
        None => Mux::None,
        Some("M") => Mux::Selector,
        Some(m) => Mux::When(m.strip_prefix('m')?.parse().ok()?),
    };
    if h.next().is_some() {
        return None;
    }
    let body = body.trim_start();
    let (layout, body) = body.split_once(' ')?;
    let (start, rest) = layout.split_once('|')?;
    let (len, rest) = rest.split_once('@')?;
    let (start, len): (u16, u16) = (start.parse().ok()?, len.parse().ok()?);
    let (little, signed) = match rest {
        "1+" => (true, false),
        "1-" => (true, true),
        "0+" => (false, false),
        "0-" => (false, true),
        _ => return None,
    };
    if !(1..=64).contains(&len) || start > 63 {
        return None;
    }
    let body = body.trim_start();
    let (factor, body) = body.strip_prefix('(')?.split_once(')')?;
    let (scale, offset) = factor.split_once(',')?;
    let num = |s: &str| s.trim().parse::<f64>().ok().filter(|v| v.is_finite());
    let (scale, offset) = (num(scale)?, num(offset)?);
    // [min|max], ignored; then the unit in quotes.
    let body = body.trim_start();
    let body = body.strip_prefix('[')?.split_once(']')?.1.trim_start();
    let unit = body.strip_prefix('"')?.split_once('"')?.0;
    if unit.len() > 16 || unit.chars().any(char::is_control) {
        return None;
    }
    Some(Signal { name, start, len, little, signed, scale, offset, unit: unit.into(), mux })
}

/// The messages in a DBC text; a line that isn't understood is skipped (and counted), never a panic.
pub fn parse(text: &str) -> (Vec<Message>, usize) {
    let mut out: Vec<Message> = Vec::new();
    let mut skipped = 0;
    let mut in_msg = false;
    for l in cut(text, MAX_FILE).lines() {
        let l = l.trim();
        if l.len() > MAX_LINE {
            skipped += 1;
            continue;
        }
        if let Some(rest) = l.strip_prefix("BO_ ") {
            in_msg = false;
            // BO_ 640 STEERING: 8 ECU
            let mut p = rest.split_whitespace();
            let (Some(id), Some(name), Some(len)) = (p.next(), p.next(), p.next()) else {
                skipped += 1;
                continue;
            };
            let (Ok(raw), Some(name), Ok(len)) = (id.parse::<u32>(), name.strip_suffix(':').filter(|n| ident_ok(n)), len.parse::<u8>()) else {
                skipped += 1;
                continue;
            };
            let ext = raw & 0x8000_0000 != 0;
            let id = raw & 0x1FFF_FFFF;
            if len > 8 || (!ext && id > 0x7FF) || out.len() >= MAX_MESSAGES {
                skipped += 1;
                continue;
            }
            out.push(Message { id, ext, name: name.into(), len, signals: Vec::new() });
            in_msg = true;
        } else if l.starts_with("SG_ ") {
            match (in_msg, parse_signal(l), out.last_mut()) {
                (true, Some(s), Some(m)) if m.signals.len() < MAX_SIGNALS => m.signals.push(s),
                _ => skipped += 1,
            }
        } else if !l.is_empty() && !l.starts_with(' ') {
            in_msg = false;
        }
    }
    (out, skipped)
}

/// A signal's raw bits from the frame's bytes, or `None` if they don't fit in its length.
pub fn raw(s: &Signal, data: &[u8]) -> Option<u64> {
    let bit = |pos: u16| -> Option<u64> { Some(u64::from(data.get(usize::from(pos / 8))? >> (pos % 8) & 1)) };
    let mut v: u64 = 0;
    if s.little {
        for i in 0..s.len {
            v |= bit(s.start.checked_add(i)?)? << i;
        }
    } else {
        // Motorola: the start bit is the most significant; downwards within a byte, then the next byte's top bit.
        let mut pos = s.start;
        for i in 0..s.len {
            v = v << 1 | bit(pos)?;
            if i + 1 < s.len {
                pos = if pos.is_multiple_of(8) { pos.checked_add(15)? } else { pos - 1 };
            }
        }
    }
    Some(v)
}

/// Writes `v` (in the signal's unit) into `data`: the inverse of [`value`]. `false` if it does not fit the frame or the
/// signal's range of raw values (nothing is written then).
pub fn put(s: &Signal, data: &mut [u8], v: f64) -> bool {
    if !v.is_finite() || s.scale == 0.0 || s.len == 0 || s.len > 64 {
        return false;
    }
    let r = ((v - s.offset) / s.scale).round();
    let bits = if s.signed {
        let half = 2f64.powi(i32::from(s.len) - 1);
        if !(-half..half).contains(&r) {
            return false;
        }
        (r as i64 as u64) & (u64::MAX >> (64 - s.len))
    } else {
        if !(0.0..2f64.powi(i32::from(s.len))).contains(&r) {
            return false;
        }
        r as u64
    };
    // The same bit walk as `raw`, collected first so a frame too short changes nothing.
    let mut at = Vec::with_capacity(usize::from(s.len));
    let mut pos = s.start;
    for i in 0..s.len {
        let p = if s.little { s.start.checked_add(i) } else { Some(pos) };
        let Some(p) = p.filter(|p| usize::from(p / 8) < data.len()) else { return false };
        at.push(p);
        if !s.little && i + 1 < s.len {
            pos = if pos.is_multiple_of(8) { match pos.checked_add(15) { Some(x) => x, None => return false } } else { pos - 1 };
        }
    }
    for (i, p) in at.iter().enumerate() {
        // Little: bit i of the value goes to start+i; Motorola: the first position is the most significant bit.
        let bit = if s.little { bits >> i & 1 } else { bits >> (usize::from(s.len) - 1 - i) & 1 };
        let (byte, mask) = (usize::from(p / 8), 1u8 << (p % 8));
        if bit == 1 { data[byte] |= mask } else { data[byte] &= !mask }
    }
    true
}

/// The signal's value in its unit: sign-extended if signed, then scaled and offset.
pub fn value(s: &Signal, data: &[u8]) -> Option<f64> {
    let r = raw(s, data)?;
    let x = if s.signed && s.len < 64 && r >> (s.len - 1) & 1 == 1 { r as f64 - 2f64.powi(i32::from(s.len)) } else if s.signed { r as i64 as f64 } else { r as f64 };
    Some(x * s.scale + s.offset).filter(|v| v.is_finite())
}

/// The mapping file's bindings: `<Message>.<Signal> <channel> [<factor>]`.
pub fn parse_map(text: &str) -> (Vec<(String, String, Chan, f64)>, usize) {
    let (mut out, mut skipped) = (Vec::new(), 0);
    for l in cut(text, MAX_FILE).lines().take(4096) {
        let l = l.split('#').next().unwrap_or("").trim();
        if l.is_empty() {
            continue;
        }
        let p: Vec<&str> = l.split_whitespace().collect();
        let factor = match p.get(2) {
            None => Some(1.0),
            Some(f) => f.parse::<f64>().ok().filter(|f| f.is_finite() && *f != 0.0),
        };
        match (p.first().and_then(|s| s.split_once('.')), p.get(1).and_then(|c| Chan::by_name(c)), factor, p.len() <= 3) {
            (Some((m, s)), Some(c), Some(f), true) if ident_ok(m) && ident_ok(s) => out.push((m.to_string(), s.to_string(), c, f)),
            _ => skipped += 1,
        }
    }
    (out, skipped)
}

/// One bound signal.
#[derive(Clone, Debug)]
struct Bound {
    sig: Signal,
    selector: Option<Signal>,
    chan: Chan,
    factor: f64,
}

/// The decoder: the bound signals by (interface or every car interface, identifier, extended).
#[derive(Clone, Debug, Default)]
pub struct Decoder {
    by_id: HashMap<(Option<String>, u32, bool), Vec<Bound>>,
    /// What was loaded, in words, for the Devices page.
    pub summary: String,
}

impl Decoder {
    /// From DBC texts (each with the interface its name binds it to, if any) and mapping texts. Only mapped signals
    /// are kept.
    pub fn new(dbcs: &[(Option<String>, &str)], maps: &[&str]) -> Decoder {
        let mut binds = Vec::new();
        let mut skipped = 0;
        for m in maps {
            let (b, s) = parse_map(m);
            binds.extend(b);
            skipped += s;
        }
        let mut d = Decoder::default();
        let (mut messages, mut bound) = (0, 0);
        for (iface, text) in dbcs {
            let (msgs, s) = parse(text);
            skipped += s;
            messages += msgs.len();
            for m in msgs {
                let selector = m.signals.iter().find(|s| s.mux == Mux::Selector).cloned();
                for s in &m.signals {
                    for (_, _, chan, factor) in binds.iter().filter(|b| b.0 == m.name && b.1 == s.name) {
                        d.by_id.entry((iface.clone(), m.id, m.ext)).or_default().push(Bound { sig: s.clone(), selector: selector.clone(), chan: *chan, factor: *factor });
                        bound += 1;
                    }
                }
            }
        }
        d.summary = format!("{} DBC file(s), {messages} messages, {bound} signals bound to channels{}", dbcs.len(), if skipped > 0 { format!(", {skipped} lines not understood") } else { String::new() });
        d
    }

    pub fn is_empty(&self) -> bool {
        self.by_id.is_empty()
    }

    /// A car frame's mapped signals as channel values.
    pub fn decode(&self, iface: &str, f: &Frame) -> Vec<(Chan, f64)> {
        let mut out = Vec::new();
        if f.rtr {
            return out;
        }
        for key in [(Some(iface.to_string()), f.id, f.ext), (None, f.id, f.ext)] {
            for b in self.by_id.get(&key).into_iter().flatten() {
                if let Mux::When(k) = b.sig.mux
                    && b.selector.as_ref().and_then(|s| raw(s, f.bytes())) != Some(k)
                {
                    continue;
                }
                if let Some(v) = value(&b.sig, f.bytes()) {
                    out.push((b.chan, v * b.factor));
                }
            }
        }
        out
    }
}

/// The interface a DBC file's name binds it to (`can1-ms.dbc`: can1), or none.
pub fn iface_of(file: &str) -> Option<String> {
    file.split_once('-').map(|(i, _)| i).filter(|i| crate::frame::iface_ok(i)).map(str::to_string)
}

/// The invented test car's database and mapping (the simulator's).
pub const SIM_DBC: &str = include_str!("../fixtures/sim.dbc");
pub const CLIMATE_DBC: &str = include_str!("../fixtures/climate.dbc");
pub const SIM_MAP: &str = include_str!("../fixtures/sim.map");

#[cfg(test)]
mod tests {
    use super::*;

    fn sig(start: u16, len: u16, little: bool, signed: bool) -> Signal {
        Signal { name: "s".into(), start, len, little, signed, scale: 1.0, offset: 0.0, unit: String::new(), mux: Mux::None }
    }

    #[test]
    fn intel_and_motorola_bits() {
        let d = [0x34, 0x12, 0xFF, 0x80, 0, 0, 0, 0];
        assert_eq!(raw(&sig(0, 16, true, false), &d), Some(0x1234));
        assert_eq!(raw(&sig(4, 8, true, false), &d), Some(0x23));
        assert_eq!(value(&sig(16, 16, true, true), &d), Some(-32513.0)); // 0x80FF
        // Motorola: start bit 7 is byte 0's top bit: 0x3412 big-endian.
        assert_eq!(raw(&sig(7, 16, false, false), &d), Some(0x3412));
        assert_eq!(raw(&sig(3, 4, false, false), &d), Some(0x4));
        assert_eq!(raw(&sig(31, 8, false, false), &d), Some(0x80));
        assert_eq!(value(&sig(31, 8, false, true), &d), Some(-128.0));
        // Past the frame's length: none.
        assert_eq!(raw(&sig(60, 16, true, false), &d), None);
        assert_eq!(raw(&sig(0, 16, true, false), &d[..1]), None);
        assert_eq!(raw(&sig(7, 64, false, false), &[0xFF; 8]), Some(u64::MAX));
        assert_eq!(raw(&sig(63, 16, false, false), &[0xFF; 8]), None, "Motorola from the last byte's top bit runs past the frame");
    }

    #[test]
    fn the_test_car_decodes_through_its_mapping() {
        let d = Decoder::new(&[(None, SIM_DBC)], &[SIM_MAP]);
        assert!(d.summary.starts_with("1 DBC file(s), 6 messages"), "{}", d.summary);
        let steer = (-455i16).to_le_bytes();
        assert_eq!(d.decode("sim0", &Frame::std(0x080, &[steer[0], steer[1], 0, 0, 0, 0, 0, 3])), [(Chan::SteeringDeg, -45.5)]);
        let w = |k: f64| ((k * 100.0) as u16).to_be_bytes();
        let (a, b, c, e) = (w(50.0), w(51.0), w(49.5), w(50.25));
        let v = d.decode("sim0", &Frame::std(0x200, &[a[0], a[1], b[0], b[1], c[0], c[1], e[0], e[1]]));
        assert_eq!(v, [(Chan::WheelSpd0, 50.0), (Chan::WheelSpd1, 51.0), (Chan::WheelSpd2, 49.5), (Chan::WheelSpd3, 50.25)]);
        let v = d.decode("sim0", &Frame::std(0x310, &[0b1_0001, 1]));
        assert!(v.contains(&(Chan::Door0, 1.0)) && v.contains(&(Chan::Door1, 0.0)) && v.contains(&(Chan::Boot, 1.0)) && v.contains(&(Chan::Lights, 1.0)), "{v:?}");
        assert_eq!(d.decode("sim0", &Frame::std(0x320, &[124, 143, 0, 0])), [(Chan::FuelPct, 62.0), (Chan::AmbientC, 31.5)]);
        // Multiplexed: the selector picks the signal.
        assert_eq!(d.decode("sim0", &Frame::std(0x330, &[0, 135])), [(Chan::OilC, 95.0)]);
        assert_eq!(d.decode("sim0", &Frame::std(0x330, &[1, 128])), [(Chan::CoolantC, 88.0)]);
        assert_eq!(d.decode("sim0", &Frame::std(0x330, &[2, 128])), []);
        // Unmapped, too short, or a remote frame: nothing.
        assert!(d.decode("sim0", &Frame::std(0x0F0, &[1, 2, 3])).is_empty());
        assert!(d.decode("sim0", &Frame::std(0x080, &[1])).is_empty());
    }

    #[test]
    fn a_file_named_for_an_interface_is_that_interfaces_alone() {
        assert_eq!(iface_of("can1-ms.dbc"), Some("can1".into()));
        assert_eq!(iface_of("ford-hs.dbc"), None);
        let d = Decoder::new(&[(Some("can1".into()), SIM_DBC)], &[SIM_MAP]);
        assert!(d.decode("can0", &Frame::std(0x320, &[124, 143])).is_empty());
        assert_eq!(d.decode("can1", &Frame::std(0x320, &[124, 143])).len(), 2);
    }

    #[test]
    fn junk_is_skipped_never_a_panic() {
        let (m, skipped) = parse("BO_ 99999 X: 8 E\nBO_ 2047 OK: 8 E\n SG_ a : 0|16@1+ (1,0) [0|1] \"\" X\n SG_ b : 70|8@1+ (1,0) [0|1] \"\" X\n SG_ c : 0|0@1+ (1,0) [0|1] \"\" X\n SG_ d : 0|8@2+ (1,0) [0|1] \"\" X\n SG_ e : 0|8@1+ (x,0) [0|1] \"\" X\n SG_ f m : 0|8@1+ (1,0) [0|1] \"\" X\nBO_ 3 Y: 9 E\n");
        assert_eq!((m.len(), m[0].signals.len(), skipped), (1, 1, 7));
        let (b, skipped) = parse_map("A.b engine.rpm\nA.b nope.chan\nA engine.rpm\nA.b engine.rpm 0\nA.b engine.rpm 2 3\n# comment\nA.c fuel.level_pct 0.5 # half\n");
        assert_eq!((b.len(), skipped), (2, 4));
        let mut r = crate::frame::Rng(3);
        for _ in 0..5000 {
            let n = (r.next() % 200) as usize;
            let junk = String::from_utf8_lossy(&r.bytes(n)).into_owned();
            for t in [junk.clone(), format!("BO_ 100 M: 8 E\n SG_ {junk}"), format!(" SG_ s : {junk}")] {
                let _ = parse(&t);
                let _ = parse_map(&t);
            }
            let s = Signal { name: "x".into(), start: (r.next() % 64) as u16, len: (r.next() % 64 + 1) as u16, little: r.next().is_multiple_of(2), signed: r.next().is_multiple_of(2), scale: 1.0, offset: 0.0, unit: String::new(), mux: Mux::None };
            let n = (r.next() % 9) as usize;
            let _ = value(&s, &r.bytes(n));
        }
    }
}
