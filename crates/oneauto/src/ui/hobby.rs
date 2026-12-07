// SPDX-License-Identifier: GPL-3.0-or-later
//! f-radio hobby modes: the Hobby page (Radio › Tools › Hobby; docs/design/radio-hobby.md): the APRS stations heard, the
//! radiosondes heard, the next satellite passes with a live sky plot, and DRM's status. The decoders are the radio
//! process's (oneauto-radio: aprs, sonde, drm); the satellite predictor (oneauto_radio::sat, SGP4) runs here from the TLE
//! files on the media partition (`tle/*.txt`), for the unit's GNSS position and the system clock, on a thread of its own.
//! Nothing here runs until the page is opened. The page is in the shape of the Emergency page: a header with the four
//! tabs, a control row, then the tab's list (the passes share the page with the sky plot) or panel.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use oneauto_maps::layers::age_text;
use oneauto_maps::merc;
use oneauto_radio::aprs::Region;
use oneauto_radio::arbiter::Mode;
use oneauto_radio::sat;
use slint::{ComponentHandle, Model, ModelRc, VecModel};

use super::UiAction;
use super::app::{self, ButtonId, MediaRow};
use crate::radio::{AprsHeard, RadioCmd, RadioView, SondeHeard};
use crate::settings::{SONDE_HZ, SettingChange, Settings};

/// The media partition's mount point, and the folder in it the owner puts the element files in.
const MEDIA: &str = "/run/media";
pub const TLE_DIR: &str = "tle";
/// The passes looked for: the next day, above this elevation, at most this many.
const HOURS: f64 = 24.0;
const MIN_EL: f64 = 5.0;
const MAX_PASSES: usize = 40;
/// The predictions are made again after this long (a pass over drops off the list), or when the car has moved this far.
const REDO_S: f64 = 600.0;
const REDO_M: f64 = 50_000.0;
/// The page redraws this often while it is open (ages, the sky plot's marker).
pub const REDRAW: Duration = Duration::from_secs(2);
/// DRM's frequency step (the medium-wave raster), and its range.
const DRM_STEP: u32 = 9_000;
const DRM_RANGE: (u32, u32) = (531_000, 1_602_000);
const DRM_DEFAULT: u32 = 1_368_000;
/// The radiosonde frequency's steps: the Settings sheet's coarse list, and the page's keys (sondes sit on a 10 kHz
/// raster: one at 403.23 MHz is never heard from a 0.5 MHz list).
const SONDE_STEP: u32 = 500_000;
const SONDE_FINE: u32 = 10_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    Aprs,
    Sonde,
    Passes,
    Drm,
}

pub const TABS: [(ButtonId, Tab, &str); 4] = [(ButtonId::HobbyAprs, Tab::Aprs, "APRS"), (ButtonId::HobbySonde, Tab::Sonde, "Sondes"), (ButtonId::HobbyPasses, Tab::Passes, "Passes"), (ButtonId::HobbyDrm, Tab::Drm, "DRM")];

/// What the predictor made: the satellites, their passes, and for which position, time and setting.
pub struct Computed {
    pub sats: Vec<sat::Sat>,
    pub passes: Vec<sat::Pass>,
    pub at: f64,
    pub pos: (f64, f64),
    pub sel: String,
    /// Element files found (before the setting's choice).
    pub files: usize,
}

/// The Hobby page's own state.
#[derive(Default)]
pub struct Page {
    pub tab: Tab,
    /// The row picked on the APRS and sonde tabs (its call or serial); the pass the sky plot shows.
    pub picked: Option<String>,
    pub pass: usize,
    /// DRM's frequency (0: the Radio page's last medium-wave station, else a default).
    pub drm_hz: u32,
    /// The element files found (their names without `.txt`), read at the page's opening and Settings'.
    pub files: Vec<String>,
    /// The media partition's mount point (tests point it elsewhere); None: `/run/media`.
    pub media: Option<PathBuf>,
    /// The clock, Unix seconds, when it is set by a real source; None: it is not.
    pub clock: Option<f64>,
    /// A clock fixed by a test or a render (Unix seconds): it stands in for the system's.
    pub fixed: Option<f64>,
    pub computed: Option<Computed>,
    /// The mode last asked for to follow a setting changed under a tuned mode (not asked again until it differs).
    pub asked: Option<Mode>,
    job: Option<Receiver<Computed>>,
}

/// What the page reads of the rest of the UI.
pub struct In<'a> {
    pub settings: &'a Settings,
    pub view: &'a RadioView,
    pub source: Option<Mode>,
    /// The station last tuned on the Radio page (a medium-wave one seeds DRM's frequency).
    pub last: Mode,
    pub now: Instant,
}

/// The mode a tab listens in, with the setting's frequency.
fn mode_of(p: &Page, t: Tab, s: &Settings, last: Mode) -> Option<Mode> {
    match t {
        Tab::Aprs => Some(Mode::Aprs { hz: s.aprs_hz }),
        Tab::Sonde => Some(Mode::Sonde { hz: s.sonde_hz }),
        Tab::Drm => Some(Mode::Drm { hz: p.drm_freq(last) }),
        Tab::Passes => None,
    }
}

/// "145.825 MHz".
fn mhz(hz: u32) -> String {
    format!("{:.3} MHz", f64::from(hz) / 1e6)
}

fn row(text: String, note: String, current: bool) -> MediaRow {
    MediaRow { text: text.into(), note: note.into(), current, ..Default::default() }
}

/// What an APRS symbol (table, code) is, for the common ones.
pub fn symbol_name(sym: (char, char)) -> &'static str {
    match sym.1 {
        '>' => "car",
        '<' => "motorcycle",
        '-' => "house",
        '#' => "digipeater",
        '&' => "gateway",
        'O' => "balloon",
        '_' => "weather station",
        '[' => "person",
        'b' => "bicycle",
        'k' | 'u' => "truck",
        'v' => "van",
        'j' => "jeep",
        'U' => "bus",
        's' | 'Y' => "boat",
        'a' => "ambulance",
        'f' => "fire engine",
        '^' | '\'' => "aircraft",
        'X' => "helicopter",
        'S' => "satellite",
        'r' => "repeater",
        _ => "station",
    }
}

/// Distance and bearing from the unit's GNSS position: "12 km NE", and the bearing in degrees.
fn from_here(pos: Option<(f64, f64)>, lat: f64, lon: f64) -> Option<(String, f64)> {
    let p = pos?;
    let b = merc::bearing(p, (lat, lon));
    Some((format!("{} {}", crate::units::cur().fmt_metres(merc::distance_m(p, (lat, lon))), merc::compass(b)), b))
}

fn ago(at: Instant, now: Instant) -> String {
    format!("{} ago", age_text(now.saturating_duration_since(at)))
}

/// At most this many element files, folders and directory entries are looked at (a drive with thousands of files must
/// not stall the display thread that opens the page).
const MAX_TLE_FILES: usize = 16;
const MAX_TLE_DIRS: usize = 16;
const MAX_TLE_ENTRIES: usize = 512;

/// The element files' names (without `.txt`) and paths in the media partition's `tle` folders, sorted by name, the
/// first folder's winning a name: only names are read here, at most `MAX_TLE_ENTRIES` a folder.
pub fn list_files(media: &Path) -> Vec<(String, PathBuf)> {
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(media).into_iter().flatten().flatten().take(MAX_TLE_DIRS).map(|e| e.path().join(TLE_DIR)).collect();
    dirs.sort();
    let mut found = std::collections::BTreeMap::new();
    for d in dirs {
        for e in std::fs::read_dir(d).into_iter().flatten().flatten().take(MAX_TLE_ENTRIES) {
            let p = e.path();
            let stem = p.file_stem().and_then(|n| n.to_str()).filter(|n| crate::settings::valid_tle(n) && *n != "auto").map(str::to_string);
            if let (Some(stem), true) = (stem, p.extension().is_some_and(|x| x.eq_ignore_ascii_case("txt"))) {
                found.entry(stem).or_insert(p);
            }
        }
    }
    found.into_iter().take(MAX_TLE_FILES).collect()
}

/// The element files in the media partition's `tle` folders: (name without `.txt`, text), the names sorted, links and
/// large files refused (`oneauto_data::read`), at most 16 files (only those are read).
pub fn read_files(media: &Path) -> Vec<(String, String)> {
    list_files(media).into_iter().filter_map(|(n, p)| oneauto_data::read(&p, 256 * 1024).ok().map(|b| (n, String::from_utf8_lossy(&b).into_owned()))).collect()
}

/// The predictor: the files (all, or the setting's), their satellites, and the passes from `pos` after `from`.
pub fn compute(media: &Path, sel: &str, pos: (f64, f64), from: f64) -> Computed {
    let files = read_files(media);
    let n = files.len();
    let mut sats = Vec::new();
    for (name, text) in &files {
        if sel == "auto" || sel == name {
            sats.extend(sat::parse_tles(text));
        }
    }
    // One element set a satellite, none stale (a month old): the same satellite in two files is one.
    let mut sats = sat::prune(sats, from);
    sats.truncate(sat::MAX_SATS);
    let passes = sat::passes(&sats, pos.0, pos.1, 0.0, from, HOURS, MIN_EL, MAX_PASSES);
    Computed { sats, passes, at: from, pos, sel: sel.into(), files: n }
}

/// The APRS frequencies the Settings row and the page's keys step through: the regions' presets, and a custom one
/// (any frequency in the band, set in settings.toml) after them.
pub fn aprs_list(hz: u32) -> Vec<u32> {
    let mut l: Vec<u32> = Region::ALL.iter().map(|r| r.hz()).collect();
    if !l.contains(&hz) {
        l.push(hz);
    }
    l
}

pub fn aprs_name(hz: u32) -> (String, String) {
    match Region::ALL.iter().find(|r| r.hz() == hz) {
        Some(r) => (r.name().to_string(), mhz(hz)),
        None => ("Custom".to_string(), format!("{} (set in settings.toml)", mhz(hz))),
    }
}

/// The Settings sheet's radiosonde frequencies: every 0.5 MHz from 400 to 406, and the one set if it is between
/// (the Sondes page's keys step 10 kHz).
pub fn sonde_list(hz: u32) -> Vec<u32> {
    let mut l: Vec<u32> = (0..).map(|k| SONDE_HZ.0 + k * SONDE_STEP).take_while(|f| *f <= SONDE_HZ.1).collect();
    if !l.contains(&hz) {
        l.push(hz);
        l.sort_unstable();
    }
    l
}

/// "auto", then the files; the one set stays on the list even when its file is not there now.
pub fn tle_list(files: &[String], now: &str) -> Vec<String> {
    let mut l = vec!["auto".to_string()];
    l.extend(files.iter().cloned());
    if !l.iter().any(|f| f == now) {
        l.push(now.to_string());
    }
    l
}

/// The Settings rows of this page's settings: text, note, and the choices with the one now.
pub fn setting_text(b: ButtonId, s: &Settings) -> (String, String) {
    match b {
        ButtonId::AprsRegion => {
            let (name, note) = aprs_name(s.aprs_hz);
            (format!("APRS region: {name}"), note)
        }
        ButtonId::SondeFreq => (format!("Radiosonde frequency: {}", mhz(s.sonde_hz)), "RS41 sondes only, 400 to 406 MHz".into()),
        ButtonId::TleFile => (
            format!("Satellite passes: {}", if s.tle == "auto" { "all files" } else { s.tle.as_str() }),
            "element files in the tle folder of the media partition".into(),
        ),
        _ => (format!("DRM: {}", if s.drm { "on" } else { "off" }), "needs the Dream decoder; AAC services only".into()),
    }
}

/// A setting's sheet: the lines (name, note) and the one now.
pub type Choices = (Vec<(String, String)>, Option<usize>);

pub fn setting_choices(b: ButtonId, s: &Settings, files: &[String]) -> Option<Choices> {
    Some(match b {
        ButtonId::AprsRegion => {
            let l = aprs_list(s.aprs_hz);
            (l.iter().map(|h| aprs_name(*h)).collect(), l.iter().position(|h| *h == s.aprs_hz))
        }
        ButtonId::SondeFreq => {
            let l = sonde_list(s.sonde_hz);
            (l.iter().map(|h| (mhz(*h), String::new())).collect(), l.iter().position(|h| *h == s.sonde_hz))
        }
        ButtonId::TleFile => {
            let l = tle_list(files, &s.tle);
            (l.iter().map(|f| if f == "auto" { ("Auto: all files".to_string(), "every file in the folder".to_string()) } else { (f.clone(), String::new()) }).collect(), l.iter().position(|f| *f == s.tle))
        }
        _ => return None,
    })
}

/// A step of `by` through a setting's list.
pub fn setting_step(b: ButtonId, s: &Settings, files: &[String], by: i32) -> Option<SettingChange> {
    fn at<T: Clone + PartialEq>(l: &[T], now: &T, by: i32) -> T {
        let i = l.iter().position(|x| x == now).unwrap_or(0) as i32;
        l[(i + by).rem_euclid(l.len() as i32) as usize].clone()
    }
    Some(match b {
        ButtonId::AprsRegion => SettingChange::AprsHz(at(&aprs_list(s.aprs_hz), &s.aprs_hz, by)),
        ButtonId::SondeFreq => SettingChange::SondeHz(at(&sonde_list(s.sonde_hz), &s.sonde_hz, by)),
        ButtonId::TleFile => SettingChange::Tle(at(&tle_list(files, &s.tle), &s.tle, by)),
        ButtonId::DrmSwitch => SettingChange::Drm(!s.drm),
        _ => return None,
    })
}

/// The clock when a real source set it (not the saved time of the last run, which may be hours behind), else None.
pub fn clock_set(source: &Path) -> Option<f64> {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs() as i64;
    let word = oneauto_data::read(source, 32).ok().and_then(|b| String::from_utf8(b).ok()).unwrap_or_default();
    let src = crate::clock::Source::parse(&word);
    (crate::clock::PLAUSIBLE.contains(&t) && src.verified()).then_some(t as f64)
}

impl Page {
    pub fn new() -> Page {
        Page::default()
    }

    fn media(&self) -> PathBuf {
        self.media.clone().unwrap_or_else(|| PathBuf::from(MEDIA))
    }

    /// The element files' names, read again.
    pub fn scan(&mut self) {
        self.files = list_files(&self.media()).into_iter().map(|f| f.0).collect();
    }

    /// The Radio page's last medium-wave station, else a default, until the keys move it.
    fn drm_freq(&self, last: Mode) -> u32 {
        match (self.drm_hz, last) {
            (0, Mode::Am { hz }) if (DRM_RANGE.0..=DRM_RANGE.1).contains(&hz) => hz,
            (0, _) => DRM_DEFAULT,
            (hz, _) => hz,
        }
    }

    /// The page's controls, in the knob's order: Back, the tabs, then the tab's keys.
    pub fn controls(&self) -> Vec<ButtonId> {
        let keys: &[ButtonId] = if self.tab == Tab::Passes { &[ButtonId::HobbyDown, ButtonId::HobbyUp] } else { &[ButtonId::HobbyListen, ButtonId::HobbyDown, ButtonId::HobbyUp] };
        [ButtonId::Back].into_iter().chain(TABS.iter().map(|t| t.0)).chain(keys.iter().copied()).collect()
    }

    /// The rows of the tab's list.
    pub fn rows(&self, i: &In) -> Vec<MediaRow> {
        let units = i.settings.units();
        let pos = i.view.position;
        match self.tab {
            Tab::Aprs => i
                .view
                .aprs
                .iter()
                .map(|a| {
                    let st = &a.st;
                    let mut text = format!("{} · {}", st.call, symbol_name(st.symbol));
                    if !st.comment.is_empty() {
                        text += &format!(" · {}", st.comment);
                    }
                    let note = match from_here(pos, st.lat, st.lon) {
                        Some((d, _)) => format!("{d} · {}", age_text(i.now.saturating_duration_since(a.at))),
                        None => age_text(i.now.saturating_duration_since(a.at)),
                    };
                    row(text, note, self.picked.as_deref() == Some(st.call.as_str()))
                })
                .collect(),
            Tab::Sonde => i
                .view
                .sondes
                .iter()
                .map(|s| {
                    let f = &s.fix;
                    let text = format!("{} · {} · {}", f.serial, units.fmt_alt(f.alt_m), climb(f.climb));
                    let note = from_here(pos, f.lat, f.lon).map_or_else(|| age_text(i.now.saturating_duration_since(s.at)), |(d, _)| format!("{d} · {}", age_text(i.now.saturating_duration_since(s.at))));
                    row(text, note, self.picked.as_deref() == Some(f.serial.as_str()))
                })
                .collect(),
            Tab::Passes => self.pass_rows(i),
            Tab::Drm => Vec::new(),
        }
    }

    fn pass_rows(&self, i: &In) -> Vec<MediaRow> {
        let Some(c) = self.computed.as_ref().filter(|c| !c.passes.is_empty()) else { return Vec::new() };
        let now = self.clock.unwrap_or(c.at);
        self.visible()
            .into_iter()
            .map(|k| {
                let p = &c.passes[k];
                let name = c.sats.get(p.sat).map_or("?", |s| s.name.as_str());
                let dur = format!("{} min", ((p.los - p.aos) / 60.0).round().max(1.0));
                let when = if p.aos <= now { format!("now · {dur}") } else { format!("{} · {dur}", self.clock_text(i.settings, p.aos, now)) };
                row(format!("{name} · max {:.0}°", p.max_el), when, k == self.pass)
            })
            .collect()
    }

    /// An instant as the wall clock in the settings' zone: "14:32", and the day if it is not today's.
    fn clock_text(&self, s: &Settings, t: f64, now: f64) -> String {
        let off = |e: i64| crate::clock::zone(&s.time_zone).map_or(0, |z| crate::clock::offset(&z, e));
        let (w, today) = (super::wall_clock(t as i64, off(t as i64)), super::wall_clock(now as i64, off(now as i64)));
        match (w, today) {
            (Some(w), Some(d)) => format!("{}{}", s.units().fmt_clock(w.hour, w.minute), if w.day != d.day { " tomorrow" } else { "" }),
            _ => "time unknown".into(),
        }
    }

    /// A button of the page: Some(action), or None when it only changes the page.
    pub fn press(&mut self, b: ButtonId, i: &In) -> Option<UiAction> {
        let last = i.last;
        if let Some(t) = TABS.iter().find(|t| t.0 == b) {
            (self.tab, self.picked) = (t.1, None);
            return None;
        }
        let s = i.settings;
        let up = b == ButtonId::HobbyUp;
        match (b, self.tab) {
            (ButtonId::HobbyListen, t) => {
                if t == Tab::Drm && !s.drm {
                    return None;
                }
                let m = mode_of(self, t, s, last)?;
                Some(UiAction::Radio(if i.source == Some(m) { RadioCmd::Stop } else { RadioCmd::Tune(m) }))
            }
            (ButtonId::HobbyDown | ButtonId::HobbyUp, Tab::Aprs) => setting_step(ButtonId::AprsRegion, s, &self.files, if up { 1 } else { -1 }).map(UiAction::SetSetting),
            (ButtonId::HobbyDown | ButtonId::HobbyUp, Tab::Sonde) => {
                let hz = if up { s.sonde_hz.saturating_add(SONDE_FINE) } else { s.sonde_hz.saturating_sub(SONDE_FINE) };
                Some(UiAction::SetSetting(SettingChange::SondeHz(hz.clamp(SONDE_HZ.0, SONDE_HZ.1))))
            }
            (ButtonId::HobbyDown | ButtonId::HobbyUp, Tab::Drm) => {
                let hz = self.drm_freq(last);
                let hz = if up { hz + DRM_STEP } else { hz.saturating_sub(DRM_STEP) }.clamp(DRM_RANGE.0, DRM_RANGE.1);
                self.drm_hz = hz;
                // Listening: on to the new frequency.
                matches!(i.source, Some(Mode::Drm { .. })).then_some(UiAction::Radio(RadioCmd::Tune(Mode::Drm { hz })))
            }
            (ButtonId::HobbyDown | ButtonId::HobbyUp, Tab::Passes) => {
                let vis = self.visible();
                if !vis.is_empty() {
                    let at = vis.iter().position(|k| *k == self.pass).unwrap_or(0) as i32;
                    self.pass = vis[(at + if up { 1 } else { -1 }).rem_euclid(vis.len() as i32) as usize];
                }
                None
            }
            _ => None,
        }
    }

    /// The passes not over yet (their places in the predictor's list), soonest first.
    fn visible(&self) -> Vec<usize> {
        let now = self.clock.unwrap_or(f64::MAX);
        self.computed.as_ref().map_or_else(Vec::new, |c| c.passes.iter().enumerate().filter(|(_, p)| p.los > now).map(|(k, _)| k).collect())
    }

    /// A tap on a row: picks it (the details show it), or a pass for the sky plot.
    pub fn tap(&mut self, r: usize, i: &In) -> Option<UiAction> {
        match self.tab {
            Tab::Aprs => self.picked = i.view.aprs.get(r).map(|a| a.st.call.clone()).filter(|c| self.picked.as_ref() != Some(c)),
            Tab::Sonde => self.picked = i.view.sondes.get(r).map(|s| s.fix.serial.clone()).filter(|c| self.picked.as_ref() != Some(c)),
            Tab::Passes => {
                self.pass = self.visible().get(r).copied().unwrap_or(self.pass);
            }
            Tab::Drm => {}
        }
        None
    }

    /// The page's work, from the display loop: the predictor's result taken, and a new one started when it is due (the
    /// Passes tab shown, the clock set, the position known).
    pub fn work(&mut self, i: &In) {
        if let Some(rx) = &self.job
            && let Ok(c) = rx.try_recv()
        {
            (self.computed, self.job) = (Some(c), None);
        }
        let (Some(now), Some(pos), true) = (self.clock, i.view.position, self.tab == Tab::Passes && self.job.is_none()) else { return };
        let due = self.computed.as_ref().is_none_or(|c| c.sel != i.settings.tle || now - c.at > REDO_S || now < c.at || merc::distance_m(c.pos, pos) > REDO_M);
        if due {
            let (media, sel) = (self.media(), i.settings.tle.clone());
            let (tx, rx) = channel();
            // shortcut: a thread a start, not a pool: at most one at a time, a few seconds for 200 satellites; at
            // the lowest priority, so the display and Android Auto go first.
            let work = move || {
                #[cfg(target_os = "linux")]
                crate::media::scan::lower_priority();
                drop(tx.send(compute(&media, &sel, pos, now)));
            };
            if std::thread::Builder::new().name("passes".into()).spawn(work).is_ok() {
                self.job = Some(rx);
            }
        }
    }

    /// The predictor is running.
    pub fn busy(&self) -> bool {
        self.job.is_some()
    }
}

/// "+4.5 m/s" in the altitude unit.
fn climb(v: f64) -> String {
    let u = crate::units::cur();
    format!("{:+.1} {}/s", u.alt(v), u.alt_unit())
}

/// The sky plot's polar position (0 to 100 each way, the zenith at 50, 50) of an azimuth and elevation.
pub fn polar(az: f64, el: f64) -> (f64, f64) {
    let r = (90.0 - el.clamp(0.0, 90.0)) / 90.0 * 45.0;
    (50.0 + r * az.to_radians().sin(), 50.0 - r * az.to_radians().cos())
}

/// The sky plot of the pass picked: its track as path commands, the satellite now (if it is up), where the pass starts.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sky {
    pub track: String,
    pub now: Option<(f64, f64)>,
    pub aos: Option<(f64, f64)>,
    pub line: String,
}

pub fn sky(p: &Page, s: &Settings) -> Sky {
    let (Some(c), Some(now)) = (p.computed.as_ref(), p.clock) else { return Sky::default() };
    let vis = p.visible();
    let Some(pass) = vis.iter().find(|k| **k == p.pass).or(vis.first()).map(|k| &c.passes[*k]) else { return Sky::default() };
    let Some(sat) = c.sats.get(pass.sat) else { return Sky::default() };
    let pts = sat::track(sat, c.pos.0, c.pos.1, 0.0, pass, 15.0);
    let track = pts.iter().enumerate().map(|(k, (az, el))| {
        let (x, y) = polar(*az, *el);
        format!("{} {x:.1} {y:.1} ", if k == 0 { 'M' } else { 'L' })
    }).collect::<String>();
    let up = sat::look(sat, c.pos.0, c.pos.1, 0.0, now).filter(|l| l.el >= 0.0);
    let line = match up {
        Some(l) => format!("{} now: azimuth {:.0}°, elevation {:.0}°", sat.name, l.az, l.el),
        None => format!("{}: rises at azimuth {:.0}° at {}, up to {:.0}°", sat.name, pass.aos_az, p.clock_text(s, pass.aos, now), pass.max_el),
    };
    Sky { track, now: up.map(|l| polar(l.az, l.el)), aos: pts.first().map(|(az, el)| polar(*az, *el)), line }
}

/// The text of the page's two status lines, and whether the second is a warning.
fn status(p: &Page, i: &In) -> (String, String, bool) {
    let s = i.settings;
    let v = i.view;
    let no_radio = |warn: &mut bool| -> Option<String> {
        if v.state == "absent" {
            *warn = true;
            return Some(v.state_text.clone());
        }
        if v.link.starts_with("No radio") {
            *warn = true;
            return Some(v.link.clone());
        }
        None
    };
    let mut warn = false;
    let listening = |m: Mode| i.source == Some(m);
    let counts = || format!("{} heard, {} decoded", v.frames.0, v.frames.1);
    match p.tab {
        Tab::Aprs => {
            let (name, _) = aprs_name(s.aprs_hz);
            let head = format!("APRS {} · {name}", mhz(s.aprs_hz));
            if let Some(a) = p.picked.as_deref().and_then(|c| v.aprs.iter().find(|a| a.st.call == c)) {
                return (aprs_head(a), aprs_detail(a, v.position, i.now), false);
            }
            let line = no_radio(&mut warn).unwrap_or_else(|| {
                if !v.note.is_empty() {
                    v.note.clone()
                } else if listening(Mode::Aprs { hz: s.aprs_hz }) {
                    format!("Listening · frames {} · {} stations", counts(), v.aprs.len())
                } else {
                    "Not listening: press Listen. Receive only: nothing is transmitted".into()
                }
            });
            (head, line, warn)
        }
        Tab::Sonde => {
            let head = format!("Radiosondes {} · RS41 only", mhz(s.sonde_hz));
            if let Some(x) = p.picked.as_deref().and_then(|c| v.sondes.iter().find(|x| x.fix.serial == c)) {
                return (format!("{} · frame {}", x.fix.serial, x.fix.frame), sonde_detail(x, v.position, i.now), false);
            }
            let line = no_radio(&mut warn).unwrap_or_else(|| {
                if !v.note.is_empty() {
                    v.note.clone()
                } else if listening(Mode::Sonde { hz: s.sonde_hz }) {
                    format!("Listening · frames {} · {} sondes", counts(), v.sondes.len())
                } else {
                    "Not listening: press Listen. A sonde is heard only when one is within a few hundred km".into()
                }
            });
            (head, line, warn)
        }
        Tab::Passes => {
            let head = "Satellite passes".to_string();
            let line = if p.clock.is_none() {
                warn = true;
                "The clock is not set (no GNSS time, RTC or network yet): passes need the time".into()
            } else if v.position.is_none() {
                warn = true;
                "No GNSS fix: passes need the unit's position".into()
            } else if p.busy() {
                "Working out the passes…".into()
            } else if let Some(c) = &p.computed {
                if c.files == 0 {
                    warn = true;
                    "No element file found".into()
                } else {
                    format!("{} satellites from {}, {} passes in the next day", c.sats.len(), if c.sel == "auto" { "all files".to_string() } else { c.sel.clone() }, c.passes.len())
                }
            } else {
                "Working out the passes…".into()
            };
            (head, line, warn)
        }
        Tab::Drm => (format!("DRM {} kHz", p.drm_freq(i.last) / 1000), String::new(), false),
    }
}

fn aprs_head(a: &AprsHeard) -> String {
    format!("{} · {}", a.st.call, symbol_name(a.st.symbol))
}

fn aprs_detail(a: &AprsHeard, pos: Option<(f64, f64)>, now: Instant) -> String {
    let (st, u) = (&a.st, crate::units::cur());
    let mut s = format!("{} · heard {} · {}x", u.fmt_coords(st.lat, st.lon), ago(a.at, now), a.count);
    if let Some((d, b)) = from_here(pos, st.lat, st.lon) {
        s += &format!(" · {d} ({b:.0}°)");
    }
    if let Some(k) = st.speed_kt {
        s += &format!(" · {}", u.fmt_speed(f64::from(k) * 1.852));
    }
    if let Some(c) = st.course {
        s += &format!(" · course {c:.0}°");
    }
    if !st.comment.is_empty() {
        s += &format!(" · {}", st.comment);
    }
    s
}

fn sonde_detail(x: &SondeHeard, pos: Option<(f64, f64)>, now: Instant) -> String {
    let (f, u) = (&x.fix, crate::units::cur());
    let mut s = format!("{} · {} · {} · {} {} · {} satellites · {}", u.fmt_coords(f.lat, f.lon), u.fmt_alt(f.alt_m), climb(f.climb), mhz(x.hz), if x.snr >= 0.0 { format!(" · C/N {:.0} dB", x.snr) } else { String::new() }, f.sats, ago(x.at, now));
    if let Some((d, b)) = from_here(pos, f.lat, f.lon) {
        s += &format!(" · {d} ({b:.0}°)");
    }
    s
}

/// DRM's panel: the service, its text, the facts, and what is wrong.
fn drm_panel(p: &Page, i: &In) -> (String, String, String, String, bool) {
    let (s, v) = (i.settings, i.view);
    let hz = p.drm_freq(i.last);
    let freq = format!("{} kHz · medium wave", hz / 1000);
    let warn = |t: &str| (t.to_string(), String::new(), freq.clone(), String::new(), true);
    if !s.drm {
        return warn("DRM is off in Settings");
    }
    if v.state == "absent" || v.link.starts_with("No radio") {
        return warn(if v.state == "absent" { &v.state_text } else { &v.link });
    }
    if !matches!(i.source, Some(Mode::Drm { .. })) {
        return ("Not receiving".into(), "Press Listen to receive DRM. The decoder needs a signal 10 dB or more over the noise.".into(), freq, String::new(), false);
    }
    if v.note.contains("not installed") {
        return warn(&v.note);
    }
    let Some(st) = &v.drm else { return ("Waiting for the decoder".into(), String::new(), freq, "Dream's first status takes a few seconds".into(), false) };
    let snr = st.snr.map_or("no signal level yet".to_string(), |n| format!("SNR {n:.0} dB"));
    let facts = format!("{} · {}{}", if st.mode.is_empty() { "mode unknown" } else { st.mode.as_str() }, snr, if st.fac { "" } else { " · FAC not decoded" });
    if !st.fac {
        return ("Not receiving".into(), "No DRM signal at this frequency: nothing decodes. Check the antenna and the frequency.".into(), freq, facts, false);
    }
    if st.unsupported() {
        return (
            if st.label.is_empty() { "Service found".to_string() } else { st.label.clone() },
            "This service uses a codec this decoder cannot play (xHE-AAC): there is no sound. Dream 2.1.1 decodes AAC-LC and older services only.".into(),
            freq,
            facts,
            true,
        );
    }
    let audio = if st.msc { "audio decoding" } else { "audio not decoding yet: the signal is too weak or still locking" };
    (if st.label.is_empty() { "Service found".to_string() } else { st.label.clone() }, st.text.clone(), freq, format!("{facts} · {audio}"), !st.msc)
}

/// HobbyData from the page.
pub fn sync(app: &app::App, p: &Page, i: &In) {
    let d = app.global::<app::HobbyData>();
    d.set_tab(TABS.iter().position(|t| t.1 == p.tab).unwrap_or(0) as i32);
    let (head, line, warn) = status(p, i);
    d.set_head(head.into());
    d.set_line(line.into());
    d.set_warn(warn);
    let listening = mode_of(p, p.tab, i.settings, i.last).is_some_and(|m| i.source == Some(m));
    d.set_listening(listening);
    d.set_empty(
        match p.tab {
            Tab::Aprs if listening => "No stations heard yet: APRS is quiet where you are, or the antenna is poor",
            Tab::Aprs => "Press Listen to hear APRS stations",
            Tab::Sonde if listening => "No radiosonde heard yet: most hours, none is in range",
            Tab::Sonde => "Press Listen to hear radiosondes",
            Tab::Passes => match p.computed.as_ref() {
                Some(c) if c.files == 0 => "",
                Some(c) if c.passes.is_empty() => "No passes in the next day above 5°",
                _ => "",
            },
            Tab::Drm => "",
        }
        .into(),
    );
    d.set_howto(
        if p.tab == Tab::Passes && p.computed.as_ref().is_some_and(|c| c.files == 0) && p.clock.is_some() && i.view.position.is_some() {
            "No satellite element file. Put one or more TLE files (CelesTrak's, 2- or 3-line sets) in a folder named tle on the media partition, as .txt files, from a laptop: for example tle/weather.txt and tle/amateur.txt. Refresh them every week or two."
        } else {
            ""
        }
        .into(),
    );
    let rows = p.rows(i);
    if !d.get_rows().iter().eq(rows.iter().cloned()) {
        d.set_rows(ModelRc::new(VecModel::from(rows)));
    }
    // The sky plot (Passes), the DRM panel.
    let sk = if p.tab == Tab::Passes { sky(p, i.settings) } else { Sky::default() };
    d.set_sky_track(sk.track.into());
    d.set_sky_line(sk.line.into());
    d.set_sky_now(sk.now.is_some());
    let (nx, ny) = sk.now.unwrap_or((50.0, 50.0));
    d.set_sky_x(nx as f32);
    d.set_sky_y(ny as f32);
    d.set_sky_aos(sk.aos.is_some());
    let (ax, ay) = sk.aos.unwrap_or((50.0, 50.0));
    d.set_aos_x(ax as f32);
    d.set_aos_y(ay as f32);
    let (a, b, c, e, w) = if p.tab == Tab::Drm { drm_panel(p, i) } else { Default::default() };
    d.set_drm_head(a.into());
    d.set_drm_text(b.into());
    d.set_drm_freq(c.into());
    d.set_drm_facts(e.into());
    d.set_drm_warn(w);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::radio::{AprsHeard, SondeHeard};
    use oneauto_radio::aprs::Station;
    use oneauto_radio::sonde::Fix;

    const ISS_L1: &str = "1 25544U 98067A   08264.51782528 -.00002182  00000-0 -11606-4 0  2927";
    const ISS_L2: &str = "2 25544  51.6416 247.4627 0006703 130.5360 325.0288 15.72125391563537";

    fn input<'a>(s: &'a Settings, v: &'a RadioView, src: Option<Mode>) -> In<'a> {
        In { settings: s, view: v, source: src, last: Mode::Fm { hz: 98_300_000 }, now: Instant::now() }
    }

    fn view() -> RadioView {
        let now = Instant::now();
        let mut v = RadioView { position: Some((13.0, 80.0)), frames: (9, 6), ..Default::default() };
        v.aprs = vec![
            AprsHeard { st: Station { call: "VU2ABC-9".into(), lat: 13.1, lon: 80.0, symbol: ('/', '>'), course: Some(90.0), speed_kt: Some(10.0), comment: "Test 73".into() }, at: now, count: 3 },
            AprsHeard { st: Station { call: "VU3XYZ".into(), lat: 13.0, lon: 80.2, symbol: ('/', '#'), course: None, speed_kt: None, comment: String::new() }, at: now, count: 1 },
        ];
        v.sondes = vec![SondeHeard { fix: Fix { serial: "T1234567".into(), frame: 7, lat: 13.2, lon: 80.1, alt_m: 12_345.0, climb: -4.5, sats: 9 }, hz: 403_000_000, snr: 14.0, at: now }];
        v
    }

    #[test]
    fn the_aprs_and_sonde_lists_say_who_where_and_how_long_ago() {
        let (s, v) = (Settings::default(), view());
        let mut p = Page::new();
        let rows = p.rows(&input(&s, &v, None));
        assert_eq!((rows[0].text.as_str(), rows[0].note.as_str()), ("VU2ABC-9 · car · Test 73", "11.1 km N · 0 s"));
        assert_eq!(rows[1].text.as_str(), "VU3XYZ · digipeater");
        // A tap picks one: its details are the status lines; a second tap lets go.
        p.tap(0, &input(&s, &v, None));
        let (h, l, _) = status(&p, &input(&s, &v, None));
        assert_eq!(h, "VU2ABC-9 · car");
        assert!(l.contains("3x") && l.contains("11.1 km N (0°)") && l.contains("course 90°") && l.ends_with("Test 73"), "{l}");
        p.tap(0, &input(&s, &v, None));
        assert_eq!(p.picked, None);
        // Sondes.
        p.press(ButtonId::HobbySonde, &input(&s, &v, None));
        let rows = p.rows(&input(&s, &v, None));
        assert_eq!(rows[0].text.as_str(), "T1234567 · 12345 m · -4.5 m/s");
        // No position: no distance, said.
        let v2 = RadioView { position: None, ..v.clone() };
        assert!(p.rows(&input(&s, &v2, None))[0].note.as_str() == "0 s" && !p.rows(&input(&s, &v2, None))[0].note.contains(" N "));
    }

    #[test]
    fn the_keys_listen_stop_and_step_the_settings() {
        let (s, v) = (Settings::default(), view());
        let mut p = Page::new();
        let aprs = Mode::Aprs { hz: 145_825_000 };
        assert_eq!(p.press(ButtonId::HobbyListen, &input(&s, &v, None)), Some(UiAction::Radio(RadioCmd::Tune(aprs))));
        assert_eq!(p.press(ButtonId::HobbyListen, &input(&s, &v, Some(aprs))), Some(UiAction::Radio(RadioCmd::Stop)));
        // Region: the presets in turn, then a custom one first goes back to the first preset.
        assert_eq!(p.press(ButtonId::HobbyUp, &input(&s, &v, None)), Some(UiAction::SetSetting(SettingChange::AprsHz(144_390_000))));
        let custom = Settings { aprs_hz: 144_950_000, ..Settings::default() };
        assert_eq!(aprs_name(custom.aprs_hz).0, "Custom");
        assert_eq!(p.press(ButtonId::HobbyUp, &input(&custom, &v, None)), Some(UiAction::SetSetting(SettingChange::AprsHz(145_825_000))));
        // Sondes: ten kilohertz a key (their raster), clamped to the band; the sheet's list is coarse.
        p.press(ButtonId::HobbySonde, &input(&s, &v, None));
        assert_eq!(p.press(ButtonId::HobbyListen, &input(&s, &v, None)), Some(UiAction::Radio(RadioCmd::Tune(Mode::Sonde { hz: 403_000_000 }))));
        assert_eq!(p.press(ButtonId::HobbyUp, &input(&s, &v, None)), Some(UiAction::SetSetting(SettingChange::SondeHz(403_010_000))));
        let at_end = Settings { sonde_hz: 406_000_000, ..Default::default() };
        assert_eq!(p.press(ButtonId::HobbyUp, &input(&at_end, &v, None)), Some(UiAction::SetSetting(SettingChange::SondeHz(406_000_000))));
        let odd = Settings { sonde_hz: 403_230_000, ..Default::default() };
        assert_eq!(p.press(ButtonId::HobbyDown, &input(&odd, &v, None)), Some(UiAction::SetSetting(SettingChange::SondeHz(403_220_000))), "a 403.23 MHz sonde is reachable");
        assert_eq!(sonde_list(401_250_000).iter().filter(|h| **h == 401_250_000).count(), 1);
        // DRM: the frequency in nine-kilohertz steps; off in Settings, Listen does nothing.
        p.press(ButtonId::HobbyDrm, &input(&s, &v, None));
        assert_eq!(p.press(ButtonId::HobbyListen, &input(&s, &v, None)), Some(UiAction::Radio(RadioCmd::Tune(Mode::Drm { hz: DRM_DEFAULT }))));
        assert_eq!(p.press(ButtonId::HobbyUp, &input(&s, &v, None)), None, "not listening: only the frequency moves");
        assert_eq!(p.press(ButtonId::HobbyUp, &input(&s, &v, Some(Mode::Drm { hz: 1 }))), Some(UiAction::Radio(RadioCmd::Tune(Mode::Drm { hz: DRM_DEFAULT + 18_000 }))));
        let off = Settings { drm: false, ..Settings::default() };
        assert_eq!(p.press(ButtonId::HobbyListen, &input(&off, &v, None)), None);
        assert_eq!(p.controls().len(), 1 + 4 + 3);
        p.press(ButtonId::HobbyPasses, &input(&s, &v, None));
        assert_eq!(p.controls().len(), 1 + 4 + 2, "no Listen on the passes");
    }

    #[test]
    fn the_settings_lists_and_their_steps() {
        let s = Settings::default();
        let files = vec!["amateur".to_string(), "weather".to_string()];
        assert_eq!(setting_text(ButtonId::AprsRegion, &s), ("APRS region: ISS / India".into(), "145.825 MHz".into()));
        assert_eq!(setting_text(ButtonId::SondeFreq, &s).0, "Radiosonde frequency: 403.000 MHz");
        assert_eq!(setting_text(ButtonId::TleFile, &s).0, "Satellite passes: all files");
        let (l, now) = setting_choices(ButtonId::TleFile, &s, &files).unwrap();
        assert_eq!((l.len(), now), (3, Some(0)));
        assert_eq!(setting_step(ButtonId::TleFile, &s, &files, 1), Some(SettingChange::Tle("amateur".into())));
        assert_eq!(setting_step(ButtonId::TleFile, &s, &files, -1), Some(SettingChange::Tle("weather".into())));
        let gone = Settings { tle: "old".into(), ..Settings::default() };
        assert_eq!(setting_choices(ButtonId::TleFile, &gone, &files).unwrap().1, Some(3), "a file no longer there stays on the list");
        assert_eq!(setting_step(ButtonId::DrmSwitch, &s, &files, 1), Some(SettingChange::Drm(false)));
    }

    fn media(name: &str, files: &[(&str, &str)]) -> PathBuf {
        let d = std::env::temp_dir().join(format!("oneauto-hobby-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("sd1/tle")).unwrap();
        for (n, t) in files {
            std::fs::write(d.join("sd1/tle").join(n), t).unwrap();
        }
        d
    }

    #[test]
    fn the_files_the_passes_and_the_sky_plot() {
        let m = media("passes", &[("weather.txt", &format!("ISS (ZARYA)\n{ISS_L1}\n{ISS_L2}\n")), ("notes.md", "x"), ("bad name.txt", "x")]);
        assert_eq!(read_files(&m).iter().map(|f| f.0.as_str()).collect::<Vec<_>>(), ["weather"]);
        // The element set's own epoch: 20 September 2008, 12:25 UTC.
        let from = 1_221_913_540.0;
        let c = compute(&m, "auto", (13.0, 80.0), from);
        assert_eq!((c.sats.len(), c.files), (1, 1));
        assert!(!c.passes.is_empty() && c.passes.windows(2).all(|w| w[0].aos <= w[1].aos));
        assert!(compute(&m, "other", (13.0, 80.0), from).sats.is_empty(), "a file not there: nothing");
        // The page: the rows say name, maximum elevation, time and length; the plot has a track inside the circle.
        let (s, v) = (Settings { time_zone: "UTC".into(), ..Default::default() }, RadioView { position: Some((13.0, 80.0)), ..Default::default() });
        let mut p = Page { tab: Tab::Passes, clock: Some(from), computed: Some(c), ..Page::new() };
        let rows = p.rows(&input(&s, &v, None));
        assert!(rows[0].text.starts_with("ISS (ZARYA) · max ") && rows[0].text.ends_with('°') && rows[0].note.contains(" min"), "{:?}", (rows[0].text.as_str(), rows[0].note.as_str()));
        let sk = sky(&p, &s);
        assert!(sk.track.starts_with("M ") && sk.aos.is_some() && !sk.line.is_empty());
        let (x, y) = sk.aos.unwrap();
        assert!(((x - 50.0).powi(2) + (y - 50.0).powi(2)).sqrt() <= 45.5, "{x} {y}");
        // At the middle of the pass the satellite is up: the marker is in the plot.
        let mid = p.computed.as_ref().unwrap().passes[0].max_at;
        p.clock = Some(mid);
        let sk = sky(&p, &s);
        assert!(sk.now.is_some() && sk.line.contains("now: azimuth"), "{}", sk.line);
        // No clock: no plot, and the page says so.
        p.clock = None;
        assert_eq!(sky(&p, &s), Sky::default());
        assert!(status(&p, &input(&s, &v, None)).1.contains("clock is not set"));
        // No element file: the page says how to add one.
        let none = media("none", &[]);
        let c = compute(&none, "auto", (13.0, 80.0), from);
        assert_eq!((c.files, c.passes.len()), (0, 0));
        p.computed = Some(c);
        p.clock = Some(from);
        assert!(status(&p, &input(&s, &v, None)).1.contains("No element file"));
        let _ = (std::fs::remove_dir_all(m), std::fs::remove_dir_all(none));
    }

    #[test]
    fn thousands_of_files_are_listed_by_name_and_only_sixteen_are_read() {
        let d = media("many", &[]);
        for i in 0..1500 {
            std::fs::write(d.join("sd1/tle").join(format!("f{i:04}.txt")), "x").unwrap();
        }
        let l = list_files(&d);
        assert_eq!(l.len(), MAX_TLE_FILES);
        assert!(l.windows(2).all(|w| w[0].0 < w[1].0), "sorted");
        assert_eq!(read_files(&d).len(), MAX_TLE_FILES);
        let mut p = Page { media: Some(d.clone()), ..Page::new() };
        p.scan();
        assert_eq!(p.files.len(), MAX_TLE_FILES);
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn stale_and_repeated_element_sets_are_dropped() {
        // The same ISS set in two files, and a month on: nothing is predicted from it.
        let m = media("stale", &[("a.txt", &format!("ISS\n{ISS_L1}\n{ISS_L2}\n")), ("b.txt", &format!("ISS\n{ISS_L1}\n{ISS_L2}\n"))]);
        let from = 1_221_913_540.0;
        assert_eq!(compute(&m, "auto", (13.0, 80.0), from).sats.len(), 1, "one satellite");
        assert!(compute(&m, "auto", (13.0, 80.0), from + 40.0 * 86_400.0).sats.is_empty(), "40 days old");
        let _ = std::fs::remove_dir_all(m);
    }

    #[test]
    fn the_work_thread_makes_the_passes_once_the_clock_and_position_are_there() {
        let m = media("work", &[("a.txt", &format!("ISS\n{ISS_L1}\n{ISS_L2}\n"))]);
        let from = 1_221_913_540.0;
        let (s, v) = (Settings::default(), RadioView { position: Some((13.0, 80.0)), ..Default::default() });
        let mut p = Page { tab: Tab::Passes, media: Some(m.clone()), ..Page::new() };
        p.work(&input(&s, &v, None));
        assert!(!p.busy(), "no clock: nothing started");
        p.clock = Some(from);
        p.work(&input(&s, &v, None));
        assert!(p.busy());
        let end = Instant::now() + Duration::from_secs(60);
        while p.computed.is_none() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(50));
            p.work(&input(&s, &v, None));
        }
        assert!(p.computed.as_ref().is_some_and(|c| !c.passes.is_empty()));
        let _ = std::fs::remove_dir_all(m);
    }

    #[test]
    fn drm_says_what_it_cannot_do() {
        let mut v = view();
        let s = Settings::default();
        let drm = Some(Mode::Drm { hz: DRM_DEFAULT });
        let mut p = Page { tab: Tab::Drm, ..Page::new() };
        assert_eq!(drm_panel(&p, &input(&s, &v, None)).0, "Not receiving");
        assert!(drm_panel(&p, &input(&Settings { drm: false, ..Settings::default() }, &v, None)).0.contains("off in Settings"));
        v.note = "DRM: Dream is not installed; the signal is measured only".into();
        assert!(drm_panel(&p, &input(&s, &v, drm)).0.contains("not installed"));
        v.note.clear();
        assert_eq!(drm_panel(&p, &input(&s, &v, drm)).0, "Waiting for the decoder");
        let mut st = oneauto_radio::drm::Status { snr: Some(3.0), mode: "B / 10 kHz".into(), ..Default::default() };
        v.drm = Some(st.clone());
        assert!(drm_panel(&p, &input(&s, &v, drm)).1.contains("No DRM signal"));
        st.fac = true;
        st.label = "AIR Delhi".into();
        st.codec = "Audio 18 kbps".into();
        v.drm = Some(st.clone());
        let (head, _, _, facts, warn) = drm_panel(&p, &input(&s, &v, drm));
        assert_eq!((head.as_str(), warn), ("AIR Delhi", true), "locked, the audio not decoding yet");
        assert!(facts.contains("audio not decoding yet") && facts.contains("SNR 3 dB"));
        st.msc = true;
        st.text = "News at nine".into();
        v.drm = Some(st.clone());
        let (_, text, _, facts, warn) = drm_panel(&p, &input(&s, &v, drm));
        assert_eq!((text.as_str(), warn), ("News at nine", false));
        assert!(facts.ends_with("audio decoding"));
        st.codec = "Audio xHE-AAC 24 kbps".into();
        v.drm = Some(st);
        let (_, text, ..) = drm_panel(&p, &input(&s, &v, drm));
        assert!(text.contains("xHE-AAC") && text.contains("no sound"), "{text}");
        p.drm_hz = 1_000_000;
        assert!(drm_panel(&p, &input(&s, &v, drm)).2.starts_with("1000 kHz"));
    }

    #[test]
    fn the_clock_is_set_only_by_a_real_source() {
        let d = std::env::temp_dir().join(format!("oneauto-hobby-clock-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("src");
        assert_eq!(clock_set(&f), None, "no word from root");
        for (w, set) in [("none\n", false), ("saved\n", false), ("rds\n", false), ("gnss\n", true), ("rtc\n", true), ("network\n", true)] {
            std::fs::write(&f, w).unwrap();
            assert_eq!(clock_set(&f).is_some(), set, "{w:?}");
        }
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn the_polar_plot_puts_north_up_and_the_zenith_in_the_middle() {
        assert_eq!(polar(0.0, 90.0), (50.0, 50.0));
        let (x, y) = polar(0.0, 0.0);
        assert!((x - 50.0).abs() < 1e-9 && (y - 5.0).abs() < 1e-9, "north on the horizon is the top");
        let (x, y) = polar(90.0, 0.0);
        assert!((x - 95.0).abs() < 1e-9 && (y - 50.0).abs() < 1e-9, "east is the right");
    }
}
