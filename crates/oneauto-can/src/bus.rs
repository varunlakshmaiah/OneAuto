// SPDX-License-Identifier: GPL-3.0-or-later
//! The private sensor bus (docs/design/sensor-bus.md): OneAuto's own CAN network, physically separate from the car's, on
//! which small nodes announce themselves and publish values, so a sensor is added with no programming on OneAuto's
//! side. 11-bit identifiers, 500 kbit/s, nodes 1 to 62.
//!
//! An identifier is `kind << 6 | node`. Kinds (a lower identifier wins arbitration):
//! - `HOST` (1): OneAuto to a node (or 63, every node): `[ANNOUNCE_REQ]` asks it to announce again;
//! - `VALUE` (2): `[index, raw i32 LE (4), flags]`: the value is raw × 10^exp (its announced exponent);
//! - `HEARTBEAT` (4): `[state, uptime s u16 LE (2), values, uid u32 LE (4)]`, once a second;
//! - `ANNOUNCE` (6): the node's description in parts, `[part, ...]`: 0x00 `[nvalues, fw major, fw minor, uid u32
//!   LE]`; 0x01-0x03 the name, 7 characters each; 0x10+i value i's `[unit, exp i8, period ms u16 LE, flags]`;
//!   0x20+2i+k value i's name (2 parts); 0x30+4i+k value i's suggested channel (4 parts); 0x7F the end `[parts
//!   before it, sum of their bytes mod 256]`.
//!
//! The registry here assembles announces, follows heartbeats (a node is offline 3 s after its last), reports two nodes
//! with one identifier (different uids) as a conflict, and turns values into `nv` lines. OneAuto transmits only one
//! thing, the announce request, and only on an interface where a node has been heard and nothing but sensor-bus
//! traffic ever has (`may_send`): it never speaks first on a bus that might be the car's.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use crate::frame::Frame;
use crate::proto::{Line, UNITS};

/// The most values one node may announce.
pub const MAX_VALUES: u8 = 8;
pub const HOST: u32 = 1;
pub const VALUE: u32 = 2;
pub const HEARTBEAT: u32 = 4;
pub const ANNOUNCE: u32 = 6;
pub const ANNOUNCE_REQ: u8 = 0x01;
/// Every node (a host command's target).
pub const ALL: u8 = 63;
/// A node is offline this long after its last heartbeat.
pub const OFFLINE_AFTER: Duration = Duration::from_secs(3);
/// A node's value goes to OneAuto at most this often.
pub const VALUE_EVERY: Duration = Duration::from_millis(100);
/// C1 (security review 0.12.0): OneAuto sends nothing on an interface until it has heard this many heartbeats over at
/// least `SETTLE`, with nothing else heard at any time: a car's frame that happens to look like a heartbeat (the first
/// frame on the car's bus included) never lets an announce request out.
pub const SETTLE_BEATS: u32 = 3;
pub const SETTLE: Duration = Duration::from_secs(2);

/// A node's identifier: 1 to 62 (0 is OneAuto, 63 every node).
pub fn node_id(n: u8) -> Option<u8> {
    (1..=62).contains(&n).then_some(n)
}

pub fn id(kind: u32, node: u8) -> u16 {
    ((kind << 6) | u32::from(node & 63)) as u16
}

/// A frame's kind and node, if it is a sensor-bus frame at all.
pub fn split(f: &Frame) -> Option<(u32, u8)> {
    if f.ext || f.rtr {
        return None;
    }
    let (kind, node) = (f.id >> 6, (f.id & 63) as u8);
    match kind {
        HOST if node == ALL || node_id(node).is_some() => Some((kind, node)),
        VALUE | HEARTBEAT | ANNOUNCE if node_id(node).is_some() => Some((kind, node)),
        _ => None,
    }
}

/// One announced value.
#[derive(Clone, Debug, PartialEq)]
pub struct Value {
    pub name: String,
    pub unit: u8,
    pub exp: i8,
    pub period_ms: u16,
    pub chan: String,
}

/// A node's description, as announced.
#[derive(Clone, Debug, PartialEq)]
pub struct Desc {
    pub uid: u32,
    pub fw: (u8, u8),
    pub name: String,
    pub values: Vec<Value>,
}

fn text(parts: &BTreeMap<u8, [u8; 7]>, first: u8, n: u8) -> String {
    let bytes: Vec<u8> = (first..first + n).filter_map(|p| parts.get(&p)).flat_map(|c| c.iter().copied()).take_while(|b| *b != 0).collect();
    // Printable ASCII only; anything else ends the text.
    bytes.iter().take_while(|b| b.is_ascii_graphic() || **b == b' ').map(|b| char::from(*b)).collect::<String>().trim().to_string()
}

/// The parts of an announce, collected until its end frame.
#[derive(Clone, Debug, Default)]
pub struct Assembly {
    head: Option<(u8, u8, u8, u32)>,
    infos: BTreeMap<u8, (u8, i8, u16)>,
    parts: BTreeMap<u8, [u8; 7]>,
    count: u32,
    sum: u32,
}

impl Assembly {
    /// One part; `Some` once the end frame closes a whole, consistent announce (else the parts are dropped).
    pub fn part(&mut self, d: &[u8]) -> Option<Result<Desc, &'static str>> {
        let (&p, rest) = d.split_first()?;
        if p == 0x7F {
            let a = std::mem::take(self);
            let (Some(&n), Some(&sum)) = (rest.first(), rest.get(1)) else { return Some(Err("a short end frame")) };
            if u32::from(n) != a.count || a.sum % 256 != u32::from(sum) {
                return Some(Err("parts lost or garbled"));
            }
            let Some((nv, major, minor, uid)) = a.head else { return Some(Err("no node part")) };
            let values = (0..nv)
                .map(|i| {
                    let (unit, exp, period_ms) = a.infos.get(&i).copied().ok_or("a value without its part")?;
                    let chan = text(&a.parts, 0x30 + 4 * i, 4);
                    let ok = chan.len() <= 32 && chan.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'_');
                    Ok(Value { name: text(&a.parts, 0x20 + 2 * i, 2), unit, exp, period_ms, chan: if ok { chan } else { String::new() } })
                })
                .collect::<Result<Vec<_>, &'static str>>();
            return Some(values.map(|values| Desc { uid, fw: (major, minor), name: text(&a.parts, 0x01, 3), values }));
        }
        self.count += 1;
        self.sum += d.iter().map(|b| u32::from(*b)).sum::<u32>();
        let mut seven = [0u8; 7];
        seven[..rest.len().min(7)].copy_from_slice(&rest[..rest.len().min(7)]);
        match p {
            0x00 if rest.len() >= 7 => {
                let nv = rest[0];
                if nv > MAX_VALUES {
                    *self = Assembly::default();
                    return Some(Err("too many values"));
                }
                self.head = Some((nv, rest[1], rest[2], u32::from_le_bytes([rest[3], rest[4], rest[5], rest[6]])));
            }
            0x10..=0x17 if rest.len() >= 4 => {
                let unit = if usize::from(rest[0]) < UNITS.len() { rest[0] } else { 0 };
                self.infos.insert(p - 0x10, (unit, (rest[1] as i8).clamp(-9, 9), u16::from_le_bytes([rest[2], rest[3]])));
            }
            0x01..=0x03 | 0x20..=0x4F => {
                self.parts.insert(p, seven);
            }
            _ => {}
        }
        None
    }
}

/// A node as the registry knows it.
#[derive(Clone, Debug)]
struct Node {
    uid: u32,
    desc: Option<Desc>,
    assembly: Assembly,
    last: Instant,
    online: bool,
    /// Another uid heard on this identifier, and when.
    conflict: Option<(u32, Instant)>,
    sent: [Option<Instant>; MAX_VALUES as usize],
    asked: Option<Instant>,
}

impl Node {
    fn new(uid: u32, now: Instant) -> Node {
        Node { uid, desc: None, assembly: Assembly::default(), last: now, online: true, conflict: None, sent: [None; MAX_VALUES as usize], asked: None }
    }
}

/// The sensor bus on one interface.
#[derive(Clone, Debug, Default)]
pub struct Registry {
    nodes: BTreeMap<u8, Node>,
    /// Frames heard that are not sensor-bus frames: the interface may be the car's, so OneAuto never sends on it.
    pub foreign: u64,
    /// C1: the heartbeats heard, the first frame's and the last frame's times (`may_send`'s settling).
    beats: u32,
    first: Option<Instant>,
    last: Option<Instant>,
    /// Announce requests to send, if `may_send`.
    pub outbox: Vec<Frame>,
}

impl Registry {
    /// Nothing but sensor-bus frames ever heard (one foreign frame, the first included, stops sending until a restart),
    /// and `SETTLE_BEATS` heartbeats over `SETTLE` at least.
    pub fn may_send(&self) -> bool {
        let span = match (self.first, self.last) {
            (Some(a), Some(b)) => b.saturating_duration_since(a),
            _ => Duration::ZERO,
        };
        self.foreign == 0 && !self.nodes.is_empty() && self.beats >= SETTLE_BEATS && span >= SETTLE
    }

    /// A node's lines: itself, then each value as announced.
    fn describe(id: u8, n: &Node) -> Vec<Line> {
        let state = if n.conflict.is_some() { "conflict" } else if n.online { "online" } else { "offline" };
        let (name, fw) = n.desc.as_ref().map_or((String::new(), "0.0".to_string()), |d| (d.name.clone(), format!("{}.{}", d.fw.0, d.fw.1)));
        let mut out = vec![Line::Node { id, state: state.into(), uid: n.uid, fw, name }];
        for (i, v) in n.desc.iter().flat_map(|d| d.values.iter()).enumerate() {
            out.push(Line::NodeValue { id, idx: i as u8, unit: UNITS[usize::from(v.unit)].into(), exp: v.exp, rate_ms: u32::from(v.period_ms), chan: if v.chan.is_empty() { "-".into() } else { v.chan.clone() }, name: v.name.clone() });
        }
        out
    }

    /// Every node's lines (a new connection's first).
    pub fn snapshot(&self) -> Vec<Line> {
        self.nodes.iter().flat_map(|(id, n)| Self::describe(*id, n)).collect()
    }

    fn ask(&mut self, node: u8, now: Instant) {
        if let Some(n) = self.nodes.get_mut(&node)
            && n.asked.is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_secs(5))
        {
            n.asked = Some(now);
            self.outbox.push(Frame::std(id(HOST, node), &[ANNOUNCE_REQ]));
        }
    }

    pub fn frame(&mut self, f: &Frame, now: Instant) -> Vec<Line> {
        self.first.get_or_insert(now);
        self.last = Some(self.last.map_or(now, |l| l.max(now)));
        let Some((kind, node)) = split(f) else {
            self.foreign += 1;
            return Vec::new();
        };
        let d = f.bytes();
        let mut out = Vec::new();
        match kind {
            HEARTBEAT if d.len() >= 8 => {
                self.beats = self.beats.saturating_add(1);
                let uid = u32::from_le_bytes([d[4], d[5], d[6], d[7]]);
                let n = self.nodes.entry(node).or_insert_with(|| Node { online: false, ..Node::new(uid, now) });
                let was = (n.online, n.conflict.is_some());
                if uid != n.uid {
                    n.conflict = Some((uid, now));
                } else if n.conflict.is_some_and(|c| now.saturating_duration_since(c.1) > OFFLINE_AFTER * 2) {
                    n.conflict = None;
                }
                (n.last, n.online) = (now, true);
                if was != (n.online, n.conflict.is_some()) {
                    out.extend(Self::describe(node, n));
                }
                if n.desc.is_none() {
                    self.ask(node, now);
                }
            }
            ANNOUNCE => {
                let n = self.nodes.entry(node).or_insert_with(|| Node::new(0, now));
                match n.assembly.part(d) {
                    Some(Ok(desc)) => {
                        if n.desc.is_some() && n.uid != desc.uid {
                            n.conflict = Some((desc.uid, now));
                        } else {
                            n.uid = desc.uid;
                        }
                        (n.desc, n.last, n.online) = (Some(desc), now, true);
                        out.extend(Self::describe(node, n));
                    }
                    Some(Err(_)) => self.ask(node, now),
                    None => {}
                }
            }
            VALUE if d.len() >= 5 => {
                let Some(n) = self.nodes.get_mut(&node) else { return out };
                let (i, raw) = (d[0], i32::from_le_bytes([d[1], d[2], d[3], d[4]]));
                let Some(v) = n.desc.as_ref().and_then(|x| x.values.get(usize::from(i))) else { return out };
                // A sensor's own fault flag: no value, rather than a wrong one.
                if d.get(5).is_some_and(|f| f & 1 != 0) {
                    return out;
                }
                if n.sent[usize::from(i)].is_none_or(|t| now.saturating_duration_since(t) >= VALUE_EVERY) {
                    n.sent[usize::from(i)] = Some(now);
                    out.push(Line::Nv { id: node, idx: i, v: f64::from(raw) * 10f64.powi(i32::from(v.exp)) });
                }
            }
            _ => {}
        }
        out
    }

    /// Once a second or so: nodes gone quiet go offline.
    pub fn tick(&mut self, now: Instant) -> Vec<Line> {
        let mut out = Vec::new();
        for (id, n) in self.nodes.iter_mut() {
            if n.online && now.saturating_duration_since(n.last) > OFFLINE_AFTER {
                n.online = false;
                out.extend(Self::describe(*id, n));
            }
        }
        out
    }

    /// Detect's sentence: the nodes heard, or none.
    pub fn summary(&self) -> Option<String> {
        let names: Vec<String> = self.nodes.iter().filter(|n| n.1.online).map(|(id, n)| format!("{} ({id})", n.desc.as_ref().map_or("not announced yet", |d| d.name.as_str()))).collect();
        (!names.is_empty()).then(|| format!("{} node(s): {}", names.len(), names.join(", ")))
    }

    /// The conflicts, in words.
    pub fn conflicts(&self) -> Vec<String> {
        self.nodes.iter().filter_map(|(id, n)| n.conflict.map(|(other, _)| format!("node {id}: two nodes share the identifier (uids {:08x} and {other:08x}): set another identifier on one", n.uid))).collect()
    }
}

/// A node's whole announce as frames (the simulator's and the tests'; the firmware does the same).
pub fn announce_frames(node: u8, d: &Desc) -> Vec<Frame> {
    let mut parts: Vec<Vec<u8>> = Vec::new();
    let u = d.uid.to_le_bytes();
    parts.push(vec![0x00, d.values.len() as u8, d.fw.0, d.fw.1, u[0], u[1], u[2], u[3]]);
    let chunks = |p0: u8, n: u8, s: &str, parts: &mut Vec<Vec<u8>>| {
        for k in 0..n {
            let b: Vec<u8> = s.bytes().skip(7 * usize::from(k)).take(7).collect();
            if b.is_empty() {
                break;
            }
            let mut v = vec![p0 + k];
            v.extend(b);
            parts.push(v);
        }
    };
    chunks(0x01, 3, &d.name, &mut parts);
    for (i, v) in d.values.iter().enumerate() {
        let i = i as u8;
        let p = v.period_ms.to_le_bytes();
        parts.push(vec![0x10 + i, v.unit, v.exp as u8, p[0], p[1], 0]);
        chunks(0x20 + 2 * i, 2, &v.name, &mut parts);
        chunks(0x30 + 4 * i, 4, &v.chan, &mut parts);
    }
    let sum = parts.iter().flatten().map(|b| u32::from(*b)).sum::<u32>() % 256;
    let n = parts.len() as u8;
    parts.push(vec![0x7F, n, sum as u8]);
    parts.iter().map(|p| Frame::std(id(ANNOUNCE, node), p)).collect()
}

pub fn heartbeat(node: u8, uid: u32, uptime: u16, values: u8) -> Frame {
    let (t, u) = (uptime.to_le_bytes(), uid.to_le_bytes());
    Frame::std(id(HEARTBEAT, node), &[0, t[0], t[1], values, u[0], u[1], u[2], u[3]])
}

pub fn value(node: u8, idx: u8, raw: i32) -> Frame {
    let r = raw.to_le_bytes();
    Frame::std(id(VALUE, node), &[idx, r[0], r[1], r[2], r[3], 0])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn oil() -> Desc {
        Desc {
            uid: 0x1A2B_3C4D,
            fw: (1, 2),
            name: "Oil sender".into(),
            values: vec![
                Value { name: "Oil temp".into(), unit: 1, exp: -1, period_ms: 500, chan: "engine.oil_temp_c".into() },
                Value { name: "Oil pressure".into(), unit: 2, exp: -2, period_ms: 200, chan: "engine.oil_press_bar".into() },
            ],
        }
    }

    #[test]
    fn a_node_announces_beats_and_publishes() {
        let t0 = Instant::now();
        let mut r = Registry::default();
        assert!(!r.may_send(), "never first on a silent bus");
        // A heartbeat from a node not announced yet: OneAuto asks it to announce.
        let l = r.frame(&heartbeat(12, 0x1A2B_3C4D, 5, 2), t0);
        assert_eq!(l[0], Line::Node { id: 12, state: "online".into(), uid: 0x1A2B_3C4D, fw: "0.0".into(), name: String::new() });
        assert_eq!(r.outbox, [Frame::std(0x04C, &[ANNOUNCE_REQ])]);
        assert!(!r.may_send(), "C1: not on one frame");
        r.frame(&heartbeat(12, 0x1A2B_3C4D, 5, 2), t0 + Duration::from_secs(1));
        assert!(!r.may_send(), "two heartbeats over a second: not yet");
        r.frame(&heartbeat(12, 0x1A2B_3C4D, 5, 2), t0 + Duration::from_secs(2));
        assert!(r.may_send(), "three over two seconds, nothing else heard");
        let mut lines = Vec::new();
        for f in announce_frames(12, &oil()) {
            lines.extend(r.frame(&f, t0));
        }
        assert_eq!(lines[0], Line::Node { id: 12, state: "online".into(), uid: 0x1A2B_3C4D, fw: "1.2".into(), name: "Oil sender".into() });
        assert_eq!(lines[2], Line::NodeValue { id: 12, idx: 1, unit: "bar".into(), exp: -2, rate_ms: 200, chan: "engine.oil_press_bar".into(), name: "Oil pressure".into() });
        assert_eq!(r.frame(&value(12, 0, 935), t0), [Line::Nv { id: 12, idx: 0, v: 93.5 }]);
        assert!(r.frame(&value(12, 0, 936), t0 + Duration::from_millis(50)).is_empty(), "at most ten a second");
        assert!(r.frame(&value(12, 7, 1), t0).is_empty(), "no such value");
        assert!(r.frame(&value(13, 0, 1), t0).is_empty(), "no such node");
        assert_eq!(r.summary().as_deref(), Some("1 node(s): Oil sender (12)"));
        // Quiet for three seconds: offline.
        assert!(r.tick(t0 + Duration::from_secs(2)).is_empty());
        assert!(matches!(&r.tick(t0 + Duration::from_secs(4))[0], Line::Node { state, .. } if state == "offline"));
    }

    #[test]
    fn two_nodes_on_one_identifier_are_a_conflict() {
        let t0 = Instant::now();
        let mut r = Registry::default();
        r.frame(&heartbeat(12, 1, 0, 0), t0);
        let l = r.frame(&heartbeat(12, 2, 0, 0), t0 + Duration::from_millis(10));
        assert!(matches!(&l[0], Line::Node { state, .. } if state == "conflict"), "{l:?}");
        assert_eq!(r.conflicts(), ["node 12: two nodes share the identifier (uids 00000001 and 00000002): set another identifier on one"]);
    }

    #[test]
    fn a_garbled_announce_is_dropped_and_asked_again_and_foreign_traffic_stops_sending() {
        let t0 = Instant::now();
        let mut r = Registry::default();
        let mut f = announce_frames(5, &oil());
        f.remove(2);
        let mut lines = Vec::new();
        for x in &f {
            lines.extend(r.frame(x, t0));
        }
        assert!(lines.is_empty());
        assert_eq!(r.outbox.len(), 1, "asked again");
        r.frame(&Frame::std(0x3B3, &[1, 2, 3]), t0);
        r.frame(&Frame::new(0x18DA_F110, true, &[1]).unwrap(), t0);
        assert_eq!(r.foreign, 2);
        assert!(!r.may_send(), "a car's frame was heard: never send here");
    }

    /// C1: the car's bus, whose first frames look like heartbeats (8 bytes, IDs 0x101-0x13E): nothing may be sent before
    /// the bus has settled, and the first other frame stops sending for good.
    #[test]
    fn a_car_bus_that_starts_with_heartbeat_shapes_never_gets_a_request() {
        let t0 = Instant::now();
        let mut r = Registry::default();
        r.frame(&Frame::std(0x10C, &[0, 0, 0, 0, 1, 2, 3, 4]), t0);
        assert!(!r.outbox.is_empty() && !r.may_send(), "asked, but not sent: one frame");
        r.frame(&Frame::std(0x10C, &[0, 0, 0, 0, 1, 2, 3, 4]), t0 + Duration::from_millis(10));
        r.frame(&Frame::std(0x2F0, &[9; 8]), t0 + Duration::from_millis(20));
        for k in 1..10u64 {
            r.frame(&Frame::std(0x10C, &[0, 0, 0, 0, 1, 2, 3, 4]), t0 + Duration::from_secs(k));
        }
        assert!(!r.may_send(), "a foreign frame heard once: never");
    }

    #[test]
    fn random_frames_never_panic() {
        let t0 = Instant::now();
        let mut r = Registry::default();
        let mut g = crate::frame::Rng(11);
        for k in 0..50_000u64 {
            let len = (g.next() % 9) as usize;
            let node = (g.next() % 64) as u8;
            let kind = [HOST, VALUE, HEARTBEAT, ANNOUNCE, 3][(g.next() % 5) as usize];
            let mut d = g.bytes(len);
            if kind == ANNOUNCE && !d.is_empty() && g.next().is_multiple_of(3) {
                d[0] = [0x00, 0x10, 0x7F, 0x20, 0x30][(g.next() % 5) as usize];
            }
            let _ = r.frame(&Frame::std(id(kind, node), &d), t0 + Duration::from_millis(k));
        }
        let _ = (r.tick(t0 + Duration::from_secs(100)), r.snapshot(), r.summary());
    }
}
