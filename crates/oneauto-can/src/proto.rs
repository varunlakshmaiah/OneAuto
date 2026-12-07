// SPDX-License-Identifier: GPL-3.0-or-later
//! The narrow line protocol between `oneauto-can` and OneAuto, one line each way at a time, at most `LINE` bytes.
//! The car's frames never cross it raw: only decoded channels, the interfaces' counters, the sensor bus's nodes and
//! values, the canbox's keys, and (only while the sniffer is open) one summary row an identifier.
//!
//! Process to OneAuto (`Line`):
//! - `v <can|box|bus> <channel> <value>`: a normalised channel (`oneauto_sensors::chan` names only);
//! - `if <iface> <car|bus> <state> <bit/s> <rx> <rx errors> <tx errors> <bus-offs> <load %>`: an interface's counters;
//! - `@<what> <state> <text>`: a part's state and why (Detect's answers too);
//! - `node <id> <state> <uid> <fw> <name>`, `nval <id> <idx> <unit> <exp> <ms> <channel|-> <name>`, `nv <id> <idx>
//!   <value>`: the sensor bus (`bus`): a node, one of its values as announced, and a reading;
//! - `sn <iface> <id> <len> <rate> <hex> <changed>`, `rank <n> <iface> <id> <score> <bytes>`: the sniffer (`sniff`);
//! - `key <name> <0|1>`: a canbox steering-wheel key pressed or released.
//!
//! OneAuto to the process (`Cmd`): `use`, `canbox`, `sniff`, `mark`, `capture`, `detect`, `announce`.

use oneauto_sensors::chan::Chan;

use crate::frame::iface_ok;

pub const LINE: usize = 200;

/// Who decoded a value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Src {
    Can,
    Canbox,
    Bus,
}

impl Src {
    pub fn word(self) -> &'static str {
        match self {
            Src::Can => "can",
            Src::Canbox => "box",
            Src::Bus => "bus",
        }
    }
    fn from_word(w: &str) -> Option<Src> {
        Some(match w {
            "can" => Src::Can,
            "box" => Src::Canbox,
            "bus" => Src::Bus,
            _ => return None,
        })
    }
}

/// An interface's role: the car's (listen-only, never written) or OneAuto's own sensor bus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Car,
    Bus,
}

impl Role {
    pub fn word(self) -> &'static str {
        if self == Role::Car { "car" } else { "bus" }
    }
    pub fn from_word(w: &str) -> Option<Role> {
        match w {
            "car" => Some(Role::Car),
            "bus" => Some(Role::Bus),
            _ => None,
        }
    }
}

/// The bit rates offered: the car's high-speed bus and the sensor bus at 500 kbit/s, Ford's medium-speed bus at 125.
pub const BITRATES: [u32; 2] = [500_000, 125_000];

/// The units a value may carry (the sensor bus sends the index).
pub const UNITS: [&str; 16] = ["-", "°C", "bar", "kPa", "V", "A", "%", "rpm", "km/h", "L", "L/h", "deg", "g", "lux", "ppm", "Pa"];

#[derive(Clone, Debug, PartialEq)]
pub struct Iface {
    pub name: String,
    pub role: Role,
    /// up, down (not up or not there), warning, passive or busoff (the controller's own state).
    pub state: String,
    pub bitrate: u32,
    pub rx: u64,
    pub rx_err: u64,
    pub tx_err: u64,
    pub bus_off: u64,
    pub load: f64,
}

pub const IFACE_STATES: [&str; 5] = ["up", "down", "warning", "passive", "busoff"];
/// What a status line may name besides an interface.
pub const STATUS_WHAT: [&str; 9] = ["can", "canbox", "bus", "detect", "capture", "sniff", "dbc", "climate", "climate-send"];
pub const STATUS_STATES: [&str; 11] = ["absent", "data", "found", "none", "on", "off", "conflict", "error", "ready", "readonly", "sent"];
pub const NODE_STATES: [&str; 3] = ["online", "offline", "conflict"];

#[derive(Clone, Debug, PartialEq)]
pub enum Line {
    Value { src: Src, chan: Chan, v: f64 },
    Iface(Iface),
    Status { what: String, state: String, text: String },
    Node { id: u8, state: String, uid: u32, fw: String, name: String },
    NodeValue { id: u8, idx: u8, unit: String, exp: i8, rate_ms: u32, chan: String, name: String },
    Nv { id: u8, idx: u8, v: f64 },
    Sniff { iface: String, id: String, len: u8, rate: f64, data: String, changed: u8 },
    Rank { pos: u8, iface: String, id: String, score: f64, bytes: u8 },
    Key { name: String, down: bool },
}

fn num(s: &str) -> Option<f64> {
    s.parse::<f64>().ok().filter(|v| v.is_finite())
}

/// A name a person reads: printable, at most 32 bytes (never a control character).
pub fn text_ok(s: &str, max: usize) -> bool {
    s.len() <= max && !s.chars().any(char::is_control)
}

fn id_hex_ok(s: &str) -> bool {
    matches!(s.len(), 3 | 8) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn chan_name_ok(s: &str) -> bool {
    s == "-" || (s.len() <= 32 && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'_'))
}

impl Line {
    pub fn encode(&self) -> String {
        match self {
            Line::Value { src, chan, v } => format!("v {} {} {v}", src.word(), chan.name()),
            Line::Iface(i) => format!("if {} {} {} {} {} {} {} {} {:.1}", i.name, i.role.word(), i.state, i.bitrate, i.rx, i.rx_err, i.tx_err, i.bus_off, i.load),
            Line::Status { what, state, text } => format!("@{what} {state} {text}"),
            Line::Node { id, state, uid, fw, name } => format!("node {id} {state} {uid:08x} {fw} {name}"),
            Line::NodeValue { id, idx, unit, exp, rate_ms, chan, name } => format!("nval {id} {idx} {unit} {exp} {rate_ms} {chan} {name}"),
            Line::Nv { id, idx, v } => format!("nv {id} {idx} {v}"),
            Line::Sniff { iface, id, len, rate, data, changed } => format!("sn {iface} {id} {len} {rate:.1} {} {changed:02x}", if data.is_empty() { "-" } else { data }),
            Line::Rank { pos, iface, id, score, bytes } => format!("rank {pos} {iface} {id} {score:.1} {bytes:02x}"),
            Line::Key { name, down } => format!("key {name} {}", u8::from(*down)),
        }
    }

    /// A line from the process: untrusted, so anything malformed, too long or unknown is `None`.
    pub fn decode(line: &str) -> Option<Line> {
        if line.len() > LINE || line.chars().any(char::is_control) {
            return None;
        }
        if let Some(rest) = line.strip_prefix('@') {
            let mut p = rest.splitn(3, ' ');
            let (what, state) = (p.next()?, p.next()?);
            let ok = (STATUS_WHAT.contains(&what) || iface_ok(what)) && STATUS_STATES.contains(&state);
            return ok.then(|| Line::Status { what: what.into(), state: state.into(), text: p.next().unwrap_or("").into() });
        }
        let (head, rest) = line.split_once(' ')?;
        // The kinds that end in a name keep its spaces.
        let named = |n: usize| -> Option<(Vec<&str>, String)> {
            let mut p = rest.splitn(n + 1, ' ');
            let v: Vec<&str> = (0..n).map(|_| p.next()).collect::<Option<_>>()?;
            let name = p.next().unwrap_or("").to_string();
            text_ok(&name, 32).then_some((v, name))
        };
        let p: Vec<&str> = rest.split(' ').collect();
        Some(match (head, p.as_slice()) {
            ("v", [src, chan, v]) => Line::Value { src: Src::from_word(src)?, chan: Chan::by_name(chan)?, v: num(v)? },
            ("if", [name, role, state, br, rx, re, te, bo, load]) if iface_ok(name) && IFACE_STATES.contains(state) => Line::Iface(Iface {
                name: (*name).into(),
                role: Role::from_word(role)?,
                state: (*state).into(),
                bitrate: br.parse().ok()?,
                rx: rx.parse().ok()?,
                rx_err: re.parse().ok()?,
                tx_err: te.parse().ok()?,
                bus_off: bo.parse().ok()?,
                load: num(load).filter(|l| (0.0..=1000.0).contains(l))?,
            }),
            ("nv", [id, idx, v]) => Line::Nv { id: crate::bus::node_id(id.parse().ok()?)?, idx: idx.parse().ok().filter(|i| *i < crate::bus::MAX_VALUES)?, v: num(v)? },
            ("sn", [iface, id, len, rate, data, changed]) if iface_ok(iface) && id_hex_ok(id) => {
                let len: u8 = len.parse().ok().filter(|l| *l <= 8)?;
                let data = if *data == "-" { String::new() } else { (*data).to_string() };
                (data.len() == 2 * usize::from(len) && data.bytes().all(|b| b.is_ascii_hexdigit())).then_some(())?;
                Line::Sniff { iface: (*iface).into(), id: (*id).into(), len, rate: num(rate).filter(|r| *r >= 0.0)?, data, changed: u8::from_str_radix(changed, 16).ok()? }
            }
            ("rank", [pos, iface, id, score, bytes]) if iface_ok(iface) && id_hex_ok(id) => Line::Rank { pos: pos.parse().ok()?, iface: (*iface).into(), id: (*id).into(), score: num(score)?, bytes: u8::from_str_radix(bytes, 16).ok()? },
            ("key", [name, d]) if crate::canbox::KEYS.contains(name) => Line::Key { name: (*name).into(), down: match *d {
                "1" => true,
                "0" => false,
                _ => return None,
            } },
            ("node", _) => {
                let (v, name) = named(4)?;
                let fw = v[3];
                (NODE_STATES.contains(&v[1]) && fw.len() <= 8 && fw.bytes().all(|b| b.is_ascii_digit() || b == b'.')).then_some(())?;
                Line::Node { id: crate::bus::node_id(v[0].parse().ok()?)?, state: v[1].into(), uid: u32::from_str_radix(v[2], 16).ok().filter(|_| v[2].len() == 8)?, fw: fw.into(), name }
            }
            ("nval", _) => {
                let (v, name) = named(6)?;
                (UNITS.contains(&v[2]) && chan_name_ok(v[5])).then_some(())?;
                Line::NodeValue { id: crate::bus::node_id(v[0].parse().ok()?)?, idx: v[1].parse().ok().filter(|i| *i < crate::bus::MAX_VALUES)?, unit: v[2].into(), exp: v[3].parse().ok().filter(|e: &i8| (-9..=9).contains(e))?, rate_ms: v[4].parse().ok()?, chan: v[5].into(), name }
            }
            _ => return None,
        })
    }
}

/// OneAuto's commands to the process.
#[derive(Clone, Debug, PartialEq)]
pub enum Cmd {
    /// The interfaces to run (`can0=car:500000`) and the simulator (`sim`): `use can0=car:500000 can1=bus:500000 sim`.
    Use { ifaces: Vec<(String, Role, u32)>, sim: bool },
    /// The canbox: off, or a profile on a port (`auto`: the first USB serial adapter, else the header's UART), and
    /// its raw-frame log on or off: `canbox raise ttyUSB0 log`.
    Canbox { profile: String, port: String, log: bool },
    /// The sniffer on an interface, or `off`.
    Sniff(Option<String>),
    /// "Now": the operator pressed a car button; the ranking follows.
    Mark,
    /// A capture of the sniffed interface to the media partition, on or off.
    Capture(bool),
    Detect,
    /// Every sensor-bus node announces itself again.
    Announce,
    /// The Climate profile to load (a `*.profile` file's stem in the DBC directory), or none: `climate off`.
    Climate(Option<String>),
    /// A Climate change: the role (`temp`, `fan`, ...) and the value to write. Sent only on an interface that is a `bus`.
    ClimSet(crate::climate::Role, f64),
}

/// A profile's file stem: letters, digits, `_` and `-`, at most 32.
pub fn stem_ok(s: &str) -> bool {
    !s.is_empty() && s.len() <= 32 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

pub const PROFILES: [&str; 3] = ["off", "raise", "hiworld"];

fn port_ok(p: &str) -> bool {
    p == "auto" || ["ttyUSB", "ttyACM", "ttyAMA", "ttyS"].iter().any(|pre| p.strip_prefix(pre).is_some_and(|d| !d.is_empty() && d.len() <= 2 && d.bytes().all(|b| b.is_ascii_digit())))
}

impl Cmd {
    pub fn encode(&self) -> String {
        match self {
            Cmd::Use { ifaces, sim } => {
                let mut w: Vec<String> = ifaces.iter().map(|(n, r, b)| format!("{n}={}:{b}", r.word())).collect();
                if *sim {
                    w.push("sim".into());
                }
                format!("use {}", w.join(" ")).trim_end().to_string()
            }
            Cmd::Canbox { profile, port, log } => format!("canbox {profile} {port}{}", if *log { " log" } else { "" }),
            Cmd::Sniff(i) => format!("sniff {}", i.as_deref().unwrap_or("off")),
            Cmd::Mark => "mark".into(),
            Cmd::Capture(on) => format!("capture {}", if *on { "on" } else { "off" }),
            Cmd::Detect => "detect".into(),
            Cmd::Announce => "announce".into(),
            Cmd::Climate(n) => format!("climate {}", n.as_deref().unwrap_or("off")),
            Cmd::ClimSet(r, v) => format!("climset {} {v}", r.word()),
        }
    }

    /// A command from OneAuto (the process trusts it no more than that): anything else is `None`.
    pub fn decode(line: &str) -> Option<Cmd> {
        if line.len() > LINE || !line.is_ascii() || line.bytes().any(|b| b.is_ascii_control()) {
            return None;
        }
        let mut p = line.split(' ');
        Some(match (p.next()?, p.clone().count()) {
            ("use", _) => {
                let (mut ifaces, mut sim) = (Vec::new(), false);
                for w in p.filter(|w| !w.is_empty()) {
                    if w == "sim" {
                        sim = true;
                        continue;
                    }
                    let (name, rest) = w.split_once('=')?;
                    let (role, br) = rest.split_once(':')?;
                    let br: u32 = br.parse().ok().filter(|b| BITRATES.contains(b))?;
                    if !iface_ok(name) || ifaces.iter().any(|i: &(String, Role, u32)| i.0 == name) || ifaces.len() >= 4 {
                        return None;
                    }
                    ifaces.push((name.to_string(), Role::from_word(role)?, br));
                }
                Cmd::Use { ifaces, sim }
            }
            ("canbox", 2 | 3) => {
                let (profile, port) = (p.next()?, p.next()?);
                let log = match p.next() {
                    None => false,
                    Some("log") => true,
                    _ => return None,
                };
                (PROFILES.contains(&profile) && port_ok(port)).then_some(())?;
                Cmd::Canbox { profile: profile.into(), port: port.into(), log }
            }
            ("sniff", 1) => match p.next()? {
                "off" => Cmd::Sniff(None),
                i if iface_ok(i) => Cmd::Sniff(Some(i.into())),
                _ => return None,
            },
            ("mark", 0) => Cmd::Mark,
            ("capture", 1) => Cmd::Capture(match p.next()? {
                "on" => true,
                "off" => false,
                _ => return None,
            }),
            ("detect", 0) => Cmd::Detect,
            ("announce", 0) => Cmd::Announce,
            ("climate", 1) => match p.next()? {
                "off" => Cmd::Climate(None),
                n if stem_ok(n) => Cmd::Climate(Some(n.into())),
                _ => return None,
            },
            ("climset", 2) => {
                let role = crate::climate::Role::from_word(p.next()?)?;
                let v: f64 = p.next()?.parse().ok().filter(|v: &f64| v.is_finite() && v.abs() < 1e6)?;
                Cmd::ClimSet(role, v)
            }
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_round_trip_and_junk_is_refused() {
        let lines = [
            Line::Value { src: Src::Can, chan: Chan::FuelPct, v: 54.5 },
            Line::Iface(Iface { name: "can0".into(), role: Role::Car, state: "up".into(), bitrate: 500_000, rx: 123_456, rx_err: 2, tx_err: 0, bus_off: 0, load: 31.5 }),
            Line::Status { what: "canbox".into(), state: "data".into(), text: "Raise on ttyUSB0 at 38400 baud".into() },
            Line::Status { what: "can1".into(), state: "none".into(), text: "no such interface".into() },
            Line::Node { id: 12, state: "online".into(), uid: 0xdead_beef, fw: "1.2".into(), name: "Oil sender".into() },
            Line::NodeValue { id: 12, idx: 1, unit: "°C".into(), exp: -1, rate_ms: 500, chan: "engine.oil_temp_c".into(), name: "Oil temp".into() },
            Line::NodeValue { id: 3, idx: 0, unit: "-".into(), exp: 0, rate_ms: 1000, chan: "-".into(), name: String::new() },
            Line::Nv { id: 12, idx: 1, v: 93.5 },
            Line::Sniff { iface: "can0".into(), id: "3B3".into(), len: 3, rate: 20.0, data: "00A1FF".into(), changed: 2 },
            Line::Sniff { iface: "can0".into(), id: "12345678".into(), len: 0, rate: 1.0, data: String::new(), changed: 0 },
            Line::Rank { pos: 1, iface: "can0".into(), id: "3B3".into(), score: 4.0, bytes: 0x82 },
            Line::Key { name: "next".into(), down: true },
        ];
        for l in lines {
            assert_eq!(Line::decode(&l.encode()), Some(l.clone()), "{}", l.encode());
        }
        for bad in ["", "v can nope 1", "v car fuel.level_pct 1", "v can fuel.level_pct NaN", "if CAN0 car up 1 1 1 1 1 1", "if can0 car sideways 1 1 1 1 1 1", "@root data x", "@can up x", "node 0 online deadbeef 1 x", "node 63 online deadbeef 1 x", "node 5 asleep deadbeef 1 x", "nv 5 99 1", "nval 5 0 furlongs 0 1 - x", "nval 5 0 V 0 1 Engine.Rpm x", "sn can0 3B3 2 1.0 00 00", "sn can0 3B 0 1.0 - 00", "key launch 1", "key next 2", "v can fuel.level_pct 1\t"] {
            assert_eq!(Line::decode(bad), None, "{bad:?}");
        }
        assert_eq!(Line::decode(&format!("@can data {}", "x".repeat(300))), None);
    }

    #[test]
    fn commands_round_trip_and_junk_is_refused() {
        let cmds = [
            Cmd::Use { ifaces: vec![("can0".into(), Role::Car, 500_000), ("can1".into(), Role::Bus, 125_000)], sim: true },
            Cmd::Use { ifaces: vec![], sim: false },
            Cmd::Canbox { profile: "raise".into(), port: "ttyUSB0".into(), log: true },
            Cmd::Canbox { profile: "off".into(), port: "auto".into(), log: false },
            Cmd::Sniff(Some("vcan0".into())),
            Cmd::Sniff(None),
            Cmd::Mark,
            Cmd::Capture(true),
            Cmd::Detect,
            Cmd::Announce,
            Cmd::Climate(None),
            Cmd::Climate(Some("my-car_2".into())),
            Cmd::ClimSet(crate::climate::Role::Temp, 21.5),
            Cmd::ClimSet(crate::climate::Role::Defrost, 1.0),
        ];
        for c in cmds {
            assert_eq!(Cmd::decode(&c.encode()), Some(c.clone()), "{}", c.encode());
        }
        for bad in ["use can0=car:250000", "use can0=car", "use can0=both:500000", "use can0=car:500000 can0=bus:500000", "use ../x=car:500000", "canbox raise /dev/sda", "canbox evil ttyUSB0", "canbox raise ttyUSB0 loud", "sniff", "sniff ../../x", "capture maybe", "mark now", "reboot", "climate ../x", "climate", "climate a b", "climset temp", "climset volume 3", "climset temp NaN", "climset temp 1e9", "climset temp 21 22"] {
            assert_eq!(Cmd::decode(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn random_lines_never_panic() {
        let mut r = crate::frame::Rng(99);
        let heads = ["v ", "if ", "@", "node ", "nval ", "nv ", "sn ", "rank ", "key ", "use ", "canbox ", "sniff "];
        for i in 0..20_000 {
            let n = (r.next() % 80) as usize;
            let s = format!("{}{}", heads[i % heads.len()], String::from_utf8_lossy(&r.bytes(n)));
            let _ = Line::decode(&s);
            let _ = Cmd::decode(&s);
        }
    }
}
