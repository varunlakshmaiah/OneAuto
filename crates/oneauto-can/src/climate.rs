// SPDX-License-Identifier: GPL-3.0-or-later
//! The Climate page's profile: a small text file (`*.profile` beside the car's DBC, format in
//! fixtures/climate.profile) that names the DBC signals for the set temperature, the fan, the air distribution, the air
//! conditioning, recirculation and the rear defrost, and, optionally, the DBC signals a change is written to.
//!
//! Reading is the ordinary DBC mapping: [`Profile::map_text`] is a mapping file binding each `show` signal to a
//! `climate.*` channel, so the decoder, the 10 Hz rate limit and the channel store apply unchanged, and the page shows
//! only what was seen. Writing is separate and fenced: [`Profile::frame`] builds a frame carrying one signal, and the
//! engine sends it only on an interface set to the `bus` role, never on the car's own listen-only one. OneAuto ships no
//! real car's profile; the example is invented.

use oneauto_sensors::chan::Chan;

use crate::dbc::{self, Message};
use crate::frame::Frame;

pub const MAX_FILE: usize = 16 * 1024;
pub const EXAMPLE: &str = include_str!("../fixtures/climate.profile");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Temp,
    Fan,
    Mode,
    Ac,
    Recirc,
    Defrost,
}

/// Each role: its word in the file and the page, the channel it shows on, and the page's label.
pub const ROLES: [(Role, &str, Chan, &str); 6] = [
    (Role::Temp, "temp", Chan::ClimTemp, "Temperature"),
    (Role::Fan, "fan", Chan::ClimFan, "Fan"),
    (Role::Mode, "mode", Chan::ClimMode, "Air to"),
    (Role::Ac, "ac", Chan::ClimAc, "A/C"),
    (Role::Recirc, "recirc", Chan::ClimRecirc, "Recirculation"),
    (Role::Defrost, "defrost", Chan::ClimDefrost, "Rear defrost"),
];

/// The air distribution words, by the mode's value.
pub const MODES: [&str; 5] = ["Face", "Face and feet", "Feet", "Feet and screen", "Screen"];

impl Role {
    pub fn from_word(w: &str) -> Option<Role> {
        ROLES.iter().find(|r| r.1 == w).map(|r| r.0)
    }
    pub fn word(self) -> &'static str {
        ROLES.iter().find(|r| r.0 == self).map_or("", |r| r.1)
    }
    pub fn chan(self) -> Chan {
        ROLES.iter().find(|r| r.0 == self).map_or(Chan::ClimTemp, |r| r.2)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Show {
    pub role: Role,
    pub message: String,
    pub signal: String,
    pub factor: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Send {
    pub role: Role,
    pub message: String,
    pub signal: String,
    pub min: f64,
    pub max: f64,
    pub step: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Profile {
    pub name: String,
    /// "example, not a real vehicle": the page says so.
    pub example: bool,
    pub show: Vec<Show>,
    pub send: Vec<Send>,
}

fn ident_ok(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn target(s: &str) -> Option<(String, String)> {
    let (m, g) = s.split_once('.')?;
    (ident_ok(m) && ident_ok(g)).then(|| (m.to_string(), g.to_string()))
}

impl Profile {
    /// The profile and how many lines were not understood (skipped, never fatal).
    pub fn parse(text: &str) -> (Profile, usize) {
        let mut p = Profile::default();
        let mut skipped = 0;
        for l in text.get(..text.len().min(MAX_FILE)).unwrap_or("").lines().take(256) {
            let raw = l.trim();
            let l = raw.split('#').next().unwrap_or("").trim();
            if l.is_empty() {
                continue;
            }
            let w: Vec<&str> = l.split_whitespace().collect();
            let num = |i: usize| w.get(i).and_then(|x| x.parse::<f64>().ok()).filter(|x| x.is_finite());
            match w[0] {
                "profile" if w.len() > 1 => p.name = l["profile".len()..].trim().chars().take(60).filter(|c| !c.is_control()).collect(),
                "example" if w.len() == 1 => p.example = true,
                "show" if w.len() == 3 || w.len() == 4 => {
                    let factor = if w.len() == 4 { num(3).filter(|f| *f != 0.0) } else { Some(1.0) };
                    match (Role::from_word(w[1]), target(w[2]), factor) {
                        (Some(role), Some((message, signal)), Some(factor)) if !p.show.iter().any(|s| s.role == role) => p.show.push(Show { role, message, signal, factor }),
                        _ => skipped += 1,
                    }
                }
                "send" if w.len() == 6 => match (Role::from_word(w[1]), target(w[2]), num(3), num(4), num(5)) {
                    (Some(role), Some((message, signal)), Some(min), Some(max), Some(step)) if min < max && step > 0.0 && !p.send.iter().any(|s| s.role == role) => p.send.push(Send { role, message, signal, min, max, step }),
                    _ => skipped += 1,
                },
                _ => skipped += 1,
            }
        }
        if p.name.is_empty() {
            p.name = "Climate".into();
        }
        (p, skipped)
    }

    /// The mapping file (`<Message>.<Signal> <channel> [<factor>]`) that binds the `show` signals to their channels.
    pub fn map_text(&self) -> String {
        self.show.iter().map(|s| format!("{}.{} {} {}\n", s.message, s.signal, s.role.chan().name(), s.factor)).collect()
    }

    pub fn can_send(&self, role: Role) -> bool {
        self.send.iter().any(|s| s.role == role)
    }

    /// `value` held to the role's range and step (the nearest step from its minimum), or `None` if the profile has no
    /// signal to send it to.
    pub fn snap(&self, role: Role, value: f64) -> Option<f64> {
        let s = self.send.iter().find(|s| s.role == role)?;
        if !value.is_finite() {
            return None;
        }
        let v = value.clamp(s.min, s.max);
        Some((s.min + ((v - s.min) / s.step).round() * s.step).clamp(s.min, s.max))
    }

    /// The frame that writes `value` to the role's signal: the message's identifier, its length, every other bit zero.
    /// `None` without a `send` line, or if the DBC lacks the message or the value does not fit the signal.
    pub fn frame(&self, role: Role, value: f64, messages: &[Message]) -> Option<Frame> {
        let s = self.send.iter().find(|s| s.role == role)?;
        let v = self.snap(role, value)?;
        let m = messages.iter().find(|m| m.name == s.message)?;
        let sig = m.signals.iter().find(|g| g.name == s.signal)?;
        let mut data = vec![0u8; usize::from(m.len).min(8)];
        dbc::put(sig, &mut data, v).then_some(())?;
        Frame::new(m.id, m.ext, &data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dbc::{CLIMATE_DBC, Decoder, parse, value};

    fn example() -> (Profile, Vec<Message>) {
        let (p, skipped) = Profile::parse(EXAMPLE);
        assert_eq!(skipped, 0);
        (p, parse(CLIMATE_DBC).0)
    }

    #[test]
    fn the_shipped_example_says_it_is_not_a_real_vehicle() {
        let (p, _) = example();
        assert!(p.example && p.name.contains("not a real vehicle"), "{p:?}");
        assert_eq!((p.show.len(), p.send.len()), (6, 6));
        assert!(EXAMPLE.lines().next().unwrap().to_lowercase().contains("example, not a real vehicle"));
    }

    /// A synthetic CAN log: the climate unit's state frames, one per line in candump's format.
    const LOG: &str = "(0.000) can0 410#2C04010000\n(0.100) can0 410#2C04010000\n(0.200) can0 410#3A0A110000\n(0.300) can0 123#0102\n";

    #[test]
    fn a_synthetic_can_log_drives_the_climate_channels() {
        let (p, _) = example();
        let d = Decoder::new(&[(None, CLIMATE_DBC)], &[&p.map_text()]);
        assert!(!d.is_empty());
        let mut seen: Vec<(Chan, f64)> = Vec::new();
        for l in LOG.lines() {
            let Some((_, iface, f)) = crate::frame::parse_log(l) else { panic!("{l}") };
            seen.extend(d.decode(&iface, &f));
        }
        let last = |c: Chan| seen.iter().rev().find(|x| x.0 == c).map(|x| x.1);
        // 0x2C = 44 -> 44 * 0.5 + 10 = 32 ... the first frames; the third: 0x3A = 58 -> 39: out of the DBC's range but decoded.
        assert_eq!(seen.iter().filter(|x| x.0 == Chan::ClimTemp).map(|x| x.1).collect::<Vec<_>>(), [32.0, 32.0, 39.0]);
        assert_eq!(last(Chan::ClimFan), Some(10.0), "0x0A in the fan nibble pair: byte 1 low four bits");
        let _ = last(Chan::ClimMode);
        assert_eq!(last(Chan::ClimAc), Some(1.0));
        assert_eq!(last(Chan::ClimRecirc), Some(0.0));
        assert!(seen.iter().all(|x| ROLES.iter().any(|r| r.2 == x.0)), "the unrelated frame decoded nothing");
    }

    #[test]
    fn a_change_is_a_frame_with_just_that_signal() {
        let (p, msgs) = example();
        let f = p.frame(Role::Temp, 21.0, &msgs).unwrap();
        assert_eq!((f.id, f.ext), (1056, false));
        let m = msgs.iter().find(|m| m.name == "CLIMATE_CMD").unwrap();
        let sig = |n: &str| m.signals.iter().find(|s| s.name == n).unwrap();
        assert_eq!(value(sig("SetTemp"), f.bytes()), Some(21.0));
        assert_eq!(value(sig("FanSpeed"), f.bytes()), Some(0.0), "everything else zero");
        // Snapped to the step and held to the range.
        assert_eq!(value(sig("SetTemp"), p.frame(Role::Temp, 21.3, &msgs).unwrap().bytes()), Some(21.5));
        assert_eq!(value(sig("SetTemp"), p.frame(Role::Temp, 99.0, &msgs).unwrap().bytes()), Some(30.0));
        assert_eq!(value(sig("SetTemp"), p.frame(Role::Temp, -5.0, &msgs).unwrap().bytes()), Some(16.0));
        assert_eq!(value(sig("AcOn"), p.frame(Role::Ac, 1.0, &msgs).unwrap().bytes()), Some(1.0));
        assert!(p.frame(Role::Temp, f64::NAN, &msgs).is_none());
        assert!(p.frame(Role::Temp, 21.0, &[]).is_none(), "no such message in the DBC");
    }

    #[test]
    fn a_profile_without_send_lines_cannot_write() {
        let (p, _) = Profile::parse("profile Read only\nshow temp A.B\n");
        assert!(!p.can_send(Role::Temp));
        assert!(p.frame(Role::Temp, 20.0, &parse(CLIMATE_DBC).0).is_none());
        assert_eq!(p.map_text(), "A.B climate.temp_c 1\n");
    }

    #[test]
    fn junk_lines_are_skipped_and_bounded() {
        let (p, skipped) = Profile::parse("show nonsense A.B\nshow temp A\nshow temp A.B 0\nsend temp A.B 5 1 1\nsend temp A.B 1 5 0\nfoo\nshow fan A.C 2\nshow fan A.D\n\u{0}\n");
        assert_eq!(p.show.len(), 1, "{p:?}");
        assert_eq!(skipped, 8);
        assert_eq!(Profile::parse(&"show temp A.B\n".repeat(100_000)).0.show.len(), 1, "one signal a role");
        assert_eq!(Profile::parse("profile ").0.name, "Climate");
    }

    #[test]
    fn put_inverts_value_for_both_byte_orders_and_signs() {
        let d = "BO_ 1 M: 8 X\n SG_ I : 3|10@1+ (0.25,-5) [0|0] \"\" X\n SG_ N : 20|12@1- (1,0) [0|0] \"\" X\n SG_ B : 39|13@0+ (1,0) [0|0] \"\" X\n SG_ C : 54|6@0- (1,0) [0|0] \"\" X\n";
        let (msgs, skipped) = parse(d);
        assert_eq!(skipped, 0);
        let m = &msgs[0];
        for (name, v) in [("I", 100.5), ("N", -1234.0), ("N", 2047.0), ("B", 5555.0), ("C", -17.0), ("C", 31.0)] {
            let s = m.signals.iter().find(|s| s.name == name).unwrap();
            let mut data = [0u8; 8];
            assert!(dbc::put(s, &mut data, v), "{name} {v}");
            assert_eq!(value(s, &data), Some(v), "{name} {v} -> {data:?}");
        }
        let s = m.signals.iter().find(|s| s.name == "N").unwrap();
        let mut data = [0u8; 8];
        assert!(!dbc::put(s, &mut data, 2048.0) && !dbc::put(s, &mut data, f64::NAN) && data == [0; 8]);
        assert!(!dbc::put(s, &mut [0u8; 2], 1.0), "the frame is too short");
    }
}
