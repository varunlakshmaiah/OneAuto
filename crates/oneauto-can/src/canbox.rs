// SPDX-License-Identifier: GPL-3.0-or-later
//! The canbox reader: the aftermarket CAN decoders sold with Android head units, which listen to the car's bus and
//! tell the head unit, over a UART, about the steering-wheel keys, reverse, the lights, the ignition, the doors and the
//! parking sensors. OneAuto only reads it (it never answers, so the box may resend; and OneAuto never transmits on the
//! car's bus either way: the box is the car's listener, not OneAuto).
//!
//! Two profiles, each a framing and a table of frame types:
//! - **Raise** (RZC), the first choice: 38400 baud 8N1, frames `0x2E, type, length, data..., checksum`, the checksum
//!   `(type + length + data) XOR 0xFF` (low byte).
//! - **HiWorld**: 38400 baud, frames `0x5A, 0xA5, length, type, data..., checksum`, the checksum the low byte of
//!   `length + type + data`.
//!
//! **The frame types and bit positions below follow the published Raise and HiWorld descriptions for other makes (the
//! VW-type layout most boxes share). For the reference car's Ford box they are to be confirmed with a real box**: run it
//! in logging mode for a day (the Devices page), then read the log against what was pressed and opened. Every frame is
//! bounded (at most 32 data bytes) and a bad checksum costs one byte of resync, never a panic.

use oneauto_sensors::chan::Chan;

/// The steering-wheel keys a canbox reports, by the names OneAuto's key learning uses.
pub const KEYS: [&str; 14] = ["vol_up", "vol_down", "next", "prev", "mute", "call", "hangup", "voice", "source", "mode", "menu", "up", "down", "ok"];

pub const BAUD: u32 = 38_400;
pub const MAX_DATA: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Profile {
    Raise,
    HiWorld,
}

impl Profile {
    pub fn from_word(w: &str) -> Option<Profile> {
        match w {
            "raise" => Some(Profile::Raise),
            "hiworld" => Some(Profile::HiWorld),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Profile::Raise => "Raise",
            Profile::HiWorld => "HiWorld",
        }
    }

    /// The frame types: keys, base (ACC, reverse, lights), doors, rear and front parking sensors (to confirm).
    fn types(self) -> Types {
        match self {
            Profile::Raise => Types { keys: 0x20, base: 0x24, doors: 0x41, rear: 0x22, front: 0x23 },
            Profile::HiWorld => Types { keys: 0x11, base: 0x12, doors: 0x13, rear: 0x1D, front: 0x1E },
        }
    }
}

struct Types {
    keys: u8,
    base: u8,
    doors: u8,
    rear: u8,
    front: u8,
}

/// A whole, checked frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxFrame {
    pub kind: u8,
    pub data: Vec<u8>,
}

/// What a frame means.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Value(Chan, f64),
    /// A key by its name, pressed (true) or released.
    Key(&'static str, bool),
}

/// The streaming parser: bytes in (any chunking), checked frames out. Bounded: it never holds more than one frame.
#[derive(Clone, Debug)]
pub struct Parser {
    pub profile: Profile,
    buf: Vec<u8>,
    /// Bytes skipped (resync) and frames refused by their checksum, for the Devices page.
    pub skipped: u64,
    pub bad: u64,
    held: Option<&'static str>,
}

impl Parser {
    pub fn new(profile: Profile) -> Parser {
        Parser { profile, buf: Vec::new(), skipped: 0, bad: 0, held: None }
    }

    pub fn feed(&mut self, bytes: &[u8]) -> Vec<BoxFrame> {
        let mut out = Vec::new();
        for &b in bytes {
            self.buf.push(b);
            while let Some(f) = self.step() {
                out.extend(f);
            }
        }
        out
    }

    /// One step over the buffer: `Some(Some(frame))` a frame, `Some(None)` a byte dropped, `None` more needed.
    fn step(&mut self) -> Option<Option<BoxFrame>> {
        let (head, hlen): (&[u8], usize) = match self.profile {
            Profile::Raise => (&[0x2E], 3),
            Profile::HiWorld => (&[0x5A, 0xA5], 4),
        };
        if self.buf.is_empty() {
            return None;
        }
        // Drop bytes until the buffer starts like a header.
        if !self.buf.iter().zip(head).all(|(x, y)| x == y) {
            self.buf.remove(0);
            self.skipped += 1;
            return Some(None);
        }
        if self.buf.len() < hlen {
            return None;
        }
        let (kind, len) = match self.profile {
            Profile::Raise => (self.buf[1], usize::from(self.buf[2])),
            Profile::HiWorld => (self.buf[3], usize::from(self.buf[2])),
        };
        if len > MAX_DATA {
            self.buf.remove(0);
            self.skipped += 1;
            return Some(None);
        }
        let total = hlen + len + 1;
        if self.buf.len() < total {
            return None;
        }
        let data = self.buf[hlen..hlen + len].to_vec();
        let sum = data.iter().fold(u32::from(kind) + len as u32, |s, b| s + u32::from(*b));
        let want = match self.profile {
            Profile::Raise => (sum as u8) ^ 0xFF,
            Profile::HiWorld => sum as u8,
        };
        if self.buf[total - 1] != want {
            self.bad += 1;
            self.buf.remove(0);
            return Some(None);
        }
        self.buf.drain(..total);
        Some(Some(BoxFrame { kind, data }))
    }

    /// What a frame means: channels and key events. A frame of a type the profile doesn't know means nothing.
    pub fn events(&mut self, f: &BoxFrame) -> Vec<Event> {
        let t = self.profile.types();
        let d = &f.data;
        let bit = |byte: usize, b: u8| d.get(byte).map(|x| f64::from(x >> b & 1));
        let mut out = Vec::new();
        if f.kind == t.keys {
            // [key, state]: state 0 released; key 0 (or one not known) releases the held key.
            let key = match d.first() {
                Some(1) => Some("vol_up"),
                Some(2) => Some("vol_down"),
                Some(3) => Some("next"),
                Some(4) => Some("prev"),
                Some(5) => Some("call"),
                Some(6) => Some("mute"),
                Some(7) => Some("source"),
                Some(8) => Some("voice"),
                Some(9) => Some("hangup"),
                Some(0x0A) => Some("mode"),
                Some(0x0B) => Some("menu"),
                Some(0x0C) => Some("up"),
                Some(0x0D) => Some("down"),
                Some(0x0E) => Some("ok"),
                _ => None,
            };
            let down = key.is_some() && d.get(1).is_some_and(|s| *s != 0);
            if let Some(h) = self.held {
                if down && key == Some(h) {
                    return out; // the held key again
                }
                self.held = None;
                out.push(Event::Key(h, false));
            }
            if let (Some(k), true) = (key, down) {
                self.held = Some(k);
                out.push(Event::Key(k, true));
            }
        } else if f.kind == t.base {
            for (b, c) in [(0, Chan::Acc), (1, Chan::Reverse), (2, Chan::Lights)] {
                out.extend(bit(0, b).map(|v| Event::Value(c, v)));
            }
        } else if f.kind == t.doors {
            // [sub, doors]: sub 0x01 is the doors.
            if d.first() == Some(&0x01) {
                for (b, c) in [(0, Chan::Door0), (1, Chan::Door1), (2, Chan::Door2), (3, Chan::Door3), (4, Chan::Boot)] {
                    out.extend(bit(1, b).map(|v| Event::Value(c, v)));
                }
            }
        } else if (f.kind == t.rear || f.kind == t.front) && !d.is_empty() {
            // Up to four sensors, each 0 clear or a distance step from 1 (nearest) up: the nearest as 0 to 100.
            let near = d.iter().take(4).filter(|x| **x != 0).min();
            let v = near.map_or(100.0, |n| (f64::from(*n) * 10.0).min(100.0));
            out.push(Event::Value(if f.kind == t.rear { Chan::ParkRear } else { Chan::ParkFront }, v));
        }
        out
    }
}

/// A frame as the box sends it (the simulator's and the tests').
pub fn encode(profile: Profile, kind: u8, data: &[u8]) -> Vec<u8> {
    let sum = data.iter().fold(u32::from(kind) + data.len() as u32, |s, b| s + u32::from(*b));
    match profile {
        Profile::Raise => [&[0x2E, kind, data.len() as u8][..], data, &[(sum as u8) ^ 0xFF]].concat(),
        Profile::HiWorld => [&[0x5A, 0xA5, data.len() as u8, kind][..], data, &[sum as u8]].concat(),
    }
}

/// A raw frame as the logging mode writes it: seconds since the log began, the type and the data in hex.
pub fn log_line(secs: f64, f: &BoxFrame) -> String {
    format!("{secs:.3} {:02X} {}", f.kind, f.data.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(" "))
}

/// The simulator's box: a key press and release, the ACC, reverse on and off with the rear sensors, a door and the
/// lights, as a box of profile `p` would send them, in a 20-second loop. `last` is the previous call's `t`.
pub fn sim_bytes(p: Profile, t: f64, last: f64) -> Vec<u8> {
    let k = p.types();
    let mut out = Vec::new();
    let at = |x: f64| (last % 20.0 < x && t % 20.0 >= x) || (last % 20.0 > t % 20.0 && t % 20.0 >= x);
    if at(2.0) && !at(2.2) {
        out.extend(encode(p, k.keys, &[3, 1]));
    }
    if at(2.2) {
        out.extend(encode(p, k.keys, &[0, 0]));
    }
    if t.floor() > last.floor() {
        let s = t % 20.0;
        let reverse = (8.0..12.0).contains(&s);
        out.extend(encode(p, k.base, &[1 | u8::from(reverse) << 1 | u8::from(s >= 14.0) << 2]));
        out.extend(encode(p, k.doors, &[0x01, u8::from((4.0..6.0).contains(&s))]));
        if reverse {
            out.extend(encode(p, k.rear, &[0, (12.0 - s) as u8 + 1, 0, 0]));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raise_frames_in_any_chunks_and_their_meaning() {
        let mut p = Parser::new(Profile::Raise);
        let mut bytes = vec![0x00, 0x2E, 0xFF]; // junk, and a header with an impossible length
        bytes.extend(encode(Profile::Raise, 0x20, &[3, 1]));
        bytes.extend(encode(Profile::Raise, 0x24, &[0b011]));
        let mut bad = encode(Profile::Raise, 0x41, &[1, 1]);
        *bad.last_mut().unwrap() ^= 1;
        bytes.extend(bad);
        bytes.extend(encode(Profile::Raise, 0x41, &[1, 0b10001]));
        bytes.extend(encode(Profile::Raise, 0x20, &[0, 0]));
        let mut frames = Vec::new();
        for c in bytes.chunks(3) {
            frames.extend(p.feed(c));
        }
        assert_eq!(frames.len(), 4, "{frames:?}");
        assert_eq!(p.bad, 1);
        let ev: Vec<Event> = frames.iter().flat_map(|f| p.events(f)).collect();
        assert_eq!(ev[0], Event::Key("next", true));
        assert!(ev.contains(&Event::Value(Chan::Acc, 1.0)) && ev.contains(&Event::Value(Chan::Reverse, 1.0)) && ev.contains(&Event::Value(Chan::Lights, 0.0)));
        assert!(ev.contains(&Event::Value(Chan::Door0, 1.0)) && ev.contains(&Event::Value(Chan::Door1, 0.0)) && ev.contains(&Event::Value(Chan::Boot, 1.0)));
        assert_eq!(ev.last(), Some(&Event::Key("next", false)));
    }

    #[test]
    fn hiworld_framing_and_parking_sensors() {
        let mut p = Parser::new(Profile::HiWorld);
        let f = p.feed(&[&[0x5A][..], &encode(Profile::HiWorld, 0x1D, &[0, 3, 7, 0])].concat());
        assert_eq!(f, [BoxFrame { kind: 0x1D, data: vec![0, 3, 7, 0] }]);
        assert_eq!(p.events(&f[0]), [Event::Value(Chan::ParkRear, 30.0)]);
        let f = p.feed(&encode(Profile::HiWorld, 0x1E, &[0, 0, 0, 0]));
        assert_eq!(p.events(&f[0]), [Event::Value(Chan::ParkFront, 100.0)]);
        assert_eq!(log_line(1.5, &f[0]), "1.500 1E 00 00 00 00");
    }

    #[test]
    fn a_key_held_then_another_releases_the_first() {
        let mut p = Parser::new(Profile::Raise);
        let f = |d: &[u8]| BoxFrame { kind: 0x20, data: d.to_vec() };
        assert_eq!(p.events(&f(&[1, 1])), [Event::Key("vol_up", true)]);
        assert_eq!(p.events(&f(&[1, 1])), [], "a repeat of the held key");
        assert_eq!(p.events(&f(&[2, 1])), [Event::Key("vol_up", false), Event::Key("vol_down", true)]);
        assert_eq!(p.events(&f(&[0x7F, 1])), [Event::Key("vol_down", false)], "an unknown key releases");
        assert_eq!(p.events(&f(&[0x7F, 1])), []);
    }

    #[test]
    fn random_bytes_never_panic() {
        for profile in [Profile::Raise, Profile::HiWorld] {
            let mut p = Parser::new(profile);
            let mut r = crate::frame::Rng(5);
            for _ in 0..2000 {
                let n = (r.next() % 64) as usize;
                let mut b = r.bytes(n);
                if r.next().is_multiple_of(4) {
                    let (k, n) = ((r.next() % 0x50) as u8, (r.next() % 40) as usize);
                    b.extend(encode(profile, k, &r.bytes(n)));
                }
                for f in p.feed(&b) {
                    let _ = p.events(&f);
                }
                assert!(p.buf.len() <= 4 + MAX_DATA + 1);
            }
        }
    }

    #[test]
    fn the_simulated_box_says_something_every_second() {
        let mut p = Parser::new(Profile::Raise);
        let mut ev = Vec::new();
        let mut last = 0.0;
        for k in 1..=200 {
            let t = f64::from(k) * 0.1;
            for f in p.feed(&sim_bytes(Profile::Raise, t, last)) {
                ev.extend(p.events(&f));
            }
            last = t;
        }
        assert!(ev.contains(&Event::Key("next", true)) && ev.contains(&Event::Key("next", false)), "{ev:?}");
        assert!(ev.contains(&Event::Value(Chan::Reverse, 1.0)) && ev.iter().any(|e| matches!(e, Event::Value(Chan::ParkRear, _))));
    }
}
