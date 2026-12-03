// SPDX-License-Identifier: GPL-3.0-or-later
//! A simulated helper for tests and the demo drive: one pack, "Demo city", a square of 1 degree around its centre, with a
//! few named places and a street grid made of straight legs (north-south first, then east-west). Deterministic, no file,
//! no process. Answers as the real helper does, errors included (a point outside the square: no pack covers it).

use oneauto_navtypes::{LatLon, Maneuver, Route, Turn};
use oneauto_search::Hit;

use crate::client::Backend;
use crate::proto::{CheckReport, ErrKind, NavError, PackInfo, Progress, Reply, Request, SnapInfo};

pub const DEMO_CENTRE: LatLon = LatLon::new(12.9716, 77.5946);
/// Half the side of the square, degrees.
const HALF: f64 = 0.5;
const SPEED_MPS: f64 = 11.1;
/// Route points every this many metres.
const STEP_M: f64 = 50.0;
const STREET: &str = "Demo Road";

/// (name, kind, offset north, offset east) in degrees from the centre.
const PLACES: [(&str, &str, f64, f64); 8] = [
    ("Demo Cafe", "cafe", 0.004, 0.006),
    ("Demo Fuel Station", "fuel", -0.01, 0.012),
    ("Demo Hospital", "hospital", 0.02, -0.015),
    ("Demo Airport", "airport", 0.18, 0.09),
    ("Demo Mall", "shop", -0.02, -0.02),
    ("Demo Park", "park", 0.012, -0.004),
    ("Demo Railway Station", "railway_station", -0.006, -0.012),
    ("Demo Restaurant", "restaurant", 0.0, 0.01),
];

pub struct Fake {
    centre: LatLon,
}

impl Fake {
    pub fn new(centre: LatLon) -> Fake {
        Fake { centre }
    }

    fn covers(&self, p: LatLon) -> bool {
        (p.lat - self.centre.lat).abs() <= HALF && (p.lon - self.centre.lon).abs() <= HALF
    }

    fn pack(&self) -> PackInfo {
        let c = self.centre;
        PackInfo {
            id: "demo".into(),
            name: "Demo city".into(),
            volume: "demo".into(),
            attribution: "© OpenStreetMap contributors (simulated)".into(),
            created: "2026-12-01".into(),
            bbox: Some([c.lon - HALF, c.lat - HALF, c.lon + HALF, c.lat + HALF]),
            vector: true,
            min_zoom: 0,
            max_zoom: 15,
            loose: false,
            has_route: true,
            has_search: true,
            size: 12 << 20,
            unusable: None,
        }
    }

    fn search(&self, text: &str, near: Option<LatLon>, limit: usize) -> Vec<Hit> {
        let words: Vec<String> = text.to_lowercase().split_whitespace().map(String::from).collect();
        let at = near.unwrap_or(self.centre);
        let mut hits: Vec<Hit> = PLACES
            .iter()
            .map(|&(n, k, dn, de)| (n, k, LatLon::new(self.centre.lat + dn, self.centre.lon + de)))
            .filter(|(n, k, _)| words.iter().all(|w| n.to_lowercase().split_whitespace().any(|x| x.starts_with(w.as_str())) || k.starts_with(w.as_str())))
            .map(|(n, k, pos)| Hit { name: n.into(), kind: k.into(), pos, detail: Some("Demo city".into()), score: (1.0 / (1.0 + at.distance_m(pos) / 1000.0)) as f32 })
            .collect();
        hits.sort_by(|a, b| b.score.total_cmp(&a.score));
        hits.truncate(limit);
        hits
    }

    fn route(&self, from: LatLon, to: LatLon, via: &[LatLon]) -> Result<Route, NavError> {
        let stops: Vec<(LatLon, String)> = std::iter::once((from, "the start".to_string()))
            .chain(via.iter().enumerate().map(|(i, p)| (*p, format!("stop {}", i + 1))))
            .chain(std::iter::once((to, "the destination".to_string())))
            .collect();
        if let Some((_, what)) = stops.iter().find(|(p, _)| !self.covers(*p)) {
            return Err(NavError::new(ErrKind::NoPack, format!("no map pack covers {what}")));
        }
        // Corners: each leg goes along the meridian, then along the parallel.
        let mut corners = vec![from];
        for w in stops.windows(2) {
            let (a, b) = (w[0].0, w[1].0);
            let c = LatLon::new(b.lat, a.lon);
            for p in [c, b] {
                if corners.last().is_none_or(|l| l.distance_m(p) > 1.0) {
                    corners.push(p);
                }
            }
        }
        if corners.len() < 2 {
            return Err(NavError::new(ErrKind::NoRoute, "the start and the destination are the same place"));
        }
        let mut points = vec![corners[0]];
        let mut at = vec![0usize];
        for w in corners.windows(2) {
            let n = ((w[0].distance_m(w[1]) / STEP_M).ceil() as usize).max(1);
            for i in 1..=n {
                let f = i as f64 / n as f64;
                points.push(LatLon::new(w[0].lat + (w[1].lat - w[0].lat) * f, w[0].lon + (w[1].lon - w[0].lon) * f));
            }
            at.push(points.len() - 1);
        }
        let length_m: f64 = corners.windows(2).map(|w| w[0].distance_m(w[1])).sum();
        let mut maneuvers = Vec::new();
        for (i, &idx) in at.iter().enumerate() {
            let turn = if i == 0 {
                Turn::Depart
            } else if i == at.len() - 1 {
                Turn::Arrive
            } else {
                let d = (corners[i].bearing_to(corners[i + 1]) - corners[i - 1].bearing_to(corners[i]) + 540.0) % 360.0 - 180.0;
                match d {
                    d if d.abs() < 20.0 => Turn::Straight,
                    d if d.abs() > 160.0 => Turn::UTurn,
                    d if d >= 120.0 => Turn::SharpRight,
                    d if d >= 60.0 => Turn::Right,
                    d if d > 0.0 => Turn::SlightRight,
                    d if d <= -120.0 => Turn::SharpLeft,
                    d if d <= -60.0 => Turn::Left,
                    _ => Turn::SlightLeft,
                }
            };
            let distance_m = corners.get(i + 1).map_or(0.0, |n| corners[i].distance_m(*n));
            maneuvers.push(Maneuver { turn, at: idx, distance_m, street: (i > 0 || turn == Turn::Depart).then(|| STREET.to_string()) });
        }
        Ok(Route { points, length_m, time_s: length_m / SPEED_MPS, maneuvers, limits: vec![] })
    }
}

impl Backend for Fake {
    fn call(&mut self, q: &Request, progress: &mut dyn FnMut(Progress)) -> Result<Reply, NavError> {
        Ok(match q {
            Request::Packs => Reply::Packs(vec![self.pack()]),
            Request::Search { text, near, limit } => Reply::Hits(self.search(text, *near, *limit)),
            Request::Route { from, to, via } => Reply::Route(self.route(*from, *to, via)?),
            Request::Snap { pos, .. } => {
                if !self.covers(*pos) {
                    return Err(NavError::new(ErrKind::NoPack, "no map pack covers the position"));
                }
                Reply::Snap(Some(SnapInfo { point: *pos, dist_m: 0.0, street: Some(STREET.into()), speed_limit_kmh: None }))
            }
            Request::Check { pack } if pack == "demo" => {
                for (file, total) in [("tiles.pmtiles", 10u64), ("route.oar", 4), ("search.oas", 2)] {
                    for done in [0, total / 2, total] {
                        progress(Progress { file: file.into(), done, total });
                    }
                }
                Reply::Checked(CheckReport { pack: "demo".into(), files: ["tiles.pmtiles", "route.oar", "search.oas"].map(|f| (f.to_string(), None)).to_vec() })
            }
            Request::Check { pack } => return Err(NavError::new(ErrKind::UnknownPack, format!("no map pack {pack} found"))),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::Nav;
    use std::time::Duration;

    const T: Duration = Duration::from_secs(5);

    #[test]
    fn the_simulated_city_answers_like_the_real_helper() {
        let nav = Nav::demo();
        let c = DEMO_CENTRE;
        let packs = nav.packs().wait(T).unwrap();
        assert_eq!((packs.len(), packs[0].id.as_str(), packs[0].unusable.is_none()), (1, "demo", true));
        let hits = nav.search("demo c", Some(c), 5).wait(T).unwrap();
        assert_eq!(hits.iter().map(|h| h.name.as_str()).collect::<Vec<_>>(), ["Demo Cafe"]);
        assert_eq!(nav.search("fuel", None, 5).wait(T).unwrap()[0].name, "Demo Fuel Station");
        assert!(nav.search("zzz", None, 5).wait(T).unwrap().is_empty());
        let (a, b) = (LatLon::new(c.lat, c.lon), LatLon::new(c.lat + 0.01, c.lon + 0.01));
        let r = nav.route(a, b, &[]).wait(T).unwrap();
        let kinds: Vec<Turn> = r.maneuvers.iter().map(|m| m.turn).collect();
        assert_eq!(kinds, [Turn::Depart, Turn::Right, Turn::Arrive], "north, then east: a right turn");
        assert!((r.length_m - (a.distance_m(LatLon::new(b.lat, a.lon)) + LatLon::new(b.lat, a.lon).distance_m(b))).abs() < 1.0);
        assert!(r.maneuvers.iter().all(|m| m.at < r.points.len()) && r.maneuvers.last().map(|m| m.at) == Some(r.points.len() - 1));
        assert_eq!(nav.route(b, a, &[]).wait(T).unwrap().maneuvers[1].turn, Turn::Right, "south, then west: a right turn too");
        let far = LatLon::new(40.0, 10.0);
        assert_eq!(nav.route(a, far, &[]).wait(T).unwrap_err().kind, ErrKind::NoPack);
        assert_eq!(nav.route(a, a, &[]).wait(T).unwrap_err().kind, ErrKind::NoRoute);
        assert_eq!(nav.snap(a, Some(90.0)).wait(T).unwrap().unwrap().street.as_deref(), Some("Demo Road"));
        let mut job = nav.check("demo");
        let rep = loop {
            if let Some(r) = job.try_get() {
                break r.unwrap();
            }
            std::thread::sleep(Duration::from_millis(1));
        };
        assert!(rep.ok() && rep.files.len() == 3);
        assert_eq!(nav.check("nope").wait(T).unwrap_err().kind, ErrKind::UnknownPack);
    }
}
