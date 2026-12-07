// SPDX-License-Identifier: GPL-3.0-or-later
//! The map's layers of moving things: aircraft and vessels (the radio's target cache, f-radio: ADS-B, AIS) and the
//! mesh messenger's nodes (f-mesh). The contract between them and the map is this file's `Target` and `Layer`: a
//! source keeps its targets in a `Shared` list (any thread writes it) and the map reads it each frame; `Sim` is a
//! simulator of each kind for the demo and the tests.

use std::f64::consts::PI;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Aircraft,
    Vessel,
    /// A mesh messenger's node (a person or a station with a radio).
    Node,
    /// An APRS station heard (f-radio's hobby modes).
    Station,
    /// A radiosonde heard: a weather balloon's payload, falling or rising.
    Sonde,
}

impl Kind {
    /// After this a target is stale (drawn faded, its age shown); after five times this it is dropped.
    pub fn stale_after(self) -> Duration {
        match self {
            Kind::Aircraft => Duration::from_secs(30),
            Kind::Vessel => Duration::from_secs(6 * 60),
            Kind::Node => Duration::from_secs(15 * 60),
            Kind::Station => Duration::from_secs(30 * 60),
            // A sonde reports every second, and a landed one falls silent.
            Kind::Sonde => Duration::from_secs(60),
        }
    }
}

/// One target, as a source last heard it.
#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    /// The source's own id: an ICAO address, an MMSI, a node id.
    pub id: String,
    pub kind: Kind,
    pub lat: f64,
    pub lon: f64,
    /// Degrees from true north, km/h, metres above sea level: where the source knows them.
    pub heading: Option<f64>,
    pub speed_kph: Option<f64>,
    pub alt_m: Option<f64>,
    /// A callsign, a ship's name, a person's name ("" if none).
    pub name: String,
    /// When it was last heard.
    pub seen: Instant,
}

impl Target {
    pub fn age(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.seen)
    }

    pub fn stale(&self, now: Instant) -> bool {
        self.age(now) > self.kind.stale_after()
    }

    pub fn gone(&self, now: Instant) -> bool {
        self.age(now) > self.kind.stale_after() * 5
    }

    /// The label beside it: the name else the id, and an aircraft's altitude.
    pub fn label(&self) -> String {
        let name = if self.name.is_empty() { &self.id } else { &self.name };
        match (self.kind, self.alt_m) {
            (Kind::Aircraft | Kind::Sonde, Some(a)) => format!("{name} · {} m", thousands(a)),
            _ => name.clone(),
        }
    }
}

fn thousands(v: f64) -> String {
    let n = v.round().max(0.0) as u64;
    if n >= 1000 { format!("{},{:03}", n / 1000, n % 1000) } else { n.to_string() }
}

/// An age as text: "12 s", "4 min", "2 h".
pub fn age_text(d: Duration) -> String {
    match d.as_secs() {
        s if s < 120 => format!("{s} s"),
        s if s < 7200 => format!("{} min", s / 60),
        s => format!("{} h", s / 3600),
    }
}

/// A layer: its targets now.
pub trait Layer {
    fn targets(&mut self, now: Instant) -> Vec<Target>;
}

/// The list a source shares with the map: the source replaces or updates its targets from its own thread.
pub type Shared = Arc<Mutex<Vec<Target>>>;

impl Layer for Shared {
    fn targets(&mut self, now: Instant) -> Vec<Target> {
        let list = self.lock().unwrap_or_else(PoisonError::into_inner);
        list.iter().filter(|t| !t.gone(now)).cloned().collect()
    }
}

/// A mesh node as f-mesh lists it (`Mesh::map_nodes` / `Page::map_nodes`: its node number, name, position and age in
/// seconds, `u64::MAX` when the board never said) as a target heard `age_s` before `now`.
pub fn node(id: u32, name: &str, lat: f64, lon: f64, age_s: u64, now: Instant) -> Target {
    let seen = now.checked_sub(Duration::from_secs(age_s.min(365 * 86_400))).or_else(|| now.checked_sub(Kind::Node.stale_after())).unwrap_or(now);
    Target { id: format!("!{id:08x}"), kind: Kind::Node, lat, lon, heading: None, speed_kph: None, alt_m: None, name: name.into(), seen }
}

/// Simulated targets of `kind` circling `centre`: aircraft fast and high, vessels slow, nodes still; the last of each
/// kind long unheard, so the page shows a stale one.
pub struct Sim {
    pub kind: Kind,
    pub centre: (f64, f64),
    start: Instant,
}

impl Sim {
    pub fn new(kind: Kind, centre: (f64, f64), start: Instant) -> Sim {
        Sim { kind, centre, start }
    }
}

// Id, name, altitude, the circle's radius in km: small enough that one of each shows at the page's opening zoom.
const AIRCRAFT: [(&str, &str, f64, f64); 3] = [("800c1a", "6E 512", 3400.0, 1.2), ("800d2b", "AI 804", 9100.0, 2.5), ("80a3f0", "VT-KRA", 1200.0, 6.0)];
const VESSELS: [(&str, &str, f64, f64); 2] = [("419000123", "SAGAR KANYA", 0.0, 0.6), ("419000456", "MV KAVERI", 0.0, 1.4)];
const NODES: [(&str, &str, f64, f64); 2] = [("!a1b2c3d4", "Base camp", 0.0, 0.35), ("!e5f6a7b8", "Ravi", 0.0, 0.8)];
const STATIONS: [(&str, &str, f64, f64); 3] = [("VU2ABC-9", "VU2ABC-9", 0.0, 0.9), ("VU3XYZ", "VU3XYZ", 0.0, 2.2), ("VU2QRP-7", "VU2QRP-7", 0.0, 3.4)];
const SONDES: [(&str, &str, f64, f64); 2] = [("T4630123", "T4630123", 14200.0, 2.0), ("T4630456", "T4630456", 9800.0, 4.0)];

impl Layer for Sim {
    fn targets(&mut self, now: Instant) -> Vec<Target> {
        let t = now.saturating_duration_since(self.start).as_secs_f64();
        let (list, kph): (&[(&str, &str, f64, f64)], f64) = match self.kind {
            Kind::Aircraft => (&AIRCRAFT, 600.0),
            Kind::Vessel => (&VESSELS, 25.0),
            Kind::Node => (&NODES, 0.0),
            Kind::Station => (&STATIONS, 0.0),
            Kind::Sonde => (&SONDES, 40.0),
        };
        let n = list.len();
        list.iter()
            .enumerate()
            .map(|(i, &(id, name, alt, km))| {
                // A circle of `km` radius, each its own way round; heading along it.
                let dir = if i % 2 == 0 { 1.0 } else { -1.0 };
                let a = 2.0 * PI * i as f64 / n as f64 + dir * t * kph / 3.6 / (km * 1000.0);
                let (n_m, e_m) = (km * 1000.0 * a.cos(), km * 1000.0 * a.sin());
                let lat = self.centre.0 + n_m / 111_320.0;
                let lon = self.centre.1 + e_m / (111_320.0 * self.centre.0.to_radians().cos());
                let heading = (a.to_degrees() + dir * 90.0).rem_euclid(360.0);
                let quiet = i == n - 1;
                Target {
                    id: id.into(),
                    kind: self.kind,
                    lat,
                    lon,
                    heading: (kph > 0.0).then_some(heading),
                    speed_kph: (kph > 0.0).then_some(kph),
                    alt_m: (alt > 0.0).then_some(alt),
                    name: name.into(),
                    seen: if quiet { now.checked_sub(self.kind.stale_after() * 2).unwrap_or(now) } else { now },
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::merc::distance_m;

    #[test]
    fn the_simulator_moves_and_has_a_stale_one() {
        let t0 = Instant::now();
        let mut sim = Sim::new(Kind::Aircraft, (13.0, 80.0), t0);
        let a = sim.targets(t0);
        let b = sim.targets(t0 + Duration::from_secs(1));
        assert_eq!(a.len(), 3);
        let moved = distance_m((a[0].lat, a[0].lon), (b[0].lat, b[0].lon));
        assert!((moved - 600.0 / 3.6).abs() < 2.0, "600 km/h for a second: {moved}");
        assert!((distance_m((13.0, 80.0), (a[1].lat, a[1].lon)) - 2_500.0).abs() < 20.0);
        assert!(!a[0].stale(t0) && a[2].stale(t0) && !a[2].gone(t0));
        assert_eq!(a[0].label(), "6E 512 · 3,400 m");
        let nodes = Sim::new(Kind::Node, (13.0, 80.0), t0).targets(t0 + Duration::from_secs(60));
        assert_eq!((nodes[0].heading, nodes[0].label().as_str()), (None, "Base camp"));
    }

    #[test]
    fn a_shared_list_drops_what_is_gone() {
        let now = Instant::now();
        let t = |id: &str, ago: u64| Target { id: id.into(), kind: Kind::Vessel, lat: 0.0, lon: 0.0, heading: None, speed_kph: None, alt_m: None, name: String::new(), seen: now.checked_sub(Duration::from_secs(ago)).unwrap_or(now) };
        let mut shared: Shared = Arc::new(Mutex::new(vec![t("1", 10), t("2", 31 * 60)]));
        let got = shared.targets(now);
        assert_eq!(got.iter().map(|t| t.label()).collect::<Vec<_>>(), ["1"], "a vessel unheard for 30 min is gone");
        let n = node(0xa1b2c3d4, "Ridge Camp", 13.1, 80.2, 90, now);
        assert_eq!((n.id.as_str(), n.label().as_str(), n.age(now).as_secs(), n.stale(now)), ("!a1b2c3d4", "Ridge Camp", 90, false));
        assert!(node(1, "", 0.0, 0.0, u64::MAX, now).age(now) >= Kind::Node.stale_after(), "never said when: not fresh");
        assert_eq!((age_text(Duration::from_secs(12)), age_text(Duration::from_secs(400)), age_text(Duration::from_secs(9000))), ("12 s".into(), "6 min".into(), "2 h".into()));
    }
}
