// SPDX-License-Identifier: GPL-3.0-or-later
//! Offline navigation, the app's side (tier 3: nothing here starts a thread or a helper until the Search page is
//! opened or a route is asked for): the Search page's model, the route preview, and the running guidance. A state
//! machine with no Slint in it, so the whole flow (search, route, start, simulated fixes, reroute, arrival) is tested
//! headless; `Ui` shows its state (`Ui::nav_sync`) and feeds it the position (`Ui::set_map_fix`).
//!
//! ```text
//! Idle --choose--> Planning --route--> Preview --start--> Guiding --arrived--> Arrived --done--> Idle
//!                     |                   |                  |  ^
//!                     +--error--> Preview +--cancel--> Idle  +--+ off route: a new route from the fix, with backoff
//! ```
//! The route comes from the helper (`Nav::route`) from the last fix. `oneauto_guidance::Navigator` is fed the fixes and
//! says what to show and what to speak. The banner everywhere (Home's turn card in every core, the Map page's banner,
//! the strip over the status bar on other pages) is the same `NavView` Android Auto's guidance fills (`Live.nav-*`), so
//! each core lays out one set of data in its own language. Android Auto's own guidance (its `NavView` active) outranks
//! this one: nothing of ours is shown or spoken while the phone guides, and ours resumes after.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

pub use oneauto_guidance::MAX_STOPS;
use oneauto_guidance::{Fix as GFix, Guidance, Navigator, OnRoute, Output, Prompt, Upcoming};
use oneauto_maps::merc;
use oneauto_maps::places::{self, Place};

use super::app::ButtonId;
use super::map::Fix;
use super::shell::{NavView, duration_text, maneuver_words, small};
use crate::nav::{ErrKind, Hit, LatLon, Maneuver, Nav, NavError, Pending, Route, Turn};
use crate::units::Units;

/// The category chips: their label and the search they run (a category word the place index knows).
pub const CHIPS: [(&str, &str); 6] = [("Fuel", "fuel"), ("Charging", "charging"), ("Parking", "parking"), ("Food", "food"), ("Hospital", "hospital"), ("ATM", "atm")];
/// Results asked of the helper for a search (it takes 1 to 50).
const RESULTS: usize = 20;
/// Places remembered under "Recent".
const RECENT: usize = 8;
const RECENT_FILE: &str = "recent.txt";
/// A destination this near a recent one is the same place.
const SAME_M: f64 = 30.0;
/// Fixes reach the navigator at most this often (the receiver gives about one a second).
const FEED_EVERY: f64 = 0.5;
/// The demo drive's speed along the route, metres a second.
const SIM_MPS: f64 = 20.0;

/// Where the user is going.
#[derive(Clone, Debug, PartialEq)]
pub struct Dest {
    pub name: String,
    pub pos: LatLon,
}

/// Why a route (or a search) could not be made, in terms a driver acts on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    /// No position fix yet: nothing to route from.
    NoFix,
    /// No installed map covers the start or the destination.
    NoPack,
    /// A map covers it but has no road data.
    NoRoads,
    NoRoadNear,
    NoRoute,
    /// Packs cover both ends but no road joins them.
    NoConnect,
    /// The helper did not answer (busy, starting, or stopped).
    Busy,
    Damaged,
    Other(String),
}

impl Problem {
    pub fn from_err(e: &NavError) -> Problem {
        match e.kind {
            ErrKind::NoPack => Problem::NoPack,
            ErrKind::NoRouteFile => Problem::NoRoads,
            ErrKind::NoRoadNear => Problem::NoRoadNear,
            ErrKind::NoRoute if e.msg.contains("packs do not connect here") => Problem::NoConnect,
            ErrKind::NoRoute => Problem::NoRoute,
            ErrKind::Unavailable => Problem::Busy,
            ErrKind::Damaged => Problem::Damaged,
            _ => Problem::Other(e.msg.clone()),
        }
    }

    pub fn text(&self) -> String {
        match self {
            Problem::NoFix => "No position yet. Wait for the GPS fix, then try again.".into(),
            Problem::NoPack => "No installed map covers this area. Copy a map pack for it to the unit (Settings > Maps).".into(),
            Problem::NoRoads => "The map for this area has no road data, so it can't plan a route. Install a pack made with roads.".into(),
            Problem::NoRoadNear => "No road near the start or the destination. Move onto a road, or pick a place nearer one.".into(),
            Problem::NoRoute => "No route between here and the destination on the installed maps.".into(),
            Problem::NoConnect => "The map packs do not connect here. Install a pack that covers the whole way, or packs that overlap (Settings > Maps).".into(),
            Problem::Busy => "The route helper is busy or not answering. Try again in a moment.".into(),
            Problem::Damaged => "A map file can't be read. Check the packs in Settings > Maps.".into(),
            Problem::Other(m) => m.clone(),
        }
    }

    /// Whether Settings > Maps is where to look.
    pub fn maps_link(&self) -> bool {
        matches!(self, Problem::NoPack | Problem::NoRoads | Problem::Damaged | Problem::NoRoadNear | Problem::NoRoute | Problem::NoConnect)
    }
}

/// What a failed search says.
pub fn search_note(e: &NavError) -> String {
    match e.kind {
        ErrKind::NoSearchFiles => "The installed maps have no place index, so names can't be searched. Type coordinates, or install a map with search (Settings > Maps).".into(),
        ErrKind::NoPack => "No map is installed. Copy a map pack to the unit (Settings > Maps).".into(),
        ErrKind::Unavailable => "The map helper is busy or not answering. Try again in a moment.".into(),
        ErrKind::Damaged => "A map file can't be read. Check the packs in Settings > Maps.".into(),
        _ => e.msg.clone(),
    }
}

/// A place index's kind as a word.
pub fn kind_label(kind: &str) -> String {
    match kind {
        "atm" => "ATM".into(),
        "coordinate" => "Coordinates".into(),
        "worship" => "Place of worship".into(),
        k => {
            let s = k.replace('_', " ");
            let mut c = s.chars();
            c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
        }
    }
}

/// "1.2 km NE" from `here` to a point, in the user's units.
fn from_here(here: Option<(f64, f64)>, pos: LatLon, u: Units) -> String {
    let Some(h) = here else { return String::new() };
    let p = (pos.lat, pos.lon);
    format!("{} {}", u.fmt_metres(merc::distance_m(h, p)), merc::compass(merc::bearing(h, p)))
}

/// One line of the Search page.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub text: String,
    pub note: String,
    pub dest: Dest,
}

/// The Search page's model: the query, what the helper answered, the saved places and the recent ones.
#[derive(Default)]
pub struct Search {
    pub query: String,
    asking: Option<Pending<Vec<Hit>>>,
    hits: Vec<Hit>,
    note: Option<String>,
    saved: Vec<Place>,
    recent: Vec<Place>,
    dir: Option<PathBuf>,
}

impl Search {
    /// The page opened: an empty query, the saved places given, the recent ones read.
    pub fn open(&mut self, saved: Vec<Place>, dir: PathBuf) {
        self.recent = places::load_places(&dir.join(RECENT_FILE));
        (self.query, self.hits, self.note, self.asking, self.saved, self.dir) = (String::new(), Vec::new(), None, None, saved, Some(dir));
    }

    /// The rows on screen: saved places and recent ones while nothing is typed, else the helper's hits; each with the
    /// distance and bearing from `here` in the user's units.
    pub fn rows(&self, here: Option<(f64, f64)>, u: Units) -> Vec<Row> {
        let dist = |p: LatLon| from_here(here, p, u);
        // The distance first: a long line is cut at its end.
        let join = |what: &str, d: String| if d.is_empty() { what.to_string() } else { format!("{d} · {what}") };
        if self.query.trim().is_empty() {
            let place = |p: &Place, what: &str| {
                let pos = LatLon::new(p.lat, p.lon);
                Row { text: p.name.clone(), note: join(what, dist(pos)), dest: Dest { name: p.name.clone(), pos } }
            };
            let home = self.saved.iter().filter(|p| p.home).map(|p| place(p, "Home"));
            let rest = self.saved.iter().filter(|p| !p.home).map(|p| place(p, "Saved"));
            let recent = self.recent.iter().map(|p| place(p, "Recent"));
            return home.chain(rest).chain(recent).collect();
        }
        self.hits
            .iter()
            .map(|h| {
                let what = [Some(kind_label(&h.kind)), h.detail.clone().filter(|d| !d.is_empty())].into_iter().flatten().collect::<Vec<_>>().join(" · ");
                Row { text: h.name.clone(), note: join(&what, dist(h.pos)), dest: Dest { name: h.name.clone(), pos: h.pos } }
            })
            .collect()
    }

    /// The text for an empty list.
    pub fn empty(&self) -> String {
        match (&self.note, self.query.trim().is_empty(), self.asking.is_some()) {
            (Some(n), _, _) => n.clone(),
            (_, _, true) => "Searching...".into(),
            (_, true, _) => "No saved or recent places yet. Type a place, or pick a category.".into(),
            _ => "No place matches. Try another spelling, or type coordinates.".into(),
        }
    }

    /// Whether chip `i` is the search shown.
    pub fn chip_on(&self, i: usize) -> bool {
        self.query.trim().eq_ignore_ascii_case(CHIPS[i].1)
    }

    fn remember(&mut self, d: &Dest) {
        let name: String = d.name.chars().filter(|c| !c.is_control()).take(places::NAME).collect();
        let near = |p: &Place| p.name == name || merc::distance_m((p.lat, p.lon), (d.pos.lat, d.pos.lon)) < SAME_M;
        self.recent.retain(|p| !near(p));
        self.recent.insert(0, Place { name, lat: d.pos.lat, lon: d.pos.lon, home: false });
        self.recent.truncate(RECENT);
        if let Some(dir) = &self.dir {
            let _ = places::save_places(&dir.join(RECENT_FILE), &self.recent);
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Idle,
    /// The route is asked for.
    Planning,
    /// The route is shown, or why there is none.
    Preview,
    Guiding,
    Arrived,
}

/// What speaks: the app's `Voice`, or a recorder in tests.
pub trait Speak: Send + Sync {
    fn maneuver(&self, m: &Maneuver, to_m: f64, speed_mps: f64);
    fn recalculating(&self);
    fn arrived(&self);
    fn cancel(&self);
    fn stop_reached(&self) {}
    fn speeding(&self, _limit_kmh: u16) {}
    fn apply(&self, _: &crate::settings::Settings) {}
}

impl Speak for crate::speech::Voice {
    fn maneuver(&self, m: &Maneuver, to_m: f64, speed_mps: f64) {
        let _ = crate::speech::Voice::maneuver(self, m, to_m, speed_mps);
    }
    fn recalculating(&self) {
        let _ = crate::speech::Voice::recalculating(self);
    }
    fn arrived(&self) {
        let _ = crate::speech::Voice::arrived(self);
    }
    fn cancel(&self) {
        crate::speech::Voice::cancel(self);
    }
    fn stop_reached(&self) {
        let _ = crate::speech::Voice::stop_reached(self);
    }
    fn speeding(&self, limit_kmh: u16) {
        let _ = crate::speech::Voice::speeding(self, limit_kmh);
    }
    fn apply(&self, s: &crate::settings::Settings) {
        crate::speech::Voice::apply(self, s);
    }
}

/// What the Map page draws of the route: its line, the destination, and the next manoeuvre's point.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Overlay {
    pub route: Vec<(f64, f64)>,
    pub dest: Option<(f64, f64, String)>,
    pub next: Option<(f64, f64)>,
}

/// The route preview's card.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Card {
    pub title: String,
    pub summary: String,
    pub problem: String,
    /// The problem is one Settings > Maps may fix.
    pub link: bool,
    pub can_start: bool,
    /// Add stop is offered: the route is there and there are fewer than five stops.
    pub can_add: bool,
    /// The stops in order, the last the destination (empty with one: the title is it).
    pub stops: Vec<String>,
}

pub struct Guide {
    nav: Nav,
    pub search: Search,
    phase: Phase,
    /// The stops in order, the last the destination.
    stops: Vec<Dest>,
    /// The preview's legs (position to the first stop, then stop to stop); `route` is the first, which guidance follows.
    legs: Vec<Route>,
    /// The next chosen place is a stop to add, not a new destination.
    adding: bool,
    speed_alert: bool,
    route: Option<Route>,
    problem: Option<Problem>,
    asking: Option<Pending<Route>>,
    reroute: Option<Pending<Route>>,
    navigator: Navigator,
    out: Option<Output>,
    speaker: Option<Arc<dyn Speak>>,
    /// Android Auto guides, or a call is up: nothing is said.
    pub quiet: bool,
    fix: Option<Fix>,
    sim: Option<(f64, Instant)>,
    fed: f64,
    base: Instant,
    rev: u64,
}

impl Default for Guide {
    fn default() -> Guide {
        Guide::with(crate::nav::real())
    }
}

impl Guide {
    pub fn with(nav: Nav) -> Guide {
        Guide {
            nav,
            search: Search::default(),
            phase: Phase::Idle,
            stops: Vec::new(),
            legs: Vec::new(),
            adding: false,
            speed_alert: false,
            route: None,
            problem: None,
            asking: None,
            reroute: None,
            navigator: Navigator::new(),
            out: None,
            speaker: None,
            quiet: false,
            fix: None,
            sim: None,
            fed: f64::NEG_INFINITY,
            base: Instant::now(),
            rev: 0,
        }
    }

    pub fn set_nav(&mut self, nav: Nav) {
        let (speaker, alert) = (self.speaker.take(), self.speed_alert);
        *self = Guide { speaker, ..Guide::with(nav) };
        self.set_speed_alert(alert);
    }

    pub fn set_speaker(&mut self, s: Arc<dyn Speak>) {
        self.speaker = Some(s);
    }

    /// The settings changed: the voice on or off, its level.
    pub fn apply(&self, s: &crate::settings::Settings) {
        if let Some(sp) = &self.speaker {
            sp.apply(s);
        }
    }

    /// The last position, as the search and the preview measure from.
    pub fn here(&self) -> Option<(f64, f64)> {
        self.fix.map(|f| (f.lat, f.lon))
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    pub fn dest(&self) -> Option<&Dest> {
        self.stops.last()
    }

    /// The stops in order, the last the destination.
    pub fn stops(&self) -> &[Dest] {
        &self.stops
    }

    pub fn adding(&self) -> bool {
        self.adding
    }

    /// The speed alert setting (`[navigation] speed_alert`): said once per excursion over the limit.
    pub fn set_speed_alert(&mut self, on: bool) {
        self.speed_alert = on;
        self.navigator.set_speed_alert(on);
    }

    pub fn route(&self) -> Option<&Route> {
        self.route.as_ref()
    }

    pub fn problem(&self) -> Option<&Problem> {
        self.problem.as_ref()
    }

    pub fn output(&self) -> Option<&Output> {
        self.out.as_ref()
    }

    /// Changes whenever something shown changed.
    pub fn rev(&self) -> u64 {
        self.rev
    }

    /// 0 nothing, 1 asking for the route, 2 the preview, 3 guiding, 4 arrived (`MapData.nav-mode`).
    pub fn mode(&self) -> i32 {
        self.phase as i32
    }

    fn t(&self, now: Instant) -> f64 {
        now.saturating_duration_since(self.base).as_secs_f64()
    }

    fn bump(&mut self) {
        self.rev += 1;
    }

    /// The Map page's keys for this phase, after its own.
    pub fn controls(&self) -> Vec<ButtonId> {
        match self.phase {
            Phase::Idle => vec![ButtonId::NavGo],
            Phase::Planning => vec![ButtonId::NavCancel],
            Phase::Preview => {
                let link = self.problem.as_ref().is_some_and(Problem::maps_link);
                let ok = self.route.is_some();
                [ok.then_some(ButtonId::NavStart), (ok && self.stops.len() < MAX_STOPS).then_some(ButtonId::NavAdd), (self.stops.len() > 1).then_some(ButtonId::NavStops), Some(ButtonId::NavCancel), link.then_some(ButtonId::NavMaps)]
                    .into_iter()
                    .flatten()
                    .collect()
            }
            Phase::Guiding => [Some(ButtonId::NavStop), self.can_skip().then_some(ButtonId::NavSkip)].into_iter().flatten().collect(),
            Phase::Arrived => vec![ButtonId::NavDone],
        }
    }

    // --- search ---

    /// The text of the search changed (a key typed, a chip pressed): asks the helper, or reads typed coordinates here.
    pub fn query(&mut self, text: &str) {
        self.search.query = text.to_string();
        (self.search.asking, self.search.note) = (None, None);
        self.search.hits.clear();
        let t = text.trim();
        if t.is_empty() {
        } else if let Some(c) = oneauto_search::parse_coordinate(t) {
            self.search.hits = vec![c];
        } else {
            let near = self.fix.map(|f| LatLon::new(f.lat, f.lon));
            self.search.asking = Some(self.nav.search(t, near, RESULTS));
        }
        self.bump();
    }

    pub fn chip(&mut self, i: usize) {
        if let Some(c) = CHIPS.get(i) {
            self.query(c.1);
        }
    }

    // --- the route ---

    /// A place chosen: its route is asked for from the last fix; no fix says so in the preview.
    pub fn choose(&mut self, dest: Dest) {
        self.search.remember(&dest);
        self.stops = vec![dest];
        self.plan();
    }

    /// The preview's "Add stop": the next place chosen is one more stop (the search page opens).
    pub fn begin_add(&mut self) -> bool {
        self.adding = matches!(self.phase, Phase::Preview | Phase::Planning) && self.stops.len() < MAX_STOPS;
        self.adding
    }

    /// A place chosen after `begin_add`: it becomes the destination and the old one a stop before it.
    pub fn add_stop(&mut self, dest: Dest) {
        if self.stops.len() >= MAX_STOPS {
            return self.plan();
        }
        self.search.remember(&dest);
        self.stops.push(dest);
        self.plan();
    }

    /// Takes stop `i` out of the preview's list (not the last one left); the route is asked again.
    pub fn remove_stop(&mut self, i: usize) {
        if self.stops.len() > 1 && i < self.stops.len() {
            self.stops.remove(i);
            self.plan();
        }
    }

    /// The route through `stops` is asked for, leg by leg, from the last fix; no fix says so in the preview.
    fn plan(&mut self) {
        self.stop_all();
        self.adding = false;
        (self.route, self.problem, self.legs) = (None, None, Vec::new());
        match (self.fix, self.stops.first()) {
            (Some(f), Some(first)) => {
                self.asking = Some(self.nav.route(LatLon::new(f.lat, f.lon), first.pos, &[]));
                self.phase = Phase::Planning;
            }
            _ => {
                self.problem = Some(Problem::NoFix);
                self.phase = Phase::Preview;
            }
        }
        self.bump();
    }

    /// The stop (0-based) the car is heading for: the ones the navigator still has ahead are the last of `stops`.
    fn heading(&self) -> usize {
        let n = self.stops.len();
        n.saturating_sub(self.navigator.stops().len()).min(n.saturating_sub(1))
    }

    /// Skip stop is offered while a stop other than the destination is ahead.
    pub fn can_skip(&self) -> bool {
        self.phase == Phase::Guiding && self.navigator.stops().len() > 1
    }

    /// Guidance drops the next stop and routes to the one after.
    pub fn skip_stop(&mut self) -> bool {
        self.phase == Phase::Guiding && self.navigator.skip_stop()
    }

    /// Start: the preview's route becomes the guidance.
    pub fn start(&mut self, now: Instant) -> bool {
        let Some(route) = self.route.clone().filter(|_| self.phase == Phase::Preview) else { return false };
        self.navigator.clear();
        let points: Vec<LatLon> = self.stops.iter().map(|d| d.pos).collect();
        if !self.navigator.set_stops(&points) || !self.navigator.set_route(route, self.t(now)) {
            self.problem = Some(Problem::Other("This route can't be followed.".into()));
            self.bump();
            return false;
        }
        (self.phase, self.out, self.problem, self.sim, self.fed) = (Phase::Guiding, None, None, Some((0.0, now)), f64::NEG_INFINITY);
        self.bump();
        true
    }

    /// Cancel, Stop or Done: back to nothing; nothing more is said.
    pub fn cancel(&mut self) {
        self.stop_all();
        (self.phase, self.stops, self.legs, self.route, self.problem, self.adding) = (Phase::Idle, Vec::new(), Vec::new(), None, None, false);
        self.bump();
    }

    fn stop_all(&mut self) {
        (self.asking, self.reroute, self.out, self.sim) = (None, None, None, None);
        self.navigator.clear();
        if let Some(s) = &self.speaker {
            s.cancel();
        }
    }

    // --- each tick ---

    /// Takes in the answers that came and the position, in the demo drive too (`demo`: the fixes walk the route, since
    /// the demo car drives its own circuit). Returns the fix the map should follow when the guide made it up.
    pub fn step(&mut self, fix: Option<Fix>, demo: bool, now: Instant) -> Option<Fix> {
        let mut changed = self.poll(now);
        let simulated = if demo && self.phase == Phase::Guiding { self.simulate(now) } else { None };
        self.fix = simulated.or(fix);
        if self.phase == Phase::Guiding && self.t(now) - self.fed >= FEED_EVERY {
            self.fed = self.t(now);
            let t = self.t(now);
            let out = match self.fix.filter(|f| !f.stale) {
                Some(f) => self.navigator.fix(&GFix { t, pos: LatLon::new(f.lat, f.lon), speed_mps: f.kph.unwrap_or(0.0) / 3.6, heading_deg: f.heading, accuracy_m: f.acc_m }),
                None => self.navigator.tick(t),
            };
            self.absorb(out);
            changed = true;
        }
        if changed {
            self.bump();
        }
        simulated
    }

    /// The demo drive along the route: where the car is `SIM_MPS` after the last step.
    fn simulate(&mut self, now: Instant) -> Option<Fix> {
        let route = self.route.as_ref()?;
        let (along, at) = self.sim?;
        let along = (along + SIM_MPS * now.saturating_duration_since(at).as_secs_f64()).min(route.length_m);
        self.sim = Some((along, now));
        let (mut left, pts) = (along, &route.points);
        for (i, w) in pts.windows(2).enumerate() {
            let seg = w[0].distance_m(w[1]);
            if left <= seg || i + 2 == pts.len() {
                let f = if seg > 0.0 { (left / seg).clamp(0.0, 1.0) } else { 0.0 };
                let pos = LatLon::new(w[0].lat + (w[1].lat - w[0].lat) * f, w[0].lon + (w[1].lon - w[0].lon) * f);
                return Some(Fix { lat: pos.lat, lon: pos.lon, heading: Some(w[0].bearing_to(w[1])), kph: Some(SIM_MPS * 3.6), acc_m: 5.0, stale: false });
            }
            left -= seg;
        }
        None
    }

    fn absorb(&mut self, out: Output) {
        for p in &out.prompts {
            self.say(p);
        }
        if let (Some(need), None, Some(d)) = (out.reroute, &self.reroute, self.stops.last()) {
            self.reroute = Some(self.nav.route(need.from, need.target.unwrap_or(d.pos), &[]));
        }
        if out.guidance == Guidance::Arrived {
            self.phase = Phase::Arrived;
        }
        self.out = Some(out);
    }

    fn say(&self, p: &Prompt) {
        let (Some(s), false) = (&self.speaker, self.quiet) else { return };
        match (p, &self.route) {
            (Prompt::Maneuver { index, distance_m, speed_mps, .. }, Some(r)) => {
                if let Some(m) = r.maneuvers.get(*index) {
                    s.maneuver(m, *distance_m, *speed_mps);
                }
            }
            (Prompt::Recalculating, _) => s.recalculating(),
            (Prompt::Arrived, _) => s.arrived(),
            (Prompt::StopReached { .. }, _) => s.stop_reached(),
            (Prompt::Speeding { limit_kmh }, _) => s.speeding(*limit_kmh),
            _ => {}
        }
    }

    /// The helper's answers that came; true when something shown changed.
    fn poll(&mut self, now: Instant) -> bool {
        let mut changed = false;
        if let Some(r) = self.asking.as_mut().and_then(Pending::try_get) {
            self.asking = None;
            match r {
                // The next leg: from the stop just reached to the one after.
                Ok(route) => {
                    self.legs.push(route);
                    match (self.stops.get(self.legs.len() - 1), self.stops.get(self.legs.len())) {
                        (Some(from), Some(to)) => self.asking = Some(self.nav.route(from.pos, to.pos, &[])),
                        _ => (self.phase, self.route, self.problem) = (Phase::Preview, self.legs.first().cloned(), None),
                    }
                }
                Err(e) => (self.phase, self.route, self.problem, self.legs) = (Phase::Preview, None, Some(Problem::from_err(&e)), Vec::new()),
            }
            changed = true;
        }
        if let Some(r) = self.reroute.as_mut().and_then(Pending::try_get) {
            self.reroute = None;
            match r {
                Ok(route) if self.phase == Phase::Guiding && self.navigator.set_route(route.clone(), self.t(now)) => {
                    (self.route, self.problem) = (Some(route), None);
                    // The demo car starts the new route (the next leg, or a reroute) from its start.
                    self.sim = self.sim.map(|(_, at)| (0.0, at));
                }
                Ok(_) => {}
                Err(e) => self.problem = Some(Problem::from_err(&e)),
            }
            changed = true;
        }
        if let Some(r) = self.search.asking.as_mut().and_then(Pending::try_get) {
            self.search.asking = None;
            match r {
                Ok(h) => self.search.hits = h,
                Err(e) => self.search.note = Some(search_note(&e)),
            }
            changed = true;
        }
        changed
    }

    // --- what is shown ---

    pub fn overlay(&self) -> Overlay {
        let Some(r) = self.route.as_ref().filter(|_| self.phase != Phase::Idle) else { return Overlay::default() };
        // The preview draws every leg; guidance the one being driven.
        let all: Vec<&Route> = if self.phase == Phase::Preview { self.legs.iter().collect() } else { vec![r] };
        let line: Vec<(f64, f64)> = all.iter().flat_map(|r| r.points.iter().map(|p| (p.lat, p.lon))).collect();
        let next = match self.out.as_ref().map(|o| &o.guidance) {
            Some(Guidance::OnRoute(OnRoute { next: Some(n), .. })) if self.phase == Phase::Guiding => r.maneuvers.get(n.index).and_then(|m| r.points.get(m.at)).map(|p| (p.lat, p.lon)),
            _ => None,
        };
        Overlay { route: line, dest: self.stops.last().map(|d| (d.pos.lat, d.pos.lon, d.name.clone())), next }
    }

    /// The preview's card: the destination, distance, time and arrival, or what went wrong.
    pub fn card(&self, u: Units, clock: Option<Clock>) -> Card {
        let title = self.stops.last().map_or(String::new(), |d| d.name.clone());
        let stops: Vec<String> = if self.stops.len() > 1 { self.stops.iter().map(|d| d.name.clone()).collect() } else { Vec::new() };
        if self.phase == Phase::Planning {
            return Card { title, summary: "Finding a route...".into(), stops, ..Card::default() };
        }
        match (&self.route, &self.problem) {
            (Some(_), _) => {
                let (m, s) = self.legs.iter().fold((0.0, 0.0), |a, r| (a.0 + r.length_m, a.1 + r.time_s));
                let can_add = self.stops.len() < MAX_STOPS;
                let mut text = summary(m, s, u, clock);
                if self.stops.len() > 1 {
                    text = format!("{} stops · {text}", self.stops.len());
                }
                Card { title, summary: text, can_start: true, can_add, stops, ..Card::default() }
            }
            (None, Some(p)) => Card { title, problem: p.text(), link: p.maps_link(), stops, ..Card::default() },
            (None, None) => Card { title, stops, ..Card::default() },
        }
    }

    /// The banner's data while guiding, in the shape Android Auto's fills (Home's turn card, the Map page's banner,
    /// the strip): None unless guiding.
    pub fn view(&self, u: Units, clock: Option<Clock>) -> Option<NavView> {
        let out = self.out.as_ref()?;
        if self.phase != Phase::Guiding {
            return None;
        }
        let mut v = banner(&out.guidance, self.stops.last().map_or("", |d| d.name.as_str()), self.problem.as_ref(), u, clock);
        v.can_skip = self.can_skip();
        let n = self.stops.len();
        match out.guidance {
            // Stopped at stop `index`: the next one is named.
            Guidance::AtStop { index, of } => {
                v.stop = format!("Stop {} of {of}", index + 1);
                v.destination = self.stops.get(index + 1).map_or(String::new(), |d| format!("next: {}", d.name));
                v.can_skip = false;
            }
            // Heading for stop k of n: its name replaces the destination's.
            _ if n > 1 => {
                let k = self.heading();
                v.stop = format!("Stop {} of {n}", k + 1);
                v.destination = self.stops[k].name.clone();
            }
            _ => {}
        }
        Some(v)
    }
}

/// The wall clock now, for an arrival time: seconds since 1970 and the zone's offset.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Clock {
    pub epoch: i64,
    pub offset: i32,
}

fn arrive(secs: f64, u: Units, c: Option<Clock>) -> Option<String> {
    let w = super::shell::wall_clock(c?.epoch + secs.round() as i64, c?.offset)?;
    Some(u.fmt_clock(w.hour, w.minute))
}

/// "12.4 km · 25 min · arrive 7:42 PM": no arrival while the clock is not known.
pub fn summary(metres: f64, secs: f64, u: Units, c: Option<Clock>) -> String {
    let mut parts = vec![u.fmt_metres(metres), duration_text((secs / 60.0).round().max(1.0) as i64)];
    parts.extend(arrive(secs, u, c).map(|a| format!("arrive {a}")));
    parts.join(" · ")
}

/// A turn's icon (the names of ui/icons).
pub fn icon(t: Turn) -> &'static str {
    match t {
        Turn::SlightLeft => "slight-left",
        Turn::Left => "turn-left",
        Turn::SharpLeft => "sharp-left",
        Turn::SlightRight | Turn::Merge => "slight-right",
        Turn::Right => "turn-right",
        Turn::SharpRight => "sharp-right",
        Turn::UTurn => "uturn-left",
        Turn::Roundabout(_) => "roundabout",
        Turn::Arrive => "flag",
        Turn::Depart | Turn::Straight => "straight",
    }
}

/// A step's text: its street, else what to do in words.
fn road(u: &Upcoming) -> String {
    u.street.clone().filter(|s| !s.is_empty()).unwrap_or_else(|| maneuver_words(icon(u.turn)).to_string())
}

/// The guidance as the banner shows it: the next turn's icon, its distance, the street entered, the step after it,
/// the road now, what remains and when it ends, and "recalculating" while off the route.
pub fn banner(g: &Guidance, dest: &str, problem: Option<&Problem>, u: Units, clock: Option<Clock>) -> NavView {
    let mut v = NavView { active: true, destination: dest.to_string(), icon: "straight", ..NavView::default() };
    match g {
        Guidance::OnRoute(r) => {
            if let Some(n) = &r.next {
                v.icon = icon(n.turn);
                v.distance = u.fmt_turn(n.distance_to_m.round() as i32);
                v.road = road(n);
            }
            if let Some(t) = &r.then {
                (v.then_icon, v.then_road) = (small(icon(t.turn)), road(t));
            }
            v.current_road = r.street.clone().unwrap_or_default();
            v.remaining = [u.fmt_metres(r.remaining_m), duration_text((r.remaining_s / 60.0).round().max(0.0) as i64)].join(" · ");
            v.eta = arrive(r.remaining_s, u, clock).unwrap_or_default();
            if let Some(l) = r.speed_limit_kmh {
                // The number only, in the user's speed unit, as the sign on the road.
                (v.limit, v.speeding) = (u.speed(f64::from(l)).round().to_string(), r.speeding);
            }
        }
        Guidance::OffRoute { .. } | Guidance::Rerouting => {
            v.rerouting = true;
            v.icon = "uturn-left";
            v.road = problem.map_or_else(|| "Recalculating".into(), |p| format!("Can't recalculate: {}", p.text()));
        }
        Guidance::Lost => v.road = "Waiting for the position".into(),
        Guidance::AtStop { .. } => (v.icon, v.road) = ("flag", "Stop reached".into()),
        Guidance::Idle => v.road = "Starting".into(),
        Guidance::Arrived => (v.icon, v.road) = ("flag", "You have arrived".into()),
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nav::Nav;
    use std::sync::Mutex;
    use std::time::Duration;

    #[derive(Default)]
    struct Said(Mutex<Vec<String>>);
    impl Speak for Said {
        fn maneuver(&self, m: &Maneuver, to_m: f64, _: f64) {
            self.0.lock().unwrap().push(format!("{:?} {:.0}", m.turn, to_m));
        }
        fn recalculating(&self) {
            self.0.lock().unwrap().push("recalculating".into());
        }
        fn arrived(&self) {
            self.0.lock().unwrap().push("arrived".into());
        }
        fn cancel(&self) {
            self.0.lock().unwrap().push("cancel".into());
        }
        fn stop_reached(&self) {
            self.0.lock().unwrap().push("stop reached".into());
        }
        fn speeding(&self, l: u16) {
            self.0.lock().unwrap().push(format!("speeding {l}"));
        }
    }

    const C: LatLon = LatLon::new(12.9716, 77.5946);
    const HERE: Fix = Fix { lat: 12.9716, lon: 77.5946, heading: Some(0.0), kph: Some(0.0), acc_m: 5.0, stale: false };

    fn until(g: &mut Guide, fix: Option<Fix>, now: Instant, done: impl Fn(&Guide) -> bool) {
        for _ in 0..500 {
            g.step(fix, false, now);
            if done(g) {
                return;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        panic!("never settled: {:?}", g.phase());
    }

    fn dest_cafe(g: &mut Guide) -> Dest {
        g.query("demo cafe");
        until(g, Some(HERE), Instant::now(), |g| !g.search.rows(None, Units::default()).is_empty());
        g.search.rows(None, Units::default()).remove(0).dest
    }

    #[test]
    fn search_results_come_with_distance_and_bearing_in_the_users_units() {
        let mut g = Guide::with(Nav::demo());
        g.step(Some(HERE), false, Instant::now());
        g.query("demo cafe");
        until(&mut g, Some(HERE), Instant::now(), |g| !g.search.rows(None, Units::default()).is_empty());
        let km = Units::default();
        let mi = Units { dist: crate::units::Dist::Mi, ..km };
        let here = Some((HERE.lat, HERE.lon));
        let (a, b) = (&g.search.rows(here, km)[0], &g.search.rows(here, mi)[0]);
        assert_eq!(a.text, "Demo Cafe");
        assert!(a.note.ends_with(" m NE · Cafe · Demo city"), "{}", a.note);
        assert!(b.note.contains(" mi NE · "), "{}", b.note);
        // A typed coordinate needs no helper.
        g.query("12.97, 77.59");
        assert_eq!(g.search.rows(here, km)[0].note.split(" · ").last(), Some("Coordinates"));
        // A category chip runs the category search.
        g.chip(0);
        assert!(g.search.chip_on(0) && !g.search.chip_on(1));
        until(&mut g, Some(HERE), Instant::now(), |g| !g.search.rows(here, km).is_empty());
        assert_eq!(g.search.rows(here, km)[0].text, "Demo Fuel Station");
    }

    #[test]
    fn saved_and_recent_places_show_when_nothing_is_typed() {
        let dir = std::env::temp_dir().join(format!("oneauto-nav-recent-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut g = Guide::with(Nav::demo());
        g.search.open(vec![Place { name: "Workshop".into(), lat: 12.97, lon: 77.60, home: false }, Place { name: "Home".into(), lat: 12.98, lon: 77.64, home: true }], dir.clone());
        let rows = g.search.rows(Some((HERE.lat, HERE.lon)), Units::default());
        assert_eq!(rows.iter().map(|r| r.text.as_str()).collect::<Vec<_>>(), ["Home", "Workshop"], "home first");
        assert!(rows[0].note.ends_with(" · Home") && rows[1].note.ends_with(" · Saved"), "{rows:?}");
        // Choosing a place remembers it, newest first, once.
        g.step(Some(HERE), false, Instant::now());
        g.choose(rows[1].dest.clone());
        g.choose(rows[1].dest.clone());
        let mut again = Search::default();
        again.open(Vec::new(), dir.clone());
        let r = again.rows(None, Units::default());
        assert_eq!((r.len(), r[0].text.as_str(), r[0].note.as_str()), (1, "Workshop", "Recent"), "no position: no distance");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The whole drive at state-machine level: search, route preview, start, the demo car along the route with the
    /// prompts said once, arrival, and done.
    #[test]
    fn the_demo_flow_search_route_guidance_arrival() {
        let said = Arc::new(Said::default());
        let mut g = Guide::with(Nav::demo());
        g.set_speaker(said.clone());
        let t0 = Instant::now();
        g.step(Some(HERE), true, t0);
        let d = dest_cafe(&mut g);
        g.choose(d);
        assert_eq!(g.phase(), Phase::Planning);
        until(&mut g, Some(HERE), t0, |g| g.phase() == Phase::Preview);
        let card = g.card(Units::default(), Some(Clock { epoch: 1_795_893_840, offset: 19_800 }));
        assert!(card.can_start && card.problem.is_empty(), "{card:?}");
        assert!(card.summary.starts_with("1.") && card.summary.contains(" km · ") && card.summary.contains("arrive "), "{}", card.summary);
        assert!(g.overlay().route.len() > 10 && g.overlay().dest.is_some());
        assert_eq!(g.controls(), [ButtonId::NavStart, ButtonId::NavAdd, ButtonId::NavCancel]);
        assert!(g.start(t0));
        assert_eq!(g.phase(), Phase::Guiding);
        let total = g.route().unwrap().length_m;
        let mut shown = Vec::new();
        for s in 1..=((total / SIM_MPS) as u64 + 30) {
            let sim = g.step(None, true, t0 + Duration::from_secs(s));
            assert!(sim.is_some() || g.phase() == Phase::Arrived, "the demo car drives the route");
            if let Some(v) = g.view(Units::default(), None) {
                shown.push((v.icon, v.distance, v.rerouting));
            }
            if g.phase() == Phase::Arrived {
                break;
            }
        }
        assert_eq!(g.phase(), Phase::Arrived);
        assert!(shown.iter().any(|s| s.0 == "turn-right"), "the turn was announced: {shown:?}");
        assert!(shown.iter().all(|s| !s.2), "never off the route");
        let said = said.0.lock().unwrap().clone();
        assert!(said.iter().filter(|s| s.starts_with("Right")).count() >= 1 && said.last().map(String::as_str) == Some("arrived"), "{said:?}");
        assert_eq!(said.iter().filter(|s| *s == "arrived").count(), 1, "arrival once");
        g.cancel();
        assert_eq!((g.phase(), g.mode(), g.controls()), (Phase::Idle, 0, vec![ButtonId::NavGo]));
    }

    #[test]
    fn off_route_asks_for_a_new_route_and_says_recalculating_unless_quiet() {
        let said = Arc::new(Said::default());
        let mut g = Guide::with(Nav::demo());
        g.set_speaker(said.clone());
        let t0 = Instant::now();
        g.step(Some(HERE), false, t0);
        let d = dest_cafe(&mut g);
        g.choose(d);
        until(&mut g, Some(HERE), t0, |g| g.phase() == Phase::Preview);
        g.start(t0);
        g.step(Some(HERE), false, t0 + Duration::from_secs(1));
        // 400 m east of the route's first leg, moving: off the route for good.
        let off = Fix { lon: HERE.lon + 0.0036, kph: Some(40.0), heading: Some(90.0), ..HERE };
        let first = g.route().unwrap().points[0];
        for s in 2..60 {
            g.step(Some(off), false, t0 + Duration::from_secs(s));
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(said.0.lock().unwrap().iter().any(|s| s == "recalculating"), "{:?}", said.0.lock().unwrap());
        // The new route starts at the off-route position: guidance is on the route again.
        let now = g.route().unwrap().points[0];
        assert!(now.distance_m(LatLon::new(off.lat, off.lon)) < 20.0 && now.distance_m(first) > 300.0, "{now:?}");
        assert!(matches!(g.output().map(|o| &o.guidance), Some(Guidance::OnRoute(_))), "{:?}", g.output().map(|o| &o.guidance));
        // Quiet (Android Auto guiding, or a call): the same events say nothing.
        let before = said.0.lock().unwrap().len();
        g.quiet = true;
        g.say(&Prompt::Recalculating);
        g.say(&Prompt::Arrived);
        assert_eq!(said.0.lock().unwrap().len(), before);
    }

    #[test]
    fn route_problems_are_plain_messages() {
        let e = |k, m: &str| Problem::from_err(&NavError::new(k, m));
        let all = [
            (e(ErrKind::NoPack, "x"), "No installed map covers this area. Copy a map pack for it to the unit (Settings > Maps).", true),
            (e(ErrKind::NoRouteFile, "x"), "The map for this area has no road data, so it can't plan a route. Install a pack made with roads.", true),
            (e(ErrKind::NoRoadNear, "x"), "No road near the start or the destination. Move onto a road, or pick a place nearer one.", true),
            (e(ErrKind::NoRoute, "x"), "No route between here and the destination on the installed maps.", true),
            (e(ErrKind::NoRoute, "the map packs do not connect here: no road crosses"), "The map packs do not connect here. Install a pack that covers the whole way, or packs that overlap (Settings > Maps).", true),
            (e(ErrKind::Unavailable, "x"), "The route helper is busy or not answering. Try again in a moment.", false),
            (Problem::NoFix, "No position yet. Wait for the GPS fix, then try again.", false),
            (e(ErrKind::Refused, "arguments out of bounds"), "arguments out of bounds", false),
        ];
        for (p, text, link) in all {
            assert_eq!((p.text().as_str(), p.maps_link()), (text, link), "{p:?}");
        }
        assert!(search_note(&NavError::new(ErrKind::NoSearchFiles, "")).contains("no place index"));
        assert!(search_note(&NavError::new(ErrKind::Unavailable, "")).contains("busy"));
    }

    #[test]
    fn a_route_asked_with_no_fix_explains_and_one_out_of_the_pack_says_so() {
        let mut g = Guide::with(Nav::demo());
        let d = Dest { name: "Somewhere".into(), pos: C };
        g.choose(d);
        assert_eq!((g.phase(), g.problem().cloned()), (Phase::Preview, Some(Problem::NoFix)));
        let card = g.card(Units::default(), None);
        assert!(!card.can_start && card.problem.contains("No position yet"));
        assert_eq!(g.controls(), [ButtonId::NavCancel]);
        g.cancel();
        g.step(Some(HERE), false, Instant::now());
        g.choose(Dest { name: "Far".into(), pos: LatLon::new(40.0, 10.0) });
        until(&mut g, Some(HERE), Instant::now(), |g| g.phase() == Phase::Preview);
        assert_eq!(g.problem(), Some(&Problem::NoPack));
        assert_eq!(g.controls(), [ButtonId::NavCancel, ButtonId::NavMaps], "with the link to Settings > Maps");
        assert!(!g.start(Instant::now()), "no route: nothing to start");
    }

    /// The guidance as the banner shows it, in the user's units, with the step after and what remains.
    #[test]
    fn guidance_maps_to_the_banner() {
        let on = OnRoute {
            matched: oneauto_guidance::RouteMatch { index: 0, fraction: 0.5, pos: C },
            distance_along_m: 400.0,
            remaining_m: 1100.0,
            remaining_s: 3.0 * 3600.0 + 240.0,
            next: Some(Upcoming { index: 1, turn: Turn::Right, street: Some("Brigade Road".into()), distance_to_m: 612.0, stage: oneauto_guidance::Stage::Prepare }),
            then: Some(Upcoming { index: 2, turn: Turn::Arrive, street: None, distance_to_m: 1100.0, stage: oneauto_guidance::Stage::Far }),
            street: Some("MG Road".into()),
            speed_limit_kmh: None,
            speeding: false,
            dead_reckoned: false,
        };
        let clock = Some(Clock { epoch: 1_795_893_840, offset: 0 });
        let km = Units { h24: true, ..Units::default() };
        let v = banner(&Guidance::OnRoute(on.clone()), "Brigade Rd", None, km, clock);
        assert_eq!((v.active, v.icon, v.distance.as_str(), v.road.as_str(), v.current_road.as_str()), (true, "turn-right", "610 m", "Brigade Road", "MG Road"));
        assert_eq!((v.then_icon, v.then_road.as_str(), v.destination.as_str()), ("lane-flag", "Destination", "Brigade Rd"));
        assert_eq!(v.remaining, "1.1 km · 3 h 4 min");
        assert!(v.eta.len() == 5 && v.eta.as_bytes()[2] == b':', "24-hour arrival: {}", v.eta);
        let mi = Units { dist: crate::units::Dist::Mi, h24: false, ..Units::default() };
        let v = banner(&Guidance::OnRoute(on), "x", None, mi, clock);
        assert!(v.distance.ends_with(" mi") && v.remaining.contains(" mi"), "{} / {}", v.distance, v.remaining);
        assert!(v.eta.ends_with("AM") || v.eta.ends_with("PM"), "{}", v.eta);
        let off = banner(&Guidance::Rerouting, "x", None, km, None);
        assert_eq!((off.rerouting, off.road.as_str()), (true, "Recalculating"));
        let off = banner(&Guidance::OffRoute { since_s: 6.0, distance_off_m: 80.0 }, "x", Some(&Problem::Busy), km, None);
        assert!(off.rerouting && off.road.starts_with("Can't recalculate: The route helper is busy"), "{}", off.road);
        assert_eq!(banner(&Guidance::Arrived, "x", None, km, None).road, "You have arrived");
        assert_eq!(banner(&Guidance::Lost, "x", None, km, None).road, "Waiting for the position");
        // A step with no street says what to do.
        let bare = Upcoming { index: 1, turn: Turn::SharpLeft, street: None, distance_to_m: 50.0, stage: oneauto_guidance::Stage::Now };
        assert_eq!(road(&bare), "Sharp left");
        for (t, i) in [(Turn::Left, "turn-left"), (Turn::Roundabout(2), "roundabout"), (Turn::Arrive, "flag"), (Turn::Straight, "straight"), (Turn::UTurn, "uturn-left")] {
            assert_eq!(icon(t), i);
        }
    }

    const A: LatLon = LatLon::new(12.9756, 77.6006);
    const B: LatLon = LatLon::new(12.9616, 77.6066);
    const D: LatLon = LatLon::new(12.9816, 77.5896);

    fn plan(g: &mut Guide, t0: Instant) {
        until(g, Some(HERE), t0, |g| g.phase() == Phase::Preview);
    }

    /// Stops are added after the first, taken out again, and the preview totals every leg; five at most.
    #[test]
    fn stops_are_added_removed_and_routed_leg_by_leg() {
        let mut g = Guide::with(Nav::demo());
        let t0 = Instant::now();
        g.step(Some(HERE), false, t0);
        g.choose(Dest { name: "A".into(), pos: A });
        plan(&mut g, t0);
        let one = g.overlay().route.len();
        let card = g.card(Units::default(), None);
        assert!(card.stops.is_empty() && card.can_add && !card.summary.contains("stops"));
        assert_eq!(g.controls(), [ButtonId::NavStart, ButtonId::NavAdd, ButtonId::NavCancel]);
        assert!(g.begin_add() && g.adding());
        g.add_stop(Dest { name: "B".into(), pos: B });
        assert_eq!((g.phase(), g.adding()), (Phase::Planning, false));
        plan(&mut g, t0);
        let card = g.card(Units::default(), None);
        assert_eq!(card.stops, ["A", "B"]);
        assert_eq!(card.title, "B", "the last is the destination");
        assert!(card.summary.starts_with("2 stops · "), "{}", card.summary);
        assert!(g.overlay().route.len() > one, "the preview draws every leg");
        assert_eq!(g.controls(), [ButtonId::NavStart, ButtonId::NavAdd, ButtonId::NavStops, ButtonId::NavCancel]);
        for (i, p) in [D, A, B].into_iter().enumerate() {
            if g.stops().len() < MAX_STOPS {
                assert!(g.begin_add());
                g.add_stop(Dest { name: format!("S{i}"), pos: p });
            }
        }
        assert_eq!(g.stops().len(), MAX_STOPS);
        plan(&mut g, t0);
        assert!(!g.begin_add() && !g.controls().contains(&ButtonId::NavAdd), "five is the most");
        g.remove_stop(1);
        g.remove_stop(0);
        plan(&mut g, t0);
        assert_eq!(g.stops().iter().map(|d| d.name.as_str()).collect::<Vec<_>>(), ["S0", "S1", "S2"]);
        g.remove_stop(9);
        assert_eq!(g.stops().len(), 3, "out of range: nothing");
        g.cancel();
        assert!(g.stops().is_empty() && !g.adding());
    }

    /// Driving two stops: "Stop 1 of 2", "Stop reached" at the first (said once), then "Stop 2 of 2", arrival.
    #[test]
    fn guiding_through_a_stop_says_so_and_goes_on() {
        let said = Arc::new(Said::default());
        let mut g = Guide::with(Nav::demo());
        g.set_speaker(said.clone());
        let t0 = Instant::now();
        g.step(Some(HERE), true, t0);
        g.choose(Dest { name: "A".into(), pos: A });
        plan(&mut g, t0);
        g.begin_add();
        g.add_stop(Dest { name: "B".into(), pos: B });
        plan(&mut g, t0);
        assert!(g.start(t0));
        let (mut labels, mut stopped) = (Vec::new(), None);
        for s in 1..400u64 {
            g.step(None, true, t0 + Duration::from_millis(s * 1000));
            std::thread::sleep(Duration::from_millis(3));
            if let Some(v) = g.view(Units::default(), None) {
                if labels.last() != Some(&v.stop) {
                    labels.push(v.stop.clone());
                }
                if v.road == "Stop reached" && stopped.is_none() {
                    stopped = Some((v.icon, v.destination.clone(), v.can_skip));
                }
            }
            if g.phase() == Phase::Arrived {
                break;
            }
        }
        assert_eq!(g.phase(), Phase::Arrived, "{labels:?}");
        assert_eq!(stopped, Some(("flag", "next: B".into(), false)), "{labels:?}");
        assert!(labels.contains(&"Stop 1 of 2".to_string()) && labels.contains(&"Stop 2 of 2".to_string()), "{labels:?}");
        let said = said.0.lock().unwrap().clone();
        assert_eq!(said.iter().filter(|s| *s == "stop reached").count(), 1, "{said:?}");
        assert_eq!(said.iter().filter(|s| *s == "arrived").count(), 1, "{said:?}");
    }

    /// Skip stop is offered while a stop other than the destination is ahead, and it drops that stop.
    #[test]
    fn skip_stop_drops_the_next_stop() {
        let mut g = Guide::with(Nav::demo());
        let t0 = Instant::now();
        g.step(Some(HERE), true, t0);
        g.choose(Dest { name: "A".into(), pos: A });
        plan(&mut g, t0);
        assert!(!g.can_skip() && !g.skip_stop());
        g.begin_add();
        g.add_stop(Dest { name: "B".into(), pos: B });
        plan(&mut g, t0);
        g.start(t0);
        g.step(None, true, t0 + Duration::from_secs(1));
        assert!(g.can_skip() && g.controls().contains(&ButtonId::NavSkip));
        assert!(g.skip_stop());
        for s in 2..40u64 {
            g.step(None, true, t0 + Duration::from_secs(s));
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!g.can_skip(), "only the destination is left");
        assert_eq!(g.view(Units::default(), None).map(|v| v.stop), Some("Stop 2 of 2".into()));
    }

    /// The limit sign's number in the user's unit, the over-the-limit flag, and the banner at a stop.
    #[test]
    fn the_banner_has_the_limit_and_the_stop() {
        let on = |limit, speeding| OnRoute {
            matched: oneauto_guidance::RouteMatch { index: 0, fraction: 0.5, pos: C },
            distance_along_m: 0.0,
            remaining_m: 900.0,
            remaining_s: 120.0,
            next: None,
            then: None,
            street: None,
            speed_limit_kmh: limit,
            speeding,
            dead_reckoned: false,
        };
        let (kmh, mph) = (Units::default(), Units { speed: crate::units::Speed::Mph, ..Units::default() });
        let v = banner(&Guidance::OnRoute(on(Some(50), false)), "x", None, kmh, None);
        assert_eq!((v.limit.as_str(), v.speeding), ("50", false));
        let v = banner(&Guidance::OnRoute(on(Some(50), true)), "x", None, mph, None);
        assert_eq!((v.limit.as_str(), v.speeding), ("31", true), "mph");
        assert_eq!(banner(&Guidance::OnRoute(on(None, false)), "x", None, kmh, None).limit, "");
        let v = banner(&Guidance::AtStop { index: 0, of: 3 }, "End", None, kmh, None);
        assert_eq!((v.icon, v.road.as_str(), v.active), ("flag", "Stop reached", true));
    }

    #[test]
    fn the_summary_follows_the_units_and_the_clock() {
        let c = Some(Clock { epoch: 1_795_893_840, offset: 19_800 });
        let (km, mi) = (Units { h24: true, ..Units::default() }, Units { dist: crate::units::Dist::Mi, h24: false, ..Units::default() });
        let (a, b) = (summary(12_400.0, 1500.0, km, c), summary(12_400.0, 1500.0, mi, c));
        assert!(a.starts_with("12.4 km · 25 min · arrive ") && b.starts_with("7.7 mi · 25 min · arrive "), "{a} / {b}");
        assert_eq!(summary(900.0, 20.0, km, None), "900 m · 1 min", "no arrival without a clock");
    }
}
