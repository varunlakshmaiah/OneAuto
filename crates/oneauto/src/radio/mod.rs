// SPDX-License-Identifier: GPL-3.0-or-later
//! f-radio: OneAuto's side of the radio (docs/design/radio-design.md; load tier 3). The RTL-SDR belongs to the radio process
//! (oneauto-radio, its own uid, which root starts at the first use after ui-up: the tyres added, a radio page opened,
//! Detect); OneAuto never opens it. This module keeps what OneAuto wants of the radio (`Desired`, sent whole at each
//! connection and a command at each change), reads the process's lines (untrusted: oneauto_radio::proto decodes
//! them), passes the tyre lines and statuses to the Drive model exactly as oneauto-sensors' were, and keeps the rest
//! as the `RadioView` the radio pages read.
//!
//! The simulator (a setting, or `ONEAUTO_RADIO_SIM=1`): the same engine runs here on a thread with the simulated
//! dongle (it touches no hardware), so every radio page works with no stick and no root helper.

use std::io::{BufRead, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use crate::audio::AudioSink;
use oneauto_radio::arbiter::{Demod, Kind, Mode, Tuning, TyreCheck};
use oneauto_radio::bands::Plan;
use oneauto_radio::engine::In;
use oneauto_radio::proto::{Cmd, Event, LINE, Rds};
use oneauto_sensors::chan::Line;

pub mod timeshift;
use timeshift::{Recorder, Timeshift};

/// The radio process's sockets (root's /run/oneauto-radio, radio:oneauto 0750): its lines, and its audio.
pub const SOCKET: &str = "/run/oneauto-radio/sock";
pub const AUDIO_SOCKET: &str = "/run/oneauto-radio/audio";
/// The radio's own settings file on the data partition (presets, gains, the tyre check): its own, so the shared
/// settings file is not touched.
pub const SETTINGS_PATH: &str = "/var/lib/oneauto/radio.txt";
/// The radio's audio waits this long before it starts, so the mixer never runs dry between its chunks.
pub const PREBUFFER_MS: usize = 150;
/// Recordings: on the data partition (the media partition is mounted read-only for OneAuto: design note, "Image
/// integration").
pub const RECORDINGS: &str = "/var/lib/oneauto/recordings";
/// Rewind steps back this far.
pub const REWIND_S: usize = 15;

/// What OneAuto wants of the radio (§5's inputs).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Desired {
    pub tyres: Option<bool>,
    pub source: Option<Mode>,
    pub audible: bool,
    pub view: Option<Mode>,
    pub aircraft: bool,
    pub ships: bool,
}

/// A preset or a station a scan found: where, and its name (the maintainer's, or the station's RDS name).
#[derive(Clone, Debug, PartialEq)]
pub struct Station {
    pub mode: Mode,
    pub name: String,
}

/// At most this many presets, and stations kept from the scans.
pub const PRESETS: usize = 30;
pub const STATIONS: usize = 80;
/// A name is at most this long (the keyboard's limit too).
pub const NAME_MAX: usize = 24;

/// The radio's settings, in its own file: one `key value` a line.
#[derive(Clone, Debug, PartialEq)]
pub struct RadioSettings {
    pub check: TyreCheck,
    pub tuning: Tuning,
    /// FM de-emphasis in µs: 50 in India.
    pub deemph: u32,
    /// The simulated dongle in place of the radio process.
    pub sim: bool,
    /// The station last tuned (the radio starts there).
    pub last: Mode,
    pub presets: Vec<Station>,
    pub stations: Vec<Station>,
    /// Stations by place: a cell of 0.1° (about 11 km; latitude and longitude times 10) and the frequencies a scan
    /// found there, most recent first.
    pub places: Vec<(i32, i32, Vec<u32>)>,
    /// The Emergency page: the groups the maintainer switched on (having read the licence sentence), the channels they
    /// saved (the general receiver's memories), and the squelch in dB over the noise (0 open).
    pub licensed: Vec<String>,
    pub memories: Vec<Station>,
    pub squelch: u8,
}

/// At most this many places are remembered.
pub const PLACES: usize = 50;

/// The 0.1° cell a position is in.
pub fn cell(lat: f64, lon: f64) -> (i32, i32) {
    ((lat * 10.0).floor() as i32, (lon * 10.0).floor() as i32)
}

impl Default for RadioSettings {
    fn default() -> Self {
        RadioSettings { check: TyreCheck::Gaps, tuning: Tuning::default(), deemph: 50, sim: false, last: Mode::Fm { hz: 98_300_000 }, presets: Vec::new(), stations: Vec::new(), places: Vec::new(), licensed: Vec::new(), memories: Vec::new(), squelch: 10 }
    }
}

/// A mode in the file's words (`fm 98300000`, `am 1035000`; the general receiver's by its demodulator: `nfm`,
/// `usb`, `lsb`, `gam`), and back: FM and AM in their bands, the general receiver in the dongle's range.
fn mode_words(m: Mode) -> String {
    let kind = match m {
        Mode::General { demod: Demod::Am, .. } => "gam",
        Mode::General { demod, .. } => demod.name(),
        m => m.name(),
    };
    format!("{kind} {}", m.hz().unwrap_or(0))
}

fn parse_mode(kind: &str, hz: &str) -> Option<Mode> {
    let hz = hz.parse::<u32>().ok()?;
    let m = match kind {
        "fm" => Mode::Fm { hz },
        "am" => Mode::Am { hz },
        "gam" => return (500_000..=1_766_000_000).contains(&hz).then_some(Mode::General { hz, demod: Demod::Am }),
        d => return Demod::by_name(d).filter(|_| (500_000..=1_766_000_000).contains(&hz)).map(|demod| Mode::General { hz, demod }),
    };
    let p = Plan::of(m);
    (hz >= p.first && hz <= p.last).then_some(m)
}

/// A name from the file, the keyboard or the air: printable, trimmed, at most NAME_MAX characters.
pub fn clean_name(s: &str) -> String {
    oneauto_radio::proto::clean(s.trim(), NAME_MAX).trim().to_string()
}

impl RadioSettings {
    pub fn encode(&self) -> String {
        let mut s = format!("check {}\ndeemph {}\nsim {}\nppm {}\nlast {}\n", self.check.name(), self.deemph, u8::from(self.sim), self.tuning.ppm, mode_words(self.last));
        for k in Kind::ALL {
            s += &format!("gain {} {:.1}\n", k.name(), self.tuning.gain(k));
        }
        s += &format!("squelch {}\n", self.squelch);
        for id in &self.licensed {
            s += &format!("licensed {id}\n");
        }
        for (key, list) in [("preset", &self.presets), ("station", &self.stations), ("memory", &self.memories)] {
            for st in list {
                s += &format!("{key} {} {}\n", mode_words(st.mode), st.name);
            }
        }
        for (lat, lon, hz) in &self.places {
            s += &format!("place {lat} {lon} {}\n", hz.iter().map(u32::to_string).collect::<Vec<_>>().join(","));
        }
        s
    }

    /// The file's lines; anything unknown or out of range keeps the default.
    pub fn decode(text: &str) -> RadioSettings {
        let mut s = RadioSettings::default();
        for l in text.lines() {
            let mut w = l.splitn(4, ' ');
            if let (Some(key @ ("preset" | "station" | "last" | "memory")), Some(kind), Some(hz)) = (w.next(), w.next(), w.next())
                && let Some(mode) = parse_mode(kind, hz)
            {
                let st = Station { mode, name: clean_name(w.next().unwrap_or("")) };
                match key {
                    "last" => s.last = mode,
                    "preset" if s.presets.len() < PRESETS => s.presets.push(st),
                    "station" if s.stations.len() < STATIONS => s.stations.push(st),
                    "memory" if s.memories.len() < PRESETS => s.memories.push(st),
                    _ => {}
                }
                continue;
            }
            if let Some(rest) = l.strip_prefix("place ") {
                let mut w = rest.split(' ');
                let (lat, lon, list) = (w.next().and_then(|v| v.parse::<i32>().ok()), w.next().and_then(|v| v.parse::<i32>().ok()), w.next().unwrap_or(""));
                let hz: Vec<u32> = list.split(',').filter_map(|v| v.parse::<u32>().ok()).filter(|h| (100_000..=200_000_000).contains(h)).take(STATIONS).collect();
                if let (Some(lat), Some(lon)) = (lat.filter(|l| l.abs() <= 900), lon.filter(|l| l.abs() <= 1800))
                    && s.places.len() < PLACES
                {
                    s.places.push((lat, lon, hz));
                }
                continue;
            }
            let mut p = l.split(' ');
            match (p.next(), p.next(), p.next()) {
                (Some("licensed"), Some(id), None) if oneauto_radio::emergency::group(id).is_some() && !s.licensed.iter().any(|x| x == id) => s.licensed.push(id.into()),
                (Some("squelch"), Some(db), None) => s.squelch = db.parse::<u8>().ok().filter(|d| *d <= 40).unwrap_or(10),
                (Some("check"), Some(c), None) => s.check = TyreCheck::by_name(c).unwrap_or_default(),
                (Some("deemph"), Some(u), None) if ["50", "75"].contains(&u) => s.deemph = u.parse().unwrap_or(50),
                (Some("sim"), Some(v), None) => s.sim = v == "1",
                (Some("ppm"), Some(n), None) => s.tuning.ppm = n.parse::<i32>().ok().filter(|n| n.abs() <= 200).unwrap_or(0),
                (Some("gain"), Some(k), Some(db)) => {
                    if let (Some(k), Some(db)) = (Kind::by_name(k), db.parse::<f32>().ok().filter(|g| (0.0..=50.0).contains(g))) {
                        s.tuning.gains[k as usize] = oneauto_radio::arbiter::gain_step(db);
                    }
                }
                _ => {}
            }
        }
        s
    }

    /// The commands that bring a fresh radio process up to these settings.
    pub fn cmds(&self) -> Vec<Cmd> {
        let mut c = vec![Cmd::Check(self.check), Cmd::Deemph(self.deemph), Cmd::Ppm(self.tuning.ppm), Cmd::Squelch(f32::from(self.squelch))];
        c.extend(Kind::ALL.map(|k| Cmd::Gain(k, self.tuning.gain(k))));
        c
    }
}

impl Desired {
    pub fn cmds(&self) -> Vec<Cmd> {
        vec![Cmd::Use { tyres: self.tyres }, Cmd::Source(self.source), Cmd::Audible(self.audible), Cmd::View(self.view), Cmd::Layers { aircraft: self.aircraft, ships: self.ships }]
    }
}

/// An APRS station heard: what its last packet said, when, and how many were heard.
#[derive(Clone, Debug, PartialEq)]
pub struct AprsHeard {
    pub st: oneauto_radio::aprs::Station,
    pub at: std::time::Instant,
    pub count: u32,
}

/// A radiosonde heard: its last report, the frequency and signal then, and when.
#[derive(Clone, Debug, PartialEq)]
pub struct SondeHeard {
    pub fix: oneauto_radio::sonde::Fix,
    pub hz: u32,
    pub snr: f32,
    pub at: std::time::Instant,
}

/// The hobby lists keep this many: the oldest go first.
pub const APRS_KEPT: usize = 100;
pub const SONDES_KEPT: usize = 20;

/// A hobby mode (APRS, radiosonde, DRM): the Hobby page's, not the Radio page's.
pub fn is_hobby(m: Mode) -> bool {
    matches!(m, Mode::Aprs { .. } | Mode::Sonde { .. } | Mode::Drm { .. })
}

/// What the radio says, for the radio pages.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RadioView {
    /// The hobby modes' (ui/hobby.rs): APRS stations and radiosondes heard (the latest first), the decoder's frames
    /// heard and decoded, and DRM's status screen.
    pub aprs: Vec<AprsHeard>,
    pub sondes: Vec<SondeHeard>,
    pub frames: (u32, u32),
    pub drm: Option<oneauto_radio::drm::Status>,
    /// The link: connected, the simulator, or why there is no radio.
    pub link: String,
    /// The arbiter's state (`@radio`): switching, active, off, absent; and its sentence.
    pub state: String,
    pub state_text: String,
    /// The mode active and its frequency; the note while the dongle is away (the periodic tyre check).
    pub mode: String,
    pub hz: u32,
    pub note: String,
    pub level: f32,
    pub snr: f32,
    /// The stereo blend, 0 (mono) to 100.
    pub stereo: u8,
    pub pi: Option<u16>,
    pub ps: String,
    pub rt: String,
    pub pty: Option<u8>,
    pub ct: Option<(i64, i32)>,
    /// A scan or a seek runs (`seeking`: a seek); what the last scan found so far; a seek's station.
    pub scanning: bool,
    pub seeking: bool,
    pub found: Vec<(u32, f32)>,
    pub hit: Option<u32>,
    /// The spectrum view's rows, newest first (at most `ROWS`), and their centre.
    pub spectrum: Vec<Vec<u8>>,
    pub spec_hz: u32,
    /// The noise floor by frequency (MHz, dBFS a bin), from the calibration's sweep and the spectrum view: the radio's
    /// health readout.
    pub noise: Vec<(u32, f32)>,
    /// The calibration: running, and its results (what, value, score; a score of 999 is a result to save).
    pub calibrating: bool,
    pub cal: Vec<(String, f32, f32)>,
    /// Paused (the ring filling), how far behind live, and the recording (seconds so far), from the player.
    pub held: bool,
    pub behind_s: u32,
    pub recording: Option<u32>,
    /// The stations a scan found where the car is now (by its GNSS position), and the last recording's file.
    pub here: Vec<u32>,
    pub recorded: String,
    /// The car's position (GNSS), for the Emergency page; the general receiver's squelch open; the channel scan.
    pub position: Option<(f64, f64)>,
    pub open: bool,
    pub chan_scan: bool,
    /// Bumped by every change: a page redraws only when it moved.
    pub version: u64,
}

impl RadioView {
    pub fn apply(&mut self, e: &Event) {
        match e {
            Event::Sensor(Line::Status { sensor, state, text }) if sensor == "radio" => (self.state, self.state_text) = (state.clone(), text.clone()),
            Event::Sensor(_) => return,
            Event::Mode { name, hz, note } => {
                if *hz != self.hz || *name != self.mode {
                    // Another station: what RDS said was the last one's.
                    (self.pi, self.ps, self.rt, self.pty, self.stereo, self.level, self.snr) = (None, String::new(), String::new(), None, 0, 0.0, 0.0);
                }
                if *name != self.mode {
                    (self.frames, self.drm) = ((0, 0), None);
                }
                (self.mode, self.hz, self.note) = (name.clone(), *hz, note.clone());
            }
            Event::Signal { hz, level, snr, stereo } if *hz == self.hz => (self.level, self.snr, self.stereo, self.open) = (*level, *snr, *stereo, *stereo > 50),
            Event::Rds(r) => match r {
                Rds::Pi(pi) => self.pi = Some(*pi),
                Rds::Ps(s) => self.ps = s.trim_end().to_string(),
                Rds::Rt(s) => self.rt = s.trim_end().to_string(),
                Rds::Pty(n) => self.pty = Some(*n),
                Rds::Ct(t, off) => self.ct = Some((*t, *off)),
            },
            Event::Found { hz, .. } if self.seeking => self.hit = Some(*hz),
            Event::Found { hz, db } => {
                if !self.found.iter().any(|f| f.0 == *hz) {
                    self.found.push((*hz, *db));
                }
            }
            Event::Scanned(_) => (self.scanning, self.seeking) = (false, false),
            Event::Station(st) => {
                let now = std::time::Instant::now();
                let count = self.aprs.iter().position(|a| a.st.call == st.call).map_or(0, |i| self.aprs.remove(i).count);
                self.aprs.insert(0, AprsHeard { st: st.clone(), at: now, count: count + 1 });
                self.aprs.truncate(APRS_KEPT);
            }
            Event::Sonde(fix) => {
                self.sondes.retain(|s| s.fix.serial != fix.serial);
                self.sondes.insert(0, SondeHeard { fix: fix.clone(), hz: self.hz, snr: self.snr, at: std::time::Instant::now() });
                self.sondes.truncate(SONDES_KEPT);
            }
            Event::Frames { heard, ok } => self.frames = (*heard, *ok),
            Event::Drm(st) => self.drm = Some(st.clone()),
            Event::Spectrum { hz, bins, .. } => {
                if *hz != self.spec_hz {
                    self.spectrum.clear();
                }
                self.spec_hz = *hz;
                self.spectrum.insert(0, bins.clone());
                self.spectrum.truncate(ROWS);
            }
            Event::Noise { mhz, db } => {
                match self.noise.iter_mut().find(|n| n.0 == *mhz) {
                    Some(n) => n.1 = *db,
                    None => self.noise.push((*mhz, *db)),
                }
                self.noise.sort_by_key(|n| n.0);
                self.noise.truncate(64);
            }
            Event::Cal { what, value, score } => {
                self.cal.push((what.clone(), *value, *score));
                self.cal.truncate(64);
                // The end: the frequency correction, or no FM station to calibrate on.
                if what == "ppm" || *value < 0.0 {
                    self.calibrating = false;
                }
            }
            _ => return,
        }
        self.version += 1;
    }
}

/// The spectrum view keeps this many rows (its waterfall).
pub const ROWS: usize = 48;

/// What the radio pages, the media keys and the bottom bar ask of the radio.
#[derive(Clone, Debug, PartialEq)]
pub enum RadioCmd {
    /// The radio becomes the source, at the station last tuned.
    Play,
    Pause,
    Toggle,
    /// Another source plays.
    Stop,
    Tune(Mode),
    Seek(bool),
    Scan,
    /// The next band: FM, medium wave, the shortwave bands.
    Band,
    /// The media keys: the next or previous preset in the band, or a seek when there are none.
    Next,
    Prev,
    /// The station tuned, as a preset.
    Save,
    Rename(usize, String),
    /// A preset one place up (true) or down.
    Move(usize, bool),
    Delete(usize),
    /// Live radio: back `REWIND_S`, and to now; a recording started or finished.
    Rewind,
    Live,
    Record,
    /// The simulator in place of the radio process.
    Sim(bool),
    /// The Emergency page: a group switched on (the maintainer holds any licence needed) or off; the channel tuned saved
    /// as a memory, or a memory deleted; the squelch's next step; a scan over these channels (or stopped).
    Licence(String, bool),
    Memorize(String),
    Forget(usize),
    Squelch,
    ChanScan(Option<Vec<Mode>>),
    /// The spectrum view open at this centre, or closed.
    View(Option<u32>),
    /// The calibration wizard, and its results kept as the settings.
    Calibrate,
    SaveCal,
}

impl RadioCmd {
    /// It makes the radio play (local music pauses for it).
    pub fn plays(&self) -> bool {
        matches!(self, RadioCmd::Play | RadioCmd::Tune(_) | RadioCmd::Seek(_) | RadioCmd::Band | RadioCmd::Next | RadioCmd::Prev | RadioCmd::Toggle | RadioCmd::Rewind | RadioCmd::Live)
    }

    /// A player's transport command as the radio's (the keys, the bar, the card, while the radio is the source).
    pub fn from_media(c: &crate::media::player::Cmd) -> Option<RadioCmd> {
        use crate::media::player::Cmd;
        Some(match c {
            Cmd::Toggle => RadioCmd::Toggle,
            Cmd::Play => RadioCmd::Play,
            Cmd::Pause => RadioCmd::Pause,
            Cmd::Next => RadioCmd::Next,
            Cmd::Prev => RadioCmd::Prev,
            _ => return None,
        })
    }
}

/// The frequency as the radio shows it: "98.3" MHz on FM, "1035" kHz on AM.
pub fn freq_text(m: Mode) -> (String, &'static str) {
    let hz = m.hz().unwrap_or(0);
    match m {
        Mode::Fm { .. } => (format!("{:.1}", f64::from(hz) / 1e6), "MHz"),
        _ if hz >= 30_000_000 => (format!("{:.3}", f64::from(hz) / 1e6), "MHz"),
        _ => (format!("{}", hz / 1000), "kHz"),
    }
}

enum Link {
    Socket(UnixStream),
    Engine(SyncSender<In>),
}

impl Link {
    fn send(&mut self, c: &Cmd) -> bool {
        match self {
            Link::Socket(s) => s.write_all(format!("{}\n", c.encode()).as_bytes()).is_ok(),
            Link::Engine(tx) => tx.send(In::Cmd(c.clone())).is_ok(),
        }
    }
}

/// The radio's audio on its way to the mixer: the local stream, at 48 kHz (volume, ducking and the call's mute as for
/// local music).
#[derive(Default)]
struct Player {
    sink: Option<AudioSink>,
    on: bool,
    pts_us: u64,
    buf: Vec<i32>,
    filling: bool,
    shift: Timeshift,
    out: Vec<i16>,
    rec: Option<Recorder>,
    /// The last recording's file, or why it failed.
    recorded: String,
    /// g-batch: the voice assistant paused it (its end resumes it).
    voice_held: bool,
}

impl Player {
    /// Live audio: recorded if a recording runs, through the timeshift, and what plays now to the mixer.
    fn live(&mut self, p: &[i16]) {
        if let Some(r) = self.rec.as_mut()
            && !r.write(p)
        {
            self.finish();
        }
        let mut out = std::mem::take(&mut self.out);
        out.clear();
        self.shift.push(p, &mut out);
        if !out.is_empty() {
            self.pcm(&out);
        }
        self.out = out;
    }

    fn finish(&mut self) {
        if let Some(r) = self.rec.take() {
            self.recorded = match r.finish() {
                Ok(p) => p.display().to_string(),
                Err(e) => format!("not saved: {e}"),
            };
        }
    }

    /// Back or to now: what the mixer queued goes, and the prebuffer fills again from the new place.
    fn jump(&mut self) {
        if let (true, Some(sink)) = (self.on, self.sink.as_ref()) {
            sink.local_flush();
        }
        (self.filling, self.pts_us) = (true, 0);
        self.buf.clear();
    }

    fn pcm(&mut self, p: &[i16]) {
        let Some(sink) = self.sink.as_ref() else { return };
        if !self.on {
            // The music arbiter (media::arbiter, Owner::Radio) paused local and Bluetooth music and muted the phone's.
            sink.local_start(48_000);
            (self.on, self.pts_us, self.filling) = (true, 0, true);
        }
        self.buf.extend(p.iter().map(|&s| i32::from(s) << 16));
        if self.filling && self.buf.len() < 48 * 2 * PREBUFFER_MS {
            return;
        }
        self.filling = false;
        let frames = self.buf.len() as u64 / 2;
        // shortcut: no rate matching between the dongle's clock and the DAC's; the mixer drops the oldest past 1 s
        // queued, and a dry queue is a short silence. Upgrade if the Pi shows drift (hardware checks).
        sink.local_data(self.pts_us, std::mem::take(&mut self.buf));
        self.pts_us += frames * 1_000_000 / 48_000;
    }

    fn stop(&mut self) {
        if let (true, Some(sink)) = (self.on, self.sink.as_ref()) {
            sink.local_end();
        }
        (self.on, self.filling, self.voice_held) = (false, false, false);
        self.buf.clear();
        self.shift.clear();
        self.finish();
    }
}

/// A scan over a channel list (the Emergency page's): each channel listened to `DWELL`, held while its squelch is
/// open and for `HANG` after.
struct ChanScan {
    list: Vec<Mode>,
    i: usize,
    at: std::time::Instant,
    heard: Option<std::time::Instant>,
}

pub const DWELL: Duration = Duration::from_millis(1500);
pub const HANG: Duration = Duration::from_secs(3);

struct Inner {
    ui_up: AtomicBool,
    started: AtomicBool,
    /// The maintainer wants the radio heard; a call or the mute make a gap (§5) whatever it wants.
    on: AtomicBool,
    call: AtomicBool,
    muted: AtomicBool,
    /// A seek asked for: its result is tuned.
    seeking: AtomicBool,
    /// Root was asked to set the clock from RDS (once a run).
    clock_asked: AtomicBool,
    /// The car's position (GNSS), for the stations by place.
    position: Box<dyn Fn() -> Option<(f64, f64)> + Send + Sync>,
    /// The Emergency page's channel scan.
    chan_scan: Mutex<Option<ChanScan>>,
    /// Aircraft and vessels heard, for the map layers (`targets`).
    targets: Mutex<oneauto_radio::targets::Cache>,
    recordings: PathBuf,
    desired: Mutex<Desired>,
    settings: Mutex<Option<RadioSettings>>,
    link: Mutex<Option<Link>>,
    view: Mutex<RadioView>,
    player: Mutex<Player>,
    /// The tyre lines and statuses: to the Drive model.
    on_sensor: Box<dyn Fn(Line) + Send + Sync>,
    request: PathBuf,
    socket: PathBuf,
    settings_path: PathBuf,
}

/// The handle the UI, the vehicle link and the radio thread share.
#[derive(Clone)]
pub struct Radio(Arc<Inner>);

impl Radio {
    /// Starts nothing and reads nothing.
    pub fn new(request: PathBuf, on_sensor: Box<dyn Fn(Line) + Send + Sync>) -> Self {
        Radio(Arc::new(Inner {
            ui_up: AtomicBool::new(false),
            started: AtomicBool::new(false),
            on: AtomicBool::new(false),
            call: AtomicBool::new(false),
            muted: AtomicBool::new(false),
            seeking: AtomicBool::new(false),
            clock_asked: AtomicBool::new(false),
            position: Box::new(|| None),
            chan_scan: Mutex::new(None),
            targets: Mutex::default(),
            recordings: PathBuf::from(RECORDINGS),
            desired: Mutex::default(),
            settings: Mutex::new(None),
            link: Mutex::new(None),
            view: Mutex::default(),
            player: Mutex::default(),
            on_sensor,
            request,
            socket: PathBuf::from(SOCKET),
            settings_path: PathBuf::from(SETTINGS_PATH),
        }))
    }

    /// Somewhere else (the tests): the settings file and the socket.
    pub fn with_paths(self, settings: PathBuf, socket: PathBuf) -> Self {
        let mut r = self;
        if let Some(i) = Arc::get_mut(&mut r.0) {
            (i.settings_path, i.socket) = (settings, socket);
        }
        r
    }

    /// Where recordings go (the tests').
    pub fn with_recordings(self, dir: PathBuf) -> Self {
        let mut r = self;
        if let Some(i) = Arc::get_mut(&mut r.0) {
            i.recordings = dir;
        }
        r
    }

    /// The car's position, when GNSS has one (the stations by place).
    pub fn with_position(self, f: Box<dyn Fn() -> Option<(f64, f64)> + Send + Sync>) -> Self {
        let mut r = self;
        if let Some(i) = Arc::get_mut(&mut r.0) {
            i.position = f;
        }
        r
    }

    /// The audio thread's sink: the radio's audio goes to the mixer through it.
    pub fn set_audio(&self, sink: AudioSink) {
        self.0.player.lock().unwrap_or_else(PoisonError::into_inner).sink = Some(sink);
    }

    /// Audio from the radio (S16 stereo, 48 kHz): played while the radio is the source and heard (through the
    /// timeshift); a pause as long as the ring lets the station go (a gap for the tyres, §5).
    pub fn pcm(&self, p: &[i16]) {
        let d = self.desired();
        if d.audible && d.source.is_some() {
            let full = {
                let mut pl = self.0.player.lock().unwrap_or_else(PoisonError::into_inner);
                pl.live(p);
                pl.shift.full()
            };
            if full {
                self.0.on.store(false, SeqCst);
                self.heard();
            }
        }
    }

    /// ui-up is written: the radio may start from now on, now if something already wants it (the tyres added).
    pub fn ui_up(&self) {
        self.0.ui_up.store(true, SeqCst);
        if self.desired() != Desired::default() {
            self.start();
        }
    }

    /// The settings, read from their file at the first use.
    pub fn settings(&self) -> RadioSettings {
        let mut s = self.0.settings.lock().unwrap_or_else(PoisonError::into_inner);
        s.get_or_insert_with(|| crate::data::read_text(&self.0.settings_path, 64 * 1024).map(|t| RadioSettings::decode(&t)).unwrap_or_default()).clone()
    }

    /// New settings: saved, and the radio told what changed.
    pub fn set_settings(&self, new: RadioSettings) {
        let old = self.settings();
        if old == new {
            return;
        }
        *self.0.settings.lock().unwrap_or_else(PoisonError::into_inner) = Some(new.clone());
        if let Err(e) = crate::data::write_atomic(&self.0.settings_path, new.encode().as_bytes()) {
            log::warn!("radio: {}: {e}", self.0.settings_path.display());
        }
        if old.sim != new.sim {
            self.0.player.lock().unwrap_or_else(PoisonError::into_inner).stop();
            self.drop_link(); // the thread links again, the other way
        }
        for c in new.cmds().into_iter().filter(|c| !old.cmds().contains(c)) {
            self.send(&c);
        }
    }

    /// What the radio says, with the player's state and the stations heard where the car is.
    pub fn view(&self) -> RadioView {
        let mut v = self.0.view.lock().unwrap_or_else(PoisonError::into_inner).clone();
        {
            let p = self.0.player.lock().unwrap_or_else(PoisonError::into_inner);
            (v.held, v.behind_s, v.recording, v.recorded) = (p.shift.held, p.shift.behind_s(), p.rec.as_ref().map(Recorder::seconds), p.recorded.clone());
        }
        v.position = (self.0.position)();
        v.chan_scan = self.0.chan_scan.lock().unwrap_or_else(PoisonError::into_inner).is_some();
        if let Some((lat, lon)) = v.position {
            let c = cell(lat, lon);
            v.here = self.settings().places.iter().find(|p| (p.0, p.1) == c).map(|p| p.2.clone()).unwrap_or_default();
        }
        v
    }

    pub fn desired(&self) -> Desired {
        self.0.desired.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// A change of what OneAuto wants: the radio started if it is now needed, and told.
    pub fn want(&self, f: impl FnOnce(&mut Desired)) {
        let (old, new) = {
            let mut d = self.0.desired.lock().unwrap_or_else(PoisonError::into_inner);
            let old = d.clone();
            f(&mut d);
            (old, d.clone())
        };
        if old == new {
            return;
        }
        if !new.audible || new.source.is_none() {
            self.0.player.lock().unwrap_or_else(PoisonError::into_inner).stop();
        }
        if new != Desired::default() {
            self.start();
        }
        for c in new.cmds().into_iter().zip(old.cmds()).filter(|(n, o)| n != o).map(|(n, _)| n) {
            self.send(&c);
        }
    }

    /// The radio is the audio source (playing or paused).
    pub fn is_source(&self) -> bool {
        self.desired().source.is_some()
    }

    /// The radio is the source and the maintainer wants it heard (it may still be in a call's or the mute's gap).
    pub fn playing(&self) -> bool {
        self.is_source() && self.0.on.load(SeqCst)
    }

    /// A call runs: a gap (the dongle may check the tyres meanwhile).
    pub fn set_call(&self, call: bool) {
        if self.0.call.swap(call, SeqCst) != call {
            self.heard();
        }
    }

    /// The sound is muted: a gap too.
    pub fn set_muted(&self, muted: bool) {
        if self.0.muted.swap(muted, SeqCst) != muted {
            self.heard();
        }
    }

    fn heard(&self) {
        let audible = self.0.on.load(SeqCst) && !self.0.call.load(SeqCst) && !self.0.muted.load(SeqCst);
        self.want(|d| d.audible = audible && d.source.is_some());
    }

    /// g-batch: the voice assistant pauses the radio (the timeshift holds it, so nothing is missed: it plays on from
    /// there) and its end resumes it, unless the maintainer had paused it, or pressed play or pause meanwhile.
    pub fn voice(&self, on: bool) {
        let playing = self.playing();
        let mut p = self.0.player.lock().unwrap_or_else(PoisonError::into_inner);
        if on && playing && !p.shift.held {
            (p.shift.held, p.voice_held) = (true, true);
        } else if !on && std::mem::take(&mut p.voice_held) {
            p.shift.held = false;
        }
    }

    /// A command from the radio pages, the media keys or the bottom bar.
    pub fn command(&self, c: RadioCmd) {
        if matches!(c, RadioCmd::Play | RadioCmd::Pause | RadioCmd::Toggle) {
            self.0.player.lock().unwrap_or_else(PoisonError::into_inner).voice_held = false; // the maintainer's choice wins
        }
        let s = self.settings();
        let cur = self.desired().source.unwrap_or(s.last);
        let plan = Plan::of(cur);
        let tune = |m: Mode| {
            // The broadcast station last tuned is the Radio page's; the Emergency page's channels are not.
            if !matches!(m, Mode::General { .. }) && !is_hobby(m) {
                let mut s = self.settings();
                s.last = m;
                self.set_settings(s);
            }
            self.0.on.store(true, SeqCst);
            self.want(|d| d.source = Some(m));
            self.heard();
        };
        match c {
            // Paused, live radio keeps coming into the ring; play resumes where it stopped (crate::radio::timeshift).
            RadioCmd::Play if self.playing() => self.0.player.lock().unwrap_or_else(PoisonError::into_inner).shift.held = false,
            RadioCmd::Play => tune(cur),
            RadioCmd::Pause if self.playing() => self.0.player.lock().unwrap_or_else(PoisonError::into_inner).shift.held = true,
            RadioCmd::Pause => {}
            RadioCmd::Toggle if self.playing() => {
                let mut p = self.0.player.lock().unwrap_or_else(PoisonError::into_inner);
                p.shift.held = !p.shift.held;
            }
            RadioCmd::Toggle => tune(cur),
            RadioCmd::Rewind | RadioCmd::Live => {
                let mut p = self.0.player.lock().unwrap_or_else(PoisonError::into_inner);
                if c == RadioCmd::Rewind {
                    p.shift.rewind(REWIND_S);
                } else {
                    p.shift.live();
                }
                p.jump();
            }
            RadioCmd::Record => {
                let mut p = self.0.player.lock().unwrap_or_else(PoisonError::into_inner);
                if p.rec.is_some() {
                    p.finish();
                } else {
                    let (f, unit) = freq_text(cur);
                    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
                    let name = format!("radio-{t}-{f}{}", if unit == "MHz" { "MHz" } else { "kHz" });
                    match Recorder::start(&self.0.recordings, &name) {
                        Ok(r) => p.rec = Some(r),
                        Err(e) => p.recorded = format!("not recording: {e}"),
                    }
                }
            }
            RadioCmd::Sim(on) => {
                let mut s = s;
                s.sim = on;
                self.set_settings(s);
            }
            RadioCmd::Licence(id, on) => {
                let mut s = s;
                s.licensed.retain(|x| *x != id);
                if on && oneauto_radio::emergency::group(&id).is_some() {
                    s.licensed.push(id);
                }
                self.set_settings(s);
            }
            RadioCmd::Memorize(name) => {
                let mut s = s;
                if matches!(cur, Mode::General { .. }) && !s.memories.iter().any(|m| m.mode == cur) && s.memories.len() < PRESETS {
                    s.memories.push(Station { mode: cur, name: clean_name(&name) });
                    self.set_settings(s);
                }
            }
            RadioCmd::Forget(i) => {
                let mut s = s;
                if i < s.memories.len() {
                    s.memories.remove(i);
                    self.set_settings(s);
                }
            }
            RadioCmd::Squelch => {
                let mut s = s;
                s.squelch = match s.squelch {
                    0 => 6,
                    1..=6 => 10,
                    7..=10 => 15,
                    11..=15 => 20,
                    _ => 0,
                };
                self.set_settings(s);
            }
            RadioCmd::ChanScan(list) => {
                let list = list.filter(|l| l.len() > 1);
                if let Some(l) = list.as_ref() {
                    tune(l[0]);
                }
                *self.0.chan_scan.lock().unwrap_or_else(PoisonError::into_inner) = list.map(|list| ChanScan { list, i: 0, at: std::time::Instant::now(), heard: None });
            }
            RadioCmd::Stop => {
                self.0.on.store(false, SeqCst);
                self.want(|d| (d.source, d.audible) = (None, false));
            }
            RadioCmd::Tune(m) => tune(m),
            RadioCmd::Seek(up) => {
                if !self.is_source() {
                    tune(cur);
                }
                self.0.seeking.store(true, SeqCst);
                self.begin(false);
                self.send(&Cmd::Seek(up));
            }
            RadioCmd::Scan => {
                if !self.is_source() {
                    tune(cur);
                }
                self.begin(true);
                self.send(&Cmd::Scan);
            }
            RadioCmd::Band => {
                let plans = oneauto_radio::bands::PLANS;
                let next = plans[(plans.iter().position(|p| *p == plan).unwrap_or(0) + 1) % plans.len()];
                let known = s.presets.iter().chain(&s.stations).map(|st| st.mode).find(|m| Plan::of(*m) == next && m.name() == next.mode(0).name());
                tune(known.unwrap_or_else(|| next.mode(next.snap((next.first + next.last) / 2))));
            }
            RadioCmd::Next | RadioCmd::Prev => {
                let up = c == RadioCmd::Next;
                let here: Vec<Mode> = s.presets.iter().map(|p| p.mode).filter(|m| Plan::of(*m) == plan).collect();
                match here.iter().position(|m| *m == cur) {
                    _ if here.is_empty() => self.command(RadioCmd::Seek(up)),
                    Some(i) => tune(here[(i + if up { 1 } else { here.len() - 1 }) % here.len()]),
                    None => tune(if up { here[0] } else { here[here.len() - 1] }),
                }
            }
            RadioCmd::Save => {
                let mut s = s;
                if !s.presets.iter().any(|p| p.mode == cur) && s.presets.len() < PRESETS {
                    let v = self.view();
                    let name = if v.hz == cur.hz().unwrap_or(0) && !v.ps.is_empty() { clean_name(&v.ps) } else { String::new() };
                    s.presets.push(Station { mode: cur, name });
                    self.set_settings(s);
                }
            }
            RadioCmd::Rename(i, name) => {
                let mut s = s;
                if let Some(p) = s.presets.get_mut(i) {
                    p.name = clean_name(&name);
                    self.set_settings(s);
                }
            }
            RadioCmd::Move(i, up) => {
                let mut s = s;
                let j = if up { i.checked_sub(1) } else { Some(i + 1) };
                if let Some(j) = j.filter(|&j| j < s.presets.len() && i < s.presets.len()) {
                    s.presets.swap(i, j);
                    self.set_settings(s);
                }
            }
            RadioCmd::Delete(i) => {
                let mut s = s;
                if i < s.presets.len() {
                    s.presets.remove(i);
                    self.set_settings(s);
                }
            }
            RadioCmd::View(hz) => self.want(|d| d.view = hz.map(|hz| Mode::Spectrum { hz })),
            RadioCmd::Calibrate => {
                {
                    let mut v = self.0.view.lock().unwrap_or_else(PoisonError::into_inner);
                    (v.calibrating, v.version) = (true, v.version + 1);
                    v.cal.clear();
                }
                self.start();
                self.send(&Cmd::Calibrate);
            }
            RadioCmd::SaveCal => {
                let mut s = s;
                for (what, value, _) in self.view().cal.iter().filter(|c| c.2 >= 900.0) {
                    match what.as_str() {
                        "fm" if *value > 0.0 => {
                            s.tuning.gains[Kind::Fm as usize] = *value;
                            s.tuning.gains[Kind::Spectrum as usize] = *value;
                        }
                        "ppm" => s.tuning.ppm = (*value as i32).clamp(-200, 200),
                        _ => {}
                    }
                }
                self.set_settings(s);
            }
        }
    }

    /// A scan (the list starts again) or a seek begins.
    fn begin(&self, scan: bool) {
        let mut v = self.0.view.lock().unwrap_or_else(PoisonError::into_inner);
        (v.scanning, v.seeking, v.hit) = (true, !scan, None);
        if scan {
            v.found.clear();
        }
        v.version += 1;
    }

    /// The map layers (another feature's, f-maps) on or off: the radio then sweeps for aircraft (ADS-B) and vessels
    /// (AIS) a few seconds every few minutes, or all the time when nothing else wants the dongle (§5).
    pub fn layers(&self, aircraft: bool, ships: bool) {
        self.want(|d| (d.aircraft, d.ships) = (aircraft, ships));
    }

    /// The aircraft and vessels heard in the last five minutes, each with its age, newest first: what the map layers
    /// draw (CHANGELOG.md, "Targets").
    pub fn targets(&self) -> Vec<(oneauto_radio::targets::Target, Duration)> {
        self.0.targets.lock().unwrap_or_else(PoisonError::into_inner).list(std::time::Instant::now())
    }

    /// The tyres added (`Some(mhz315)`) or not.
    pub fn tyres(&self, t: Option<bool>) {
        self.want(|d| d.tyres = t);
    }

    /// Detect: the radio started if need be, and asked.
    pub fn detect(&self) {
        self.start();
        self.send(&Cmd::Detect);
    }

    /// A one-shot command (seek, scan, calibrate); dropped if no radio is linked.
    pub fn send(&self, c: &Cmd) {
        if let Some(l) = self.0.link.lock().unwrap_or_else(PoisonError::into_inner).as_mut()
            && !l.send(c)
        {
            log::info!("radio: {} not sent: the link is down", c.encode());
        }
    }

    fn drop_link(&self) {
        if let Some(l) = self.0.link.lock().unwrap_or_else(PoisonError::into_inner).take() {
            match l {
                Link::Socket(s) => {
                    let _ = s.shutdown(std::net::Shutdown::Both);
                }
                Link::Engine(tx) => {
                    let _ = tx.send(In::Gone);
                }
            }
        }
    }

    /// The radio thread, once, after ui-up.
    pub fn start(&self) {
        if !self.0.ui_up.load(SeqCst) || self.0.started.swap(true, SeqCst) {
            return;
        }
        let me = self.clone();
        if let Err(e) = std::thread::Builder::new().name("radio".into()).spawn(move || me.link_loop()) {
            log::error!("radio: cannot start the radio link: {e}");
        }
    }

    pub fn started(&self) -> bool {
        self.0.started.load(SeqCst)
    }

    fn say(&self, s: String) {
        let mut v = self.0.view.lock().unwrap_or_else(PoisonError::into_inner);
        v.link = s;
        v.version += 1;
    }

    /// One line from the radio (the process's, or the in-process engine's).
    pub fn line(&self, l: &str) {
        let Some(e) = Event::decode(l) else { return };
        if let Event::Sensor(s) = &e {
            (self.0.on_sensor)(s.clone());
        }
        if let Event::Target(t) = e {
            return self.0.targets.lock().unwrap_or_else(PoisonError::into_inner).insert(t, std::time::Instant::now());
        }
        let (v, hit) = {
            let mut v = self.0.view.lock().unwrap_or_else(PoisonError::into_inner);
            let hit = if matches!(e, Event::Scanned(_)) { v.hit.take() } else { None };
            v.apply(&e);
            (v.clone(), hit)
        };
        // The channel scan: on to the next channel unless this one is heard (or was, a moment ago).
        if let Event::Signal { hz, stereo, .. } = e {
            let next = {
                let mut cs = self.0.chan_scan.lock().unwrap_or_else(PoisonError::into_inner);
                cs.as_mut().and_then(|c| {
                    let now = std::time::Instant::now();
                    if c.list[c.i].hz() != Some(hz) {
                        return None;
                    }
                    if stereo > 50 {
                        c.heard = Some(now);
                    }
                    let quiet = c.heard.is_none_or(|t| now.saturating_duration_since(t) >= HANG);
                    if quiet && now.saturating_duration_since(c.at) >= DWELL {
                        (c.i, c.at, c.heard) = ((c.i + 1) % c.list.len(), now, None);
                        return Some(c.list[c.i]);
                    }
                    None
                })
            };
            if let Some(m) = next {
                self.0.on.store(true, SeqCst);
                self.want(|d| d.source = Some(m));
                self.heard();
            }
        }
        match e {
            // A seek's result is tuned (the radio already went there).
            Event::Scanned(_) if self.0.seeking.swap(false, SeqCst) => {
                if let Some(hz) = hit {
                    let src = self.desired().source.unwrap_or(self.settings().last);
                    self.command(RadioCmd::Tune(Plan::of(src).mode(hz)));
                }
            }
            // A scan's stations are the band's list from now on (names kept from before); where the car is, if GNSS
            // knows, the place remembers them.
            Event::Scanned(_) => {
                let mut s = self.settings();
                if let Some((lat, lon)) = (self.0.position)() {
                    let (a, b) = cell(lat, lon);
                    s.places.retain(|p| (p.0, p.1) != (a, b));
                    s.places.insert(0, (a, b, v.found.iter().map(|f| f.0).collect()));
                    s.places.truncate(PLACES);
                }
                let band = Plan::of(self.desired().source.unwrap_or(s.last));
                let old = std::mem::take(&mut s.stations);
                s.stations = old.iter().filter(|st| Plan::of(st.mode) != band).cloned().collect();
                for (hz, _) in &v.found {
                    let mode = band.mode(*hz);
                    let name = old.iter().find(|st| st.mode == mode).map(|st| st.name.clone()).unwrap_or_default();
                    s.stations.push(Station { mode, name });
                }
                s.stations.truncate(STATIONS);
                self.set_settings(s);
            }
            // The clock from RDS (crate::radio's lowest source: root uses it only if nothing better set the time),
            // once a run, and never from the simulator.
            Event::Rds(Rds::Ct(..)) if !self.settings().sim && !self.0.clock_asked.swap(true, SeqCst) => {
                if let Err(e) = crate::power::request(&self.0.request, crate::power::Request::RdsClock) {
                    log::info!("radio: no clock asked from RDS: {e}");
                }
            }
            // The station's own name for the list, once heard.
            Event::Rds(Rds::Ps(ps)) => {
                let mut s = self.settings();
                let here = self.desired().source;
                if let Some(st) = s.stations.iter_mut().find(|st| Some(st.mode) == here && st.name != clean_name(&ps)) {
                    st.name = clean_name(&ps);
                    self.set_settings(s);
                }
            }
            _ => {}
        }
    }

    /// Everything OneAuto wants, to a fresh link.
    fn hello(&self, link: &mut Link) {
        let s = self.settings();
        for c in s.cmds().into_iter().chain(self.desired().cmds()) {
            link.send(&c);
        }
    }

    fn link_loop(&self) {
        crate::vehicle::lower_priority();
        let mut asked = false;
        loop {
            let sim = self.settings().sim || std::env::var("ONEAUTO_RADIO_SIM").is_ok_and(|v| v == "1");
            if sim {
                self.run_sim();
            } else {
                if !asked || !self.0.socket.exists() {
                    asked = crate::power::request(&self.0.request, crate::power::Request::StartRadio).is_ok();
                    let end = std::time::Instant::now() + Duration::from_secs(3);
                    while !self.0.socket.exists() && std::time::Instant::now() < end {
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
                match UnixStream::connect(&self.0.socket) {
                    Err(e) => self.say(format!("No radio process ({e}): the radio is off")),
                    Ok(conn) => {
                        self.say("Radio process connected".into());
                        self.run_socket(conn);
                        self.say("The radio process stopped: starting it again".into());
                        asked = false;
                    }
                }
            }
            std::thread::sleep(Duration::from_secs(if sim { 1 } else { 10 }));
        }
    }

    /// The radio process: its lines, at most LINE bytes each (a longer one is skipped), until it goes.
    fn run_socket(&self, conn: UnixStream) {
        let Ok(w) = conn.try_clone() else { return };
        // The audio: raw S16LE stereo on the second socket, for as long as the process runs.
        let (me, audio) = (self.clone(), self.0.socket.with_file_name("audio"));
        std::thread::spawn(move || {
            let Ok(mut a) = UnixStream::connect(&audio) else { return };
            // Whole frames only (4 bytes); a split one waits for the next read.
            let (mut b, mut s, mut carry) = (vec![0u8; 8192], Vec::with_capacity(4096), 0);
            while let Ok(n) = a.read(&mut b[carry..]) {
                if n == 0 {
                    break;
                }
                let (have, whole) = (carry + n, (carry + n) / 4 * 4);
                s.clear();
                s.extend(b[..whole].as_chunks::<2>().0.iter().map(|x| i16::from_le_bytes(*x)));
                me.pcm(&s);
                b.copy_within(whole..have, 0);
                carry = have - whole;
            }
        });
        let mut link = Link::Socket(w);
        self.hello(&mut link);
        *self.0.link.lock().unwrap_or_else(PoisonError::into_inner) = Some(link);
        let mut r = std::io::BufReader::new(conn);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match (&mut r).take(LINE as u64 + 1).read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            if buf.last() != Some(&b'\n') {
                let mut skip = Vec::new();
                if (&mut r).take(64 * 1024).read_until(b'\n', &mut skip).map_or(true, |n| n == 0) {
                    break;
                }
                continue;
            }
            if let Ok(l) = std::str::from_utf8(&buf[..buf.len() - 1]) {
                self.line(l);
            }
        }
        *self.0.link.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// The simulator: the engine on a thread here, with the simulated dongle, until the setting goes off.
    fn run_sim(&self) {
        use oneauto_radio::engine::Out;
        let (tx, out) = oneauto_radio::engine::spawn(oneauto_radio::sim::SimDongle::new(true), None);
        let mut link = Link::Engine(tx);
        self.hello(&mut link);
        *self.0.link.lock().unwrap_or_else(PoisonError::into_inner) = Some(link);
        self.say("Simulated radio (no RTL-SDR used)".into());
        loop {
            match out.recv_timeout(Duration::from_millis(500)) {
                Ok(Out::Line(l)) => self.line(&l),
                Ok(Out::Pcm(p)) => {
                    self.pcm(&p);
                    oneauto_radio::engine::recycle(p);
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(_) => break,
            }
            if self.0.link.lock().unwrap_or_else(PoisonError::into_inner).is_none() {
                break; // the setting went off: drop_link took it
            }
        }
    }
}

/// 0.12 integration: one of the radio's aircraft or vessels (f-radio's cache: knots, feet, the course) as a Map page
/// target (f-maps' layers: km/h, metres, the heading), heard `age` ago.
pub fn map_target(t: oneauto_radio::targets::Target, age: Duration, now: std::time::Instant) -> oneauto_maps::layers::Target {
    use oneauto_maps::layers::Kind as K;
    oneauto_maps::layers::Target {
        kind: match t.kind {
            oneauto_radio::targets::Kind::Aircraft => K::Aircraft,
            oneauto_radio::targets::Kind::Vessel => K::Vessel,
        },
        lat: t.lat,
        lon: t.lon,
        heading: t.course.map(f64::from),
        speed_kph: t.speed_kt.map(|k| f64::from(k) * 1.852),
        alt_m: t.alt_ft.map(|f| f64::from(f) * 0.3048),
        seen: now.checked_sub(age).unwrap_or(now),
        id: t.id,
        name: t.name,
    }
}

/// The APRS stations and radiosondes heard (the Hobby page's lists) as Map page targets: km/h, metres, the heading.
pub fn hobby_targets(v: &RadioView) -> Vec<oneauto_maps::layers::Target> {
    use oneauto_maps::layers::{Kind as K, Target};
    let stations = v.aprs.iter().map(|a| Target {
        id: a.st.call.clone(),
        kind: K::Station,
        lat: a.st.lat,
        lon: a.st.lon,
        heading: a.st.course.map(f64::from),
        speed_kph: a.st.speed_kt.map(|k| f64::from(k) * 1.852),
        alt_m: None,
        name: a.st.call.clone(),
        seen: a.at,
    });
    let sondes = v.sondes.iter().map(|s| Target { id: s.fix.serial.clone(), kind: K::Sonde, lat: s.fix.lat, lon: s.fix.lon, heading: None, speed_kph: None, alt_m: Some(s.fix.alt_m), name: s.fix.serial.clone(), seen: s.at });
    stations.chain(sondes).collect()
}

/// The radio's target cache is the Map page's aircraft and vessel layers (given to it once, `Ui::add_map_layer`), and
/// what the hobby modes heard its APRS and radiosonde layers.
impl oneauto_maps::layers::Layer for Radio {
    fn targets(&mut self, now: std::time::Instant) -> Vec<oneauto_maps::layers::Target> {
        let mut all: Vec<_> = Radio::targets(self).into_iter().map(|(t, age)| map_target(t, age, now)).collect();
        all.extend(hobby_targets(&self.0.view.lock().unwrap_or_else(PoisonError::into_inner)));
        all
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_radio_plays_through_the_local_stream_after_its_prebuffer() {
        use crate::audio::AudioMsg;
        let (sink, rx) = AudioSink::new();
        let r = Radio::new(PathBuf::from("/nonexistent"), Box::new(|_| {}));
        r.set_audio(sink);
        r.pcm(&[1; 960]);
        assert!(rx.try_recv().is_err(), "not the source: nothing");
        r.want(|d| (d.source, d.audible) = (Some(Mode::Fm { hz: 98_300_000 }), true));
        r.pcm(&[1; 960]); // 10 ms
        assert_eq!(rx.try_recv(), Ok(AudioMsg::LocalStart { rate: 48_000 }));
        assert!(rx.try_recv().is_err(), "filling (the phone's media is the music arbiter's to mute: Owner::Radio)");
        for _ in 0..14 {
            r.pcm(&[1; 960]);
        }
        match rx.try_recv() {
            Ok(AudioMsg::LocalData { pts_us: 0, samples }) => assert_eq!((samples.len(), samples[0]), (960 * 15, 1 << 16)),
            m => panic!("{m:?}"),
        }
        r.want(|d| d.audible = false);
        assert_eq!(rx.try_recv(), Ok(AudioMsg::LocalEnd));
        assert!(rx.try_recv().is_err());
    }

    /// Paused, the ring keeps filling and nothing plays; play resumes behind live; "record this" writes a WAV file.
    #[test]
    fn pause_rewind_and_record() {
        use crate::audio::AudioMsg;
        let dir = std::env::temp_dir().join(format!("oneauto-radio-rec-{}", std::process::id()));
        let (sink, rx) = AudioSink::new();
        let r = Radio::new(PathBuf::from("/nonexistent"), Box::new(|_| {})).with_recordings(dir.clone()).with_paths(dir.join("radio.txt"), dir.join("sock"));
        r.set_audio(sink);
        r.command(RadioCmd::Play);
        r.command(RadioCmd::Record);
        let second = vec![7i16; timeshift::PER_S];
        r.pcm(&second);
        assert!(std::iter::from_fn(|| rx.try_recv().ok()).any(|m| matches!(m, AudioMsg::LocalData { .. })), "playing");
        r.command(RadioCmd::Toggle);
        assert!(r.view().held, "paused");
        r.pcm(&second);
        assert!(!std::iter::from_fn(|| rx.try_recv().ok()).any(|m| matches!(m, AudioMsg::LocalData { .. })), "paused: nothing plays");
        r.command(RadioCmd::Toggle);
        r.pcm(&second);
        assert_eq!(r.view().behind_s, 1, "resumed a second behind live");
        r.command(RadioCmd::Live);
        assert_eq!(r.view().behind_s, 0);
        assert_eq!(r.view().recording, Some(3));
        r.command(RadioCmd::Record);
        let v = r.view();
        assert!(v.recording.is_none() && v.recorded.ends_with("MHz.wav"), "{}", v.recorded);
        assert_eq!(std::fs::metadata(&v.recorded).map(|m| m.len()).ok(), Some(44 + 3 * 48_000 * 4));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// g-batch: the assistant pauses the radio and resumes it a little behind live; a pause the maintainer made stays.
    #[test]
    fn the_assistant_pauses_and_resumes() {
        let dir = std::env::temp_dir().join(format!("oneauto-radio-voice-{}", std::process::id()));
        let (sink, _rx) = AudioSink::new();
        let r = Radio::new(PathBuf::from("/nonexistent"), Box::new(|_| {})).with_paths(dir.join("radio.txt"), dir.join("sock"));
        r.set_audio(sink);
        r.command(RadioCmd::Play);
        let second = vec![7i16; timeshift::PER_S];
        r.pcm(&second);
        r.voice(true);
        assert!(r.view().held, "paused for the assistant");
        r.pcm(&second);
        r.voice(false);
        assert!(!r.view().held, "resumed at its end");
        r.pcm(&second);
        assert_eq!(r.view().behind_s, 1, "where it stopped: nothing missed");
        r.command(RadioCmd::Pause);
        r.voice(true);
        r.voice(false);
        assert!(r.view().held, "the maintainer's pause stays");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The Emergency page's scan: on after its dwell while the squelch is shut; held while it is open.
    #[test]
    fn the_channel_scan_moves_on_and_holds_on_activity() {
        let dir = std::env::temp_dir().join(format!("oneauto-radio-scan-{}", std::process::id()));
        let r = Radio::new(PathBuf::from("/nonexistent"), Box::new(|_| {})).with_paths(dir.join("radio.txt"), dir.join("sock"));
        let ch = |hz| Mode::General { hz, demod: Demod::Nfm };
        r.command(RadioCmd::ChanScan(Some(vec![ch(156_800_000), ch(156_300_000)])));
        assert_eq!(r.desired().source, Some(ch(156_800_000)));
        r.line("mode gen 156800000 ");
        r.line("sig 156800000 -40.0 20.0 100");
        std::thread::sleep(DWELL + Duration::from_millis(100));
        r.line("sig 156800000 -40.0 20.0 100");
        assert_eq!(r.desired().source, Some(ch(156_800_000)), "someone talking: held");
        r.line("sig 156800000 -60.0 2.0 0");
        assert_eq!(r.desired().source, Some(ch(156_800_000)), "and a moment after");
        std::thread::sleep(HANG);
        r.line("sig 156800000 -60.0 2.0 0");
        assert_eq!(r.desired().source, Some(ch(156_300_000)), "quiet: the next channel");
        r.command(RadioCmd::ChanScan(None));
        assert!(!r.view().chan_scan);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn targets_for_the_map_layers() {
        let r = Radio::new(PathBuf::from("/nonexistent"), Box::new(|_| {}));
        r.line("ship 419000123 9.96667 76.24167 12.3 87.5 SAGAR_DEEP");
        r.line("ac 800abc 12.95100 77.66800 35000 450.2 270.1 AIC101");
        r.line("ac nothex 1 1 - - - -");
        let t = r.targets();
        assert_eq!(t.len(), 2);
        assert!(t.iter().any(|(t, _)| t.name == "SAGAR DEEP") && t.iter().any(|(t, _)| t.alt_ft == Some(35000)));
        r.layers(true, false);
        assert!(r.desired().aircraft && !r.desired().ships);
    }

    #[test]
    fn settings_round_trip_and_junk_keeps_the_defaults() {
        let mut s = RadioSettings { check: TyreCheck::Every20, deemph: 75, sim: true, ..RadioSettings::default() };
        s.tuning.ppm = -3;
        s.tuning.gains[Kind::Fm as usize] = 20.7;
        s.presets = vec![Station { mode: Mode::Fm { hz: 91_100_000 }, name: "SURYA FM".into() }];
        s.stations = vec![Station { mode: Mode::Am { hz: 1_035_000 }, name: String::new() }];
        s.places = vec![(129, 776, vec![98_300_000, 91_100_000])];
        (s.licensed, s.squelch) = (vec!["marine".into()], 15);
        s.memories = vec![Station { mode: Mode::General { hz: 156_800_000, demod: Demod::Nfm }, name: "Ch 16".into() }, Station { mode: Mode::General { hz: 7_100_000, demod: Demod::Lsb }, name: "40 m".into() }, Station { mode: Mode::General { hz: 121_500_000, demod: Demod::Am }, name: String::new() }];
        assert_eq!(RadioSettings::decode(&s.encode()), s);
        assert_eq!(cell(12.95, 77.66), (129, 776));
        let junk = RadioSettings::decode("check sometimes\ndeemph 60\nppm 9999\ngain fm 99\ngain nope 3\npreset fm 5 x\nplace 9999 1 1\nlicensed pagers\nmemory nfm 10 x\nsquelch 99\n\u{0}");
        assert_eq!(junk, RadioSettings::default());
    }

    #[test]
    fn the_view_follows_the_lines_and_forgets_rds_on_another_station() {
        let mut v = RadioView::default();
        for l in ["mode fm 98300000 ", "sig 98300000 -20.0 30.0 100", "rds ps DEMO FM ", "rds rt Hello", "@radio active fm: 98.300 MHz"] {
            v.apply(&Event::decode(l).unwrap());
        }
        assert_eq!((v.hz, v.ps.as_str(), v.rt.as_str(), v.stereo, v.state.as_str()), (98_300_000, "DEMO FM", "Hello", 100, "active"));
        v.apply(&Event::decode("mode fm 91100000 ").unwrap());
        assert_eq!((v.ps.as_str(), v.stereo), ("", 0));
    }
}

#[cfg(test)]
mod map_tests {
    /// 0.12 integration: an aircraft from the radio's cache on the map: knots to km/h, feet to metres, its age kept.
    #[test]
    fn a_radio_target_is_a_map_target() {
        use oneauto_radio::targets::{Kind, Target};
        let now = std::time::Instant::now();
        let t = Target { kind: Kind::Aircraft, id: "800abc".into(), name: "AIC101".into(), lat: 13.0, lon: 80.2, alt_ft: Some(10_000), speed_kt: Some(100.0), course: Some(90.0) };
        let m = super::map_target(t, std::time::Duration::from_secs(12), now);
        assert_eq!((m.kind, m.id.as_str(), m.name.as_str()), (oneauto_maps::layers::Kind::Aircraft, "800abc", "AIC101"));
        assert!((m.alt_m.unwrap() - 3048.0).abs() < 0.01 && (m.speed_kph.unwrap() - 185.2).abs() < 0.01 && m.heading == Some(90.0));
        assert_eq!(now.duration_since(m.seen), std::time::Duration::from_secs(12));
    }
}
