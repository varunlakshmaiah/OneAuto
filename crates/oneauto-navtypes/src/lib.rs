// SPDX-License-Identifier: GPL-3.0-or-later
//! The types the offline map's parts share (docs/design/offline-maps.md): positions, boxes, routes and manoeuvres.
//! Plain data, no logic beyond the distance helpers, no dependencies.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LatLon {
    pub lat: f64,
    pub lon: f64,
}

impl LatLon {
    pub const fn new(lat: f64, lon: f64) -> Self {
        LatLon { lat, lon }
    }

    /// Great-circle distance in metres (haversine).
    pub fn distance_m(self, o: LatLon) -> f64 {
        let (p1, p2) = (self.lat.to_radians(), o.lat.to_radians());
        let (dp, dl) = ((o.lat - self.lat).to_radians(), (o.lon - self.lon).to_radians());
        let a = (dp / 2.0).sin().powi(2) + p1.cos() * p2.cos() * (dl / 2.0).sin().powi(2);
        6_371_000.0 * 2.0 * a.sqrt().asin()
    }

    /// Initial bearing to `o` in degrees, 0 = north, clockwise, in [0, 360).
    pub fn bearing_to(self, o: LatLon) -> f64 {
        let (p1, p2) = (self.lat.to_radians(), o.lat.to_radians());
        let dl = (o.lon - self.lon).to_radians();
        let y = dl.sin() * p2.cos();
        let x = p1.cos() * p2.sin() - p1.sin() * p2.cos() * dl.cos();
        (y.atan2(x).to_degrees() + 360.0) % 360.0
    }
}

/// A box in degrees: west, south, east, north.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bbox {
    pub west: f64,
    pub south: f64,
    pub east: f64,
    pub north: f64,
}

impl Bbox {
    pub fn contains(&self, p: LatLon) -> bool {
        p.lat >= self.south && p.lat <= self.north && p.lon >= self.west && p.lon <= self.east
    }

    /// The box both share, if it has an area (boxes that only touch share none).
    pub fn overlap(&self, o: &Bbox) -> Option<Bbox> {
        let b = Bbox { west: self.west.max(o.west), south: self.south.max(o.south), east: self.east.min(o.east), north: self.north.min(o.north) };
        (b.west < b.east && b.south < b.north).then_some(b)
    }
}

/// What to do at a point of the route.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Turn {
    Depart,
    Straight,
    SlightLeft,
    Left,
    SharpLeft,
    SlightRight,
    Right,
    SharpRight,
    UTurn,
    /// Take the n-th exit (1-based) of a roundabout.
    Roundabout(u8),
    Merge,
    Arrive,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Maneuver {
    pub turn: Turn,
    /// Index into [`Route::points`] where it happens.
    pub at: usize,
    /// Metres from this manoeuvre to the next (or to the end for the last).
    pub distance_m: f64,
    /// The street entered, when it has a name.
    pub street: Option<String>,
}

/// The posted speed limit from route point `at` on, until the next span; `None` where none is posted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LimitSpan {
    pub at: usize,
    pub kmh: Option<u16>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Route {
    pub points: Vec<LatLon>,
    pub length_m: f64,
    pub time_s: f64,
    pub maneuvers: Vec<Maneuver>,
    /// Posted limits along the route, sorted by `at`, consecutive spans differ; empty when the map has none.
    pub limits: Vec<LimitSpan>,
}

impl Route {
    /// The posted limit at route point `idx`.
    pub fn limit_at(&self, idx: usize) -> Option<u16> {
        self.limits.iter().rev().find(|s| s.at <= idx).and_then(|s| s.kmh)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RouteError {
    /// A pack covering both ends was not found or the graph is damaged (the reason).
    NoGraph(String),
    /// No road within reach of the start or end.
    NoRoadNear,
    /// No connected route between them.
    NoRoute,
    /// The ends lie in different map packs and no road crosses from one to the other (the packs do not overlap, or the
    /// road is in only one of them).
    PacksDoNotConnect,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distance_and_bearing() {
        let a = LatLon::new(12.9716, 77.5946);
        let b = LatLon::new(13.0827, 80.2707);
        let d = a.distance_m(b);
        assert!((d - 290_000.0).abs() < 5_000.0, "{d}");
        assert!((a.bearing_to(LatLon::new(13.9716, 77.5946)) - 0.0).abs() < 0.01);
        assert!((a.bearing_to(LatLon::new(12.9716, 78.5946)) - 90.0).abs() < 1.0);
    }
}
