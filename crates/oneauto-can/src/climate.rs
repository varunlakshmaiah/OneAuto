// SPDX-License-Identifier: GPL-3.0-or-later
//! The Climate page's profile: a small text file (`*.profile` beside the car's DBC, format in
//! fixtures/climate.profile) that names the DBC signals for the set temperature, the fan, the air distribution, the air
//! conditioning, recirculation and the rear defrost, and, optionally, the DBC signals a change is written to.
//!
//! Reading is the ordinary DBC mapping: [`Profile::map_text`] is a mapping file binding each `show` signal to a
//! `climate.*` channel, so the decoder, the 10 Hz rate limit and the channel store apply unchanged, and the page shows
//! only what was seen. Writing is separate and fenced: [`Profile::frame`] builds the command frame (the changed signal, and the other `send` signals of the same message at the
//! unit's last shown values: a command message carries the whole state), and the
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
        for l in dbc::cut(text, MAX_FILE).lines().take(256) {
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

    /// The frame that writes `value` to the role's signal. A command message often carries the whole state (fan, mode,
    /// A/C ...) and the unit takes every field as the new state, so the other `send` signals of the same message are
    /// filled from `seen` (the last value the unit showed for that role); one never seen is no frame (never a zero that
    /// would switch it off). Bits no `send` line names stay zero. `Err` says why not.
    pub fn frame(&self, role: Role, value: f64, messages: &[Message], seen: &dyn Fn(Role) -> Option<f64>) -> Result<Frame, String> {
        let no = || "the DBC does not fit that value".to_string();
        let s = self.send.iter().find(|s| s.role == role).ok_or_else(no)?;
        let v = self.snap(role, value).ok_or_else(no)?;
        let m = messages.iter().find(|m| m.name == s.message).ok_or_else(no)?;
        let mut data = vec![0u8; usize::from(m.len).min(8)];
        for o in self.send.iter().filter(|o| o.message == s.message) {
            let sig = m.signals.iter().find(|g| g.name == o.signal).ok_or_else(no)?;
            let x = if o.role == role { v } else { seen(o.role).and_then(|x| self.snap(o.role, x)).ok_or_else(|| format!("the {} has not been seen yet: the unit's whole state goes in one message, so nothing is sent until it is", o.role.word()))? };
            dbc::put(sig, &mut data, x).then_some(()).ok_or_else(no)?;
        }
        Frame::new(m.id, m.ext, &data).ok_or_else(no)
    }
}

/// A loaded profile with the DBC messages its `send` lines write to: what the CAN process holds while one is selected.
#[derive(Clone, Debug)]
pub struct Unit {
    pub stem: String,
    pub profile: Profile,
    pub messages: Vec<Message>,
}

/// The status the page reads: `<name>;<example 0|1>;<role>:<min>:<max>:<step>,...;<bus interface or ->`. The state word is
/// `ready` (a profile and a sendable bus), `readonly` (a profile, no bus), `absent` (no such file) or `off`.
pub fn status_text(p: &Profile, bus: Option<&str>) -> String {
    let sends: Vec<String> = p.send.iter().map(|s| format!("{}:{}:{}:{}", s.role.word(), s.min, s.max, s.step)).collect();
    format!("{};{};{};{}", p.name.replace(';', ","), u8::from(p.example), if sends.is_empty() { "-".into() } else { sends.join(",") }, bus.unwrap_or("-"))
}

impl Unit {
    pub fn new(stem: &str, profile_text: &str, dbcs: &[&str]) -> (Unit, usize) {
        let (profile, skipped) = Profile::parse(profile_text);
        let messages = dbcs.iter().flat_map(|t| dbc::parse(t).0).collect();
        (Unit { stem: stem.into(), profile, messages }, skipped)
    }

    /// (state, text) for `bus`, the interface frames may go to (the engine's: only one marked as the bus).
    pub fn status(&self, bus: Option<&str>) -> (&'static str, String) {
        let sendable = bus.is_some() && !self.profile.send.is_empty();
        (if sendable { "ready" } else { "readonly" }, status_text(&self.profile, if sendable { bus } else { None }))
    }

    /// The frame for a change and the interface to send it on, or why not in plain words.
    pub fn send(&self, role: Role, value: f64, bus: Option<&str>, seen: &dyn Fn(Role) -> Option<f64>) -> Result<(String, Frame), String> {
        let Some(bus) = bus else { return Err("read-only: no interface is set to the bus role".into()) };
        if !self.profile.can_send(role) {
            return Err(format!("the profile has no way to change the {}", role.word()));
        }
        self.profile.frame(role, value, &self.messages, seen).map(|f| (bus.to_string(), f))
    }
}

/// A made-up climate unit for the simulator: it answers a change the way a car's would, by showing it. Its state is what the
/// `show` signals would carry.
#[derive(Clone, Debug, PartialEq)]
pub struct Loopback(pub [f64; 6]);

impl Default for Loopback {
    fn default() -> Self {
        Loopback([21.0, 3.0, 1.0, 1.0, 0.0, 0.0])
    }
}

impl Loopback {
    /// A change applied, held to the profile's range (a profile with no `send` for the role leaves it alone).
    pub fn apply(&mut self, p: &Profile, role: Role, value: f64) {
        if let (Some(v), Some(i)) = (p.snap(role, value), ROLES.iter().position(|r| r.0 == role)) {
            self.0[i] = v;
        }
    }

    pub fn value(&self, role: Role) -> Option<f64> {
        ROLES.iter().position(|r| r.0 == role).map(|i| self.0[i])
    }

    pub fn values(&self) -> impl Iterator<Item = (Chan, f64)> + '_ {
        ROLES.iter().zip(self.0).map(|(r, v)| (r.2, v))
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
    fn a_change_is_a_frame_with_the_units_other_state() {
        let (p, msgs) = example();
        // The unit shows fan 4, mode 2, A/C on, recirculation on, rear defrost on.
        let state = |r: Role| Some(match r { Role::Fan => 4.0, Role::Mode => 2.0, Role::Temp => 20.0, _ => 1.0 });
        let f = p.frame(Role::Temp, 21.0, &msgs, &state).unwrap();
        assert_eq!((f.id, f.ext), (1056, false));
        let m = msgs.iter().find(|m| m.name == "CLIMATE_CMD").unwrap();
        let sig = |n: &str| m.signals.iter().find(|s| s.name == n).unwrap();
        assert_eq!(value(sig("SetTemp"), f.bytes()), Some(21.0));
        for (n, v) in [("FanSpeed", 4.0), ("Mode", 2.0), ("AcOn", 1.0), ("Recirc", 1.0), ("RearDefrost", 1.0)] {
            assert_eq!(value(sig(n), f.bytes()), Some(v), "{n} stays as the unit shows it (a zero would switch it off)");
        }
        // Never seen: refused, not zero.
        let e = p.frame(Role::Temp, 21.0, &msgs, &|r| (r != Role::Fan).then_some(1.0)).unwrap_err();
        assert!(e.contains("fan has not been seen"), "{e}");
        assert!(p.frame(Role::Temp, 21.0, &msgs, &|_| None).is_err());
        // Snapped to the step and held to the range.
        assert_eq!(value(sig("SetTemp"), p.frame(Role::Temp, 21.3, &msgs, &state).unwrap().bytes()), Some(21.5));
        assert_eq!(value(sig("SetTemp"), p.frame(Role::Temp, 99.0, &msgs, &state).unwrap().bytes()), Some(30.0));
        assert_eq!(value(sig("SetTemp"), p.frame(Role::Temp, -5.0, &msgs, &state).unwrap().bytes()), Some(16.0));
        assert_eq!(value(sig("AcOn"), p.frame(Role::Ac, 1.0, &msgs, &state).unwrap().bytes()), Some(1.0));
        assert!(p.frame(Role::Temp, f64::NAN, &msgs, &state).is_err());
        assert!(p.frame(Role::Temp, 21.0, &[], &state).is_err(), "no such message in the DBC");
    }

    #[test]
    fn a_profile_without_send_lines_cannot_write() {
        let (p, _) = Profile::parse("profile Read only\nshow temp A.B\n");
        assert!(!p.can_send(Role::Temp));
        assert!(p.frame(Role::Temp, 20.0, &parse(CLIMATE_DBC).0, &|_| Some(1.0)).is_err());
        assert_eq!(p.map_text(), "A.B climate.temp_c 1\n");
    }

    #[test]
    fn a_multibyte_character_at_the_cut_keeps_the_profile() {
        let mut t = String::from("profile Cut\nshow temp A.B\n#");
        while t.len() < MAX_FILE - 1 {
            t.push('x');
        }
        t.push('\u{e9}'); // two bytes: the cut at MAX_FILE falls inside it
        assert_eq!(t.len(), MAX_FILE + 1);
        let (p, _) = Profile::parse(&t);
        assert_eq!((p.name.as_str(), p.show.len()), ("Cut", 1));
        assert_eq!(dbc::cut("a\u{e9}", 2), "a");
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

    #[test]
    fn a_unit_says_ready_or_read_only_and_builds_the_frame() {
        let (u, skipped) = Unit::new("example", EXAMPLE, &[crate::dbc::CLIMATE_DBC]);
        assert_eq!(skipped, 0);
        let (state, text) = u.status(None);
        assert_eq!(state, "readonly");
        assert!(text.ends_with(";-") && text.contains("temp:16:30:0.5"), "{text}");
        let (state, text) = u.status(Some("can1"));
        assert_eq!((state, text.rsplit(';').next()), ("ready", Some("can1")));
        let state = |_: Role| Some(1.0);
        assert!(u.send(Role::Temp, 22.0, None, &state).unwrap_err().contains("read-only"));
        let (iface, f) = u.send(Role::Temp, 22.3, Some("can1"), &state).unwrap();
        assert_eq!((iface.as_str(), f.id), ("can1", 1056), "snapped to 22.5 and written to CLIMATE_CMD");
        assert_eq!(f.data[0], 25, "(22.5 - 10) / 0.5");
        // A profile with no send lines is read-only whatever the bus.
        let (u, _) = Unit::new("x", "profile X\nshow temp CLIMATE_STATE.SetTemp\n", &[crate::dbc::CLIMATE_DBC]);
        assert_eq!(u.status(Some("can1")).0, "readonly");
        assert!(u.send(Role::Fan, 3.0, Some("can1"), &state).is_err());
    }

    #[test]
    fn the_simulated_unit_shows_what_it_was_told() {
        let (u, _) = Unit::new("example", EXAMPLE, &[crate::dbc::CLIMATE_DBC]);
        let mut l = Loopback::default();
        l.apply(&u.profile, Role::Temp, 99.0);
        l.apply(&u.profile, Role::Fan, 5.0);
        l.apply(&u.profile, Role::Ac, 0.0);
        let v: Vec<(Chan, f64)> = l.values().collect();
        assert_eq!(v[0], (Chan::ClimTemp, 30.0), "held to the range");
        assert_eq!(v[1], (Chan::ClimFan, 5.0));
        assert_eq!(v[2], (Chan::ClimMode, 1.0));
        assert_eq!(v[3], (Chan::ClimAc, 0.0));
    }
}
