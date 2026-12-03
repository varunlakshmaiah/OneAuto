// SPDX-License-Identifier: GPL-3.0-or-later
//! Turn-by-turn guidance: a pure state machine, no I/O, no threads, no clock (time arrives with each fix).
//!
//! API summary (for the UI and navd glue):
//! - `let mut nav = Navigator::new();`
//! - `nav.set_route(route, t)`: start or replace the route (also the answer to a reroute; progress restarts and the
//!   next fix is matched anywhere on it). `nav.clear()` goes back to Idle. `false` = the route was unusable.
//! - `nav.fix(&Fix) -> Output` per GNSS fix (about 1 Hz); `nav.tick(t) -> Output` when no fix came (call it every
//!   second or so: it dead-reckons along the route for `DEAD_RECKON_S`, then reports `Guidance::Lost`).
//! - `Output { guidance, prompts, reroute }`: `guidance` is the screen's state, `prompts` are events to speak (each
//!   maneuver stage, `Recalculating` and `Arrived` appear once per route), `reroute` is `Some(NeedReroute)` when
//!   the app should ask the router for a new route from `from` (rate limited: at once, then 5 s, doubling to 60 s).
//! - `Guidance`: `Idle` (no route, or no match yet) | `OnRoute(OnRoute)` | `OffRoute{since_s, distance_off_m}` (the
//!   fix that declares it) | `Rerouting` (a request was issued, no new route yet) | `Lost` (no fix for too long) | `Arrived`.
//! - `OnRoute`: `matched` (segment's start index, fraction, snapped LatLon), `distance_along_m`, `remaining_m`,
//!   `remaining_s` (route time scaled by observed vs. route speed, factor kept in 0.7..1.5, stable at a standstill),
//!   `next` and `then` (`Upcoming`: index into `route.maneuvers`, turn, street, `distance_to_m`, `stage`),
//!   `street` (entered at the last passed maneuver), `speed_limit_kmh` (`Option<u16>`, the posted limit from
//!   `Route::limits`, `None` when the map has none), `speeding` (over max(limit + 3 km/h, +5%), clears 2 km/h lower),
//!   `dead_reckoned` (the position is an estimate).
//! - `Stage`: `Far` (nothing said yet), `Prepare` (about 40 s ahead, 300 m to 1.2 km), `Now` (about 4 s, at least 40 m),
//!   `Passed` (the 10 m after the maneuver point). Same thresholds as `oneauto_speech::phrases::stage_for` (tested).
//! - Prompts: `Prompt::Maneuver{index, stage, distance_m, speed_mps}`: speak with
//!   `phrases::for_maneuver(lang, &route.maneuvers[index], distance_m, speed_mps, units)`; `Prompt::Recalculating` with
//!   `phrases::recalculating(lang)`; `Prompt::Arrived` with `lang.now(Turn::Arrive, None)`. The Arrive maneuver gets
//!   a Prepare prompt only; `Arrived` replaces its Now. The Depart maneuver is never announced.
//! - Several stops: `nav.set_stops(&[via.., destination])` (1 to 5); the caller routes each leg: first from the position
//!   to `nav.target()` then `set_route`. At an intermediate stop the output says `Guidance::AtStop{index, of}` and
//!   `Prompt::StopReached{index}` once (`phrases::stop_reached`); after `STOP_DWELL_S` or when the car drives off,
//!   `Output::reroute` asks for the next leg (`NeedReroute::target` = next stop; repeated every 5 s until `set_route`).
//!   Reroutes keep the remaining stops. `nav.skip_stop()` drops the next stop and issues the reroute to the following
//!   one. `nav.stops()` lists what is left. The arrival of the last stop is the normal `Arrived`.
//! - Speeding: `nav.set_speed_alert(true)` (config `[navigation] speed_alert`, default false) adds
//!   `Prompt::Speeding{limit_kmh}` (once per excursion; `phrases::speeding`). The `speeding` flag is always set.
//! - Fixes not later than the previous one, or worse than 100 m accuracy, count as "no fix". Heading is trusted only
//!   above 2 m/s. Units: metres, seconds, degrees, m/s.
//!
//! Limits: positions are projected flat around the route's first point (fine for routes of a few hundred km); one
//! route at a time; a route that doubles back within 30 m of itself is told apart by heading and by progress never
//! moving backwards (a genuine U-turn goes off-route and is rerouted).

use std::collections::HashSet;

use oneauto_navtypes::{LatLon, Route, Turn};

/// A fix with no better accuracy than this is not used.
pub const MAX_ACCURACY_M: f64 = 100.0;
/// Off-route: farther than max(this, 2 x accuracy) from the route ...
pub const OFF_ROUTE_MIN_M: f64 = 30.0;
/// ... for this long, or travelling against the route's direction for `OPPOSED_S`.
pub const OFF_ROUTE_S: f64 = 5.0;
pub const OPPOSED_S: f64 = 3.0;
/// Without a fix the position is carried along the route at the last speed for this long, then `Lost`.
pub const DEAD_RECKON_S: f64 = 30.0;
/// Arrived: within this of the end of the route (and in its last 100 m), or at its last point.
pub const ARRIVE_M: f64 = 30.0;
/// A maneuver counts as passed this far beyond its point.
pub const PASS_M: f64 = 10.0;
/// Most stops, the destination included.
pub const MAX_STOPS: usize = 5;
/// At an intermediate stop the next leg is requested after this long, or as soon as the car drives off.
pub const STOP_DWELL_S: f64 = 15.0;
const MOVE_ON_M: f64 = 30.0;
/// Speeding: over the limit by more than max(`SPEED_TOL_KMH`, 5%); it clears `SPEED_HYST_KMH` below that.
pub const SPEED_TOL_KMH: f64 = 3.0;
const SPEED_HYST_KMH: f64 = 2.0;
const BACK_M: f64 = 50.0;
const FIRST_BACKOFF_S: f64 = 5.0;
const MAX_BACKOFF_S: f64 = 60.0;
const R: f64 = 6_371_000.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fix {
    /// Seconds on any monotonic clock.
    pub t: f64,
    pub pos: LatLon,
    pub speed_mps: f64,
    /// Degrees, 0 = north, when the receiver has one.
    pub heading_deg: Option<f64>,
    pub accuracy_m: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Far,
    Prepare,
    Now,
    Passed,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Upcoming {
    /// Index into `route.maneuvers`.
    pub index: usize,
    pub turn: Turn,
    pub street: Option<String>,
    pub distance_to_m: f64,
    pub stage: Stage,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RouteMatch {
    /// The route point the matched segment starts at.
    pub index: usize,
    /// 0..=1 along that segment.
    pub fraction: f64,
    pub pos: LatLon,
}

#[derive(Clone, Debug, PartialEq)]
pub struct OnRoute {
    pub matched: RouteMatch,
    pub distance_along_m: f64,
    pub remaining_m: f64,
    pub remaining_s: f64,
    pub next: Option<Upcoming>,
    pub then: Option<Upcoming>,
    pub street: Option<String>,
    /// The posted limit of the road at the matched position (km/h), from `Route::limits`; `None` when unknown.
    pub speed_limit_kmh: Option<u16>,
    /// Over the limit by more than max(3 km/h, 5%); clears 2 km/h below that (no flapping). Never true without a limit.
    pub speeding: bool,
    pub dead_reckoned: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Guidance {
    Idle,
    OnRoute(OnRoute),
    OffRoute { since_s: f64, distance_off_m: f64 },
    Rerouting,
    Lost,
    /// An intermediate stop is reached: `index` (0-based) of `of` stops. Guidance continues with the next leg when
    /// the car moves on or after `STOP_DWELL_S` (a `reroute` request with `target` = the next stop).
    AtStop { index: usize, of: usize },
    Arrived,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Prompt {
    Maneuver { index: usize, stage: Stage, distance_m: f64, speed_mps: f64 },
    Recalculating,
    Arrived,
    /// An intermediate stop was reached: `phrases::stop_reached(lang)`.
    StopReached { index: usize },
    /// Over the limit, only emitted after `set_speed_alert(true)`, once per excursion: `phrases::speeding(lang, limit_kmh)`.
    Speeding { limit_kmh: u16 },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NeedReroute {
    pub from: LatLon,
    pub heading_deg: Option<f64>,
    /// Where the new route must go: the next stop (or the destination) when stops were set with `set_stops`; else `None`
    /// and the caller uses the destination it keeps itself. Also the request for the next leg at a stop.
    pub target: Option<LatLon>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Output {
    pub guidance: Guidance,
    pub prompts: Vec<Prompt>,
    pub reroute: Option<NeedReroute>,
}

/// The route with what matching needs, worked out once.
struct Rt {
    route: Route,
    xy: Vec<(f64, f64)>,
    /// Metres along the route at each point.
    cum: Vec<f64>,
    /// (index into route.maneuvers, metres along) of every maneuver on the route except Depart.
    mans: Vec<(usize, f64)>,
    lat0: f64,
    lon0: f64,
    kx: f64,
}

struct Cand {
    dist: f64,
    along: f64,
    /// Angle between the heading and the segment, when the heading is trusted.
    diff: Option<f64>,
}

fn ang_diff(a: f64, b: f64) -> f64 {
    ((a - b + 540.0).rem_euclid(360.0) - 180.0).abs()
}

fn valid(p: LatLon) -> bool {
    p.lat.is_finite() && p.lon.is_finite() && p.lat.abs() <= 90.0 && p.lon.abs() <= 180.0
}

impl Rt {
    fn new(route: Route) -> Option<Rt> {
        if route.points.len() < 2 || !route.points.iter().all(|p| valid(*p)) {
            return None;
        }
        let o = route.points[0];
        // shortcut: flat projection around the first point, upgrade if routes of 1000 km matter.
        let kx = R * o.lat.to_radians().cos().max(0.01);
        let xy = route.points.iter().map(|p| ((p.lon - o.lon).to_radians() * kx, (p.lat - o.lat).to_radians() * R)).collect();
        let mut cum = vec![0.0];
        for w in route.points.windows(2) {
            cum.push(cum.last().unwrap() + w[0].distance_m(w[1]));
        }
        let mans = route.maneuvers.iter().enumerate().filter(|(_, m)| m.turn != Turn::Depart && m.at < route.points.len()).map(|(i, m)| (i, cum[m.at])).collect();
        Some(Rt { route, xy, cum, mans, lat0: o.lat, lon0: o.lon, kx })
    }

    fn total(&self) -> f64 {
        *self.cum.last().unwrap()
    }

    fn project(&self, p: LatLon) -> (f64, f64) {
        ((p.lon - self.lon0).to_radians() * self.kx, (p.lat - self.lat0).to_radians() * R)
    }

    /// The point `along` metres down the route.
    fn locate(&self, along: f64) -> RouteMatch {
        let a = along.clamp(0.0, self.total());
        let i = self.cum.partition_point(|&c| c <= a).saturating_sub(1).min(self.cum.len() - 2);
        let len = self.cum[i + 1] - self.cum[i];
        let fraction = if len > 0.0 { ((a - self.cum[i]) / len).clamp(0.0, 1.0) } else { 0.0 };
        let (p, q) = (self.route.points[i], self.route.points[i + 1]);
        RouteMatch { index: i, fraction, pos: LatLon::new(p.lat + (q.lat - p.lat) * fraction, p.lon + (q.lon - p.lon) * fraction) }
    }

    /// Every segment touching [lo, hi] metres along, projected on by the fix; `heading` (when trusted) gives each its angle off.
    fn search(&self, lo: f64, hi: f64, p: LatLon, heading: Option<f64>) -> Vec<Cand> {
        let (px, py) = self.project(p);
        let first = self.cum.partition_point(|&c| c < lo).saturating_sub(1);
        let mut out = Vec::new();
        for i in first..self.xy.len() - 1 {
            if self.cum[i] > hi {
                break;
            }
            let (a, b) = (self.xy[i], self.xy[i + 1]);
            let (dx, dy) = (b.0 - a.0, b.1 - a.1);
            let l2 = dx * dx + dy * dy;
            let frac = if l2 > 1e-9 { (((px - a.0) * dx + (py - a.1) * dy) / l2).clamp(0.0, 1.0) } else { 0.0 };
            let dist = (px - (a.0 + dx * frac)).hypot(py - (a.1 + dy * frac));
            let along = self.cum[i] + frac * (self.cum[i + 1] - self.cum[i]);
            let diff = heading.filter(|_| l2 > 1e-9).map(|h| ang_diff(h, dx.atan2(dy).to_degrees()));
            out.push(Cand { dist, along, diff });
        }
        out
    }
}

pub struct Navigator {
    rt: Option<Rt>,
    progress: f64,
    locked: bool,
    last: Option<Fix>,
    /// Since when the fixes do not match the route.
    bad: Option<f64>,
    /// Declared off-route: since when, and how far.
    off: Option<(f64, f64)>,
    outstanding: bool,
    arrived: bool,
    /// (maneuver index, is the Now stage) already spoken.
    fired: HashSet<(usize, bool)>,
    recalc_said: bool,
    ema_speed: Option<f64>,
    next_req_t: f64,
    backoff: f64,
    route_t: f64,
    /// Remaining stops, the front one is where the current leg ends, the last is the destination.
    stops: Vec<LatLon>,
    stops_total: usize,
    at_stop: Option<AtStop>,
    force_reroute: bool,
    speeding: bool,
    speed_alert: bool,
}

struct AtStop {
    since: f64,
    pos: LatLon,
    index: usize,
    next_req: f64,
}

impl Default for Navigator {
    fn default() -> Self {
        Navigator::new()
    }
}

impl Navigator {
    pub fn new() -> Navigator {
        Navigator {
            rt: None,
            progress: 0.0,
            locked: false,
            last: None,
            bad: None,
            off: None,
            outstanding: false,
            arrived: false,
            fired: HashSet::new(),
            recalc_said: false,
            ema_speed: None,
            next_req_t: f64::NEG_INFINITY,
            backoff: FIRST_BACKOFF_S,
            route_t: f64::NEG_INFINITY,
            stops: Vec::new(),
            stops_total: 0,
            at_stop: None,
            force_reroute: false,
            speeding: false,
            speed_alert: false,
        }
    }

    pub fn clear(&mut self) {
        self.rt = None;
        self.stops.clear();
        self.stops_total = 0;
        self.reset();
    }

    /// Voice alert when over the limit (`Prompt::Speeding`); off by default. Config key `[navigation] speed_alert`.
    pub fn set_speed_alert(&mut self, on: bool) {
        self.speed_alert = on;
    }

    /// The stops still ahead, in order, the last being the destination, as `set_stops` took them (the reached ones gone).
    pub fn stops(&self) -> &[LatLon] {
        &self.stops
    }

    /// Where the current leg ends: the next stop. The caller routes to it (`NeedReroute::target` says the same).
    pub fn target(&self) -> Option<LatLon> {
        self.stops.first().copied()
    }

    /// Sets the stops in order, the last one the destination (1 to `MAX_STOPS`, all valid points; else false and
    /// nothing changes). The caller routes the first leg (current position to `target()`) and passes it to
    /// `set_route`; later legs and reroutes come as `Output::reroute` with `target` set. Replaces earlier stops.
    pub fn set_stops(&mut self, stops: &[LatLon]) -> bool {
        if stops.is_empty() || stops.len() > MAX_STOPS || !stops.iter().all(|p| valid(*p)) {
            return false;
        }
        self.stops = stops.to_vec();
        self.stops_total = stops.len();
        self.at_stop = None;
        true
    }

    /// Drops the next stop (not the destination) and asks for a route to the one after it. False: only the
    /// destination is left.
    pub fn skip_stop(&mut self) -> bool {
        if self.stops.len() < 2 {
            return false;
        }
        self.stops.remove(0);
        self.force_reroute = self.at_stop.is_none();
        true
    }

    fn reset(&mut self) {
        self.progress = 0.0;
        self.locked = false;
        self.bad = None;
        self.off = None;
        self.outstanding = false;
        self.arrived = false;
        self.at_stop = None;
        self.speeding = false;
        self.fired.clear();
        self.recalc_said = false;
    }

    /// Starts guiding along `route` (a first route or the answer to a reroute). False: unusable, state is Idle.
    pub fn set_route(&mut self, route: Route, t: f64) -> bool {
        self.rt = Rt::new(route);
        self.reset();
        // A reroute soon after the last one keeps its backoff, so a bad router cannot be hammered.
        if t - self.route_t >= 30.0 {
            self.backoff = FIRST_BACKOFF_S;
            self.next_req_t = f64::NEG_INFINITY;
        }
        self.route_t = t;
        self.ema_speed = None;
        self.rt.is_some()
    }

    /// No fix this time (`t` is now): the position is carried on along the route for `DEAD_RECKON_S`, then `Lost`.
    pub fn tick(&mut self, t: f64) -> Output {
        let mut o = self.tick_inner(t);
        self.post(&mut o);
        o
    }

    /// One GNSS fix.
    pub fn fix(&mut self, f: &Fix) -> Output {
        let mut o = self.fix_inner(f);
        self.post(&mut o);
        o
    }

    /// Speed limit and speeding of the position just reported, and a pending skip-stop reroute.
    fn post(&mut self, out: &mut Output) {
        if let (true, Some(l)) = (self.force_reroute, self.last) {
            self.force_reroute = false;
            self.outstanding = true;
            out.guidance = Guidance::Rerouting;
            out.reroute = Some(NeedReroute { from: l.pos, heading_deg: l.heading_deg.filter(|_| l.speed_mps >= 2.0), target: self.target() });
        }
        let (Some(l), Some(rt)) = (self.last, &self.rt) else { return };
        let Guidance::OnRoute(r) = &mut out.guidance else {
            self.speeding = false;
            return;
        };
        let limit = rt.route.limit_at(r.matched.index);
        r.speed_limit_kmh = limit;
        let kmh = l.speed_mps.max(0.0) * 3.6;
        let was = self.speeding;
        self.speeding = limit.is_some_and(|lim| {
            let thr = lim as f64 + SPEED_TOL_KMH.max(lim as f64 * 0.05);
            kmh > thr || (was && kmh > thr - SPEED_HYST_KMH)
        });
        r.speeding = self.speeding;
        if let (true, false, true, Some(limit_kmh)) = (self.speeding, was, self.speed_alert, limit) {
            out.prompts.push(Prompt::Speeding { limit_kmh });
        }
    }

    /// At an intermediate stop: wait, then ask for the next leg.
    fn stop_step(&mut self, t: f64, f: Option<&Fix>) -> Output {
        let mut out = Output { guidance: Guidance::Idle, prompts: vec![], reroute: None };
        let (Some(s), Some(next)) = (&mut self.at_stop, self.stops.first().copied()) else { return out };
        out.guidance = Guidance::AtStop { index: s.index, of: self.stops_total };
        let moved = f.is_some_and(|f| f.speed_mps >= 3.0 && f.pos.distance_m(s.pos) >= MOVE_ON_M);
        if (moved || t - s.since >= STOP_DWELL_S) && t >= s.next_req {
            s.next_req = t + FIRST_BACKOFF_S;
            let from = f.map_or(s.pos, |f| f.pos);
            out.reroute = Some(NeedReroute { from, heading_deg: f.and_then(|f| f.heading_deg.filter(|_| f.speed_mps >= 2.0)), target: Some(next) });
        }
        out
    }

    fn tick_inner(&mut self, t: f64) -> Output {
        if self.at_stop.is_some() {
            return self.stop_step(t, None);
        }
        let mut out = Output { guidance: Guidance::Idle, prompts: vec![], reroute: None };
        let (Some(rt), Some(last)) = (&self.rt, self.last) else { return out };
        if self.arrived {
            out.guidance = Guidance::Arrived;
        } else if let Some((since, d)) = self.off {
            out.guidance = self.off_view(since, d);
        } else if self.locked {
            let dt = (t - last.t).max(0.0);
            if dt > DEAD_RECKON_S {
                out.guidance = Guidance::Lost;
            } else {
                let dr = dt > 2.0;
                let along = if dr { (self.progress + last.speed_mps.max(0.0) * dt).min(rt.total()) } else { self.progress };
                out.guidance = Guidance::OnRoute(Self::view(rt, &mut self.fired, &mut out.prompts, along, last.speed_mps.max(0.0), self.ema_speed, dr));
            }
        }
        out
    }

    fn fix_inner(&mut self, f: &Fix) -> Output {
        if self.at_stop.is_some() && self.last.is_none_or(|l| f.t > l.t) {
            self.last = Some(*f);
            return self.stop_step(f.t, Some(f));
        }
        if self.rt.is_none() || self.arrived || self.last.is_some_and(|l| f.t <= l.t) || f.accuracy_m.is_nan() || f.accuracy_m > MAX_ACCURACY_M || !valid(f.pos) {
            return self.tick_inner(f.t);
        }
        let rt = self.rt.as_ref().unwrap();
        let mut out = Output { guidance: Guidance::Idle, prompts: vec![], reroute: None };
        let dt = self.last.map_or(0.0, |l| f.t - l.t);
        let v = f.speed_mps.max(0.0);
        let last_v = self.last.map_or(v, |l| l.speed_mps.max(0.0));
        self.last = Some(*f);
        if v >= 2.0 {
            let rs = if rt.route.time_s > 0.0 { rt.route.length_m / rt.route.time_s } else { v };
            let e = self.ema_speed.get_or_insert(rs);
            *e += (1.0 - (-dt.min(10.0) / 60.0).exp()) * (v - *e);
        }
        let heading = f.heading_deg.filter(|h| h.is_finite() && v >= 2.0);
        let t_off = OFF_ROUTE_MIN_M.max(2.0 * f.accuracy_m);
        let hi = if self.locked && self.off.is_none() { self.progress + 150.0 + v.max(last_v) * (dt + 5.0) * 1.5 } else { f64::INFINITY };
        let cands = rt.search(self.progress - BACK_M, hi, f.pos, heading);
        let progress = self.progress;
        let cost = |c: &&Cand| c.dist + c.diff.unwrap_or(0.0) / 9.0 + (c.along - progress).abs() * 0.01;
        let best = cands.iter().filter(|c| c.diff.is_none_or(|d| d <= 90.0)).min_by(|a, b| cost(a).total_cmp(&cost(b)));
        // Back on the route after a detour wants a tighter fit than staying on it.
        let limit = if self.off.is_some() { 20.0_f64.max(1.5 * f.accuracy_m) } else { t_off };
        if let Some(c) = best.filter(|c| c.dist <= limit) {
            self.progress = self.progress.max(c.along);
            self.locked = true;
            self.bad = None;
            self.off = None;
            self.outstanding = false;
        } else {
            let opposed = cands.iter().any(|c| c.dist <= t_off && c.diff.is_some_and(|d| d > 90.0));
            let since = *self.bad.get_or_insert(f.t);
            let d = cands.iter().map(|c| c.dist).fold(f64::INFINITY, f64::min);
            let d = if d.is_finite() { d } else { t_off };
            if self.off.is_none() && f.t - since >= if opposed { OPPOSED_S } else { OFF_ROUTE_S } {
                self.off = Some((since, d));
                if !self.recalc_said {
                    self.recalc_said = true;
                    out.prompts.push(Prompt::Recalculating);
                }
                out.guidance = self.off_view(since, d); // OffRoute: the request below is its first
                self.request(f, &mut out);
                return out;
            }
            if let Some((since, _)) = self.off {
                self.off = Some((since, d));
                out.guidance = self.off_view(since, d);
                self.request(f, &mut out);
                return out;
            }
            if !self.locked {
                return out; // not on the route yet, and not for long enough to say it is off it
            }
        }
        let remaining = rt.total() - self.progress;
        if remaining <= 5.0 || (remaining <= 100.0 && f.pos.distance_m(*rt.route.points.last().unwrap()) <= ARRIVE_M) {
            if self.stops.len() > 1 {
                let index = self.stops_total - self.stops.len();
                let pos = rt.route.points.last().copied().unwrap_or(f.pos);
                self.stops.remove(0);
                self.at_stop = Some(AtStop { since: f.t, pos, index, next_req: f.t });
                out.prompts.push(Prompt::StopReached { index });
                out.guidance = Guidance::AtStop { index, of: self.stops_total };
                return out;
            }
            self.arrived = true;
            out.guidance = Guidance::Arrived;
            out.prompts.push(Prompt::Arrived);
            return out;
        }
        out.guidance = Guidance::OnRoute(Self::view(rt, &mut self.fired, &mut out.prompts, self.progress, v, self.ema_speed, false));
        out
    }

    fn off_view(&self, since: f64, d: f64) -> Guidance {
        if self.outstanding { Guidance::Rerouting } else { Guidance::OffRoute { since_s: since, distance_off_m: d } }
    }

    /// A reroute request when due: at once, then 5 s, 10 s, 20 s ... up to 60 s apart.
    fn request(&mut self, f: &Fix, out: &mut Output) {
        if f.t >= self.next_req_t {
            out.reroute = Some(NeedReroute { from: f.pos, heading_deg: f.heading_deg.filter(|_| f.speed_mps >= 2.0), target: self.target() });
            self.next_req_t = f.t + self.backoff;
            self.backoff = (self.backoff * 2.0).min(MAX_BACKOFF_S);
            self.outstanding = true;
        }
    }

    fn view(rt: &Rt, fired: &mut HashSet<(usize, bool)>, prompts: &mut Vec<Prompt>, along: f64, v: f64, ema: Option<f64>, dr: bool) -> OnRoute {
        let remaining_m = (rt.total() - along).max(0.0);
        let rs = if rt.route.time_s > 0.0 { rt.route.length_m / rt.route.time_s } else { 0.0 };
        let factor = match ema {
            Some(e) if rs > 0.0 && e > 0.1 => (rs / e).clamp(0.7, 1.5),
            _ => 1.0,
        };
        let remaining_s = if rt.total() > 0.0 { rt.route.time_s * remaining_m / rt.total() * factor } else { 0.0 };
        let up = |k: usize| {
            let (index, at) = rt.mans[k];
            let m = &rt.route.maneuvers[index];
            let to = at - along;
            let (now_d, prep_d) = ((4.0 * v).max(40.0), (40.0 * v).clamp(300.0, 1200.0)); // as oneauto_speech::phrases::stage_for
            let stage = if to < 0.0 {
                Stage::Passed
            } else if to <= now_d {
                Stage::Now
            } else if to <= prep_d {
                Stage::Prepare
            } else {
                Stage::Far
            };
            Upcoming { index, turn: m.turn, street: m.street.clone(), distance_to_m: to.max(0.0), stage }
        };
        let k = rt.mans.iter().position(|&(_, at)| at + PASS_M >= along);
        let next = k.map(up);
        let then = k.filter(|k| k + 1 < rt.mans.len()).map(|k| up(k + 1));
        if let Some(n) = next.as_ref().filter(|n| matches!(n.stage, Stage::Prepare | Stage::Now)) {
            let now = n.stage == Stage::Now;
            if !fired.contains(&(n.index, now)) && !(now && n.turn == Turn::Arrive) {
                fired.insert((n.index, false));
                fired.insert((n.index, now));
                prompts.push(Prompt::Maneuver { index: n.index, stage: n.stage, distance_m: n.distance_to_m, speed_mps: v });
            }
        }
        let street = rt.mans.iter().rev().find(|&&(_, at)| at <= along).map(|&(i, _)| i).or_else(|| rt.route.maneuvers.iter().position(|m| m.turn == Turn::Depart)).and_then(|i| rt.route.maneuvers[i].street.clone());
        OnRoute { matched: rt.locate(along), distance_along_m: along, remaining_m, remaining_s, next, then, street, speed_limit_kmh: None, speeding: false, dead_reckoned: dr }
    }
}
