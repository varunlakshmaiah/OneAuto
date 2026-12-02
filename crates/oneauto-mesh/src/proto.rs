// SPDX-License-Identifier: GPL-3.0-or-later
//! The Meshtastic client API's framing and the few protobuf messages OneAuto needs, written by hand and bounded.
//!
//! Sources (read 1 Dec 2026): docs `development/device/client-api` (meshtastic/meshtastic repo): a packet is START1 0x94,
//! START2 0xC3, a 16-bit big-endian length, then the protobuf; a length over 512 means corruption and the reader goes back
//! to looking for START1 (other bytes are the device's debug text). Field numbers are from meshtastic/protobufs
//! (mesh.proto, portnums.proto, config.proto, admin.proto, telemetry.proto, master branch).
//! Anything the device sends that is not listed below is skipped. Nothing here panics on any input.

pub const START1: u8 = 0x94;
pub const START2: u8 = 0xC3;
/// The largest packet the API allows.
pub const MAX_PACKET: usize = 512;
/// Text payload limit we send (the firmware's Data payload is 233 bytes).
pub const MAX_TEXT: usize = 200;
pub const BROADCAST: u32 = 0xffff_ffff;

const PORT_TEXT: u64 = 1;
const PORT_POSITION: u64 = 3;
const PORT_ROUTING: u64 = 5;
const PORT_ADMIN: u64 = 6;

/// A node as the device reports it. Positions are degrees times 1e7.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Node {
    pub num: u32,
    pub long: String,
    pub short: String,
    pub last_heard: u32,
    pub snr: f32,
    pub pos: Option<(i32, i32)>,
    pub battery: Option<u32>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Me {
    pub num: u32,
    pub long: String,
    pub short: String,
    pub firmware: String,
    /// LoRaConfig.RegionCode; 0 is unset, 10 is India (config.proto).
    pub region: u32,
    pub battery: Option<u32>,
}

pub const REGION_UNSET: u32 = 0;
pub const REGION_IN: u32 = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    /// The local node took it (or a broadcast was heard rebroadcast by self).
    Sent,
    Acked,
    Failed,
}

/// What a FromRadio carries, as far as OneAuto cares.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    MyNum(u32),
    Node(Node),
    Firmware(String),
    Region(u32),
    ConfigDone,
    Text { from: u32, to: u32, id: u32, time: u32, text: String },
    Position { from: u32, lat: i32, lon: i32, time: u32 },
    Ack { id: u32, from: u32, state: Delivery },
}

// ---------- wire primitives ----------

fn put_varint(o: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        o.push(v as u8 | 0x80);
        v >>= 7;
    }
    o.push(v as u8);
}
fn put_tag(o: &mut Vec<u8>, n: u32, wt: u8) {
    put_varint(o, (u64::from(n) << 3) | u64::from(wt));
}
fn put_u(o: &mut Vec<u8>, n: u32, v: u64) {
    put_tag(o, n, 0);
    put_varint(o, v);
}
fn put_f32bits(o: &mut Vec<u8>, n: u32, v: u32) {
    put_tag(o, n, 5);
    o.extend_from_slice(&v.to_le_bytes());
}
fn put_len(o: &mut Vec<u8>, n: u32, b: &[u8]) {
    put_tag(o, n, 2);
    put_varint(o, b.len() as u64);
    o.extend_from_slice(b);
}

enum V<'a> {
    Var(u64),
    Fix(u32),
    Bytes(&'a [u8]),
}

/// The fields of one message; stops with `None` at the first malformed one (so garbage yields few or no fields).
fn fields(mut b: &[u8]) -> impl Iterator<Item = (u32, V<'_>)> {
    std::iter::from_fn(move || {
        let (tag, n) = varint(b)?;
        b = &b[n..];
        let num = u32::try_from(tag >> 3).ok().filter(|&n| n != 0)?;
        let v = match tag & 7 {
            0 => {
                let (v, n) = varint(b)?;
                b = &b[n..];
                V::Var(v)
            }
            1 => {
                b = b.get(8..)?; // 64-bit fields are skipped, as a zero Fix
                V::Fix(0)
            }
            2 => {
                let (l, n) = varint(b)?;
                let l = usize::try_from(l).ok()?;
                let body = b.get(n..n.checked_add(l)?)?;
                b = &b[n + l..];
                V::Bytes(body)
            }
            5 => {
                let w = u32::from_le_bytes(b.get(..4)?.try_into().ok()?);
                b = &b[4..];
                V::Fix(w)
            }
            _ => return None,
        };
        Some((num, v))
    })
}

fn varint(b: &[u8]) -> Option<(u64, usize)> {
    let mut v = 0u64;
    for (i, &x) in b.iter().take(10).enumerate() {
        v |= u64::from(x & 0x7f) << (7 * i);
        if x & 0x80 == 0 {
            return Some((v, i + 1));
        }
    }
    None
}

fn text(b: &[u8], max: usize) -> String {
    String::from_utf8_lossy(&b[..b.len().min(max)]).chars().filter(|c| !c.is_control() || *c == '\n').collect()
}

// ---------- framing ----------

/// A frame: header and body. Panics never; a body over [`MAX_PACKET`] is refused by the caller's sizes, so this clamps.
pub fn frame(body: &[u8]) -> Vec<u8> {
    let body = &body[..body.len().min(MAX_PACKET)];
    let mut o = vec![START1, START2];
    o.extend_from_slice(&(body.len() as u16).to_be_bytes());
    o.extend_from_slice(body);
    o
}

/// Cuts a byte stream into packets, resynchronising after garbage.
#[derive(Default)]
pub struct Framer {
    buf: Vec<u8>,
    /// Bytes skipped as noise (device debug text or corruption), for the log.
    pub skipped: u64,
}

impl Framer {
    pub fn push(&mut self, bytes: &[u8]) -> Vec<Vec<u8>> {
        self.buf.extend_from_slice(bytes);
        let mut out = Vec::new();
        loop {
            // Drop everything before the next START1.
            let at = self.buf.iter().position(|&b| b == START1).unwrap_or(self.buf.len());
            self.skipped += at as u64;
            self.buf.drain(..at);
            if self.buf.len() < 4 {
                break;
            }
            let len = usize::from(u16::from_be_bytes([self.buf[2], self.buf[3]]));
            if self.buf[1] != START2 || len > MAX_PACKET {
                self.skipped += 1;
                self.buf.remove(0); // a false start: look again from the next byte
                continue;
            }
            if self.buf.len() < 4 + len {
                break;
            }
            out.push(self.buf[4..4 + len].to_vec());
            self.buf.drain(..4 + len);
        }
        // A stream with no START1 is dropped above; what remains is at most one partial packet.
        out
    }
}

// ---------- ToRadio ----------

pub fn want_config(id: u32) -> Vec<u8> {
    let mut o = Vec::new();
    put_u(&mut o, 3, u64::from(id));
    o
}

fn to_radio_packet(to: u32, channel: u32, id: u32, want_ack: bool, port: u64, payload: &[u8]) -> Vec<u8> {
    let mut data = Vec::new();
    put_u(&mut data, 1, port);
    put_len(&mut data, 2, payload);
    let mut p = Vec::new();
    put_f32bits(&mut p, 2, to);
    if channel != 0 {
        put_u(&mut p, 3, u64::from(channel));
    }
    put_len(&mut p, 4, &data);
    put_f32bits(&mut p, 6, id);
    if want_ack {
        put_u(&mut p, 10, 1);
    }
    let mut o = Vec::new();
    put_len(&mut o, 1, &p);
    o
}

/// A text message (`want_ack`: the device retries and reports an ack).
pub fn send_text(to: u32, channel: u32, id: u32, text: &str) -> Vec<u8> {
    let t = &text.as_bytes()[..text.len().min(MAX_TEXT)];
    to_radio_packet(to, channel, id, true, PORT_TEXT, t)
}

/// Our position to the mesh (Position: latitude_i 1, longitude_i 2, both sfixed32).
pub fn send_position(id: u32, lat: i32, lon: i32, time: u32) -> Vec<u8> {
    let mut pos = Vec::new();
    put_f32bits(&mut pos, 1, lat as u32);
    put_f32bits(&mut pos, 2, lon as u32);
    put_f32bits(&mut pos, 4, time);
    to_radio_packet(BROADCAST, 0, id, false, PORT_POSITION, &pos)
}

/// AdminMessage to the local node: set_owner = 32 (User), set_config = 34 (Config{lora = 6{region = 7}}).
fn admin(my: u32, id: u32, msg: &[u8]) -> Vec<u8> {
    to_radio_packet(my, 0, id, true, PORT_ADMIN, msg)
}

pub fn set_owner(my: u32, id: u32, long: &str, short: &str) -> Vec<u8> {
    let mut user = Vec::new();
    put_len(&mut user, 2, &long.as_bytes()[..long.len().min(39)]);
    put_len(&mut user, 3, &short.as_bytes()[..short.len().min(4)]);
    let mut m = Vec::new();
    put_len(&mut m, 32, &user);
    admin(my, id, &m)
}

pub fn set_region(my: u32, id: u32, region: u32) -> Vec<u8> {
    let mut lora = Vec::new();
    put_u(&mut lora, 7, u64::from(region));
    let mut cfg = Vec::new();
    put_len(&mut cfg, 6, &lora);
    let mut m = Vec::new();
    put_len(&mut m, 34, &cfg);
    admin(my, id, &m)
}

// ---------- FromRadio ----------

fn user(b: &[u8], n: &mut Node) {
    for (f, v) in fields(b) {
        match (f, v) {
            (2, V::Bytes(s)) => n.long = text(s, 39),
            (3, V::Bytes(s)) => n.short = text(s, 4),
            _ => {}
        }
    }
}

fn position(b: &[u8]) -> Option<(i32, i32)> {
    let (mut la, mut lo) = (None, None);
    for (f, v) in fields(b) {
        match (f, v) {
            (1, V::Fix(x)) => la = Some(x as i32),
            (2, V::Fix(x)) => lo = Some(x as i32),
            _ => {}
        }
    }
    // 0,0 is "no fix" to the firmware; latitude and longitude must be in range.
    let (la, lo) = (la?, lo?);
    (la.abs() <= 900_000_000 && lo.abs() <= 1_800_000_000 && (la, lo) != (0, 0)).then_some((la, lo))
}

fn node_info(b: &[u8]) -> Option<Node> {
    let mut n = Node::default();
    for (f, v) in fields(b) {
        match (f, v) {
            (1, V::Var(x)) => n.num = u32::try_from(x).ok()?,
            (2, V::Bytes(s)) => user(s, &mut n),
            (3, V::Bytes(s)) => n.pos = position(s),
            (4, V::Fix(x)) => n.snr = Some(f32::from_bits(x)).filter(|s| s.is_finite()).map_or(0.0, |s| s.clamp(-60.0, 60.0)),
            (5, V::Fix(x)) => n.last_heard = x,
            (6, V::Bytes(s)) => n.battery = fields(s).find_map(|(f, v)| if let (1, V::Var(x)) = (f, v) { u32::try_from(x).ok() } else { None }),
            _ => {}
        }
    }
    (n.num != 0).then_some(n)
}

fn packet(b: &[u8], out: &mut Vec<Event>) {
    let (mut from, mut to, mut id, mut time) = (0u32, 0u32, 0u32, 0u32);
    let mut data: Option<&[u8]> = None;
    for (f, v) in fields(b) {
        match (f, v) {
            (1, V::Fix(x)) => from = x,
            (2, V::Fix(x)) => to = x,
            (4, V::Bytes(d)) => data = Some(d),
            (6, V::Fix(x)) => id = x,
            (7, V::Fix(x)) => time = x,
            _ => {}
        }
    }
    let Some(data) = data else { return }; // encrypted for a channel we don't hold: nothing to show
    let (mut port, mut payload, mut request_id) = (0u64, &[][..], 0u32);
    for (f, v) in fields(data) {
        match (f, v) {
            (1, V::Var(x)) => port = x,
            (2, V::Bytes(p)) => payload = p,
            (6, V::Fix(x)) => request_id = x,
            _ => {}
        }
    }
    match port {
        PORT_TEXT => out.push(Event::Text { from, to, id, time, text: text(payload, MAX_PACKET) }),
        PORT_POSITION => {
            if let Some((lat, lon)) = position(payload) {
                out.push(Event::Position { from, lat, lon, time });
            }
        }
        PORT_ROUTING if request_id != 0 => {
            // Routing.error_reason = 3; NONE (0) is the ack.
            let err = fields(payload).find_map(|(f, v)| if let (3, V::Var(x)) = (f, v) { Some(x) } else { None }).unwrap_or(0);
            let state = if err == 0 { Delivery::Acked } else { Delivery::Failed };
            out.push(Event::Ack { id: request_id, from, state });
        }
        _ => {}
    }
}

/// Decodes one FromRadio body into the events OneAuto uses (none for what it skips or cannot read).
pub fn decode(body: &[u8]) -> Vec<Event> {
    let mut out = Vec::new();
    for (f, v) in fields(body) {
        match (f, v) {
            (2, V::Bytes(p)) => packet(p, &mut out),
            (3, V::Bytes(m)) => {
                if let Some((_, V::Var(x))) = fields(m).find(|(f, _)| *f == 1) {
                    out.push(Event::MyNum(x as u32));
                }
            }
            (4, V::Bytes(n)) => out.extend(node_info(n).map(Event::Node)),
            (5, V::Bytes(c)) => {
                // Config.lora = 6, LoRaConfig.region = 7
                for (f, v) in fields(c) {
                    if let (6, V::Bytes(l)) = (f, v) {
                        let region = fields(l).find_map(|(f, v)| if let (7, V::Var(x)) = (f, v) { Some(x as u32) } else { None }).unwrap_or(0);
                        out.push(Event::Region(region));
                    }
                }
            }
            (7, V::Var(_)) => out.push(Event::ConfigDone),
            (13, V::Bytes(m)) => {
                if let Some((_, V::Bytes(s))) = fields(m).find(|(f, _)| *f == 1) {
                    out.push(Event::Firmware(text(s, 32)));
                }
            }
            _ => {}
        }
    }
    out
}

// ---------- encoders for FromRadio, for the simulator and tests ----------

pub mod build {
    use super::*;

    fn from_radio(n: u32, body: &[u8]) -> Vec<u8> {
        let mut o = Vec::new();
        put_len(&mut o, n, body);
        o
    }
    pub fn my_info(num: u32) -> Vec<u8> {
        let mut m = Vec::new();
        put_u(&mut m, 1, u64::from(num));
        from_radio(3, &m)
    }
    pub fn node(n: &Node) -> Vec<u8> {
        let mut u = Vec::new();
        put_len(&mut u, 2, n.long.as_bytes());
        put_len(&mut u, 3, n.short.as_bytes());
        let mut m = Vec::new();
        put_u(&mut m, 1, u64::from(n.num));
        put_len(&mut m, 2, &u);
        if let Some((la, lo)) = n.pos {
            let mut p = Vec::new();
            put_f32bits(&mut p, 1, la as u32);
            put_f32bits(&mut p, 2, lo as u32);
            put_len(&mut m, 3, &p);
        }
        put_f32bits(&mut m, 4, n.snr.to_bits());
        put_f32bits(&mut m, 5, n.last_heard);
        if let Some(b) = n.battery {
            let mut d = Vec::new();
            put_u(&mut d, 1, u64::from(b));
            put_len(&mut m, 6, &d);
        }
        from_radio(4, &m)
    }
    pub fn region(r: u32) -> Vec<u8> {
        let mut l = Vec::new();
        put_u(&mut l, 7, u64::from(r));
        let mut c = Vec::new();
        put_len(&mut c, 6, &l);
        from_radio(5, &c)
    }
    pub fn firmware(s: &str) -> Vec<u8> {
        let mut m = Vec::new();
        put_len(&mut m, 1, s.as_bytes());
        from_radio(13, &m)
    }
    pub fn config_done(id: u32) -> Vec<u8> {
        let mut o = Vec::new();
        put_u(&mut o, 7, u64::from(id));
        o
    }
    fn mesh(from: u32, to: u32, id: u32, port: u64, payload: &[u8], request_id: u32) -> Vec<u8> {
        let mut d = Vec::new();
        put_u(&mut d, 1, port);
        put_len(&mut d, 2, payload);
        if request_id != 0 {
            put_f32bits(&mut d, 6, request_id);
        }
        let mut p = Vec::new();
        put_f32bits(&mut p, 1, from);
        put_f32bits(&mut p, 2, to);
        put_len(&mut p, 4, &d);
        put_f32bits(&mut p, 6, id);
        from_radio(2, &p)
    }
    pub fn text_in(from: u32, to: u32, id: u32, t: &str) -> Vec<u8> {
        mesh(from, to, id, PORT_TEXT, t.as_bytes(), 0)
    }
    pub fn position_in(from: u32, id: u32, lat: i32, lon: i32) -> Vec<u8> {
        let mut p = Vec::new();
        put_f32bits(&mut p, 1, lat as u32);
        put_f32bits(&mut p, 2, lon as u32);
        mesh(from, BROADCAST, id, PORT_POSITION, &p, 0)
    }
    /// A routing reply: `error` 0 is an ack.
    pub fn routing(from: u32, to: u32, id: u32, request_id: u32, error: u32) -> Vec<u8> {
        let mut r = Vec::new();
        put_u(&mut r, 3, u64::from(error));
        mesh(from, to, id, PORT_ROUTING, &r, request_id)
    }
}

/// What a ToRadio carries, for the simulator: (to, id, port, payload) of its packet, or the want_config id.
pub enum ToRadio {
    WantConfig(u32),
    Packet { to: u32, id: u32, want_ack: bool, port: u64, payload: Vec<u8> },
    Other,
}

pub fn parse_to_radio(body: &[u8]) -> ToRadio {
    for (f, v) in fields(body) {
        match (f, v) {
            (3, V::Var(x)) => return ToRadio::WantConfig(x as u32),
            (1, V::Bytes(p)) => {
                let (mut to, mut id, mut want_ack, mut port, mut payload) = (0, 0, false, 0, Vec::new());
                for (f, v) in fields(p) {
                    match (f, v) {
                        (2, V::Fix(x)) => to = x,
                        (6, V::Fix(x)) => id = x,
                        (10, V::Var(x)) => want_ack = x != 0,
                        (4, V::Bytes(d)) => {
                            for (f, v) in fields(d) {
                                match (f, v) {
                                    (1, V::Var(x)) => port = x,
                                    (2, V::Bytes(b)) => payload = b.to_vec(),
                                    _ => {}
                                }
                            }
                        }
                        _ => {}
                    }
                }
                return ToRadio::Packet { to, id, want_ack, port, payload };
            }
            _ => {}
        }
    }
    ToRadio::Other
}

/// The region in an admin set_config packet's payload, if it is one.
pub fn admin_region(payload: &[u8]) -> Option<u32> {
    let (_, V::Bytes(cfg)) = fields(payload).find(|(f, _)| *f == 34)? else { return None };
    let (_, V::Bytes(lora)) = fields(cfg).find(|(f, _)| *f == 6)? else { return None };
    fields(lora).find_map(|(f, v)| if let (7, V::Var(x)) = (f, v) { Some(x as u32) } else { None })
}

pub const PORT_ADMIN_NUM: u64 = PORT_ADMIN;
pub const PORT_TEXT_NUM: u64 = PORT_TEXT;
pub const PORT_POSITION_NUM: u64 = PORT_POSITION;
