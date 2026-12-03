// SPDX-License-Identifier: GPL-3.0-or-later
//! Test helpers: synthetic routes in local metres, a drive simulator with GPS noise, and a tiny GPX reader.
#![allow(dead_code)]

use oneauto_guidance::Fix;
use oneauto_navtypes::{LatLon, Maneuver, Route, Turn};

pub const O: LatLon = LatLon::new(12.9716, 77.5946);

/// Local metres (x east, y north) to a position near Bengaluru.
pub fn ll(x: f64, y: f64) -> LatLon {
    LatLon::new(O.lat + y / 111_195.0, O.lon + x / (111_195.0 * O.lat.to_radians().cos()))
}

/// A route through `wps` (metres), points every <= 20 m, 50 km/h; maneuvers at waypoint indices.
pub fn route(wps: &[(f64, f64)], mans: &[(usize, Turn, &str)]) -> Route {
    route_at(wps, mans, (0.0, 0.0))
}

pub fn route_at(wps: &[(f64, f64)], mans: &[(usize, Turn, &str)], shift: (f64, f64)) -> Route {
    let mut pts = vec![ll(wps[0].0 + shift.0, wps[0].1 + shift.1)];
    let mut at = vec![0usize];
    for w in wps.windows(2) {
        let len = (w[1].0 - w[0].0).hypot(w[1].1 - w[0].1);
        let n = (len / 20.0).ceil().max(1.0) as usize;
        for k in 1..=n {
            let f = k as f64 / n as f64;
            pts.push(ll(w[0].0 + (w[1].0 - w[0].0) * f + shift.0, w[0].1 + (w[1].1 - w[0].1) * f + shift.1));
        }
        at.push(pts.len() - 1);
    }
    let cum: Vec<f64> = std::iter::once(0.0).chain(pts.windows(2).scan(0.0, |s, w| { *s += w[0].distance_m(w[1]); Some(*s) })).collect();
    let length_m = *cum.last().unwrap();
    let maneuvers = mans
        .iter()
        .enumerate()
        .map(|(i, &(wp, turn, street))| {
            let next = mans.get(i + 1).map_or(length_m, |m| cum[at[m.0]]);
            Maneuver { turn, at: at[wp], distance_m: next - cum[at[wp]], street: (!street.is_empty()).then(|| street.to_string()) }
        })
        .collect();
    Route { points: pts, length_m, time_s: length_m / (50.0 / 3.6), maneuvers, limits: vec![] }
}

/// The L-shaped test route: 1000 m north, 800 m east, 1000 m north (2800 m).
pub fn l_route() -> Route {
    route(
        &[(0.0, 0.0), (0.0, 1000.0), (800.0, 1000.0), (800.0, 2000.0)],
        &[(0, Turn::Depart, "Start Rd"), (1, Turn::Right, "East Rd"), (2, Turn::Left, "North Rd"), (3, Turn::Arrive, "")],
    )
}

pub const L_PATH: [(f64, f64); 4] = [(0.0, 0.0), (0.0, 1000.0), (800.0, 1000.0), (800.0, 2000.0)];

#[derive(Clone, Copy, Debug)]
pub struct Truth {
    pub t: f64,
    pub x: f64,
    pub y: f64,
    pub speed: f64,
    pub heading: f64,
}

/// The car's true positions once a second down `path`, at `speed(t)`, until the end.
pub fn walk(path: &[(f64, f64)], speed: impl Fn(f64) -> f64) -> Vec<Truth> {
    let lens: Vec<f64> = path.windows(2).map(|w| (w[1].0 - w[0].0).hypot(w[1].1 - w[0].1)).collect();
    let total: f64 = lens.iter().sum();
    let (mut s, mut t, mut out) = (0.0_f64, 0.0_f64, vec![]);
    loop {
        let mut rem = s.min(total);
        let mut i = 0;
        while i + 1 < lens.len() && rem > lens[i] {
            rem -= lens[i];
            i += 1;
        }
        let (a, b) = (path[i], path[i + 1]);
        let f = if lens[i] > 0.0 { (rem / lens[i]).min(1.0) } else { 0.0 };
        let heading = (b.0 - a.0).atan2(b.1 - a.1).to_degrees().rem_euclid(360.0);
        out.push(Truth { t, x: a.0 + (b.0 - a.0) * f, y: a.1 + (b.1 - a.1) * f, speed: speed(t), heading });
        if s >= total || t > 5000.0 {
            return out;
        }
        s += speed(t);
        t += 1.0;
    }
}

pub struct Rng(pub u64);

impl Rng {
    /// Uniform in [-1, 1].
    pub fn next(&mut self) -> f64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((self.0 >> 33) as f64 / (1u64 << 30) as f64) - 1.0
    }
}

pub fn fixes(truth: &[Truth], noise_m: f64, seed: u64) -> Vec<Fix> {
    let mut r = Rng(seed);
    truth
        .iter()
        .map(|p| Fix { t: p.t, pos: ll(p.x + r.next() * noise_m, p.y + r.next() * noise_m), speed_mps: p.speed, heading_deg: Some(p.heading), accuracy_m: noise_m.max(3.0) })
        .collect()
}

/// `<trkpt lat="..." lon="..."><time>...Z</time>` lines (the format of `oneauto_maps::places::Track::gpx`): (lat, lon, unix s).
pub fn parse_gpx(s: &str) -> Vec<(f64, f64, i64)> {
    let attr = |l: &str, k: &str| -> Option<f64> {
        let i = l.find(&format!("{k}=\""))? + k.len() + 2;
        l[i..].split('"').next()?.parse().ok()
    };
    s.lines()
        .filter(|l| l.starts_with("<trkpt"))
        .filter_map(|l| {
            let time = l.split("<time>").nth(1)?.split('<').next()?;
            Some((attr(l, "lat")?, attr(l, "lon")?, unix(time)?))
        })
        .collect()
}

/// "2026-12-01T09:30:00Z" to Unix seconds.
fn unix(s: &str) -> Option<i64> {
    let n: Vec<i64> = s.trim_end_matches('Z').split(['-', 'T', ':']).map(|x| x.parse().ok()).collect::<Option<_>>()?;
    let [y, m, d, h, mi, se] = n[..] else { return None };
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some((era * 146_097 + doe - 719_468) * 86_400 + h * 3600 + mi * 60 + se)
}

/// Fixes from a recorded track: speed and heading from consecutive points.
pub fn fixes_from_track(pts: &[(f64, f64, i64)]) -> Vec<Fix> {
    let t0 = pts[0].2;
    (0..pts.len())
        .map(|i| {
            let (a, b) = (pts[i.saturating_sub(1)], pts[(i + 1).min(pts.len() - 1)]);
            let (pa, pb) = (LatLon::new(a.0, a.1), LatLon::new(b.0, b.1));
            let dt = (b.2 - a.2).max(1) as f64;
            Fix { t: (pts[i].2 - t0) as f64, pos: LatLon::new(pts[i].0, pts[i].1), speed_mps: pa.distance_m(pb) / dt, heading_deg: Some(pa.bearing_to(pb)), accuracy_m: 5.0 }
        })
        .collect()
}
