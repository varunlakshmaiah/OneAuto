// SPDX-License-Identifier: GPL-3.0-or-later
//! f-maps: the Map page (tier 3: the tile thread started the first time it shows; it has the map reader, a process of
//! its own, open the map files: OneAuto never opens, parses or decodes one, g-mapproc). The picture is made from the
//! tiles in Rust (oneauto_maps::view: one pass, heading-up turned there, as the software
//! renderer turns nothing) and only when the view or the tiles change; the position marker, its accuracy circle and
//! the scale bar are small items over it, so a marker that moves alone redraws only its own place. Position, heading
//! and speed come from the channel store (`pos.*`: the GNSS receiver, or the demo drive).

use std::cell::RefCell;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use oneauto_maps::layers::{self, Kind, Layer, Sim, Target};
use oneauto_maps::merc;
use oneauto_maps::places::{self, Place, Track};
use oneauto_maps::tiles::{self, Connect, Tiles};
use oneauto_maps::view::View;
use oneauto_sensors::chan::{Chan, State, Store};
use slint::{ComponentHandle, Image, ModelRc, Rgb8Pixel, SharedPixelBuffer, SharedString, VecModel};

use super::UiKey;
use super::navigate::Overlay;
use super::app::{App, ButtonId, MapData, MapMark, Theme};

/// Where oneauto-storage mounts the volumes: each one's `maps` folder is looked in.
const MEDIA: &str = "/run/media";
/// g-mapproc: the map reader's socket (root's /run/oneauto-maps, maps:oneauto 0750).
pub const READER: &str = "/run/oneauto-maps/sock";
const MIN_ZOOM: u8 = 2;
/// Zoom levels past the maps' deepest: their tiles enlarged.
const OVERZOOM: u8 = 3;
/// Zoom levels at most (a street's width fills the screen).
const MAX_ZOOM: u8 = 19;
/// The zoom the page opens at on a position.
const START_ZOOM: u8 = 15;
/// The zoom guidance follows the car at: a street's name and the next turn can be read off the map.
const GUIDE_ZOOM: u8 = 16;
/// A press that moves less than this, in pixels, is a tap.
const TAP_PX: f32 = 12.0;
/// The arrow keys pan by this share of the page.
const KEY_PAN: f64 = 0.25;
/// Two fingers spread or pinched this much (as a ratio of their first distance) zoom one level.
const PINCH_STEP: f32 = 1.6;
/// Below this speed a receiver's course is noise: the marker is a dot and heading-up holds its last turn.
const MOVING_KPH: f64 = 3.0;
/// The scale bar's longest, in pixels at 480 lines (Theme.u scales it).
const SCALE_PX: f64 = 110.0;
/// The data partition: the saved places, and this drive's track.
const DATA: &str = "/var/lib/oneauto";
const PLACES_FILE: &str = "places.txt";
const TRACK_FILE: &str = "track.txt";
/// g-mapproc: the GPX files on the data partition, for root to copy to a USB drive; the newest `TRACKS` kept.
const TRACKS_DIR: &str = "tracks";
const TRACKS: usize = 10;
/// A tap this near a mark picks it, pixels at 480 lines.
const PICK_PX: f32 = 32.0;
/// A message on the page (saved, exported, why not) shows this long.
const SAID_FOR: Duration = Duration::from_secs(5);
/// The track line's points drawn at most (those under 3 px from the last drawn are left out).
const LINE_POINTS: usize = 4000;
/// g-mapproc: while a finger drags, the picture is made again at most every this many moves (and at the lift); between,
/// the last one is moved with the finger (f-maps measured 28 ms a frame at 1920×1080 making it every move).
const DRAG_REDRAW: u32 = 4;
/// The layers' targets are read again this often (they move; the picture under them does not).
const TARGETS_EVERY: Duration = Duration::from_secs(1);
/// The layer keys' order: aircraft, vessels, mesh nodes, APRS stations, radiosondes, the track.
const LAYER_KEYS: [ButtonId; 6] = [ButtonId::MapAircraft, ButtonId::MapVessels, ButtonId::MapMesh, ButtonId::MapAprs, ButtonId::MapSondes, ButtonId::MapTrack];
const KINDS: [Kind; 5] = [Kind::Aircraft, Kind::Vessel, Kind::Node, Kind::Station, Kind::Sonde];
/// A radiosonde's trail: its last positions, at most this many (one a second while it is heard).
const TRAIL: usize = 90;
/// A sonde's id and its trail (latitude, longitude, unused), newest last.
type Trail = (String, Vec<(f64, f64, i64)>);
/// The layer a kind is under (the index in `hidden`).
fn layer_of(k: Kind) -> usize {
    match k {
        Kind::Aircraft => 0,
        Kind::Vessel => 1,
        Kind::Node => 2,
        Kind::Station => 3,
        Kind::Sonde => 4,
    }
}

/// The receiver's position now, from the channel store.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fix {
    pub lat: f64,
    pub lon: f64,
    /// Degrees from true north, while moving.
    pub heading: Option<f64>,
    pub kph: Option<f64>,
    /// About how far off it may be, in metres.
    pub acc_m: f64,
    /// Older than the channel's timeout (shown dimmed).
    pub stale: bool,
}

impl Fix {
    /// The position in the store, if it has one (fresh or stale; absent after five timeouts).
    pub fn read(s: &Store, now: Instant) -> Option<Fix> {
        let lat = s.state(Chan::Lat, now);
        let stale = matches!(lat, State::Stale(..));
        let (lat, lon) = (lat.value()?, s.state(Chan::Lon, now).value()?);
        if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
            return None;
        }
        let kph = s.state(Chan::PosSpeed, now).value();
        let heading = s.state(Chan::Heading, now).fresh().filter(|_| kph.is_some_and(|k| k >= MOVING_KPH));
        // shortcut: the accuracy is guessed from the satellites used (no HDOP channel yet); publish GGA's HDOP from
        // nmea.rs as a channel and use about 5 m × HDOP when the hardware run shows the circle misleads.
        let sats = s.state(Chan::Sats, now).value().unwrap_or(4.0).max(1.0);
        Some(Fix { lat, lon, heading, kph, acc_m: (60.0 / sats).clamp(3.0, 60.0), stale })
    }
}

/// What the page's touch area reports (MapData's callbacks), done after Slint dispatched the event.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Ev {
    Resized(f32, f32),
    Pressed(f32, f32),
    Moved(f32, f32),
    Released(f32, f32),
}

/// The page's callbacks into a queue the UI empties after each event and each frame.
pub fn connect(app: &App) -> Rc<RefCell<Vec<Ev>>> {
    let q = Rc::new(RefCell::new(Vec::new()));
    let d = app.global::<MapData>();
    let p = q.clone();
    d.on_resized(move |w, h| p.borrow_mut().push(Ev::Resized(w, h)));
    let p = q.clone();
    d.on_pressed(move |x, y| p.borrow_mut().push(Ev::Pressed(x, y)));
    let p = q.clone();
    d.on_moved(move |x, y| p.borrow_mut().push(Ev::Moved(x, y)));
    let p = q.clone();
    d.on_released(move |x, y| p.borrow_mut().push(Ev::Released(x, y)));
    q
}

/// What a tap picked: a saved place (by its place in the list), or a layer's target (by its id).
#[derive(Clone, Debug, PartialEq)]
pub enum Sel {
    Place(usize),
    Target(String),
}

fn unix_now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// Distance and bearing from the car, "as the crow flies".
fn from_here(fix: Option<Fix>, lat: f64, lon: f64) -> String {
    let Some(f) = fix else { return "No position: distance unknown".into() };
    let b = merc::bearing((f.lat, f.lon), (lat, lon));
    format!("{} {} ({b:.0}°) from here, as the crow flies", crate::units::cur().fmt_metres(merc::distance_m((f.lat, f.lon), (lat, lon))), merc::compass(b))
}

#[derive(Clone, Copy, Debug)]
struct Drag {
    start: (f32, f32),
    last: (f32, f32),
    moved: bool,
}

/// g-mapproc: OneAuto's way to its map reader: its socket, else root asked to start it (oneauto-power's `y`) and 3 s
/// for it to come up. Called on the tile thread, never the UI's.
fn reader() -> Connect {
    Arc::new(|| {
        let sock = Path::new(READER);
        if let Ok(s) = UnixStream::connect(sock) {
            return Ok(s);
        }
        crate::power::request(Path::new(crate::power::REQUEST_PATH), crate::power::Request::StartMaps)?;
        let end = Instant::now() + Duration::from_secs(3);
        loop {
            std::thread::sleep(Duration::from_millis(100));
            match UnixStream::connect(sock) {
                Err(e) if Instant::now() >= end => return Err(e),
                Err(_) => {}
                ok => return ok,
            }
        }
    })
}

/// The Map page's state (in the UI's View: tier 3, nothing made until `open`).
#[derive(Default)]
pub struct Map {
    tiles: Option<Tiles>,
    /// How the tile thread reaches the map reader (tests: one on a thread); None: root's process (`reader`).
    pub reader: Option<Connect>,
    /// The `maps` folders looked in (tests point it elsewhere); empty: `/run/media`'s.
    pub media: Option<PathBuf>,
    view: Option<View>,
    size: (u32, u32),
    /// The map follows the position (and turns with the heading if `heading_up`); a drag lets it go.
    pub follow: bool,
    pub heading_up: bool,
    /// The app's night state: vector maps are drawn in the night style.
    pub night: bool,
    /// `[map] label_language`: which names the vector maps' labels show.
    pub labels: oneauto_maps::proto::LabelLang,
    /// The knob holds the map (Move pushed): the arrows pan it and a turn zooms, until a push or Back.
    pub moving: bool,
    fix: Option<Fix>,
    drag: Option<Drag>,
    /// The first distance between two fingers, while they are down.
    pinch: Option<f32>,
    /// The picture must be made again; the overlay set again.
    dirty: bool,
    /// The last turn while moving, held while stopped.
    turn: f64,
    /// The view the picture was last made for: made again only when it changes or tiles come.
    drawn: Option<View>,
    /// Drag moves since the picture was made (it was moved instead), and pictures made (tests, the bench).
    slid: u32,
    pub made: u64,
    /// Theme.u at the last sync: the tap's reach.
    u: f32,
    /// The data partition (tests point it elsewhere); empty: /var/lib/oneauto.
    pub data: Option<PathBuf>,
    /// Root's request FIFO (tests: a file); empty: oneauto-power's.
    pub request: Option<PathBuf>,
    /// The saved places, read at their first use; this drive's track, from its first point.
    places: Option<Vec<Place>>,
    track: Option<Track>,
    pub sel: Option<Sel>,
    /// The place Places shows next.
    place_next: usize,
    /// A message for a few seconds: a place saved, a track exported, or why not.
    said: Option<(String, Instant)>,
    /// Where the last sync put each mark, for a tap.
    marks: Vec<(Sel, f32, f32)>,
    /// The layers hidden by their keys: aircraft, vessels, mesh nodes, APRS stations, radiosondes, the track.
    pub hidden: [bool; 6],
    /// The sources of targets (f-radio's cache, f-mesh's nodes: `Ui::add_map_layer`), and the demo's simulators.
    sources: Vec<Box<dyn Layer>>,
    sims: Vec<Sim>,
    targets: Vec<Target>,
    targets_at: Option<Instant>,
    /// Each sonde's trail (by id), newest last.
    trails: Vec<Trail>,
    /// Offline navigation (ui::navigate): the route, the destination and the next manoeuvre to draw; a route to fit
    /// on the page when its view exists.
    nav: Overlay,
    fit: Option<Vec<(f64, f64)>>,
}

impl Map {
    /// The page's own keys, for the knob's line: the turn, the right column, the detail panel's, then the strip's. While
    /// a route is made or followed (`mode` 1: the route card is up, 2: the banner; `nav`: their keys) the layers and the
    /// strip are not drawn, and the card's keys take their place (the follow key is not drawn under the card); idle
    /// (`mode` 0) the Navigate key leads the strip.
    pub fn controls(&self, mode: u8, nav: &[ButtonId]) -> Vec<ButtonId> {
        let busy = mode != 0;
        let panel: &[ButtonId] = match (&self.sel, busy) {
            (Some(Sel::Place(_)), false) => &[ButtonId::MapClose, ButtonId::MapHome, ButtonId::MapDelete, ButtonId::NavHere],
            (Some(Sel::Place(_)), true) => &[ButtonId::MapClose, ButtonId::MapHome, ButtonId::MapDelete],
            (Some(Sel::Target(_)), _) => &[ButtonId::MapClose],
            (None, _) => &[],
        };
        let layers: &[ButtonId] = if busy { &[] } else { &LAYER_KEYS };
        let follow: &[ButtonId] = if mode == 1 { &[] } else { &[ButtonId::MapFollow] };
        let strip: &[ButtonId] = if busy { &[] } else { &[ButtonId::MapMove, ButtonId::MapMark, ButtonId::MapPlaces, ButtonId::MapGpx] };
        [ButtonId::MapNorth].iter()
            .chain(layers)
            .chain(&[ButtonId::MapZoomIn, ButtonId::MapZoomOut])
            .chain(follow)
            .chain(panel)
            .chain(nav)
            .chain(strip)
            .copied()
            .collect()
    }

    pub fn data(&self) -> PathBuf {
        self.data.clone().unwrap_or_else(|| PathBuf::from(DATA))
    }

    /// The route and marks navigation draws (ui::navigate), changed only when they are.
    pub fn set_overlay(&mut self, o: Overlay) {
        if self.nav != o {
            self.nav = o;
            self.dirty = true;
        }
    }

    /// The route preview: the whole route shown above the card at the page's foot, north up (done once the view exists).
    pub fn fit_route(&mut self) {
        (self.fit, self.follow, self.heading_up, self.dirty) = (Some(self.nav.route.clone()), false, false, true);
    }

    /// Guidance began: the map follows the car, heading up, at a zoom where streets read.
    pub fn follow_car(&mut self) {
        (self.fit, self.follow, self.heading_up, self.dirty) = (None, true, true, true);
        let z = GUIDE_ZOOM.min(self.zooms().1);
        if let Some(v) = self.view.as_mut() {
            v.set_zoom(z);
        }
    }

    /// The saved place the detail panel shows, if one is picked.
    pub fn picked_place(&mut self) -> Option<Place> {
        match self.sel {
            Some(Sel::Place(i)) => self.places().get(i).cloned(),
            _ => None,
        }
    }

    /// A view with `pts` all between the page's top controls and the card at its foot, at the closest zoom that holds them.
    fn apply_fit(&mut self, pts: &[(f64, f64)]) {
        let (lo, hi) = self.zooms();
        let Some(v0) = self.view.filter(|_| !pts.is_empty()) else { return };
        let min = |f: fn(&(f64, f64)) -> f64| pts.iter().map(f).fold(f64::INFINITY, f64::min);
        let max = |f: fn(&(f64, f64)) -> f64| pts.iter().map(f).fold(f64::NEG_INFINITY, f64::max);
        let (clat, clon) = ((min(|p| p.0) + max(|p| p.0)) / 2.0, (min(|p| p.1) + max(|p| p.1)) / 2.0);
        let (w, h) = (f64::from(v0.w), f64::from(v0.h));
        for z in (lo..=hi).rev() {
            let mut v = View::new(clat, clon, z, v0.w, v0.h);
            v.pan(0.0, -0.11 * h);
            let inside = |p: &(f64, f64)| {
                let (x, y) = v.to_screen(p.0, p.1);
                (0.1 * w..=0.9 * w).contains(&x) && (0.2 * h..=0.58 * h).contains(&y)
            };
            if z == lo || pts.iter().all(inside) {
                self.view = Some(v);
                return;
            }
        }
    }

    fn say(&mut self, text: impl Into<String>) {
        self.said = Some((text.into(), Instant::now()));
        self.dirty = true;
    }

    pub fn places(&mut self) -> &mut Vec<Place> {
        let path = self.data().join(PLACES_FILE);
        self.places.get_or_insert_with(|| places::load_places(&path))
    }

    fn save_places(&mut self) {
        let path = self.data().join(PLACES_FILE);
        let saved = places::save_places(&path, self.places());
        if let Err(e) = saved {
            self.say(format!("Places not saved: {e}"));
        }
    }

    /// Mark here: a favourite where the car is (else at the map's centre), named in turn; shown picked.
    fn mark(&mut self) {
        let Some((lat, lon)) = self.fix.map(|f| (f.lat, f.lon)).or_else(|| self.view.map(|v| v.centre())) else { return };
        let list = self.places();
        if list.len() >= places::PLACES {
            return self.say(format!("{} places saved: delete one first", places::PLACES));
        }
        let name = format!("Place {}", list.len() + 1);
        list.push(Place { name: name.clone(), lat, lon, home: false });
        let i = list.len() - 1;
        self.save_places();
        self.sel = Some(Sel::Place(i));
        self.say(format!("Saved {name}"));
    }

    /// Places: the next saved place (home first), picked and the map moved to it.
    fn next_place(&mut self) {
        let next = self.place_next;
        let list = self.places();
        let order: Vec<(usize, f64, f64)> = list.iter().enumerate().filter(|p| p.1.home).chain(list.iter().enumerate().filter(|p| !p.1.home)).map(|(i, p)| (i, p.lat, p.lon)).collect();
        let Some(&(i, lat, lon)) = order.get(next % order.len().max(1)) else {
            return self.say("No saved places: Mark here saves where you are");
        };
        self.place_next += 1;
        self.sel = Some(Sel::Place(i));
        if let Some(v) = self.view_mut() {
            v.set_centre(lat, lon);
        }
        self.follow = false;
    }

    fn set_home(&mut self, i: usize) {
        for (k, p) in self.places().iter_mut().enumerate() {
            p.home = k == i;
        }
        self.save_places();
    }

    fn delete(&mut self, i: usize) {
        if i < self.places().len() {
            self.places().remove(i);
        }
        self.sel = None;
        self.save_places();
    }

    /// GPX: this drive's track, `track-<start>.gpx`, saved on the data partition, then root asked to copy it to the
    /// first USB drive's `oneauto-tracks/` (oneauto-power's `x`, g-mapproc): USB drives are read-only for OneAuto
    /// (R147), and stay so. The key press is the maintainer's say-so.
    // shortcut: written on the UI thread (20,000 points are about 1.5 MB, into the page cache); move it to a thread
    // if a slow card shows a stall.
    fn export(&mut self) {
        let Some(track) = self.track.as_ref().filter(|t| !t.points.is_empty()) else {
            return self.say("No track yet: it starts when the car moves");
        };
        let media = self.media.clone().unwrap_or_else(|| PathBuf::from(MEDIA));
        let usb = std::fs::read_dir(&media).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("usb"))).min();
        if usb.is_none() {
            return self.say("No USB drive to save the track to");
        }
        let start = places::iso(track.points[0].2);
        let name = format!("track-{}.gpx", start.replace([':', '-'], ""));
        let gpx = track.gpx(&format!("OneAuto drive {start}"));
        let dir = self.data().join(TRACKS_DIR);
        if let Err(e) = std::fs::create_dir_all(&dir).and_then(|()| oneauto_data::write_atomic(&dir.join(&name), gpx.as_bytes())) {
            return self.say(format!("Track not saved: {e}"));
        }
        // The newest kept (the names sort by time); root copies the newest.
        let mut all: Vec<PathBuf> = std::fs::read_dir(&dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "gpx")).collect();
        all.sort();
        all.iter().rev().skip(TRACKS).for_each(|p| {
            let _ = std::fs::remove_file(p);
        });
        let request = self.request.clone().unwrap_or_else(|| PathBuf::from(crate::power::REQUEST_PATH));
        match crate::power::request(&request, crate::power::Request::CopyTrack) {
            Ok(()) => self.say(format!("Track saved: {name}, copied to the USB drive's oneauto-tracks folder")),
            Err(e) => self.say(format!("Track saved on the unit ({name}), not on the USB drive: {e}")),
        }
    }

    /// A source of targets for the layers (f-radio's aircraft and vessels, f-mesh's nodes).
    pub fn add_layer(&mut self, layer: Box<dyn Layer>) {
        self.sources.push(layer);
        self.targets_at = None;
    }

    /// The demo on: simulated aircraft, vessels and mesh nodes around the car (else the map's centre); off: gone.
    fn demo(&mut self, on: bool) {
        if on == !self.sims.is_empty() {
            return;
        }
        self.sims.clear();
        if on {
            let centre = self.fix.map(|f| (f.lat, f.lon)).or_else(|| self.view.map(|v| v.centre())).unwrap_or((13.0, 80.0));
            self.sims = KINDS.iter().map(|&k| Sim::new(k, centre, Instant::now())).collect();
        }
        self.targets_at = None;
    }

    /// The targets now, from every source and simulator, those gone dropped (read at most each `TARGETS_EVERY`).
    fn read_targets(&mut self, now: Instant) {
        if self.targets_at.is_some_and(|t| now.duration_since(t) < TARGETS_EVERY) || (self.sources.is_empty() && self.sims.is_empty() && self.targets.is_empty()) {
            return;
        }
        let mut all: Vec<Target> = self.sims.iter_mut().flat_map(|s| s.targets(now)).collect();
        all.extend(self.sources.iter_mut().flat_map(|s| s.targets(now)));
        all.retain(|t| !t.gone(now));
        // A sonde's trail grows when it moved; one that is gone loses it.
        self.trails.retain(|t| all.iter().any(|a| a.id == t.0));
        for t in all.iter().filter(|t| t.kind == Kind::Sonde && !t.stale(now)) {
            let i = self.trails.iter().position(|x| x.0 == t.id).unwrap_or_else(|| {
                self.trails.push((t.id.clone(), Vec::new()));
                self.trails.len() - 1
            });
            let trail = &mut self.trails[i].1;
            if trail.last().is_none_or(|l| (l.0, l.1) != (t.lat, t.lon)) {
                trail.push((t.lat, t.lon, 0));
                if trail.len() > TRAIL {
                    trail.remove(0);
                }
            }
        }
        (self.targets, self.targets_at, self.dirty) = (all, Some(now), true);
    }

    /// The targets the page shows (tests).
    pub fn targets(&self) -> &[Target] {
        &self.targets
    }

    /// A tap at (x, y): the nearest mark within reach, else nothing picked.
    fn pick(&mut self, x: f32, y: f32) {
        let reach = PICK_PX * self.u.max(1.0);
        self.sel = self.marks.iter().map(|(s, mx, my)| (s, (mx - x).hypot(my - y))).filter(|m| m.1 <= reach).min_by(|a, b| a.1.total_cmp(&b.1)).map(|m| m.0.clone());
        self.dirty = true;
    }

    /// The page shown: the tile thread started (it lists the map files and has the reader open them), or asked to
    /// look again (a drive plugged in since): never a file opened here, on the UI thread.
    pub fn open(&mut self) {
        match &self.tiles {
            Some(t) => t.look(),
            None => {
                let media = self.media.clone().unwrap_or_else(|| PathBuf::from(MEDIA));
                self.tiles = Some(Tiles::start(media, tiles::BUDGET, self.reader.clone().unwrap_or_else(reader)));
            }
        }
        if self.view.is_none_or(|_| self.fix.is_some()) {
            self.follow = true;
        }
        self.dirty = true;
    }

    fn zooms(&self) -> (u8, u8) {
        let max = self.tiles.as_ref().map_or(18, |t| t.zooms().1);
        (MIN_ZOOM, (max + OVERZOOM).clamp(MIN_ZOOM, MAX_ZOOM))
    }

    /// The view, made once the page's size is known and the files are opened: on the position, else the first map's
    /// centre, else India.
    fn view_mut(&mut self) -> Option<&mut View> {
        let (w, h) = self.size;
        if self.view.is_none() && w > 0 && h > 0 && self.tiles.as_ref().is_some_and(Tiles::ready) {
            let first = self.tiles.as_ref().and_then(|t| t.files.first()).map(|f| (f.center.2, f.center.1, f.center.0.max(MIN_ZOOM)));
            let (lat, lon, z) = match self.fix {
                Some(f) => (f.lat, f.lon, START_ZOOM),
                None => first.unwrap_or((22.0, 79.0, 5)),
            };
            self.view = Some(View::new(lat, lon, z.min(self.zooms().1), w, h));
        }
        self.view.as_mut()
    }

    pub fn zoom(&mut self, by: i32) {
        let (lo, hi) = self.zooms();
        if let Some(v) = self.view_mut() {
            let z = (i32::from(v.z) + by).clamp(i32::from(lo), i32::from(hi)) as u8;
            if z != v.z {
                v.set_zoom(z);
                self.dirty = true;
            }
        }
    }

    fn pan(&mut self, dx: f64, dy: f64) {
        if let Some(v) = self.view_mut() {
            v.pan(dx, dy);
            self.follow = false;
            self.dirty = true;
        }
    }

    /// One of the page's keys pressed; false if it is not the page's.
    pub fn button(&mut self, b: ButtonId) -> bool {
        match b {
            ButtonId::MapZoomIn => self.zoom(1),
            ButtonId::MapZoomOut => self.zoom(-1),
            ButtonId::MapFollow => self.follow = true,
            ButtonId::MapNorth => self.heading_up = !self.heading_up,
            ButtonId::MapMove => self.moving = !self.moving,
            ButtonId::MapMark => self.mark(),
            ButtonId::MapPlaces => self.next_place(),
            ButtonId::MapGpx => self.export(),
            ButtonId::MapClose => self.sel = None,
            b if LAYER_KEYS.contains(&b) => {
                let i = LAYER_KEYS.iter().position(|&k| k == b).unwrap_or(0);
                self.hidden[i] = !self.hidden[i];
            }
            ButtonId::MapHome | ButtonId::MapDelete => {
                if let Some(Sel::Place(i)) = self.sel {
                    if b == ButtonId::MapHome { self.set_home(i) } else { self.delete(i) }
                }
            }
            _ => return false,
        }
        self.dirty = true;
        true
    }

    /// A key while the knob holds the map: the arrows pan, a turn zooms, a push or Back lets go. False: not taken.
    pub fn key(&mut self, k: UiKey) -> bool {
        if !self.moving {
            return false;
        }
        let (w, h) = (f64::from(self.size.0) * KEY_PAN, f64::from(self.size.1) * KEY_PAN);
        match k {
            UiKey::Up => self.pan(0.0, h),
            UiKey::Down => self.pan(0.0, -h),
            UiKey::Left => self.pan(w, 0.0),
            UiKey::Right => self.pan(-w, 0.0),
            UiKey::Next => self.zoom(1),
            UiKey::Prev => self.zoom(-1),
            UiKey::Enter | UiKey::Back => self.moving = false,
            _ => {
                self.moving = false;
                return false;
            }
        }
        self.dirty = true;
        true
    }

    /// Two fingers `dist` pixels apart (None: fewer than two down): spread or pinched far enough, a zoom level.
    pub fn pinch(&mut self, dist: Option<f32>) {
        let (Some(d), Some(from)) = (dist, self.pinch) else {
            self.pinch = dist.filter(|d| *d > 0.0);
            return;
        };
        self.drag = None; // two fingers zoom; they don't pan
        if d / from >= PINCH_STEP {
            self.zoom(1);
            self.pinch = Some(d);
        } else if from / d >= PINCH_STEP {
            self.zoom(-1);
            self.pinch = Some(d);
        }
    }

    pub fn event(&mut self, e: Ev) {
        match e {
            Ev::Resized(w, h) => {
                let size = (w.max(0.0) as u32, h.max(0.0) as u32);
                if size != self.size {
                    self.size = size;
                    if let Some(v) = self.view.as_mut() {
                        (v.w, v.h) = size;
                    }
                    self.dirty = true;
                }
            }
            Ev::Pressed(x, y) => self.drag = Some(Drag { start: (x, y), last: (x, y), moved: false }),
            Ev::Moved(x, y) => {
                let Some(mut d) = self.drag else { return };
                d.moved |= (x - d.start.0).hypot(y - d.start.1) >= TAP_PX;
                if d.moved {
                    self.pan(f64::from(x - d.last.0), f64::from(y - d.last.1));
                    d.last = (x, y);
                }
                self.drag = Some(d);
            }
            Ev::Released(x, y) => match self.drag.take() {
                Some(d) if !d.moved => self.pick(x, y),
                // The picture moved during the drag is made again where it stopped.
                Some(_) => self.dirty = true,
                None => {}
            },
        }
    }

    /// The position from the store (each Drive tick, whatever the page): followed if following, and a point of this
    /// drive's track each `places::STEP_M` moved.
    pub fn set_fix(&mut self, fix: Option<Fix>) {
        if fix == self.fix {
            return;
        }
        self.fix = fix;
        self.dirty = true;
        if let Some(f) = fix.filter(|f| !f.stale) {
            let path = self.data().join(TRACK_FILE);
            self.track.get_or_insert_with(|| Track::new(Some(path))).add(f.lat, f.lon, unix_now());
        }
    }

    /// This drive's track (tests).
    pub fn track(&self) -> Option<&Track> {
        self.track.as_ref()
    }

    /// Each frame while the page shows: the tiles decoded since, the view following the position, the picture made
    /// again if anything changed, and the overlay's properties.
    pub fn sync(&mut self, app: &App, demo: bool) {
        self.demo(demo);
        self.read_targets(Instant::now());
        // Vector maps in the day or the night style (the tile cache keeps both).
        let style = if self.night { oneauto_maps::proto::Style::Night } else { oneauto_maps::proto::Style::Day };
        if let Some(t) = self.tiles.as_mut().filter(|t| t.style() != style) {
            t.set_style(style);
            self.dirty = true;
        }
        if let Some(t) = self.tiles.as_mut().filter(|t| t.labels() != self.labels) {
            t.set_labels(self.labels);
            self.dirty = true;
        }
        let fresh = self.tiles.as_mut().is_some_and(Tiles::poll);
        if self.said.as_ref().is_some_and(|s| s.1.elapsed() >= SAID_FOR) {
            (self.said, self.dirty) = (None, true);
        }
        if !(self.dirty || fresh) {
            return;
        }
        self.dirty = false;
        // The files' zooms known now (or changed, a file refused): the view kept within them.
        let hi = self.zooms().1;
        if let Some(v) = self.view.as_mut().filter(|v| v.z > hi) {
            v.set_zoom(hi);
        }
        if self.fit.is_some() && self.view_mut().is_some() {
            let pts = self.fit.take().unwrap_or_default();
            self.apply_fit(&pts);
        }
        let (follow, heading_up, fix) = (self.follow, self.heading_up, self.fix);
        if let Some(h) = fix.and_then(|f| f.heading) {
            self.turn = h;
        }
        let turn = if heading_up { self.turn } else { 0.0 };
        let Some(v) = self.view_mut() else { return };
        if let (true, Some(f)) = (follow, fix) {
            v.set_centre(f.lat, f.lon);
        }
        v.rot = turn;
        let view = *v;
        let d = app.global::<MapData>();
        // A drag moves the last picture (whole pixels; the page's ground shows at the edge it uncovers) and makes it
        // again every DRAG_REDRAW moves; tiles that came meanwhile show then.
        let dragging = self.drag.is_some_and(|g| g.moved);
        let slide = self.drawn.filter(|p| dragging && self.slid < DRAG_REDRAW && *p != view && (p.z, p.rot, p.w, p.h) == (view.z, view.rot, view.w, view.h));
        if let Some(p) = slide {
            let (lat, lon) = p.centre();
            let (sx, sy) = view.to_screen(lat, lon);
            d.set_picture_x((sx - f64::from(view.w) / 2.0).round() as f32);
            d.set_picture_y((sy - f64::from(view.h) / 2.0).round() as f32);
            self.slid += 1;
        } else if fresh || self.drawn != Some(view) {
            let mut buf = SharedPixelBuffer::<Rgb8Pixel>::new(view.w, view.h);
            if let Some(t) = self.tiles.as_mut() {
                let src = view.z.min(t.zooms().1);
                view.draw(buf.make_mut_bytes(), src, |k, ask| t.get(k, ask));
            }
            d.set_picture(Image::from_rgb8(buf));
            d.set_picture_x(0.0);
            d.set_picture_y(0.0);
            (self.drawn, self.slid, self.made) = (Some(view), 0, self.made + 1);
        }
        self.u = app.global::<Theme>().get_u();
        self.overlay(app, &view);
        let mpp = view.metres_per_px();
        let u = crate::units::cur();
        let (bar, text) = if u.dist == crate::units::Dist::Km { merc::scale_bar(mpp, SCALE_PX * f64::from(app.global::<Theme>().get_u())) } else { u.scale_bar(mpp, SCALE_PX * f64::from(app.global::<Theme>().get_u())) };
        d.set_scale_w(bar as f32);
        d.set_scale_text(text.into());
        d.set_follow(follow && fix.is_some());
        d.set_heading_up(heading_up);
        d.set_moving(self.moving);
        match fix {
            Some(f) => {
                let (x, y) = view.to_screen(f.lat, f.lon);
                d.set_me(true);
                d.set_me_x(x as f32);
                d.set_me_y(y as f32);
                d.set_me_glyph(marker(f.heading.map(|h| h - turn)).into());
                d.set_me_stale(f.stale);
                d.set_accuracy((f.acc_m / mpp) as f32);
                d.set_line1(u.fmt_coords(f.lat, f.lon).into());
                let speed = f.kph.map(|k| format!(" · {}", u.fmt_speed(k))).unwrap_or_default();
                d.set_line2(format!("{} · ±{}{speed}{}", merc::dm(f.lat, f.lon), u.fmt_metres(f.acc_m), if f.stale { " · old fix" } else { "" }).into());
            }
            None => {
                d.set_me(false);
                let (lat, lon) = view.centre();
                d.set_line1("No position: no GNSS fix".into());
                d.set_line2(format!("Map centre {}", merc::dm(lat, lon)).into());
            }
        }
        let note = match self.tiles.as_ref() {
            _ if self.said.is_some() => self.said.as_ref().map(|s| s.0.clone()).unwrap_or_default(),
            Some(t) if !t.refused.is_empty() => {
                let (path, why) = &t.refused[0];
                format!("{} can't be read: {why}", path.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned()))
            }
            Some(t) if t.synthetic() => "No map file: put a .pmtiles map in a maps folder on a USB drive".into(),
            _ => String::new(),
        };
        d.set_note(SharedString::from(note));
        d.set_attribution(self.tiles.as_ref().map_or(String::new(), Tiles::attribution).into());
    }

    /// The marks (saved places), the track line and the detail panel, for `view`.
    fn overlay(&mut self, app: &App, view: &View) {
        let d = app.global::<MapData>();
        let (fix, sel) = (self.fix, self.sel.clone());
        let mut marks = Vec::new();
        let mut at = Vec::new();
        for (i, p) in self.places().iter().enumerate() {
            let (x, y) = view.to_screen(p.lat, p.lon);
            if (-50.0..f64::from(view.w) + 50.0).contains(&x) && (-50.0..f64::from(view.h) + 50.0).contains(&y) {
                let picked = sel == Some(Sel::Place(i));
                marks.push(MapMark { x: x as f32, y: y as f32, kind: i32::from(p.home), label: p.name.as_str().into(), glyph: glyph(i32::from(p.home), None).into(), faded: false, selected: picked });
                at.push((Sel::Place(i), x as f32, y as f32));
            }
        }
        let now = Instant::now();
        for t in &self.targets {
            let k = layer_of(t.kind);
            // The marks' kinds: 2 an aircraft, 3 a vessel, 4 a mesh node, 7 an APRS station, 8 a radiosonde.
            let mk = if k < 3 { k as i32 + 2 } else { k as i32 + 4 };
            let (x, y) = view.to_screen(t.lat, t.lon);
            if self.hidden[k] || !(-50.0..f64::from(view.w) + 50.0).contains(&x) || !(-50.0..f64::from(view.h) + 50.0).contains(&y) {
                continue;
            }
            let picked = sel.as_ref() == Some(&Sel::Target(t.id.clone()));
            let glyph = glyph(mk, t.heading.map(|h| h - view.rot));
            marks.push(MapMark { x: x as f32, y: y as f32, kind: mk, label: t.label().into(), glyph: glyph.into(), faded: t.stale(now), selected: picked });
            at.push((Sel::Target(t.id.clone()), x as f32, y as f32));
        }
        // Navigation: the destination's flag, and the next manoeuvre's point ringed.
        let guiding = !self.nav.route.is_empty();
        for (kind, (lat, lon), label, ring) in self.nav.dest.iter().map(|d| (5, (d.0, d.1), d.2.clone(), false)).chain(self.nav.next.iter().map(|n| (6, *n, String::new(), true))) {
            let (x, y) = view.to_screen(lat, lon);
            marks.push(MapMark { x: x as f32, y: y as f32, kind, label: label.into(), glyph: glyph(kind, None).into(), faded: false, selected: ring });
        }
        d.set_route(line(view, &self.nav.route.iter().map(|p| (p.0, p.1, 0)).collect::<Vec<_>>()).into());
        self.marks = at;
        d.set_marks(ModelRc::new(VecModel::from(marks)));
        d.set_trails(if self.hidden[4] { String::new() } else { self.trails.iter().map(|t| line(view, &t.1)).collect::<Vec<_>>().join(" ") }.into());
        d.set_track(self.track.as_ref().filter(|_| !self.hidden[5] && !guiding).map_or(String::new(), |t| line(view, &t.points)).into());
        d.set_layers(ModelRc::new(VecModel::from(self.hidden.iter().map(|h| !h).collect::<Vec<bool>>())));
        let (title, text, place) = match &sel {
            Some(Sel::Place(i)) => match self.places().get(*i) {
                Some(p) => (format!("{}{}", p.name, if p.home { " · Home" } else { "" }), format!("{}\n{}\n{}", crate::units::cur().fmt_coords(p.lat, p.lon), merc::dm(p.lat, p.lon), from_here(fix, p.lat, p.lon)), true),
                None => (String::new(), String::new(), false),
            },
            Some(Sel::Target(id)) => match self.targets.iter().find(|t| &t.id == id) {
                Some(t) => (t.label(), target_text(t, fix, now), false),
                None => ("Out of range".into(), "Not heard for a while: it has gone from the list".into(), false),
            },
            None => (String::new(), String::new(), false),
        };
        d.set_sel(!title.is_empty());
        d.set_sel_title(title.into());
        d.set_sel_text(text.into());
        d.set_sel_place(place);
    }

    /// The view now (tests, the renders).
    pub fn view(&self) -> Option<View> {
        self.view
    }

    /// The tile store: the files read and refused (tests).
    pub fn tiles(&self) -> Option<&Tiles> {
        self.tiles.as_ref()
    }

    /// Tiles still being decoded, or a picture still to make (tests, the renders).
    pub fn waiting(&self) -> bool {
        self.dirty || self.tiles.as_ref().is_some_and(Tiles::waiting)
    }
}

/// A target's detail lines: what it is and how it moves, when it was last heard, and where it is from the car.
fn target_text(t: &Target, fix: Option<Fix>, now: Instant) -> String {
    let kind = match t.kind {
        Kind::Aircraft => "Aircraft",
        Kind::Vessel => "Vessel",
        Kind::Node => "Mesh node",
        Kind::Station => "APRS station",
        Kind::Sonde => "Radiosonde",
    };
    let mut first = format!("{kind} {}", t.id);
    if let Some(a) = t.alt_m {
        first += &format!(" · {}", crate::units::cur().fmt_alt(a));
    }
    if let Some(s) = t.speed_kph {
        first += &format!(" · {}", crate::units::cur().fmt_speed(s));
    }
    if let Some(h) = t.heading {
        first += &format!(" · heading {h:03.0}°");
    }
    let age = layers::age_text(t.age(now));
    let heard = if t.stale(now) { format!("Not heard for {age}") } else { format!("Heard {age} ago") };
    format!("{first}\n{heard} · {}\n{}", merc::dm(t.lat, t.lon), from_here(fix, t.lat, t.lon))
}

/// The track as path commands in the page's pixels: points under 3 px from the last drawn left out, at most
/// `LINE_POINTS` of them (the newest kept).
fn line(view: &View, points: &[(f64, f64, i64)]) -> String {
    let mut out: Vec<(f64, f64)> = Vec::new();
    for p in points.iter().rev() {
        let (x, y) = view.to_screen(p.0, p.1);
        if out.last().is_none_or(|l| (l.0 - x).hypot(l.1 - y) >= 3.0) {
            out.push((x, y));
            if out.len() >= LINE_POINTS {
                break;
            }
        }
    }
    if out.len() < 2 {
        return String::new();
    }
    let mut s = String::with_capacity(out.len() * 14);
    for (i, (x, y)) in out.iter().enumerate() {
        s += &format!("{} {x:.0} {y:.0} ", if i == 0 { 'M' } else { 'L' });
    }
    s
}

/// A mark's glyph in a 28×28 box: 0 a place's pin, 1 home's house; 2 an aircraft, 3 a vessel (turned to `dir`, degrees
/// clockwise from the screen's up), 4 a mesh node.
fn glyph(kind: i32, dir: Option<f64>) -> String {
    let pts: &[(f64, f64)] = match kind {
        0 => return "M 14 27 L 7.5 15.5 A 7.5 7.5 0 1 1 20.5 15.5 Z".into(),
        1 => &[(14.0, 3.0), (26.0, 13.0), (22.0, 13.0), (22.0, 25.0), (6.0, 25.0), (6.0, 13.0), (2.0, 13.0)],
        2 => &[(14.0, 1.5), (16.0, 9.0), (26.0, 15.0), (26.0, 17.5), (16.0, 14.5), (15.5, 21.0), (19.0, 24.0), (19.0, 26.0), (14.0, 24.5), (9.0, 26.0), (9.0, 24.0), (12.5, 21.0), (12.0, 14.5), (2.0, 17.5), (2.0, 15.0), (12.0, 9.0)],
        3 => &[(14.0, 2.0), (20.0, 9.0), (20.0, 25.0), (8.0, 25.0), (8.0, 9.0)],
        // The destination's flag; the next manoeuvre's point (a round dot, ringed by the page).
        5 => &[(5.0, 2.0), (23.0, 8.0), (8.0, 14.0), (8.0, 26.0), (5.0, 26.0)],
        6 => &[(14.0, 6.0), (19.0, 8.0), (22.0, 14.0), (19.0, 20.0), (14.0, 22.0), (9.0, 20.0), (6.0, 14.0), (9.0, 8.0)],
        // An APRS station: a mast with its signal; a radiosonde: a balloon over its payload.
        7 => &[(14.0, 2.0), (22.0, 24.0), (17.0, 24.0), (14.0, 14.0), (11.0, 24.0), (6.0, 24.0)],
        8 => &[(14.0, 1.5), (19.0, 3.5), (22.0, 8.5), (21.0, 14.0), (16.0, 18.5), (16.0, 21.0), (17.5, 21.0), (17.5, 26.0), (10.5, 26.0), (10.5, 21.0), (12.0, 21.0), (12.0, 18.5), (7.0, 14.0), (6.0, 8.5), (9.0, 3.5)],
        _ => &[(14.0, 3.0), (25.0, 14.0), (14.0, 25.0), (3.0, 14.0)],
    };
    let (s, c) = dir.unwrap_or(0.0).to_radians().sin_cos();
    let mut out = String::new();
    for (i, (x, y)) in pts.iter().enumerate() {
        let (dx, dy) = (x - 14.0, y - 14.0);
        out += &format!("{} {:.1} {:.1} ", if i == 0 { 'M' } else { 'L' }, 14.0 + dx * c - dy * s, 14.0 + dx * s + dy * c);
    }
    out + "Z"
}

/// The position marker in a 40×40 box: an arrow pointing `dir` degrees clockwise from the screen's up, or a dot.
fn marker(dir: Option<f64>) -> String {
    let Some(dir) = dir else { return "M 20 10 A 10 10 0 1 1 19.99 10 Z".into() };
    let at = |deg: f64, r: f64| {
        let a = (dir + deg).to_radians();
        format!("{:.1} {:.1}", 20.0 + r * a.sin(), 20.0 - r * a.cos())
    };
    format!("M {} L {} L {} L {} Z", at(0.0, 17.0), at(140.0, 14.0), at(180.0, 6.0), at(220.0, 14.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store(lat: f64, lon: f64, heading: f64, kph: f64, at: Instant) -> Store {
        let mut s = Store::default();
        for (c, v) in [(Chan::Lat, lat), (Chan::Lon, lon), (Chan::Heading, heading), (Chan::PosSpeed, kph), (Chan::Sats, 12.0)] {
            s.publish(c, v, at, oneauto_sensors::chan::Src::Gnss);
        }
        s
    }

    #[test]
    fn the_fix_comes_from_the_channel_store() {
        let now = Instant::now();
        let f = Fix::read(&store(13.0, 80.0, 90.0, 40.0, now), now).unwrap();
        assert_eq!((f.lat, f.lon, f.heading, f.kph, f.acc_m, f.stale), (13.0, 80.0, Some(90.0), Some(40.0), 5.0, false));
        assert_eq!(Fix::read(&store(13.0, 80.0, 90.0, 1.0, now), now).unwrap().heading, None, "standing still: no heading");
        let later = now + std::time::Duration::from_secs(5);
        assert!(Fix::read(&store(13.0, 80.0, 90.0, 40.0, now), later).unwrap().stale);
        assert_eq!(Fix::read(&store(13.0, 80.0, 90.0, 40.0, now), now + std::time::Duration::from_secs(11)), None, "absent");
        assert_eq!(Fix::read(&store(95.0, 80.0, 0.0, 0.0, now), now), None, "not a position");
        assert_eq!(Fix::read(&Store::default(), now), None);
    }

    #[test]
    fn drag_pans_a_tap_does_not_and_keys_pan_while_held() {
        let mut m = Map { size: (400, 300), media: Some(std::env::temp_dir().join("oneauto-no-media")), data: Some(dir("drag")), ..Default::default() };
        opened(&mut m);
        m.set_fix(Some(Fix { lat: 13.0, lon: 80.0, heading: None, kph: None, acc_m: 5.0, stale: false }));
        let v0 = m.view_mut().map(|v| *v).unwrap();
        assert!(m.follow);
        for e in [Ev::Pressed(100.0, 100.0), Ev::Moved(105.0, 100.0), Ev::Released(105.0, 100.0)] {
            m.event(e);
        }
        assert_eq!(m.view.unwrap(), v0, "a tap moves nothing");
        for e in [Ev::Pressed(100.0, 100.0), Ev::Moved(130.0, 100.0), Ev::Moved(150.0, 90.0), Ev::Released(150.0, 90.0)] {
            m.event(e);
        }
        let v1 = m.view.unwrap();
        assert!(!m.follow, "a drag lets the position go");
        assert!((v0.x - v1.x - 50.0).abs() < 1e-9 && (v1.y - v0.y - 10.0).abs() < 1e-9, "the ground follows the finger");
        assert!(!m.key(UiKey::Up), "not held: the arrows move the focus");
        assert!(m.button(ButtonId::MapMove) && m.moving);
        assert!(m.key(UiKey::Right) && m.key(UiKey::Next));
        assert_eq!(m.view.unwrap().z, v1.z + 1);
        assert!(m.key(UiKey::Back) && !m.moving);
        m.button(ButtonId::MapFollow);
        assert!(m.follow);
        // Two fingers spread to 1.6 times their distance: a level in; pinched back: a level out.
        let z = m.view.unwrap().z;
        m.pinch(Some(100.0));
        m.pinch(Some(170.0));
        assert_eq!(m.view.unwrap().z, z + 1);
        m.pinch(Some(100.0));
        assert_eq!(m.view.unwrap().z, z);
        m.pinch(None);
        for _ in 0..30 {
            m.zoom(1);
        }
        assert_eq!(m.view.unwrap().z, MAX_ZOOM, "synthetic tiles to 18, enlarged to the most");
    }

    /// The page opened and its files listed (none here: no reader is asked).
    fn opened(m: &mut Map) {
        m.open();
        for _ in 0..1000 {
            let t = m.tiles.as_mut().unwrap();
            t.poll();
            if t.ready() {
                return;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        panic!("the tile thread never listed the files");
    }

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("oneauto-map-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    const AT: Fix = Fix { lat: 13.0, lon: 80.0, heading: None, kph: None, acc_m: 5.0, stale: false };

    /// Mark here saves a place where the car is (kept on the data partition), Places walks them home first, a tap
    /// picks one, Set as home and Delete change the file; the track grows as the car moves and goes to the USB drive
    /// as GPX.
    #[test]
    fn places_track_and_gpx() {
        let (data, media) = (dir("data"), dir("media"));
        let mut m = Map { size: (400, 300), data: Some(data.clone()), media: Some(media.clone()), u: 1.0, ..Default::default() };
        opened(&mut m);
        m.set_fix(Some(AT));
        m.button(ButtonId::MapMark);
        m.set_fix(Some(Fix { lat: 13.01, ..AT }));
        m.button(ButtonId::MapMark);
        assert_eq!(m.sel, Some(Sel::Place(1)));
        assert_eq!(std::fs::read_to_string(data.join(PLACES_FILE)).unwrap(), "fav 13.000000 80.000000 Place 1\nfav 13.010000 80.000000 Place 2\n");
        m.button(ButtonId::MapHome);
        m.button(ButtonId::MapClose);
        assert_eq!(m.sel, None);
        m.button(ButtonId::MapPlaces);
        assert_eq!(m.sel, Some(Sel::Place(1)), "home first");
        assert!(!m.follow && (m.view.unwrap().centre().0 - 13.01).abs() < 1e-6, "the map moved to it");
        m.button(ButtonId::MapPlaces);
        assert_eq!(m.sel, Some(Sel::Place(0)));
        // A tap near a place's mark picks it, a tap on nothing lets go (marks are placed by the overlay).
        m.marks = vec![(Sel::Place(0), 100.0, 100.0)];
        m.event(Ev::Pressed(110.0, 112.0));
        m.event(Ev::Released(110.0, 112.0));
        assert_eq!(m.sel, Some(Sel::Place(0)));
        m.event(Ev::Pressed(300.0, 250.0));
        m.event(Ev::Released(300.0, 250.0));
        assert_eq!(m.sel, None);
        m.sel = Some(Sel::Place(0));
        m.button(ButtonId::MapDelete);
        let mut again = Map { data: Some(data.clone()), ..Default::default() };
        assert_eq!(again.places().iter().map(|p| (p.name.as_str(), p.home)).collect::<Vec<_>>(), [("Place 2", true)], "read back");
        // The track: a point each 10 m moved (two so far: the two fixes), written as it goes.
        assert_eq!(m.track().unwrap().points.len(), 2);
        m.set_fix(Some(Fix { lat: 13.010_05, ..AT }));
        assert_eq!(m.track().unwrap().points.len(), 2, "5 m: no point");
        assert_eq!(std::fs::read_to_string(data.join(TRACK_FILE)).unwrap().lines().count(), 2);
        // GPX: no USB drive, then one: saved on the data partition and root asked (its FIFO a file here) to copy it;
        // OneAuto never writes the drive.
        m.button(ButtonId::MapGpx);
        assert_eq!(m.said.as_ref().unwrap().0, "No USB drive to save the track to");
        std::fs::create_dir_all(media.join("usb-1")).unwrap();
        std::fs::write(data.join("request"), b"").unwrap();
        m.request = Some(data.join("request"));
        m.button(ButtonId::MapGpx);
        let saved: Vec<_> = std::fs::read_dir(data.join(TRACKS_DIR)).unwrap().flatten().collect();
        assert_eq!(saved.len(), 1);
        assert!(std::fs::read_to_string(saved[0].path()).unwrap().contains("<trkpt lat=\"13.010000\" lon=\"80.000000\">"));
        assert_eq!(std::fs::read(data.join("request")).unwrap(), b"x", "root asked to copy it");
        let said = &m.said.as_ref().unwrap().0;
        assert!(said.starts_with("Track saved: track-") && said.ends_with("copied to the USB drive's oneauto-tracks folder"), "{said}");
        assert!(!media.join("usb-1/oneauto-tracks").exists());
    }

    /// The demo's simulators put aircraft, vessels and mesh nodes around the car; a tap picks one; the layer keys hide
    /// them; another source (f-radio's, f-mesh's) adds its own; the demo off takes the simulated ones away.
    #[test]
    fn layers_show_targets_from_the_simulator_and_sources() {
        let mut m = Map { size: (400, 300), media: Some(dir("layers-media")), data: Some(dir("layers")), u: 1.0, ..Default::default() };
        opened(&mut m);
        m.set_fix(Some(AT));
        m.view_mut();
        m.demo(true);
        let now = Instant::now();
        m.read_targets(now);
        assert_eq!(m.targets().len(), 12, "three aircraft, two vessels, two nodes, three APRS stations, two sondes");
        assert_eq!(m.targets().iter().filter(|t| t.stale(now)).count(), 5, "the last of each kind long unheard");
        let shared: layers::Shared = std::sync::Arc::new(std::sync::Mutex::new(vec![Target { id: "!0001".into(), kind: Kind::Node, lat: 13.001, lon: 80.0, heading: None, speed_kph: None, alt_m: None, name: "Gate".into(), seen: now }]));
        m.add_layer(Box::new(shared));
        m.read_targets(now);
        assert_eq!(m.targets().len(), 13);
        m.button(ButtonId::MapMesh);
        assert!(m.hidden[2]);
        let t = m.targets().iter().find(|t| t.id == "!0001").cloned().unwrap();
        let text = target_text(&t, Some(AT), now);
        assert!(text.starts_with("Mesh node !0001\nHeard 0 s ago · 13° 00.060′ N, 80° 00.000′ E\n111 m N"), "{text}");
        m.demo(false);
        m.read_targets(now + TARGETS_EVERY);
        assert_eq!(m.targets().len(), 1, "the simulated ones go with the demo");
    }

    #[test]
    fn distance_and_bearing_from_the_car() {
        assert_eq!(from_here(Some(AT), 13.1, 80.0), "11.1 km N (0°) from here, as the crow flies");
        assert_eq!(from_here(None, 13.1, 80.0), "No position: distance unknown");
    }

    #[test]
    fn the_track_line_leaves_out_what_does_not_show() {
        let v = View::new(13.0, 80.0, 16, 400, 300);
        assert_eq!(line(&v, &[(13.0, 80.0, 0)]), "", "one point: no line");
        let pts = [(13.0, 80.0, 0), (13.000_001, 80.0, 1), (13.001, 80.0, 2)];
        let l = line(&v, &pts);
        assert_eq!(l.matches('L').count(), 1, "the second point is under 3 px from the first: {l}");
        assert!(l.starts_with("M 200 "), "the newest first: {l}");
    }

    #[test]
    fn the_marker_points_where_the_car_goes() {
        assert!(marker(Some(0.0)).starts_with("M 20.0 3.0 "), "{}", marker(Some(0.0)));
        assert!(marker(Some(90.0)).starts_with("M 37.0 20.0 "), "{}", marker(Some(90.0)));
        assert!(marker(None).contains('A'), "a dot");
    }
}
