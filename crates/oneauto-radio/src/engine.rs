// SPDX-License-Identifier: GPL-3.0-or-later
//! The radio engine: the arbiter (crate::arbiter) carried out. One thread owns it; everything reaches it as an `In`
//! (OneAuto's commands, the worker's samples or lines), and everything leaves as an `Out` (protocol lines, audio).
//!
//! The dongle is a trait (`Dongle`): the real one starts worker programs (rtl_433, rtl_sdr, the aircraft and ship
//! decoders) as children and reads their stdout; the simulator's (crate::sim) generates the same bytes. The engine is
//! the same code for both, so the simulator exercises the real command lines, hand-over and parsers.

use std::io::{self, BufRead, BufReader, Read};
use std::process::Child;
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, SyncSender};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::arbiter::{Cmdline, Mode, Policy, Profile, SPECTRUM_RATE, Step, Tuning, Wants, gain_step, switch};
use crate::bands::Plan;
use crate::spectrum::{Averager, stations};
use crate::proto::{Cmd, Event};
use oneauto_sensors::chan::Line;
use oneauto_sensors::tpms;

/// A worker that ended by itself, or could not start: try again after this long, not at once.
pub const AGAIN: Duration = Duration::from_secs(10);
/// One read of samples: about 9 ms of FM's I/Q.
pub const CHUNK: usize = 16_384;
/// The buffers in flight between the reader and the engine; more and the reader waits (rtl_sdr then drops samples).
pub const DEPTH: usize = 32;

/// The sample source and the worker programs: the RTL-SDR (crate::dongle's real one) or the simulator.
pub trait Dongle: Send {
    /// An RTL-SDR is there (its description), or why not.
    fn present(&mut self) -> Result<String, String>;
    /// The worker program is in this image.
    fn has(&self, bin: &str) -> bool;
    /// Starts a worker: its stdout (raw 8-bit I/Q for rtl_sdr, lines for the decoders).
    fn start(&mut self, bin: &'static str, args: &[String]) -> io::Result<Worker>;
    /// The aircraft decoder's latest aircraft.json (it writes a file, not lines), at most 1 MiB.
    fn aircraft_json(&mut self) -> Option<Vec<u8>>;
}

pub struct Worker {
    /// The child to stop; none for the simulator's (its reader stops when the engine moves on).
    pub child: Option<Child>,
    pub out: Box<dyn Read + Send>,
}

pub enum In {
    Cmd(Cmd),
    /// Raw 8-bit I/Q from the worker of this generation.
    Iq(u64, Vec<u8>),
    /// A line from the worker of this generation.
    Text(u64, String),
    /// The worker's output ended.
    End(u64),
    /// OneAuto went away: everything it wanted stops (the settings stay).
    Gone,
    /// Decoded audio and a status screen from the DRM decoder of this generation (crate::drm).
    DrmAudio(u64, Vec<i16>),
    DrmStatus(u64, String),
    /// The decoder's audio cannot be used (its WAV header is not 48 kHz 16-bit stereo), and why.
    DrmFault(u64, &'static str),
}

pub enum Out {
    /// A protocol line (crate::proto::Event, encoded).
    Line(String),
    /// Interleaved stereo S16 at 48 kHz (from `pcm_buf`: give it back with `recycle` once written).
    Pcm(Vec<i16>),
}

/// The audio's buffers, used again: the audio path allocates nothing once running.
static PCM: Mutex<Vec<Vec<i16>>> = Mutex::new(Vec::new());

pub fn pcm_buf() -> Vec<i16> {
    PCM.lock().unwrap_or_else(PoisonError::into_inner).pop().unwrap_or_else(|| Vec::with_capacity(2048))
}

pub fn recycle(mut v: Vec<i16>) {
    v.clear();
    let mut p = PCM.lock().unwrap_or_else(PoisonError::into_inner);
    if p.len() < DEPTH {
        p.push(v);
    }
}

struct Running {
    cmd: Cmdline,
    child: Option<Child>,
    ended: bool,
}

/// Spectrum frames averaged in each window of a scan or a seek, and the chunks dropped after each retune.
const FRAMES: u32 = 16;
const SKIP: u32 = 2;

/// A scan (every station of a band) or a seek (the next one up or down): the band's spectrum windows in turn.
struct Sweep {
    plan: Plan,
    windows: Vec<u32>,
    order: Vec<usize>,
    i: usize,
    skip: u32,
    avg: Averager,
    found: Vec<(u32, f32)>,
    /// A seek: from where, and up or down.
    seek: Option<(u32, bool)>,
}

/// The calibration wizard (docs/design/radio-design.md §7): a noise sweep of 80 to 1100 MHz (the noise floor, and the
/// strongest FM station), FM's gain stepped in about 3 dB steps on that station keeping the best carrier-to-noise,
/// then the frequency correction from the station's carrier. Its results go to OneAuto (`noise`, `cal`), which saves
/// them as the per-mode settings; the tuning in force before it comes back at its end.
struct Calibration {
    step: CalStep,
    windows: Vec<u32>,
    avg: Averager,
    skip: u32,
    best_fm: Option<(u32, f32)>,
    before: Tuning,
}

#[derive(Clone, Debug, PartialEq)]
enum CalStep {
    Sweep(usize),
    /// The gains to try, the one tried, the readings taken at it, and the best so far (gain, C/N).
    Gain { hz: u32, gains: Vec<f32>, i: usize, reads: u32, best: (f32, f32) },
    /// The carrier's offset readings.
    Ppm { hz: u32, reads: u32, sum: f64 },
}

/// The sweep's windows: 80 to 1100 MHz every 40 MHz.
const CAL_WINDOWS: std::ops::RangeInclusive<u32> = 2..=27;

impl Calibration {
    /// The noise windows, then FM's (where the strongest station is looked for).
    fn new(before: Tuning) -> Self {
        let windows = CAL_WINDOWS.map(|k| k * 40_000_000).chain(crate::bands::FM.windows()).collect();
        Calibration { step: CalStep::Sweep(0), windows, avg: Averager::default(), skip: SKIP, best_fm: None, before }
    }

    fn mode(&self) -> Mode {
        match &self.step {
            CalStep::Sweep(i) => Mode::Spectrum { hz: self.windows[*i] },
            CalStep::Gain { hz, .. } | CalStep::Ppm { hz, .. } => Mode::Fm { hz: *hz },
        }
    }
}

impl Sweep {
    fn new(plan: Plan, seek: Option<(u32, bool)>) -> Sweep {
        let windows = plan.windows();
        let n = windows.len();
        let order = match seek {
            None => (0..n).collect(),
            Some((from, up)) => {
                let k = plan.window_of(from);
                (0..=n).map(|j| if up { (k + j) % n } else { (k + n - j % n) % n }).collect()
            }
        };
        Sweep { plan, windows, order, i: 0, skip: SKIP, avg: Averager::default(), found: Vec::new(), seek }
    }

    fn centre(&self) -> u32 {
        self.windows[self.order[self.i]]
    }

    /// The window's stations; for a seek, the nearest beyond the start in its direction, if any.
    fn window(&mut self) -> Option<u32> {
        let p = self.plan;
        let width = if p.am { 6_000 } else { 150_000 };
        let st = stations(&self.avg.db(), self.centre(), SPECTRUM_RATE, (p.first, p.step, p.last), width, 10.0);
        let span = p.last - p.first + p.step;
        let hit = self.seek.and_then(|(from, up)| {
            let d = |hz: u32| if up { (hz + span - from) % span } else { (from + span - hz) % span };
            st.iter().map(|s| s.0).filter(|&hz| d(hz) > 0).min_by_key(|&hz| d(hz))
        });
        for s in st {
            if !self.found.iter().any(|f| f.0 == s.0) {
                self.found.push(s);
            }
        }
        (self.i, self.skip) = (self.i + 1, SKIP);
        self.avg.clear();
        hit
    }
}

pub struct Engine<D: Dongle> {
    dongle: D,
    out: Sender<Out>,
    me: SyncSender<In>,
    pub wants: Wants,
    pub tuning: Tuning,
    policy: Policy,
    mode: Mode,
    note: Option<&'static str>,
    profile: Option<Profile>,
    run: Option<Running>,
    epoch: Arc<AtomicU64>,
    retry_at: Option<Instant>,
    heard: bool,
    last_tpms: Option<(String, String)>,
    /// The vessels' sentences, and when the aircraft file was last read.
    ais: crate::targets::Ais,
    adsb_at: Option<Instant>,
    pool: Arc<Mutex<Vec<Vec<u8>>>>,
    /// The DRM decoder (Dream) while the DRM mode runs, and its generation.
    drm: Option<crate::drm::Helper>,
    /// The running decoder's own number (each start has a new one: a late line of an earlier one is dropped).
    drm_gen: u64,
    drm_ids: u64,
    /// What the Radio says while no decoder runs in the DRM mode.
    drm_note: &'static str,
    /// The decoder's program (tests give a stand-in) and run directory.
    pub dream: (String, std::path::PathBuf),
    pub rx: crate::rx::Rx,
    sweep: Option<Sweep>,
    cal: Option<Calibration>,
    /// The spectrum view's rows: averaged, then a pause (about five rows a second).
    view: Averager,
    view_skip: u32,
    /// The hand-over's waits (a no-op in the tests).
    pub sleep: fn(Duration),
}

impl<D: Dongle> Engine<D> {
    /// `me` is the sending side of the engine's own input (its readers use it).
    pub fn new(dongle: D, out: Sender<Out>, me: SyncSender<In>, now: Instant) -> Self {
        Engine {
            dongle,
            out,
            me,
            wants: Wants::default(),
            tuning: Tuning::default(),
            policy: Policy::new(now),
            mode: Mode::Off,
            note: None,
            profile: None,
            run: None,
            epoch: Arc::new(AtomicU64::new(0)),
            retry_at: None,
            heard: false,
            last_tpms: None,
            ais: crate::targets::Ais::default(),
            adsb_at: None,
            pool: Arc::default(),
            drm: None,
            drm_gen: 0,
            drm_ids: 0,
            drm_note: crate::arbiter::DRM_NOTE,
            dream: (crate::drm::DREAM.into(), crate::drm::DIR.into()),
            rx: crate::rx::Rx::default(),
            sweep: None,
            cal: None,
            view: Averager::default(),
            view_skip: 0,
            sleep: std::thread::sleep,
        }
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// Runs until every sender of `rx` is gone.
    pub fn run(mut self, rx: Receiver<In>) {
        let mut ticked = Instant::now();
        loop {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(i) => self.input(i),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            if ticked.elapsed() >= Duration::from_millis(100) {
                ticked = Instant::now();
                self.tick(ticked);
            }
        }
        self.wants = Wants::default();
        self.tick(Instant::now());
    }

    pub fn input(&mut self, i: In) {
        let cur = self.epoch.load(SeqCst);
        match i {
            In::Cmd(c) => {
                self.cmd(c);
                self.tick(Instant::now());
            }
            In::Iq(g, buf) if self.cal.as_ref().is_some_and(|c| matches!(c.step, CalStep::Sweep(_))) || (self.sweep.is_none() && self.cal.is_none() && self.wants.view.is_some() && matches!(self.mode, Mode::Spectrum { .. })) => {
                // Only the window asked for (a chunk of the last one may still come before the retune).
                let here = self.cal.as_ref().map_or(self.wants.view, |c| Some(c.mode())) == Some(self.mode);
                if g == cur && here {
                    if self.cal.is_some() {
                        self.cal_sweep(&buf);
                    } else {
                        self.view_feed(&buf);
                    }
                }
                let mut p = self.pool.lock().unwrap_or_else(PoisonError::into_inner);
                if p.len() < DEPTH {
                    p.push(buf);
                }
            }
            In::Iq(g, buf) if self.sweep.is_some() => {
                if g == cur && self.sweep.as_ref().is_some_and(|s| self.mode == Mode::Spectrum { hz: s.centre() }) {
                    self.sweep_feed(&buf);
                }
                let mut p = self.pool.lock().unwrap_or_else(PoisonError::into_inner);
                if p.len() < DEPTH {
                    p.push(buf);
                }
            }
            In::Iq(g, buf) => {
                if g == cur && self.mode.in_process() {
                    let (out, audible) = (&self.out, self.wants.audible && self.wants.source == Some(self.mode));
                    let mut events = Vec::new();
                    self.rx.feed(&buf, &mut |o| match o {
                        Out::Line(l) => events.push(l),
                        // Heard only while it is the source and not paused, muted or under a call.
                        Out::Pcm(p) if audible => {
                            let _ = out.send(Out::Pcm(p));
                        }
                        Out::Pcm(p) => recycle(p),
                    });
                    for l in events {
                        if self.cal.is_some() {
                            self.cal_reading(&l);
                        }
                        self.send_line(l);
                    }
                }
                let mut p = self.pool.lock().unwrap_or_else(PoisonError::into_inner);
                if p.len() < DEPTH {
                    p.push(buf);
                }
            }
            In::Text(g, l) if g == cur => self.text(&l),
            In::DrmAudio(g, pcm) if g == self.drm_gen && self.drm.is_some() => {
                if self.wants.audible && self.wants.source == Some(self.mode) {
                    let mut b = pcm_buf();
                    b.extend(pcm);
                    let _ = self.out.send(Out::Pcm(b));
                }
            }
            In::DrmStatus(g, s) if g == self.drm_gen && self.drm.is_some() => {
                if let Some(st) = crate::drm::parse_screen(&s) {
                    self.event(Event::Drm(st));
                }
            }
            In::DrmFault(g, why) if g == self.drm_gen && self.drm.is_some() => self.drm_stopped(why),
            In::End(g) if g == cur => {
                if let Some(r) = self.run.as_mut() {
                    r.ended = true;
                }
            }
            In::Gone => {
                self.wants = Wants { check: self.wants.check, ..Wants::default() };
                self.sweep = None;
                if let Some(c) = self.cal.take() {
                    self.tuning = c.before;
                }
                self.tick(Instant::now());
            }
            _ => {}
        }
    }

    fn send_line(&mut self, l: String) {
        let _ = self.out.send(Out::Line(l));
    }

    fn event(&mut self, e: Event) {
        self.send_line(e.encode());
    }

    fn status(&mut self, sensor: &str, state: &str, text: &str) {
        if sensor == "tpms" {
            self.last_tpms = Some((state.into(), text.into()));
        }
        self.event(Event::Sensor(Line::Status { sensor: sensor.into(), state: state.into(), text: text.into() }));
    }

    fn cmd(&mut self, c: Cmd) {
        match c {
            Cmd::Use { tyres } => {
                if tyres.is_none() && self.wants.tyres.is_some() {
                    self.last_tpms = None;
                }
                self.wants.tyres = tyres;
            }
            Cmd::Source(m) => self.wants.source = m.filter(|m| *m != Mode::Off),
            Cmd::Audible(on) => self.wants.audible = on,
            Cmd::View(m) => self.wants.view = m.filter(|m| *m != Mode::Off),
            Cmd::Check(c) => self.wants.check = c,
            Cmd::Gain(k, db) => self.tuning.gains[k as usize] = gain_step(db),
            Cmd::Ppm(n) => self.tuning.ppm = n,
            Cmd::Layers { aircraft, ships } => (self.wants.aircraft, self.wants.ships) = (aircraft, ships),
            Cmd::Detect => self.detect(),
            Cmd::Calibrate => {
                self.sweep = None;
                self.cal = Some(Calibration::new(self.tuning));
            }
            Cmd::Scan | Cmd::Seek(_) => {
                let src = self.wants.source.unwrap_or(Mode::Fm { hz: crate::bands::FM.first });
                let plan = Plan::of(src);
                let seek = match c {
                    Cmd::Seek(up) => Some((src.hz().unwrap_or(plan.first), up)),
                    _ => None,
                };
                self.sweep = Some(Sweep::new(plan, seek));
            }
            other => self.rx.cmd(other),
        }
    }

    /// The spectrum view's samples: a row of `BINS` every 16 frames, then a pause, about five rows a second at
    /// 2.4 MS/s; and the window's noise floor (the radio health readout).
    fn view_feed(&mut self, buf: &[u8]) {
        if self.view_skip > 0 {
            self.view_skip -= 1;
            return;
        }
        self.view.feed(buf);
        if self.view.frames < FRAMES {
            return;
        }
        let row = self.view.row(crate::proto::BINS);
        let floor = crate::spectrum::median(&self.view.db());
        self.view.clear();
        self.view_skip = 50;
        let hz = self.mode.hz().unwrap_or(0);
        self.event(Event::Spectrum { hz, span: SPECTRUM_RATE, bins: row.iter().map(|d| crate::proto::bin_byte(*d)).collect() });
        self.event(Event::Noise { mhz: hz / 1_000_000, db: floor });
    }

    /// The calibration's sweep: each window's noise floor, the strongest FM station; then the gain steps.
    fn cal_sweep(&mut self, buf: &[u8]) {
        let Some(c) = self.cal.as_mut() else { return };
        let CalStep::Sweep(i) = c.step else { return };
        if c.skip > 0 {
            c.skip -= 1;
            return;
        }
        c.avg.feed(buf);
        if c.avg.frames < FRAMES {
            return;
        }
        let centre = c.windows[i];
        let db = c.avg.db();
        let floor = crate::spectrum::median(&db);
        let fm = crate::bands::FM;
        for (hz, over) in stations(&db, centre, SPECTRUM_RATE, (fm.first, fm.step, fm.last), 150_000, 10.0) {
            if c.best_fm.is_none_or(|b| over > b.1) {
                c.best_fm = Some((hz, over));
            }
        }
        c.avg.clear();
        c.skip = SKIP;
        let fm_window = crate::bands::FM.windows().contains(&centre);
        c.step = if i + 1 < c.windows.len() {
            CalStep::Sweep(i + 1)
        } else if let Some((hz, _)) = c.best_fm {
            let gains: Vec<f32> = crate::arbiter::GAINS.iter().copied().filter(|g| *g >= 8.0).fold(Vec::new(), |mut v, g| {
                if v.last().is_none_or(|l: &f32| g - l >= 2.9) {
                    v.push(g);
                }
                v
            });
            self.tuning.gains[crate::arbiter::Kind::Fm as usize] = gains[0];
            CalStep::Gain { hz, gains, i: 0, reads: 0, best: (0.0, f32::MIN) }
        } else {
            self.tuning = c.before;
            self.cal = None;
            self.event(Event::Noise { mhz: centre / 1_000_000, db: floor });
            self.event(Event::Cal { what: "fm".into(), value: -1.0, score: 0.0 });
            return self.tick(Instant::now());
        };
        // The FM windows only look for the station: the noise floor is the 40 MHz grid's.
        if !fm_window {
            self.event(Event::Noise { mhz: centre / 1_000_000, db: floor });
        }
        self.tick(Instant::now());
    }

    /// A receiver's reading during the calibration: a gain step's C/N, or the carrier's offset.
    fn cal_reading(&mut self, l: &str) {
        let Some(Event::Signal { snr, .. }) = Event::decode(l) else { return };
        let offset = self.rx.fm_offset();
        let Some(c) = self.cal.as_mut() else { return };
        let fm = crate::arbiter::Kind::Fm as usize;
        match &mut c.step {
            CalStep::Gain { hz, gains, i, reads, best } => {
                // The first reading after a retune is half old: the second counts.
                *reads += 1;
                if *reads < 2 {
                    return;
                }
                let g = gains[*i];
                if snr > best.1 {
                    *best = (g, snr);
                }
                let (hz, best) = (*hz, *best);
                let next = *i + 1;
                let more = next < gains.len();
                if more {
                    (*i, *reads) = (next, 0);
                    self.tuning.gains[fm] = gains[next];
                } else {
                    self.tuning.gains[fm] = best.0;
                    c.step = CalStep::Ppm { hz, reads: 0, sum: 0.0 };
                }
                self.event(Event::Cal { what: "fm".into(), value: g, score: snr });
                if !more {
                    self.event(Event::Cal { what: "fm".into(), value: best.0, score: 999.0 });
                }
                self.tick(Instant::now());
            }
            CalStep::Ppm { hz, reads, sum } => {
                *reads += 1;
                if *reads < 2 {
                    return;
                }
                *sum += f64::from(offset);
                if *reads < 5 {
                    return;
                }
                let ppm = (*sum / 4.0 / f64::from(*hz) * 1e6).round() as f32;
                self.tuning = c.before;
                self.cal = None;
                self.event(Event::Cal { what: "ppm".into(), value: ppm, score: 999.0 });
                self.tick(Instant::now());
            }
            CalStep::Sweep(_) => {}
        }
    }

    /// A scan's or a seek's samples: a window's spectrum, then the next window, or the end.
    fn sweep_feed(&mut self, buf: &[u8]) {
        let Some(s) = self.sweep.as_mut() else { return };
        if s.skip > 0 {
            s.skip -= 1;
            return;
        }
        s.avg.feed(buf);
        if s.avg.frames < FRAMES {
            return;
        }
        let known = s.found.len();
        let hit = s.window();
        let new: Vec<(u32, f32)> = s.found[known..].to_vec();
        let (done, plan) = (s.i >= s.order.len(), s.plan);
        if s.seek.is_none() {
            for (hz, db) in new {
                self.event(Event::Found { hz, db });
            }
        }
        if let Some(hz) = hit {
            let db = self.sweep.as_ref().and_then(|s| s.found.iter().find(|f| f.0 == hz)).map_or(0.0, |f| f.1);
            self.sweep = None;
            self.wants.source = Some(plan.mode(hz));
            self.event(Event::Found { hz, db });
            self.event(Event::Scanned(1));
        } else if done {
            let n = self.sweep.take().map_or(0, |s| if s.seek.is_some() { 0 } else { s.found.len() });
            self.event(Event::Scanned(n as u32));
        }
    }

    /// Detect's answer for the tyres, as oneauto-sensors gave it: a running one its own state, else the probe.
    fn detect(&mut self) {
        let r = match (self.wants.tyres.is_some(), self.last_tpms.clone()) {
            (true, Some((state, text))) => if state == "absent" { Err(text) } else { Ok(text) },
            _ => match (self.dongle.present(), self.dongle.has(crate::arbiter::RTL_433)) {
                (Ok(d), true) => Ok(format!("{d}; rtl_433 ready")),
                (Ok(d), false) => Err(format!("{d}, but rtl_433 is not in this image")),
                (Err(e), _) => Err(e),
            },
        };
        let (state, text) = match r {
            Ok(t) => ("found", t),
            Err(t) => ("none", t),
        };
        self.event(Event::Sensor(Line::Status { sensor: "tpms".into(), state: state.into(), text }));
    }

    fn text(&mut self, l: &str) {
        if self.mode == Mode::Ships {
            if let Some(t) = self.ais.line(l) {
                self.event(Event::Target(t));
            }
            return;
        }
        if let Mode::Tyres { .. } = self.mode
            && let Some(t) = tpms::parse(l)
        {
            if !self.heard {
                self.heard = true;
                let mhz = self.mode.hz().map_or(0.0, |h| f64::from(h) / 1e6);
                self.status("tpms", "data", &format!("RTL-SDR at {mhz:.2} MHz: tyre sensors heard"));
            }
            self.event(Event::Sensor(t));
        }
    }

    /// Why `m` cannot run now, if it cannot.
    fn blocked(&mut self, cmd: &Cmdline) -> Option<String> {
        if !self.dongle.has(cmd.0) {
            return Some(format!("{} is not in this image", cmd.0.rsplit('/').next().unwrap_or(cmd.0)));
        }
        self.dongle.present().err()
    }

    /// The DRM decoder ended (crashed, hung, bad audio): measuring only, and the note says it stopped, not that it is missing.
    fn drm_stopped(&mut self, why: &str) {
        (self.drm, self.drm_note) = (None, crate::arbiter::DRM_STOPPED);
        self.rx.drm_off();
        self.status("radio", "absent", why);
    }

    /// One pass: §5's choice, and a hand-over if it changed.
    pub fn tick(&mut self, now: Instant) {
        // The DRM decoder's watchdog: gone (crashed, over its memory limit) or silent (hung) means measuring only, said so.
        if self.drm.as_mut().is_some_and(|h| !h.alive()) {
            self.drm_stopped("the DRM decoder stopped");
        }
        // The aircraft decoder's file, each second while it runs.
        if self.mode == Mode::Aircraft && self.run.is_some() && self.adsb_at.is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_secs(1)) {
            self.adsb_at = Some(now);
            if let Some(json) = self.dongle.aircraft_json() {
                for t in crate::targets::aircraft(&json) {
                    self.event(Event::Target(t));
                }
            }
        }
        // A worker that ended by itself (the stick unplugged): off, and a new try after AGAIN, not at once.
        if let Some(r) = self.run.as_mut()
            && (r.ended || r.child.as_mut().is_some_and(|c| !matches!(c.try_wait(), Ok(None))))
        {
            let tyres = matches!(self.mode, Mode::Tyres { .. });
            if let Some(mut c) = self.run.take().and_then(|r| r.child) {
                let _ = c.wait();
            }
            (self.mode, self.profile, self.retry_at) = (Mode::Off, None, Some(now + AGAIN));
            self.epoch.fetch_add(1, SeqCst);
            self.status("radio", "off", "the worker ended");
            if tyres {
                self.status("tpms", "absent", "rtl_433 stopped (is the RTL-SDR still plugged in?)");
            }
        }
        let (mut want, note) = match (self.cal.as_ref(), self.sweep.as_ref()) {
            (Some(c), _) => (c.mode(), Some("Calibrating the radio...")),
            (_, Some(s)) => (Mode::Spectrum { hz: s.centre() }, None),
            _ => self.policy.choose(&self.wants, now),
        };
        let mut note = note.or((matches!(want, Mode::Drm { .. }) && self.drm.is_none()).then_some(self.drm_note));
        if self.retry_at.is_some_and(|t| now < t) {
            want = self.mode;
        }
        let mut profile = want.profile(&self.tuning, self.profile);
        let mut cmd = profile.and_then(|p| want.worker(&p, self.tuning.ppm));
        let same = cmd.as_ref() == self.run.as_ref().map(|r| &r.cmd);
        if want == self.mode && same {
            if note != self.note {
                self.note = note;
                let e = Event::Mode { name: want.name().into(), hz: want.hz().unwrap_or(0), note: note.unwrap_or("").into() };
                self.event(e);
            }
            return;
        }
        if let Some(why) = cmd.clone().filter(|_| !same).and_then(|c| self.blocked(&c)) {
            let sensor = if matches!(want, Mode::Tyres { .. }) { "tpms" } else { "radio" };
            self.status(sensor, "absent", &why);
            self.retry_at = Some(now + AGAIN);
            (want, profile, cmd) = (Mode::Off, None, None);
            if self.mode == Mode::Off && self.run.is_none() {
                return;
            }
        }
        let from = self.mode;
        for step in switch(self.run.as_ref().map(|r| &r.cmd), cmd) {
            match step {
                Step::Switching => {
                    self.status("radio", "switching", &format!("{} to {}", from.name(), want.name()));
                    // The tyres were listening and the dongle goes elsewhere: say so, they come back at the next gap.
                    if matches!(from, Mode::Tyres { .. }) && self.wants.tyres.is_some() && want != Mode::Off {
                        self.status("tpms", "detected", &format!("the RTL-SDR is on {} now; tyres again at the next gap", want.name()));
                    }
                }
                Step::Term => {
                    self.epoch.fetch_add(1, SeqCst);
                    #[cfg(unix)]
                    if let Some(c) = self.run.as_ref().and_then(|r| r.child.as_ref()) {
                        // SAFETY: our own child, not yet reaped, so the pid is still its.
                        unsafe { libc::kill(c.id() as libc::pid_t, libc::SIGTERM) };
                    }
                }
                Step::WaitExit(d) => {
                    let end = Instant::now() + d;
                    while self.run.as_mut().and_then(|r| r.child.as_mut()).is_some_and(|c| matches!(c.try_wait(), Ok(None))) && Instant::now() < end {
                        (self.sleep)(Duration::from_millis(20));
                    }
                }
                Step::KillReap => {
                    if let Some(mut c) = self.run.take().and_then(|r| r.child) {
                        if matches!(c.try_wait(), Ok(None)) {
                            let _ = c.kill();
                        }
                        let _ = c.wait();
                    }
                }
                Step::Settle(d) => (self.sleep)(d),
                Step::Spawn(bin, args) => match self.dongle.start(bin, &args) {
                    Err(e) => {
                        let sensor = if matches!(want, Mode::Tyres { .. }) { "tpms" } else { "radio" };
                        let name = bin.rsplit('/').next().unwrap_or(bin);
                        let why = if e.kind() == std::io::ErrorKind::NotFound { format!("{name}: decoder not installed") } else { format!("{name} didn't start: {e}") };
                        self.status(sensor, "absent", &why);
                        self.retry_at = Some(now + AGAIN);
                        // The old mode's decoder must not keep running (or playing) behind an off radio.
                        (self.drm, self.mode, self.profile) = (None, Mode::Off, None);
                        self.rx.clear();
                        self.status("radio", "off", "radio off");
                        return;
                    }
                    Ok(w) => {
                        let g = self.epoch.fetch_add(1, SeqCst) + 1;
                        let (tx, cur) = (self.me.clone(), self.epoch.clone());
                        if want.in_process() {
                            let pool = self.pool.clone();
                            std::thread::spawn(move || read_iq(w.out, g, &cur, &tx, &pool));
                        } else {
                            std::thread::spawn(move || read_lines(w.out, g, &cur, &tx));
                        }
                        self.run = Some(Running { cmd: (bin, args), child: w.child, ended: false });
                        if let Mode::Tyres { .. } = want {
                            self.heard = false;
                            let mhz = want.hz().map_or(0.0, |h| f64::from(h) / 1e6);
                            self.status("tpms", "detected", &format!("RTL-SDR listening at {mhz:.2} MHz: no tyre sensor heard yet"));
                        }
                    }
                },
                Step::Retune => {}
                Step::Active => {
                    self.drm = None;
                    if matches!(want, Mode::Drm { .. }) {
                        self.drm_ids += 1;
                        match crate::drm::Helper::start(&self.dream.0, &self.dream.1, self.me.clone(), self.drm_ids) {
                            Ok((h, tx)) => {
                                (self.drm, self.drm_gen, self.rx.drm_tx) = (Some(h), self.drm_ids, Some(tx));
                                note = None;
                            }
                            Err(e) => {
                                self.drm_note = if e.kind() == std::io::ErrorKind::NotFound { crate::arbiter::DRM_NOTE } else { crate::arbiter::DRM_STOPPED };
                                note = Some(self.drm_note);
                            }
                        }
                    }
                    (self.mode, self.profile, self.note) = (want, profile, note);
                    match profile.filter(|_| want.in_process()) {
                        Some(p) => self.rx.set(want, p),
                        None => self.rx.clear(),
                    }
                    let d = want.describe(profile.as_ref());
                    self.status("radio", "active", &d);
                    let e = Event::Mode { name: want.name().into(), hz: want.hz().unwrap_or(0), note: note.unwrap_or("").into() };
                    self.event(e);
                }
                Step::Off => {
                    self.drm = None;
                    (self.mode, self.profile, self.note) = (Mode::Off, None, None);
                    self.rx.clear();
                    self.status("radio", "off", "radio off");
                    self.event(Event::Mode { name: "off".into(), hz: 0, note: String::new() });
                }
            }
        }
    }
}

/// The worker's raw I/Q in `CHUNK`s, until its output ends or the engine moves on.
fn read_iq(mut out: Box<dyn Read + Send>, g: u64, cur: &AtomicU64, tx: &SyncSender<In>, pool: &Mutex<Vec<Vec<u8>>>) {
    while cur.load(SeqCst) == g {
        let mut b = pool.lock().unwrap_or_else(PoisonError::into_inner).pop().unwrap_or_else(|| vec![0; CHUNK]);
        b.resize(CHUNK, 0);
        let mut n = 0;
        while n < CHUNK {
            match out.read(&mut b[n..]) {
                Ok(0) | Err(_) => {
                    let _ = tx.send(In::End(g));
                    return;
                }
                Ok(k) => n += k,
            }
        }
        if tx.send(In::Iq(g, b)).is_err() {
            return;
        }
    }
}

/// The worker's lines, each of at most tpms::MAX bytes (a longer one, radio data dumped whole, is read past).
fn read_lines(out: Box<dyn Read + Send>, g: u64, cur: &AtomicU64, tx: &SyncSender<In>) {
    let (mut r, mut l) = (BufReader::new(out), Vec::new());
    while cur.load(SeqCst) == g {
        l.clear();
        match (&mut r).take(tpms::MAX as u64 + 1).read_until(b'\n', &mut l) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        if l.last() != Some(&b'\n') {
            let mut skip = Vec::new();
            if (&mut r).take(1 << 20).read_until(b'\n', &mut skip).map_or(true, |n| n == 0) {
                break;
            }
            continue;
        }
        if let Ok(s) = std::str::from_utf8(&l[..l.len() - 1])
            && tx.send(In::Text(g, s.trim_end_matches('\r').to_string())).is_err()
        {
            return;
        }
    }
    let _ = tx.send(In::End(g));
}

/// The engine on a thread of its own: its input's sender, and its output.
pub fn spawn<D: Dongle + 'static>(dongle: D, sleep: Option<fn(Duration)>) -> (SyncSender<In>, Receiver<Out>) {
    spawn_with_dream(dongle, sleep, crate::drm::DREAM.into(), crate::drm::DIR.into())
}

/// [`spawn`] with the DRM decoder's program and run directory given (the tests' stand-ins).
pub fn spawn_with_dream<D: Dongle + 'static>(dongle: D, sleep: Option<fn(Duration)>, dream: String, dir: std::path::PathBuf) -> (SyncSender<In>, Receiver<Out>) {
    let (tx, rx) = std::sync::mpsc::sync_channel(DEPTH);
    let (out_tx, out_rx) = std::sync::mpsc::channel();
    let mut e = Engine::new(dongle, out_tx, tx.clone(), Instant::now());
    e.dream = (dream, dir);
    if let Some(s) = sleep {
        e.sleep = s;
    }
    let _ = std::thread::Builder::new().name("radio".into()).spawn(move || e.run(rx));
    (tx, out_rx)
}
