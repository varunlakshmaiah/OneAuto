// SPDX-License-Identifier: GPL-3.0-or-later
//! Aircraft and vessels heard (docs/design/radio-design.md §4 and §6): the external decoders' output parsed, bounded, into
//! a target cache with ages, each target dropped 5 minutes after it was last heard.
//!
//! - Aircraft: readsb's `aircraft.json` (ADS-B at 1090 MHz): `{"aircraft": [{"hex", "flight", "lat", "lon",
//!   "alt_baro", "gs", "track", "seen"}, ...]}`, at most 1 MiB and `MAX` aircraft, only those with a position.
//! - Vessels: AIS-catcher's NMEA (`!AIVDM`/`!AIVDO`): the checksum, the 6-bit payload; types 1, 2, 3 (class A
//!   position), 18 (class B position), 5 (a ship's name, two sentences), 24 part A (class B name).
//!
//! The interface for the map layers (another feature's): `Target` (with `encode`/`decode`, the radio's `ac` and `ship`
//! lines) and `Cache`; OneAuto keeps one (`oneauto::radio::Radio::targets`). See CHANGELOG.md, "Targets".

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// A target is dropped this long after it was last heard.
pub const EXPIRE: Duration = Duration::from_secs(300);
/// At most this many targets are kept (the oldest go first).
pub const MAX: usize = 500;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Aircraft,
    Vessel,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    pub kind: Kind,
    /// The ICAO address (6 hex digits) or the MMSI (9 digits).
    pub id: String,
    /// The flight or the ship's name ("" if not heard yet).
    pub name: String,
    pub lat: f64,
    pub lon: f64,
    /// Feet (aircraft).
    pub alt_ft: Option<i32>,
    /// Knots over the ground, and the track or course in degrees.
    pub speed_kt: Option<f32>,
    pub course: Option<f32>,
}

fn opt<T: std::fmt::Display>(v: Option<T>) -> String {
    v.map_or("-".into(), |v| v.to_string())
}

/// A flight or ship's name: letters, digits, '-' and single spaces, at most 20.
fn name_ok(s: &str) -> String {
    let n: String = s.trim().chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == ' ').take(20).collect();
    n.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl Target {
    /// `ac <hex> <lat> <lon> <alt> <kt> <track> <flight>` or `ship <mmsi> <lat> <lon> <kt> <course> <name>`; "-" for
    /// none; the name without spaces (`_` for one).
    pub fn encode(&self) -> String {
        let name = if self.name.is_empty() { "-".to_string() } else { self.name.replace(' ', "_") };
        let (kt, crs) = (opt(self.speed_kt.map(|v| format!("{v:.1}"))), opt(self.course.map(|v| format!("{v:.1}"))));
        match self.kind {
            Kind::Aircraft => format!("ac {} {:.5} {:.5} {} {kt} {crs} {name}", self.id, self.lat, self.lon, opt(self.alt_ft)),
            Kind::Vessel => format!("ship {} {:.5} {:.5} {kt} {crs} {name}", self.id, self.lat, self.lon),
        }
    }

    pub fn decode(l: &str) -> Option<Target> {
        let mut p = l.split(' ');
        let kind = match p.next()? {
            "ac" => Kind::Aircraft,
            "ship" => Kind::Vessel,
            _ => return None,
        };
        let id = p.next()?;
        let ok = match kind {
            Kind::Aircraft => id.len() == 6 && id.bytes().all(|b| b.is_ascii_hexdigit()),
            Kind::Vessel => id.len() == 9 && id.bytes().all(|b| b.is_ascii_digit()),
        };
        if !ok {
            return None;
        }
        let num = |s: Option<&str>, lo: f64, hi: f64| s?.parse::<f64>().ok().filter(|v| v.is_finite() && (lo..=hi).contains(v));
        let maybe = |s: Option<&str>, lo: f64, hi: f64| -> Option<Option<f64>> {
            match s? {
                "-" => Some(None),
                v => num(Some(v), lo, hi).map(Some),
            }
        };
        let lat = num(p.next(), -90.0, 90.0)?;
        let lon = num(p.next(), -180.0, 180.0)?;
        let alt_ft = if kind == Kind::Aircraft { maybe(p.next(), -2000.0, 100_000.0)?.map(|a| a as i32) } else { None };
        let speed_kt = maybe(p.next(), 0.0, 5000.0)?.map(|v| v as f32);
        let course = maybe(p.next(), 0.0, 360.0)?.map(|v| v as f32);
        let name = match p.next()? {
            "-" => String::new(),
            n => name_ok(&n.replace('_', " ")),
        };
        p.next().is_none().then(|| Target { kind, id: id.to_ascii_lowercase(), name, lat, lon, alt_ft, speed_kt, course })
    }
}

/// The targets heard, with when.
#[derive(Clone, Debug, Default)]
pub struct Cache {
    map: HashMap<(Kind, String), (Target, Instant)>,
}

impl Cache {
    /// A target heard now; a vessel's name already known is kept when a position report brings none.
    pub fn insert(&mut self, mut t: Target, now: Instant) {
        let key = (t.kind, t.id.clone());
        if let Some((old, _)) = self.map.get(&key)
            && t.name.is_empty()
        {
            t.name = old.name.clone();
        }
        self.map.insert(key, (t, now));
        self.expire(now);
        while self.map.len() > MAX {
            let oldest = self.map.iter().min_by_key(|(_, (_, at))| *at).map(|(k, _)| k.clone());
            if let Some(k) = oldest {
                self.map.remove(&k);
            }
        }
    }

    pub fn expire(&mut self, now: Instant) {
        self.map.retain(|_, (_, at)| now.saturating_duration_since(*at) < EXPIRE);
    }

    /// Every target with its age, newest first.
    pub fn list(&self, now: Instant) -> Vec<(Target, Duration)> {
        let mut v: Vec<(Target, Duration)> = self.map.values().filter(|(_, at)| now.saturating_duration_since(*at) < EXPIRE).map(|(t, at)| (t.clone(), now.saturating_duration_since(*at))).collect();
        v.sort_by_key(|x| x.1);
        v
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

/// readsb's aircraft.json: the aircraft with a position, at most `MAX`; anything malformed is skipped.
pub fn aircraft(json: &[u8]) -> Vec<Target> {
    if json.len() > 1 << 20 {
        return Vec::new();
    }
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(json) else { return Vec::new() };
    let Some(list) = v.get("aircraft").and_then(|a| a.as_array()) else { return Vec::new() };
    list.iter()
        .take(MAX)
        .filter_map(|a| {
            let num = |k: &str| a.get(k).and_then(serde_json::Value::as_f64).filter(|x| x.is_finite());
            let hex = a.get("hex")?.as_str()?.trim_start_matches('~');
            let t = Target {
                kind: Kind::Aircraft,
                id: hex.to_ascii_lowercase(),
                name: a.get("flight").and_then(|f| f.as_str()).map(name_ok).unwrap_or_default(),
                lat: num("lat").filter(|l| (-90.0..=90.0).contains(l))?,
                lon: num("lon").filter(|l| (-180.0..=180.0).contains(l))?,
                alt_ft: num("alt_baro").filter(|x| (-2000.0..=100_000.0).contains(x)).map(|x| x as i32),
                speed_kt: num("gs").filter(|x| (0.0..=5000.0).contains(x)).map(|x| x as f32),
                course: num("track").filter(|x| (0.0..=360.0).contains(x)).map(|x| x as f32),
            };
            (t.id.len() == 6 && t.id.bytes().all(|b| b.is_ascii_hexdigit())).then_some(t)
        })
        .collect()
}

/// The AIS sentences' state: the first part of a two-part message waiting for its second.
#[derive(Default)]
pub struct Ais {
    part: Option<(String, String)>,
    /// Ships' names from their static reports (types 5 and 24), for their position reports; at most `MAX`.
    names: HashMap<u32, String>,
}

/// NMEA's checksum: the XOR of the bytes between '!' and '*'.
pub fn nmea_ok(l: &str) -> bool {
    let Some(body) = l.strip_prefix('!').or_else(|| l.strip_prefix('$')) else { return false };
    let Some((data, sum)) = body.rsplit_once('*') else { return false };
    let x = data.bytes().fold(0u8, |a, b| a ^ b);
    u8::from_str_radix(sum.trim(), 16).is_ok_and(|s| s == x)
}

/// The payload's bits, six a character.
fn bits(payload: &str) -> Option<Vec<bool>> {
    let mut v = Vec::with_capacity(payload.len() * 6);
    for c in payload.bytes() {
        let mut x = c.checked_sub(48)?;
        if x > 40 {
            x = x.checked_sub(8)?;
        }
        if x > 63 {
            return None;
        }
        v.extend((0..6).rev().map(|i| x & (1 << i) != 0));
    }
    Some(v)
}

fn uint(b: &[bool], at: usize, n: usize) -> Option<u32> {
    b.get(at..at + n).map(|s| s.iter().fold(0u32, |a, &x| (a << 1) | u32::from(x)))
}

fn int(b: &[bool], at: usize, n: usize) -> Option<i32> {
    let u = uint(b, at, n)?;
    Some(if n < 32 && u & (1 << (n - 1)) != 0 { u as i32 - (1i32 << n) } else { u as i32 })
}

fn text(b: &[bool], at: usize, chars: usize) -> String {
    let s: String = (0..chars)
        .filter_map(|i| uint(b, at + i * 6, 6))
        .map(|c| if c < 32 { (c as u8 + 64) as char } else { c as u8 as char })
        .collect();
    name_ok(s.trim_end_matches('@'))
}

impl Ais {
    /// One NMEA line: a vessel's report, or nothing (other sentences, other types, a bad checksum, no position).
    pub fn line(&mut self, l: &str) -> Option<Target> {
        let l = l.trim();
        if l.len() > 100 || !(l.starts_with("!AIVDM") || l.starts_with("!AIVDO")) || !nmea_ok(l) {
            return None;
        }
        let f: Vec<&str> = l.split(',').collect();
        let (count, n, id, payload) = (f.get(1)?.parse::<u8>().ok()?, f.get(2)?.parse::<u8>().ok()?, *f.get(3)?, *f.get(5)?);
        let payload = match (count, n) {
            (1, 1) => payload.to_string(),
            (2, 1) => {
                self.part = Some((id.to_string(), payload.to_string()));
                return None;
            }
            (2, 2) => {
                let (pid, first) = self.part.take()?;
                if pid != id {
                    return None;
                }
                first + payload
            }
            _ => return None,
        };
        let b = bits(&payload)?;
        let kind = uint(&b, 0, 6)?;
        let mmsi = uint(&b, 8, 30)?;
        let name = self.names.get(&mmsi).cloned().unwrap_or_default();
        let vessel = |lat: f64, lon: f64, sog: Option<f32>, cog: Option<f32>| Some(Target { kind: Kind::Vessel, id: format!("{mmsi:09}"), name, lat, lon, alt_ft: None, speed_kt: sog, course: cog });
        let pos = |lon_at: usize, lat_at: usize| {
            let lon = f64::from(int(&b, lon_at, 28)?) / 600_000.0;
            let lat = f64::from(int(&b, lat_at, 27)?) / 600_000.0;
            ((-180.0..=180.0).contains(&lon) && (-90.0..=90.0).contains(&lat)).then_some((lat, lon))
        };
        let sog = |at: usize| uint(&b, at, 10).filter(|&s| s < 1023).map(|s| s as f32 / 10.0);
        let cog = |at: usize| uint(&b, at, 12).filter(|&c| c < 3600).map(|c| c as f32 / 10.0);
        match kind {
            1..=3 => {
                let (lat, lon) = pos(61, 89)?;
                vessel(lat, lon, sog(50), cog(116))
            }
            18 => {
                let (lat, lon) = pos(57, 85)?;
                vessel(lat, lon, sog(46), cog(112))
            }
            // A name: kept for the ship's position reports.
            5 | 24 => {
                let n = match kind {
                    5 => text(&b, 112, 20),
                    _ if uint(&b, 38, 2) == Some(0) => text(&b, 40, 20),
                    _ => return None,
                };
                if self.names.len() < MAX || self.names.contains_key(&mmsi) {
                    self.names.insert(mmsi, n);
                }
                None
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_round_trip_and_junk_is_refused() {
        let a = Target { kind: Kind::Aircraft, id: "800abc".into(), name: "AIC101".into(), lat: 12.95, lon: 77.66, alt_ft: Some(35000), speed_kt: Some(450.5), course: Some(270.0) };
        let s = Target { kind: Kind::Vessel, id: "419000123".into(), name: "SAGAR DEEP".into(), lat: 9.96, lon: 76.25, alt_ft: None, speed_kt: None, course: Some(90.5) };
        for t in [a, s] {
            assert_eq!(Target::decode(&t.encode()), Some(t.clone()), "{}", t.encode());
        }
        for bad in ["ac 12 1 1 - - - -", "ship 12345 1 1 - - -", "ac 800abc 91 1 - - - -", "ac 800abc 1 1 - - -", "ship 419000123 1 1 - - - x y"] {
            assert_eq!(Target::decode(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_cache_ages_expires_and_is_bounded() {
        let t0 = Instant::now();
        let mut c = Cache::default();
        let t = |id: u32| Target { kind: Kind::Vessel, id: format!("{id:09}"), name: String::new(), lat: 1.0, lon: 1.0, alt_ft: None, speed_kt: None, course: None };
        c.insert(Target { name: "NAMED".into(), ..t(1) }, t0);
        c.insert(t(1), t0 + Duration::from_secs(10));
        assert_eq!(c.list(t0 + Duration::from_secs(20))[0].0.name, "NAMED", "the name kept");
        assert_eq!(c.list(t0 + Duration::from_secs(20))[0].1, Duration::from_secs(10));
        assert!(c.list(t0 + Duration::from_secs(311)).is_empty(), "five minutes");
        for i in 0..(MAX as u32 + 20) {
            c.insert(t(i + 10), t0 + Duration::from_millis(u64::from(i)));
        }
        assert_eq!(c.len(), MAX);
    }
}
