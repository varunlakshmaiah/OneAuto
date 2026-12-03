// SPDX-License-Identifier: GPL-3.0-or-later
//! The helper's protocol: one request a connection, any number of reply frames, the last one final. Every frame is
//! `[kind u8][len u32 LE][payload]`; a length past its bound is refused before a byte of the payload is read or any
//! memory is set aside, and everything inside a payload is range-checked (counts against the bytes left, points on the
//! globe, text without control characters). The helper trusts nothing OneAuto sends, OneAuto nothing the helper sends.
//!
//! Requests (kind): 1 Packs, 2 Search, 3 Route, 4 Snap, 5 Check. Replies: 1 Packs, 2 Hits, 3 Route, 4 Snap,
//! 5 Progress (a Check's, not final), 6 Checked, 7 Error. Every request is answered by exactly one final reply, which is
//! the one of its kind or an Error.

use std::io::{self, Read, Write};

use oneauto_navtypes::{LatLon, LimitSpan, Maneuver, Route, Turn};
use oneauto_search::Hit;

pub const SOCKET: &str = "/run/oneauto-navd/sock";
/// A request frame's payload at most (the largest, a route with 8 stops, is 150 bytes).
pub const MAX_REQUEST: usize = 4096;
/// A reply frame's payload at most: a route of 200 000 points is 3.2 MB.
pub const MAX_REPLY: usize = 4 << 20;
/// A search text, in bytes.
pub const MAX_TEXT: usize = 100;
/// Search results at most, and the longest string in a reply.
pub const MAX_LIMIT: usize = 50;
pub const MAX_STR: usize = 512;
/// Stops between the start and the end of a route.
pub const MAX_VIA: usize = 8;
pub const MAX_POINTS: usize = 200_000;
pub const MAX_MANEUVERS: usize = 20_000;
/// Packs listed (oneauto_maps::packs::PACKS) and files of one pack checked.
pub const MAX_PACKS: usize = 16;
pub const MAX_FILES: usize = 3;

fn bad(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why.to_string())
}

/// Text as the screen shows it: no control characters, at most `n` characters.
pub fn clean(s: &str, n: usize) -> String {
    s.chars().filter(|c| !c.is_control()).take(n).collect()
}

/// A pack id as manifests allow it: 1 to 40 of `a-z 0-9 - _`.
pub fn id_ok(s: &str) -> bool {
    (1..=40).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

fn point_ok(p: LatLon) -> bool {
    p.lat.is_finite() && p.lon.is_finite() && (-90.0..=90.0).contains(&p.lat) && (-180.0..=180.0).contains(&p.lon)
}

// ---- frames ----

pub fn write_frame(w: &mut impl Write, kind: u8, payload: &[u8]) -> io::Result<()> {
    let mut b = Vec::with_capacity(5 + payload.len());
    b.push(kind);
    b.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    b.extend_from_slice(payload);
    w.write_all(&b)
}

/// One frame; `max` bounds its payload, checked before the payload is read.
pub fn read_frame(r: &mut impl Read, max: usize) -> io::Result<(u8, Vec<u8>)> {
    let mut h = [0u8; 5];
    r.read_exact(&mut h)?;
    let len = u32::from_le_bytes([h[1], h[2], h[3], h[4]]) as usize;
    if len > max {
        return Err(bad("frame longer than its bound"));
    }
    let mut p = vec![0u8; len];
    r.read_exact(&mut p)?;
    Ok((h[0], p))
}

#[derive(Default)]
struct W(Vec<u8>);

impl W {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u16(&mut self, v: u16) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn f64(&mut self, v: f64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn pt(&mut self, p: LatLon) {
        self.f64(p.lat);
        self.f64(p.lon);
    }
    /// Cleaned and cut to the bound on a character boundary.
    fn s(&mut self, s: &str) {
        let c = clean(s, MAX_STR);
        let mut end = c.len().min(MAX_STR);
        while !c.is_char_boundary(end) {
            end -= 1;
        }
        self.u16(end as u16);
        self.0.extend_from_slice(&c.as_bytes()[..end]);
    }
    fn opt_s(&mut self, s: &Option<String>) {
        self.u8(u8::from(s.is_some()));
        if let Some(s) = s {
            self.s(s);
        }
    }
}

struct R<'a> {
    b: &'a [u8],
}

impl<'a> R<'a> {
    fn take(&mut self, n: usize) -> io::Result<&'a [u8]> {
        if n > self.b.len() {
            return Err(bad("payload too short"));
        }
        let (a, b) = self.b.split_at(n);
        self.b = b;
        Ok(a)
    }
    fn u8(&mut self) -> io::Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> io::Result<u16> {
        self.take(2).map(|b| u16::from_le_bytes([b[0], b[1]]))
    }
    fn u32(&mut self) -> io::Result<u32> {
        self.take(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn u64(&mut self) -> io::Result<u64> {
        self.take(8).map(|b| u64::from_le_bytes(b.try_into().unwrap_or([0; 8])))
    }
    fn f64(&mut self) -> io::Result<f64> {
        self.u64().map(f64::from_bits)
    }
    fn pt(&mut self) -> io::Result<LatLon> {
        let p = LatLon::new(self.f64()?, self.f64()?);
        if point_ok(p) { Ok(p) } else { Err(bad("a position off the globe")) }
    }
    /// A count whose items are at least `each` bytes, so it can't promise more than the payload holds.
    fn count(&mut self, max: usize, each: usize) -> io::Result<usize> {
        let n = self.u32()? as usize;
        if n > max || n.saturating_mul(each) > self.b.len() {
            return Err(bad("a count past its bound"));
        }
        Ok(n)
    }
    fn s(&mut self) -> io::Result<String> {
        let n = self.u16()? as usize;
        if n > MAX_STR {
            return Err(bad("text longer than its bound"));
        }
        let t = std::str::from_utf8(self.take(n)?).map_err(|_| bad("text is not UTF-8"))?;
        Ok(clean(t, MAX_STR))
    }
    fn opt_s(&mut self) -> io::Result<Option<String>> {
        match self.u8()? {
            0 => Ok(None),
            1 => self.s().map(Some),
            _ => Err(bad("a flag that is neither 0 nor 1")),
        }
    }
    fn flag(&mut self) -> io::Result<bool> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(bad("a flag that is neither 0 nor 1")),
        }
    }
    fn end(&self) -> io::Result<()> {
        if self.b.is_empty() { Ok(()) } else { Err(bad("bytes after the end of the payload")) }
    }
}

// ---- requests ----

#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    /// The packs found, usable or not, with what each holds.
    Packs,
    Search { text: String, near: Option<LatLon>, limit: usize },
    Route { from: LatLon, to: LatLon, via: Vec<LatLon> },
    /// The nearest drivable road to `pos` (the heading, degrees clockwise from north, prefers the road you drive along).
    Snap { pos: LatLon, heading: Option<f64> },
    /// Verifies the files of pack `pack` against its manifest's checksums; progress frames, then the result.
    Check { pack: String },
}

impl Request {
    /// The request's frame; `Err` if it breaks a bound (so a client never sends what the helper refuses).
    pub fn encode(&self) -> io::Result<(u8, Vec<u8>)> {
        let mut w = W::default();
        let kind = match self {
            Request::Packs => 1,
            Request::Search { text, near, limit } => {
                if text.trim().is_empty() || text.len() > MAX_TEXT || text.chars().any(char::is_control) || !(1..=MAX_LIMIT).contains(limit) {
                    return Err(bad("search text or limit out of bounds"));
                }
                w.u8(*limit as u8);
                w.u8(u8::from(near.is_some()));
                if let Some(n) = near {
                    w.pt(*n);
                }
                w.0.extend_from_slice(text.as_bytes());
                2
            }
            Request::Route { from, to, via } => {
                if via.len() > MAX_VIA {
                    return Err(bad("too many stops"));
                }
                w.u8(via.len() as u8);
                [*from, *to].iter().chain(via).for_each(|p| w.pt(*p));
                3
            }
            Request::Snap { pos, heading } => {
                w.u8(u8::from(heading.is_some()));
                w.pt(*pos);
                if let Some(h) = heading {
                    w.f64(*h);
                }
                4
            }
            Request::Check { pack } => {
                if !id_ok(pack) {
                    return Err(bad("not a pack id"));
                }
                w.0.extend_from_slice(pack.as_bytes());
                5
            }
        };
        if w.0.len() > MAX_REQUEST {
            return Err(bad("request longer than its bound"));
        }
        Ok((kind, w.0))
    }

    pub fn decode(kind: u8, payload: &[u8]) -> io::Result<Request> {
        let mut r = R { b: payload };
        let q = match kind {
            1 => Request::Packs,
            2 => {
                let limit = r.u8()? as usize;
                let near = if r.flag()? { Some(r.pt()?) } else { None };
                let text = std::str::from_utf8(r.take(r.b.len())?).map_err(|_| bad("text is not UTF-8"))?.to_string();
                if !(1..=MAX_LIMIT).contains(&limit) || text.trim().is_empty() || text.len() > MAX_TEXT || text.chars().any(char::is_control) {
                    return Err(bad("search text or limit out of bounds"));
                }
                Request::Search { text, near, limit }
            }
            3 => {
                let n = r.u8()? as usize;
                if n > MAX_VIA {
                    return Err(bad("too many stops"));
                }
                let (from, to) = (r.pt()?, r.pt()?);
                let via = (0..n).map(|_| r.pt()).collect::<io::Result<Vec<_>>>()?;
                Request::Route { from, to, via }
            }
            4 => {
                let has = r.flag()?;
                let pos = r.pt()?;
                let heading = if has { Some(r.f64()?).filter(|h| h.is_finite()).map(|h| h.rem_euclid(360.0)) } else { None };
                if has && heading.is_none() {
                    return Err(bad("heading is not a number"));
                }
                Request::Snap { pos, heading }
            }
            5 => {
                let id = std::str::from_utf8(r.take(r.b.len())?).map_err(|_| bad("id is not UTF-8"))?;
                if !id_ok(id) {
                    return Err(bad("not a pack id"));
                }
                Request::Check { pack: id.to_string() }
            }
            _ => return Err(bad("unknown request")),
        };
        r.end()?;
        Ok(q)
    }
}

pub fn write_request(w: &mut impl Write, q: &Request) -> io::Result<()> {
    let (k, p) = q.encode()?;
    write_frame(w, k, &p)
}

pub fn read_request(r: &mut impl Read) -> io::Result<Request> {
    let (k, p) = read_frame(r, MAX_REQUEST)?;
    Request::decode(k, &p)
}

// ---- replies ----

/// One pack as the Maps screen shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct PackInfo {
    pub id: String,
    pub name: String,
    /// The volume it is on: "internal" or "usb-xxxx" (the folder under /run/media).
    pub volume: String,
    pub attribution: String,
    /// YYYY-MM-DD, or empty.
    pub created: String,
    /// West, south, east, north; None for a loose `.pmtiles` file (it covers everywhere, last).
    pub bbox: Option<[f64; 4]>,
    pub vector: bool,
    pub min_zoom: u8,
    pub max_zoom: u8,
    pub loose: bool,
    pub has_route: bool,
    pub has_search: bool,
    /// The bytes of the pack's files.
    pub size: u64,
    /// None: usable; else why not.
    pub unusable: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SnapInfo {
    pub point: LatLon,
    pub dist_m: f64,
    pub street: Option<String>,
    /// The posted limit of the road, km/h.
    pub speed_limit_kmh: Option<u16>,
}

/// A Check's progress: the file being read, bytes done of its total.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Progress {
    pub file: String,
    pub done: u64,
    pub total: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckReport {
    pub pack: String,
    /// Each file checked and the problem found with it (None: sound).
    pub files: Vec<(String, Option<String>)>,
}

impl CheckReport {
    pub fn ok(&self) -> bool {
        self.files.iter().all(|f| f.1.is_none())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrKind {
    /// No usable pack covers a point (the message names which).
    NoPack,
    /// A pack covers the points but has no road graph.
    NoRouteFile,
    /// No pack has a place index.
    NoSearchFiles,
    /// No road near the start or end.
    NoRoadNear,
    /// No connected route.
    NoRoute,
    /// A pack file is damaged or unreadable.
    Damaged,
    /// The pack id is not one found.
    UnknownPack,
    /// The request was out of bounds (never sent by this client).
    Refused,
    /// The helper did not answer (client side only: it is never on the wire).
    Unavailable,
}

const KINDS: [ErrKind; 9] =
    [ErrKind::NoPack, ErrKind::NoRouteFile, ErrKind::NoSearchFiles, ErrKind::NoRoadNear, ErrKind::NoRoute, ErrKind::Damaged, ErrKind::UnknownPack, ErrKind::Refused, ErrKind::Unavailable];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NavError {
    pub kind: ErrKind,
    /// A sentence the screen may show.
    pub msg: String,
}

impl NavError {
    pub fn new(kind: ErrKind, msg: impl Into<String>) -> NavError {
        NavError { kind, msg: msg.into() }
    }
}

impl std::fmt::Display for NavError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.msg)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Reply {
    Packs(Vec<PackInfo>),
    Hits(Vec<Hit>),
    Route(Route),
    Snap(Option<SnapInfo>),
    Progress(Progress),
    Checked(CheckReport),
    Error(NavError),
}

fn turn_code(t: Turn) -> (u8, u8) {
    match t {
        Turn::Depart => (0, 0),
        Turn::Straight => (1, 0),
        Turn::SlightLeft => (2, 0),
        Turn::Left => (3, 0),
        Turn::SharpLeft => (4, 0),
        Turn::SlightRight => (5, 0),
        Turn::Right => (6, 0),
        Turn::SharpRight => (7, 0),
        Turn::UTurn => (8, 0),
        Turn::Roundabout(n) => (9, n),
        Turn::Merge => (10, 0),
        Turn::Arrive => (11, 0),
    }
}

fn turn_of(c: u8, n: u8) -> io::Result<Turn> {
    Ok(match c {
        0 => Turn::Depart,
        1 => Turn::Straight,
        2 => Turn::SlightLeft,
        3 => Turn::Left,
        4 => Turn::SharpLeft,
        5 => Turn::SlightRight,
        6 => Turn::Right,
        7 => Turn::SharpRight,
        8 => Turn::UTurn,
        9 => Turn::Roundabout(n),
        10 => Turn::Merge,
        11 => Turn::Arrive,
        _ => return Err(bad("unknown turn")),
    })
}

impl Reply {
    /// Whether more frames follow this one.
    pub fn is_final(&self) -> bool {
        !matches!(self, Reply::Progress(_))
    }

    /// The reply's frame; `Err` if it can't be sent within the bounds (the server then sends an Error instead).
    pub fn encode(&self) -> io::Result<(u8, Vec<u8>)> {
        let mut w = W::default();
        let kind = match self {
            Reply::Packs(v) => {
                w.u32(v.len().min(MAX_PACKS) as u32);
                for p in v.iter().take(MAX_PACKS) {
                    for s in [&p.id, &p.name, &p.volume, &p.attribution, &p.created] {
                        w.s(s);
                    }
                    w.u8(u8::from(p.bbox.is_some()));
                    for c in p.bbox.unwrap_or_default() {
                        w.f64(c);
                    }
                    for f in [p.vector, p.loose, p.has_route, p.has_search] {
                        w.u8(u8::from(f));
                    }
                    w.u8(p.min_zoom);
                    w.u8(p.max_zoom);
                    w.u64(p.size);
                    w.opt_s(&p.unusable);
                }
                1
            }
            Reply::Hits(v) => {
                w.u32(v.len().min(MAX_LIMIT) as u32);
                for h in v.iter().take(MAX_LIMIT) {
                    w.s(&h.name);
                    w.s(&h.kind);
                    w.pt(h.pos);
                    w.opt_s(&h.detail);
                    w.0.extend_from_slice(&h.score.to_le_bytes());
                }
                2
            }
            Reply::Route(r) => {
                if r.points.len() > MAX_POINTS || r.maneuvers.len() > MAX_MANEUVERS {
                    return Err(bad("route longer than its bound"));
                }
                w.f64(r.length_m);
                w.f64(r.time_s);
                w.u32(r.points.len() as u32);
                r.points.iter().for_each(|p| w.pt(*p));
                w.u32(r.maneuvers.len() as u32);
                for m in &r.maneuvers {
                    let (c, n) = turn_code(m.turn);
                    w.u8(c);
                    w.u8(n);
                    w.u32(m.at as u32);
                    w.f64(m.distance_m);
                    w.opt_s(&m.street);
                }
                w.u32(r.limits.len() as u32);
                for l in &r.limits {
                    w.u32(l.at as u32);
                    w.0.extend_from_slice(&l.kmh.unwrap_or(0).to_le_bytes());
                }
                3
            }
            Reply::Snap(s) => {
                w.u8(u8::from(s.is_some()));
                if let Some(s) = s {
                    w.pt(s.point);
                    w.f64(s.dist_m);
                    w.opt_s(&s.street);
                    w.0.extend_from_slice(&s.speed_limit_kmh.unwrap_or(0).to_le_bytes());
                }
                4
            }
            Reply::Progress(p) => {
                w.s(&p.file);
                w.u64(p.done);
                w.u64(p.total);
                5
            }
            Reply::Checked(c) => {
                w.s(&c.pack);
                w.u32(c.files.len().min(MAX_FILES) as u32);
                for (f, why) in c.files.iter().take(MAX_FILES) {
                    w.s(f);
                    w.opt_s(why);
                }
                6
            }
            Reply::Error(e) => {
                w.u8(KINDS.iter().position(|k| *k == e.kind).unwrap_or(7) as u8);
                w.s(&e.msg);
                7
            }
        };
        if w.0.len() > MAX_REPLY {
            return Err(bad("reply longer than its bound"));
        }
        Ok((kind, w.0))
    }

    pub fn decode(kind: u8, payload: &[u8]) -> io::Result<Reply> {
        let mut r = R { b: payload };
        let q = match kind {
            1 => {
                let n = r.count(MAX_PACKS, 20)?;
                let mut v = Vec::with_capacity(n);
                for _ in 0..n {
                    let (id, name, volume, attribution, created) = (r.s()?, r.s()?, r.s()?, r.s()?, r.s()?);
                    let has = r.flag()?;
                    let b = [r.f64()?, r.f64()?, r.f64()?, r.f64()?];
                    let bbox = has.then_some(b);
                    if bbox.is_some_and(|b| !b.iter().all(|c| c.is_finite())) {
                        return Err(bad("bbox is not numbers"));
                    }
                    let (vector, loose, has_route, has_search) = (r.flag()?, r.flag()?, r.flag()?, r.flag()?);
                    let (min_zoom, max_zoom, size, unusable) = (r.u8()?, r.u8()?, r.u64()?, r.opt_s()?);
                    v.push(PackInfo { id, name, volume, attribution, created, bbox, vector, min_zoom, max_zoom, loose, has_route, has_search, size, unusable });
                }
                Reply::Packs(v)
            }
            2 => {
                let n = r.count(MAX_LIMIT, 20)?;
                let mut v = Vec::with_capacity(n);
                for _ in 0..n {
                    let (name, kind, pos, detail) = (r.s()?, r.s()?, r.pt()?, r.opt_s()?);
                    let score = f32::from_le_bytes(r.take(4)?.try_into().unwrap_or([0; 4]));
                    v.push(Hit { name, kind, pos, detail, score });
                }
                Reply::Hits(v)
            }
            3 => {
                let (length_m, time_s) = (r.f64()?, r.f64()?);
                if !(length_m.is_finite() && time_s.is_finite() && length_m >= 0.0 && time_s >= 0.0) {
                    return Err(bad("route length or time"));
                }
                let n = r.count(MAX_POINTS, 16)?;
                let points = (0..n).map(|_| r.pt()).collect::<io::Result<Vec<_>>>()?;
                let m = r.count(MAX_MANEUVERS, 15)?;
                let mut maneuvers = Vec::with_capacity(m);
                for _ in 0..m {
                    let (c, x, at, distance_m, street) = (r.u8()?, r.u8()?, r.u32()? as usize, r.f64()?, r.opt_s()?);
                    if at >= points.len().max(1) || !distance_m.is_finite() || distance_m < 0.0 {
                        return Err(bad("a manoeuvre off the route"));
                    }
                    maneuvers.push(Maneuver { turn: turn_of(c, x)?, at, distance_m, street });
                }
                let k = r.count(MAX_POINTS, 6)?;
                let mut limits = Vec::with_capacity(k);
                for _ in 0..k {
                    let (at, kmh) = (r.u32()? as usize, u16::from_le_bytes(r.take(2)?.try_into().unwrap_or([0; 2])));
                    if at >= points.len().max(1) || kmh > 400 {
                        return Err(bad("a speed limit off the route"));
                    }
                    limits.push(LimitSpan { at, kmh: (kmh > 0).then_some(kmh) });
                }
                Reply::Route(Route { points, length_m, time_s, maneuvers, limits })
            }
            4 => Reply::Snap(if r.flag()? {
                let (point, dist_m, street) = (r.pt()?, r.f64()?, r.opt_s()?);
                if !dist_m.is_finite() {
                    return Err(bad("distance is not a number"));
                }
                let kmh = u16::from_le_bytes(r.take(2)?.try_into().unwrap_or([0; 2]));
                Some(SnapInfo { point, dist_m, street, speed_limit_kmh: (kmh > 0 && kmh <= 400).then_some(kmh) })
            } else {
                None
            }),
            5 => Reply::Progress(Progress { file: r.s()?, done: r.u64()?, total: r.u64()? }),
            6 => {
                let pack = r.s()?;
                let n = r.count(MAX_FILES, 3)?;
                let files = (0..n).map(|_| Ok((r.s()?, r.opt_s()?))).collect::<io::Result<Vec<_>>>()?;
                Reply::Checked(CheckReport { pack, files })
            }
            7 => {
                let k = *KINDS.get(r.u8()? as usize).ok_or_else(|| bad("unknown error kind"))?;
                if k == ErrKind::Unavailable {
                    return Err(bad("the client's own error kind on the wire"));
                }
                Reply::Error(NavError { kind: k, msg: r.s()? })
            }
            _ => return Err(bad("unknown reply")),
        };
        r.end()?;
        Ok(q)
    }
}

pub fn write_reply(w: &mut impl Write, p: &Reply) -> io::Result<()> {
    let (k, b) = p.encode()?;
    write_frame(w, k, &b)
}

pub fn read_reply(r: &mut impl Read) -> io::Result<Reply> {
    let (k, p) = read_frame(r, MAX_REPLY)?;
    Reply::decode(k, &p)
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: LatLon = LatLon::new(12.97, 77.59);
    const B: LatLon = LatLon::new(13.01, 77.65);

    fn rt_req(q: Request) {
        let mut v = Vec::new();
        write_request(&mut v, &q).unwrap();
        assert_eq!(read_request(&mut &v[..]).unwrap(), q);
    }

    fn rt_reply(p: Reply) {
        let mut v = Vec::new();
        write_reply(&mut v, &p).unwrap();
        assert_eq!(read_reply(&mut &v[..]).unwrap(), p);
    }

    #[test]
    fn every_request_and_reply_round_trips() {
        rt_req(Request::Packs);
        rt_req(Request::Search { text: "cafe indiranagar".into(), near: Some(A), limit: 8 });
        rt_req(Request::Search { text: "ಬೆಂಗಳೂರು".into(), near: None, limit: 1 });
        rt_req(Request::Route { from: A, to: B, via: vec![A, B] });
        rt_req(Request::Snap { pos: A, heading: Some(270.0) });
        rt_req(Request::Snap { pos: A, heading: None });
        rt_req(Request::Check { pack: "bengaluru-2026".into() });
        let info = PackInfo {
            id: "a".into(),
            name: "A".into(),
            volume: "internal".into(),
            attribution: "© OSM".into(),
            created: "2026-12-01".into(),
            bbox: Some([1.0, 2.0, 3.0, 4.0]),
            vector: true,
            min_zoom: 0,
            max_zoom: 15,
            loose: false,
            has_route: true,
            has_search: false,
            size: 123,
            unusable: Some("no".into()),
        };
        rt_reply(Reply::Packs(vec![info.clone(), PackInfo { bbox: None, unusable: None, ..info }]));
        rt_reply(Reply::Hits(vec![Hit { name: "Cafe".into(), kind: "cafe".into(), pos: A, detail: Some("Church St".into()), score: 1.5 }]));
        let route = Route {
            points: vec![A, B, A],
            length_m: 1234.5,
            time_s: 99.0,
            maneuvers: vec![
                Maneuver { turn: Turn::Depart, at: 0, distance_m: 10.0, street: Some("MG Road".into()) },
                Maneuver { turn: Turn::Roundabout(3), at: 1, distance_m: 5.0, street: None },
                Maneuver { turn: Turn::Arrive, at: 2, distance_m: 0.0, street: None },
            ],
            limits: vec![LimitSpan { at: 0, kmh: Some(50) }, LimitSpan { at: 2, kmh: None }],
        };
        rt_reply(Reply::Route(route));
        rt_reply(Reply::Snap(Some(SnapInfo { point: A, dist_m: 3.5, street: None, speed_limit_kmh: Some(50) })));
        rt_reply(Reply::Snap(None));
        rt_reply(Reply::Progress(Progress { file: "tiles.pmtiles".into(), done: 5, total: 10 }));
        rt_reply(Reply::Checked(CheckReport { pack: "a".into(), files: vec![("tiles.pmtiles".into(), None), ("route.oar".into(), Some("damaged".into()))] }));
        for k in &KINDS[..8] {
            rt_reply(Reply::Error(NavError::new(*k, "why")));
        }
    }

    #[test]
    fn requests_out_of_bounds_are_refused_before_they_are_sent() {
        let long = "x".repeat(MAX_TEXT + 1);
        for q in [
            Request::Search { text: long, near: None, limit: 5 },
            Request::Search { text: "  ".into(), near: None, limit: 5 },
            Request::Search { text: "a\nb".into(), near: None, limit: 5 },
            Request::Search { text: "a".into(), near: None, limit: 0 },
            Request::Search { text: "a".into(), near: None, limit: MAX_LIMIT + 1 },
            Request::Route { from: A, to: B, via: vec![A; MAX_VIA + 1] },
            Request::Check { pack: "../etc".into() },
            Request::Check { pack: String::new() },
        ] {
            assert!(q.encode().is_err(), "{q:?}");
        }
    }

    #[test]
    fn hostile_requests_are_refused_without_allocating() {
        let nan = f64::NAN.to_le_bytes();
        let pt = |lat: f64, lon: f64| [lat.to_le_bytes(), lon.to_le_bytes()].concat();
        let mut cases: Vec<(u8, Vec<u8>)> = vec![
            (9, vec![]),
            (0, vec![]),
            (1, vec![0]),
            (2, vec![]),
            (2, vec![5, 2]),
            (2, [vec![5, 1], pt(91.0, 0.0), b"x".to_vec()].concat()),
            (2, [vec![5, 1], [nan, nan].concat(), b"x".to_vec()].concat()),
            (2, vec![5, 0, 0xff, 0xfe]),
            (2, [vec![5, 0], vec![b'a'; MAX_TEXT + 1]].concat()),
            (2, vec![0, 0, b'a']),
            (3, vec![200]),
            (3, vec![0]),
            (3, [vec![0], pt(1.0, 1.0)].concat()),
            (3, [vec![9], pt(1.0, 1.0), pt(1.0, 1.0)].concat()),
            (3, [vec![0], pt(1.0, 1.0), pt(1.0, 200.0)].concat()),
            (3, [vec![0], pt(1.0, 1.0), pt(1.0, 1.0), vec![0]].concat()),
            (4, [vec![1], pt(1.0, 1.0)].concat()),
            (4, [vec![1], pt(1.0, 1.0), nan.to_vec()].concat()),
            (4, [vec![2], pt(1.0, 1.0)].concat()),
            (5, b"../x".to_vec()),
            (5, vec![0xff]),
            (5, vec![b'a'; 41]),
        ];
        cases.push((1, vec![0; MAX_REQUEST]));
        for (k, p) in cases {
            assert!(Request::decode(k, &p).is_err(), "{k} {p:?}");
        }
        // A frame whose length is past the bound is refused on its header alone: nothing follows it to read.
        let mut h = vec![3u8];
        h.extend_from_slice(&(MAX_REQUEST as u32 + 1).to_le_bytes());
        assert!(read_request(&mut &h[..]).is_err());
        h[1..5].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(read_request(&mut &h[..]).is_err());
        assert!(read_request(&mut &[][..]).is_err());
        assert!(read_request(&mut &b"GET / HTTP/1.1\r\n\r\n"[..]).is_err());
    }

    #[test]
    fn hostile_replies_are_refused() {
        // Counts that promise more than the payload holds, or more than the bound.
        let big = u32::MAX.to_le_bytes().to_vec();
        for k in [1, 2, 3] {
            assert!(Reply::decode(k, &big).is_err());
        }
        let mut route = Vec::new();
        for v in [1.0f64, 1.0] {
            route.extend_from_slice(&v.to_le_bytes());
        }
        route.extend_from_slice(&(MAX_POINTS as u32 + 1).to_le_bytes());
        assert!(Reply::decode(3, &route).is_err(), "more points than the bound");
        route.truncate(16);
        route.extend_from_slice(&1000u32.to_le_bytes());
        assert!(Reply::decode(3, &route).is_err(), "a count the payload can't hold");
        assert!(Reply::decode(7, &[200, 0, 0]).is_err());
        assert!(Reply::decode(7, &[8, 0, 0]).is_err(), "Unavailable is the client's own");
        assert!(Reply::decode(5, &[0xff, 0xff]).is_err(), "a string past its bound");
        assert!(Reply::decode(99, &[]).is_err());
        assert!(read_reply(&mut &[1u8, 0xff, 0xff, 0xff, 0xff][..]).is_err());
        // A manoeuvre off the route, and a position off the globe.
        let mut r = Vec::new();
        r.extend_from_slice(&1.0f64.to_le_bytes());
        r.extend_from_slice(&1.0f64.to_le_bytes());
        r.extend_from_slice(&1u32.to_le_bytes());
        r.extend_from_slice(&[[1.0f64, 1.0].map(f64::to_le_bytes)].concat().concat());
        r.extend_from_slice(&1u32.to_le_bytes());
        r.extend_from_slice(&[0, 0]);
        r.extend_from_slice(&5u32.to_le_bytes());
        r.extend_from_slice(&1.0f64.to_le_bytes());
        r.push(0);
        assert!(Reply::decode(3, &r).is_err());
        let mut s = vec![1u8];
        s.extend_from_slice(&[500.0f64, 0.0].map(f64::to_le_bytes).concat());
        s.extend_from_slice(&[0; 9]);
        assert!(Reply::decode(4, &s).is_err());
    }

    #[test]
    fn text_is_cleaned_and_bounded_on_the_way_out_and_in() {
        let mut v = Vec::new();
        let long = "é".repeat(600);
        write_reply(&mut v, &Reply::Hits(vec![Hit { name: format!("a\u{7}b{long}"), kind: "x".into(), pos: A, detail: None, score: 0.0 }])).unwrap();
        let Reply::Hits(h) = read_reply(&mut &v[..]).unwrap() else { panic!() };
        assert!(h[0].name.starts_with("ab") && h[0].name.len() <= MAX_STR && !h[0].name.chars().any(char::is_control));
    }
}
