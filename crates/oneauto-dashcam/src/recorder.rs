// SPDX-License-Identifier: GPL-3.0-or-later
//! The recorder: the policy around an encoder that writes segments. It starts the encoder when recording is wanted and a
//! drive is there, follows the segments the encoder opens and closes, writes each segment's sidecar once a second, makes
//! room when one closes, protects the current and the previous segment on an incident, and stops cleanly. The encoder
//! and the drive are seams ([`Encoder`], [`crate::store::Drive`]); `fake` has the test doubles.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crate::Settings;
use crate::incident::Detector;
use crate::store::{self, Drive};

/// What an encoder reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// A segment's file was named and opened.
    Opened(PathBuf),
    /// A segment's file is finished.
    Closed(PathBuf),
    /// The encoder cannot go on (the camera, the encoder block, a write error).
    Failed(String),
}

/// Names the next segment's file (inside the clips' folder, unique, a valid stem).
pub type Namer = Arc<dyn Fn() -> PathBuf + Send + Sync>;

pub trait Encoder {
    /// Starts writing segments, each named by `namer`.
    fn start(&mut self, namer: Namer, s: &Settings) -> Result<(), String>;
    fn poll(&mut self) -> Vec<Event>;
    /// Ends the stream so the file being written is finished, within `limit`. True if it was.
    fn stop(&mut self, limit: Duration) -> bool;
    /// Drops the stream at once (the drive is gone): nothing more is written.
    fn abort(&mut self);
    /// Waits, at most `limit`, for a `stop`'s file to be finished (the shutdown's wait: the power stays until it is).
    fn wait_closed(&mut self, _limit: Duration) -> bool {
        true
    }
    /// A thing the owner should know about the stream as started (sound left out and why), for the page.
    fn note(&self) -> Option<String> {
        None
    }
    /// The Sound setting's microphone, for the next start.
    fn set_mic(&mut self, _: &str) {}
    /// The reverse camera's (mirror, flip), which the stream's shared picture follows. True if it changed, so a stream
    /// started without it should be restarted.
    fn set_flip(&mut self, _: (bool, bool)) -> bool {
        false
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    /// Not wanted (disabled, or the ignition is off).
    Idle,
    Recording,
    /// Wanted, but there is no drive: the screen says storage is needed.
    NoDrive,
    /// The drive holds only protected clips and the one being written: no room.
    Full,
    Failed(String),
}

/// What the car knows each second, for the sidecar.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Telemetry {
    pub pos: Option<(f64, f64)>,
    pub kph: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Status {
    pub state: State,
    /// The segment being written.
    pub current: Option<String>,
    pub free: Option<u64>,
    /// The clips' bytes, their count and how many are protected.
    pub used: u64,
    pub clips: usize,
    pub protected: usize,
    /// An incident was saved in the last seconds: the screen flags it.
    pub incident: bool,
    /// An incident was asked for (an impact, the button) in the last seconds and the drive refused to protect the clips.
    pub incident_failed: bool,
    /// How many since this run began.
    pub incidents: u32,
    /// What the encoder says about how it started (no sound, and why).
    pub note: Option<String>,
}

impl Status {
    /// The line the Dashcam page and the status bar's tooltip show.
    pub fn message(&self) -> String {
        match &self.state {
            State::Idle => "Not recording".into(),
            State::Recording if self.incident_failed => "Recording: incident NOT saved (the drive refused)".into(),
            State::Recording if self.incident => "Recording: incident saved".into(),
            State::Recording => "Recording".into(),
            State::NoDrive => "Storage needed: plug in a USB drive named OneAutoCam".into(),
            State::Full => "The drive is full of protected clips: delete some".into(),
            State::Failed(e) => format!("Not recording: {e}"),
        }
    }
}

struct Seg {
    stem: String,
    started: u64,
    lines: u32,
}

/// A try again after a failure or no drive, in seconds.
const RETRY_S: u64 = 10;
/// How long the encoder gets to finish its file when recording stops for a reason of its own (the budget).
const STOP_LIMIT: Duration = Duration::from_secs(3);
/// An incident this near the end of a segment also protects the next one, which holds what followed.
const TAIL_S: u64 = 10;
/// How long "incident saved" shows.
const FLAG_S: u64 = 15;
/// Consecutive sidecar writes that failed before the drive is taken as gone.
const IO_ERRORS: u32 = 3;
/// Retention also runs this often while a segment is being written (a drive another program fills, a cap cut), not only
/// as segments close.
const ROOM_EVERY_S: u64 = 30;
/// The page lists at most this many clips (the newest); the rest are counted.
pub const SHOW_MAX: usize = 200;

pub struct Recorder<E: Encoder, D: Drive> {
    pub settings: Settings,
    pub enc: E,
    pub drive: D,
    clock: Arc<AtomicU64>,
    running: bool,
    state: State,
    cur: Option<Seg>,
    prev: Option<String>,
    protect_next: bool,
    pending: bool,
    flag_until: u64,
    /// Until when "the drive refused to protect" shows.
    failed_until: u64,
    room_at: u64,
    incidents: u32,
    det: Detector,
    retry_at: u64,
    io_errors: u32,
}

impl<E: Encoder, D: Drive> Recorder<E, D> {
    pub fn new(settings: Settings, enc: E, drive: D) -> Self {
        let det = Detector::new(settings.incident_g());
        Recorder { settings, enc, drive, clock: Arc::new(AtomicU64::new(0)), running: false, state: State::Idle, cur: None, prev: None, protect_next: false, pending: false, flag_until: 0, failed_until: 0, room_at: 0, incidents: 0, det, retry_at: 0, io_errors: 0 }
    }

    /// Until when the incident flag shows (Unix seconds), for a snapshot the display thread reads.
    pub fn incident_until(&self) -> u64 {
        self.flag_until
    }

    /// New settings: the threshold at once; a change to what the encoder was started with ends the run (the next tick
    /// starts it again with them).
    pub fn set_settings(&mut self, s: Settings) {
        self.det.set_threshold(s.incident_g());
        let restart = (s.camera.as_str(), s.segment_s, s.audio, s.hd) != (self.settings.camera.as_str(), self.settings.segment_s, self.settings.audio, self.settings.hd);
        self.settings = s;
        if restart {
            self.stop(STOP_LIMIT);
        }
    }

    pub fn recording(&self) -> bool {
        self.running
    }

    /// One accelerometer sample (m/s², the chip's axes) at `t` seconds; an incident is acted on by the next tick.
    pub fn feed_accel(&mut self, a: [f64; 3], t: f64) {
        if self.running && self.det.feed(a, t) {
            self.pending = true;
        }
    }

    /// The owner's "Save incident now": the same as an impact, acted on by the next tick. False when not recording.
    pub fn mark_incident(&mut self) -> bool {
        self.pending |= self.running;
        self.running
    }

    /// An incident was saved in the last seconds (cheap: no folder is read, unlike `status`).
    pub fn incident_active(&self, now: u64) -> bool {
        self.running && now < self.flag_until
    }

    /// Once a second, with `want` true while recording is wanted (enabled, ignition on, the first frame shown).
    pub fn tick(&mut self, now: u64, want: bool, t: &Telemetry) {
        self.clock.store(now, Ordering::Relaxed);
        if !self.running {
            return self.try_start(now, want);
        }
        if !want {
            self.stop(STOP_LIMIT);
            return;
        }
        let Some(root) = self.drive.root() else {
            // Unplugged mid-recording: nothing more can be written; the files hold what reached the drive.
            self.enc.abort();
            self.end(State::NoDrive, now);
            return;
        };
        self.take_events(now, &root);
        if self.running {
            self.second(now, &root, t);
        }
    }

    fn try_start(&mut self, now: u64, want: bool) {
        if !want {
            self.state = State::Idle;
            return;
        }
        if now < self.retry_at {
            return;
        }
        let Some(root) = self.drive.root() else {
            self.state = State::NoDrive;
            return;
        };
        if store::make_room(&root, self.cap(), self.drive.free(), self.settings.segment_bytes(), None).full {
            (self.state, self.retry_at) = (State::Full, now + RETRY_S);
            return;
        }
        let (clock, dir) = (self.clock.clone(), root);
        let namer: Namer = Arc::new(move || {
            let base = store::stem_for(clock.load(Ordering::Relaxed));
            let mut stem = base.clone();
            let mut n = 1;
            while dir.join(format!("{stem}.ts")).exists() {
                stem = format!("{base}-{n}");
                n += 1;
            }
            dir.join(format!("{stem}.ts"))
        });
        match self.enc.start(namer, &self.settings) {
            Ok(()) => {
                (self.running, self.state, self.cur, self.prev, self.protect_next, self.pending, self.io_errors) = (true, State::Recording, None, None, false, false, 0);
            }
            Err(e) => (self.state, self.retry_at) = (State::Failed(e), now + RETRY_S),
        }
    }

    fn cap(&self) -> u64 {
        u64::from(self.settings.cap_gb) << 30
    }

    fn end(&mut self, state: State, now: u64) {
        (self.running, self.state, self.cur, self.prev, self.retry_at) = (false, state, None, None, now + RETRY_S);
    }

    /// Recording stops cleanly (ignition off, shutdown, a setting): the encoder finishes its file within `limit`.
    pub fn stop(&mut self, limit: Duration) -> bool {
        if !self.running {
            return true;
        }
        let ok = self.enc.stop(limit);
        (self.running, self.state, self.cur, self.prev, self.pending) = (false, State::Idle, None, None, false);
        ok
    }

    fn take_events(&mut self, now: u64, root: &std::path::Path) {
        for ev in self.enc.poll() {
            match ev {
                Event::Opened(p) => {
                    let Some(stem) = p.file_stem().and_then(|s| s.to_str()).filter(|s| store::valid_stem(s)).map(String::from) else {
                        log::warn!("dashcam: the encoder named {p:?}: not a clip");
                        continue;
                    };
                    self.prev = self.cur.take().map(|c| c.stem);
                    if std::mem::take(&mut self.protect_next) && store::protect(root, &stem).is_err() {
                        log::warn!("dashcam: the drive refused to protect {stem}");
                        self.failed_until = now + FLAG_S;
                    }
                    self.cur = Some(Seg { stem, started: now, lines: 0 });
                    // A segment is opening: its room is made now, not only when the last one closes.
                    if !self.room(now, root) {
                        return;
                    }
                }
                Event::Closed(_) => {
                    if !self.room(now, root) {
                        return;
                    }
                }
                Event::Failed(e) => {
                    self.enc.abort();
                    return self.end(State::Failed(e), now);
                }
            }
        }
    }

    /// Retention for the segment being written; false when only protected clips (and it) are left and the recording
    /// ended as Full.
    fn room(&mut self, now: u64, root: &std::path::Path) -> bool {
        self.room_at = now;
        let cur = self.cur.as_ref().map(|c| c.stem.as_str());
        if store::make_room(root, self.cap(), self.drive.free(), self.settings.segment_bytes(), cur).full {
            self.enc.stop(STOP_LIMIT);
            self.end(State::Full, now);
            return false;
        }
        true
    }

    fn second(&mut self, now: u64, root: &std::path::Path, t: &Telemetry) {
        if std::mem::take(&mut self.pending) {
            self.incident(now, root);
        }
        if now.saturating_sub(self.room_at) >= ROOM_EVERY_S && !self.room(now, root) {
            return;
        }
        let Some(seg) = self.cur.as_mut() else { return };
        let (n, s) = (seg.lines + 1, seg.lines);
        let at = |s: u32| format!("{:02}:{:02}:{:02},000", s / 3600, s % 3600 / 60, s % 60);
        let block = format!("{n}\n{} --> {}\n{}\n\n", at(s), at(s + 1), sidecar_text(now, t));
        let ok = store::append_synced(&store::srt(root, &seg.stem), &block).is_ok() && store::sync(&root.join(format!("{}.ts", seg.stem))).is_ok();
        seg.lines += 1;
        self.io_errors = if ok { 0 } else { self.io_errors + 1 };
        if self.io_errors >= IO_ERRORS {
            self.enc.abort();
            self.end(State::Failed("the drive stopped taking writes".into()), now);
        }
    }

    fn incident(&mut self, now: u64, root: &std::path::Path) {
        self.incidents += 1;
        let mut saved = true;
        for stem in self.cur.iter().map(|c| &c.stem).chain(self.prev.iter()) {
            saved &= store::protect(root, stem).is_ok();
        }
        // "Incident saved" only when the markers are on the drive.
        if saved {
            (self.flag_until, self.failed_until) = (now + FLAG_S, 0);
        } else {
            log::warn!("dashcam: the drive refused to protect the incident's clips");
            self.failed_until = now + FLAG_S;
        }
        // Near a segment's end the aftermath is in the next one.
        self.protect_next = self.cur.as_ref().is_some_and(|c| now.saturating_sub(c.started) + TAIL_S >= u64::from(self.settings.segment_s));
    }

    pub fn status(&self, now: u64) -> Status {
        let root = self.drive.root();
        let clips = root.as_deref().map(store::list).unwrap_or_default();
        Status {
            state: self.state.clone(),
            current: self.cur.as_ref().map(|c| c.stem.clone()),
            free: root.as_ref().and_then(|_| self.drive.free()),
            used: clips.iter().map(|c| c.bytes).sum(),
            clips: clips.len(),
            protected: clips.iter().filter(|c| c.protected).count(),
            incident: self.incident_active(now),
            incident_failed: self.running && now < self.failed_until,
            incidents: self.incidents,
            note: self.enc.note(),
        }
    }

    /// The clips the page lists, oldest first: the newest [`SHOW_MAX`], and how many older ones there are.
    pub fn clips(&self) -> (Vec<store::Clip>, usize) {
        let mut all = self.drive.root().map(|r| store::list(&r)).unwrap_or_default();
        let older = all.len().saturating_sub(SHOW_MAX);
        (all.split_off(older), older)
    }

    /// Recording stops cleanly and the file is finished within `limit` (the shutdown's wait).
    pub fn finish(&mut self, limit: Duration) -> bool {
        let ok = self.stop(limit);
        self.enc.wait_closed(limit) && ok
    }

    pub fn protect(&self, stem: &str, on: bool) -> std::io::Result<()> {
        let root = self.drive.root().ok_or_else(|| std::io::Error::other("no drive"))?;
        if on { store::protect(&root, stem) } else { store::unprotect(&root, stem) }
    }

    /// The owner's Delete: a protected clip too, never the one being written.
    pub fn delete(&self, stem: &str) -> std::io::Result<()> {
        if self.cur.as_ref().is_some_and(|c| c.stem == stem) {
            return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "recording"));
        }
        store::delete(&self.drive.root().ok_or_else(|| std::io::Error::other("no drive"))?, stem, true)
    }
}

/// One second's line in a sidecar: speed, position and the time.
pub fn sidecar_text(now: u64, t: &Telemetry) -> String {
    let (y, mo, d, h, mi, s) = crate::civil(now);
    let speed = t.kph.map_or("-- km/h".to_string(), |k| format!("{k:.0} km/h"));
    let pos = t.pos.map_or("no GNSS fix".to_string(), |(la, lo)| format!("{:.5}{} {:.5}{}", la.abs(), if la >= 0.0 { "N" } else { "S" }, lo.abs(), if lo >= 0.0 { "E" } else { "W" }));
    format!("{speed}  {pos}  {y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02} UTC")
}

/// Test doubles for the encoder and the drive.
pub mod fake {
    use super::*;
    use std::sync::Mutex;

    /// An encoder that makes a file of `bytes` per segment each time `rotate` is called.
    #[derive(Default)]
    pub struct FakeEncoder {
        pub namer: Option<Namer>,
        pub events: Vec<Event>,
        pub started: u32,
        pub stopped_clean: u32,
        pub aborted: u32,
        pub fail_start: Option<String>,
        pub bytes: usize,
        pub open: Option<PathBuf>,
    }

    impl FakeEncoder {
        /// The muxer cuts the segment: a new file opens, the old one closes.
        pub fn rotate(&mut self) {
            let Some(namer) = &self.namer else { return };
            let p = namer();
            std::fs::write(&p, vec![0u8; self.bytes]).unwrap();
            self.events.push(Event::Opened(p.clone()));
            if let Some(old) = self.open.replace(p) {
                self.events.push(Event::Closed(old));
            }
        }
    }

    impl Encoder for FakeEncoder {
        fn start(&mut self, namer: Namer, _: &Settings) -> Result<(), String> {
            if let Some(e) = self.fail_start.clone() {
                return Err(e);
            }
            (self.namer, self.started) = (Some(namer), self.started + 1);
            self.rotate();
            Ok(())
        }
        fn poll(&mut self) -> Vec<Event> {
            std::mem::take(&mut self.events)
        }
        fn stop(&mut self, _: Duration) -> bool {
            self.namer = None;
            self.open = None;
            self.stopped_clean += 1;
            true
        }
        fn abort(&mut self) {
            self.namer = None;
            self.open = None;
            self.aborted += 1;
        }
    }

    /// A drive in a folder that can be unplugged and plugged back.
    #[derive(Clone)]
    pub struct FakeDrive {
        pub dir: PathBuf,
        pub there: Arc<Mutex<bool>>,
        pub free: Arc<Mutex<Option<u64>>>,
    }

    impl FakeDrive {
        pub fn new(dir: PathBuf) -> FakeDrive {
            FakeDrive { dir, there: Arc::new(Mutex::new(true)), free: Arc::new(Mutex::new(None)) }
        }
        pub fn plug(&self, on: bool) {
            *self.there.lock().unwrap() = on;
        }
    }

    impl Drive for FakeDrive {
        fn root(&self) -> Option<PathBuf> {
            self.there.lock().unwrap().then(|| self.dir.clone())
        }
        fn free(&self) -> Option<u64> {
            *self.free.lock().unwrap()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::*;
    use super::*;
    use crate::store::tests::tmp;
    use std::fs;

    const T0: u64 = 1_796_292_300; // 2026-12-03 10:05:00 UTC

    fn rig(tag: &str) -> (Recorder<FakeEncoder, FakeDrive>, PathBuf) {
        let d = tmp(tag);
        let s = Settings { enabled: true, ..Default::default() };
        let enc = FakeEncoder { bytes: 1000, ..Default::default() };
        (Recorder::new(s, enc, FakeDrive::new(d.clone())), d)
    }

    fn fix() -> Telemetry {
        Telemetry { pos: Some((12.9716, 77.5946)), kph: Some(47.6) }
    }

    fn stems(d: &std::path::Path) -> Vec<String> {
        store::list(d).into_iter().map(|c| c.stem).collect()
    }

    /// A minute of recording: the first segment opens at the start, the muxer cuts the next at 60 s, and each segment has
    /// its own sidecar of one block a second.
    #[test]
    fn segments_rotate_and_each_has_a_sidecar() {
        let (mut r, d) = rig("rotate");
        for i in 0..130 {
            if i == 60 || i == 120 {
                r.enc.rotate();
            }
            r.tick(T0 + i, true, &fix());
        }
        assert_eq!(stems(&d), ["20261203-100500", "20261203-100559", "20261203-100659"]);
        let a = fs::read_to_string(d.join("20261203-100500.srt")).unwrap();
        let b = fs::read_to_string(d.join("20261203-100559.srt")).unwrap();
        assert_eq!(a.matches(" --> ").count(), 59, "the first second is the start");
        assert_eq!(b.matches(" --> ").count(), 60);
        assert!(a.starts_with("1\n00:00:00,000 --> 00:00:01,000\n48 km/h  12.97160N 77.59460E  2026-12-03 10:05:01 UTC\n\n2\n00:00:01,000"), "{a}");
        assert!(b.contains("60\n00:00:59,000 --> 00:01:00,000\n"));
        assert_eq!(r.status(T0 + 130).state, State::Recording);
        assert_eq!(r.status(T0 + 130).clips, 3);
        let _ = fs::remove_dir_all(d);
    }

    #[test]
    fn nothing_starts_unless_wanted_and_a_drive_is_there() {
        let (mut r, d) = rig("want");
        r.tick(T0, false, &fix());
        assert_eq!((r.enc.started, r.status(T0).state), (0, State::Idle));
        r.drive.plug(false);
        r.tick(T0 + 1, true, &fix());
        let s = r.status(T0 + 1);
        assert_eq!((r.enc.started, s.state.clone()), (0, State::NoDrive));
        assert!(s.message().starts_with("Storage needed"), "{}", s.message());
        r.drive.plug(true);
        r.tick(T0 + 2, true, &fix());
        assert_eq!((r.enc.started, r.status(T0 + 2).state), (1, State::Recording));
        r.tick(T0 + 3, false, &fix());
        assert_eq!((r.enc.stopped_clean, r.status(T0 + 3).state), (1, State::Idle), "ignition off: finished, not dropped");
        let _ = fs::remove_dir_all(d);
    }

    /// The drive is pulled mid-segment: the encoder is dropped, the clips already on it stay, the screen asks for
    /// storage, and recording resumes by itself when a drive is back.
    #[test]
    fn unplugging_mid_recording_stops_cleanly_and_resumes_when_it_is_back() {
        let (mut r, d) = rig("unplug");
        for i in 0..5 {
            r.tick(T0 + i, true, &fix());
        }
        r.drive.plug(false);
        r.tick(T0 + 5, true, &fix());
        assert_eq!((r.enc.aborted, r.status(T0 + 5).state), (1, State::NoDrive));
        assert!(!r.recording());
        assert_eq!(stems(&d), ["20261203-100500"], "what reached the drive is a clip");
        r.drive.plug(true);
        r.tick(T0 + 6, true, &fix());
        assert_eq!(r.status(T0 + 6).state, State::NoDrive, "a short wait before trying again");
        r.tick(T0 + 5 + RETRY_S, true, &fix());
        assert_eq!((r.enc.started, r.status(T0 + 20).state), (2, State::Recording));
        assert_eq!(stems(&d).len(), 2);
        let _ = fs::remove_dir_all(d);
    }

    #[test]
    fn an_encoder_that_fails_is_reported_and_tried_again() {
        let (mut r, d) = rig("fail");
        r.enc.fail_start = Some("the encoder is not there".into());
        r.tick(T0, true, &fix());
        assert_eq!(r.status(T0).message(), "Not recording: the encoder is not there");
        r.enc.fail_start = None;
        r.tick(T0 + 1, true, &fix());
        assert!(!r.recording());
        r.tick(T0 + RETRY_S, true, &fix());
        assert!(r.recording());
        r.enc.events.push(Event::Failed("camera lost".into()));
        r.tick(T0 + RETRY_S + 1, true, &fix());
        assert_eq!((r.enc.aborted, r.status(T0 + RETRY_S + 1).state), (1, State::Failed("camera lost".into())));
        let _ = fs::remove_dir_all(d);
    }

    /// Retention: a 1 GB budget with 400 MB segments keeps the newest and drops the oldest unprotected as each closes.
    #[test]
    fn retention_runs_as_segments_close_and_spares_protected_clips() {
        let d = tmp("retention");
        let s = Settings { enabled: true, cap_gb: 4, segment_s: 30, ..Default::default() };
        let seg = s.segment_bytes() as usize; // 22.5 MB: 4 GB holds about 180
        let mut r = Recorder::new(s, FakeEncoder { bytes: 1, ..Default::default() }, FakeDrive::new(d.clone()));
        // Seed 200 old clips of the segment size (so the budget is exceeded) with the 3rd protected.
        for i in 0..200u64 {
            let stem = store::stem_for(T0 - 100_000 + i * 30);
            store::tests::clip(&d, &stem, seg, i + 1, i == 3);
        }
        r.tick(T0, true, &fix());
        assert!(r.recording(), "room was made before starting");
        let held: u64 = store::list(&d).iter().map(|c| c.bytes).sum();
        assert!(held + seg as u64 <= 4 << 30, "{held}");
        assert!(store::list(&d).iter().any(|c| c.protected), "the protected clip is still there");
        assert_eq!(store::list(&d).iter().filter(|c| c.protected).count(), 1);
        // The oldest unprotected went first: the first clip is gone, the protected fourth stays.
        assert!(!d.join(format!("{}.ts", store::stem_for(T0 - 100_000))).exists());
        assert!(d.join(format!("{}.ts", store::stem_for(T0 - 100_000 + 90))).exists());
        let _ = fs::remove_dir_all(d);
    }

    #[test]
    fn a_drive_of_protected_clips_is_full_and_nothing_is_overwritten() {
        let d = tmp("full");
        let s = Settings { enabled: true, cap_gb: 4, segment_s: 30, ..Default::default() };
        let seg = s.segment_bytes() as usize;
        let mut r = Recorder::new(s, FakeEncoder { bytes: 1, ..Default::default() }, FakeDrive::new(d.clone()));
        for i in 0..200u64 {
            store::tests::clip(&d, &store::stem_for(T0 - 100_000 + i * 30), seg, i + 1, true);
        }
        r.tick(T0, true, &fix());
        assert_eq!((r.status(T0).state.clone(), r.enc.started), (State::Full, 0));
        assert_eq!(store::list(&d).len(), 200);
        assert!(r.status(T0).message().contains("protected"));
        let _ = fs::remove_dir_all(d);
    }

    /// A synthetic drive: a bump, then a 4 g hit in the middle of the second segment. The current and the previous
    /// segment are protected, the screen flags it, and the flag clears.
    #[test]
    fn an_incident_locks_the_current_and_the_previous_segment() {
        let (mut r, d) = rig("incident");
        let g = 9.80665;
        for i in 0..100u64 {
            if i == 60 {
                r.enc.rotate();
            }
            r.tick(T0 + i, true, &fix());
            for k in 0..100 {
                let t = (i * 100 + k) as f64 / 100.0;
                let hit = i == 80 && (30..33).contains(&k);
                r.feed_accel([if hit { 4.0 * g } else { 0.02 }, 0.01, g], t);
            }
        }
        r.tick(T0 + 100, true, &fix());
        let kept: Vec<_> = store::list(&d).into_iter().map(|c| (c.stem, c.protected)).collect();
        assert_eq!(kept, [("20261203-100500".to_string(), true), ("20261203-100559".to_string(), true)]);
        let s = r.status(T0 + 85);
        assert!(s.incident && s.incidents == 1 && s.protected == 2);
        assert_eq!(s.message(), "Recording: incident saved");
        assert!(!r.status(T0 + 100 + FLAG_S + 1).incident, "the flag clears");
        // The owner can still delete a protected clip, but not the one being written.
        assert!(r.delete("20261203-100559").is_err());
        r.delete("20261203-100500").unwrap();
        assert_eq!(stems(&d), ["20261203-100559"]);
        let _ = fs::remove_dir_all(d);
    }

    /// The Save incident button: like a hit, but only while recording.
    #[test]
    fn save_incident_now_protects_the_segment_and_needs_a_recording() {
        let (mut r, d) = rig("mark");
        assert!(!r.mark_incident(), "not recording: nothing to save");
        r.tick(T0, true, &fix());
        assert!(r.mark_incident());
        r.tick(T0 + 1, true, &fix());
        assert!(r.incident_active(T0 + 2) && !r.incident_active(T0 + 100));
        assert_eq!(store::list(&d).iter().filter(|c| c.protected).count(), 1);
        let _ = fs::remove_dir_all(d);
    }

    /// A hit in the last seconds of a segment also protects the next one, which holds what followed.
    #[test]
    fn an_incident_at_the_end_of_a_segment_protects_the_next_too() {
        let (mut r, d) = rig("tail");
        let g = 9.80665;
        for i in 0..70u64 {
            if i == 60 {
                r.enc.rotate();
            }
            r.tick(T0 + i, true, &fix());
            for k in 0..100 {
                let hit = i == 55 && k < 3;
                r.feed_accel([if hit { 4.0 * g } else { 0.0 }, 0.0, g], (i * 100 + k) as f64 / 100.0);
            }
        }
        assert_eq!(store::list(&d).iter().filter(|c| c.protected).count(), 2, "first and second");
        let _ = fs::remove_dir_all(d);
    }

    #[test]
    fn a_change_of_settings_the_encoder_depends_on_restarts_it() {
        let (mut r, d) = rig("settings");
        r.tick(T0, true, &fix());
        let mut s = r.settings.clone();
        s.incident_tenths = 40;
        r.set_settings(s.clone());
        assert!(r.recording(), "the threshold needs no restart");
        s.segment_s = 120;
        r.set_settings(s);
        assert!(!r.recording());
        r.tick(T0 + 1, true, &fix());
        assert_eq!((r.enc.started, r.enc.stopped_clean), (2, 1));
        let _ = fs::remove_dir_all(d);
    }

    /// M10: "Incident saved" is said only when the markers reached the drive; a drive that refuses them says so.
    #[test]
    fn an_incident_the_drive_could_not_protect_is_not_called_saved() {
        let (mut r, d) = rig("protect-fails");
        r.tick(T0, true, &fix());
        // A folder where the marker should go: creating the marker fails.
        fs::create_dir(d.join("20261203-100500.keep")).unwrap();
        assert!(r.mark_incident());
        r.tick(T0 + 1, true, &fix());
        let st = r.status(T0 + 2);
        assert!(!st.incident && st.incident_failed, "{st:?}");
        assert!(st.message().contains("NOT saved"), "{}", st.message());
        assert!(!r.incident_active(T0 + 2));
        // When it works the flag is set as before.
        fs::remove_dir(d.join("20261203-100500.keep")).unwrap();
        r.mark_incident();
        r.tick(T0 + 3, true, &fix());
        assert!(r.status(T0 + 4).incident && r.status(T0 + 4).message().contains("incident saved"));
        let _ = fs::remove_dir_all(d);
    }

    /// M19: retention is not only as a segment closes: a cap cut or a drive filling by other means is met within 30 s,
    /// and a segment that opens makes its room too.
    #[test]
    fn retention_also_runs_while_a_segment_is_written() {
        let d = tmp("periodic");
        let s = Settings { enabled: true, cap_gb: 4, segment_s: 30, ..Default::default() };
        let mut r = Recorder::new(s, FakeEncoder { bytes: 1, ..Default::default() }, FakeDrive::new(d.clone()));
        for i in 0..5u64 {
            store::tests::clip(&d, &store::stem_for(T0 - 10_000 + i * 30), 1000, i + 1, false);
        }
        r.tick(T0, true, &fix());
        r.tick(T0 + 1, true, &fix()); // the first segment's Opened: its room is made now
        assert_eq!(store::list(&d).len(), 6, "everything fits");
        // Another program fills the drive: short of the reserve and the next segment by 2500 bytes.
        *r.drive.free.lock().unwrap() = Some(store::RESERVE + r.settings.segment_bytes() - 2500);
        for i in 2..=ROOM_EVERY_S {
            r.tick(T0 + i, true, &fix());
        }
        assert_eq!(store::list(&d).len(), 6, "not before the half minute");
        r.tick(T0 + 1 + ROOM_EVERY_S, true, &fix());
        assert_eq!(store::list(&d).len(), 3, "the oldest three went with no segment closing");
        assert_eq!(r.status(T0 + 40).state, State::Recording);
        let _ = fs::remove_dir_all(d);
    }

    #[test]
    fn the_page_lists_the_newest_clips_and_counts_the_rest() {
        let (r, d) = rig("many");
        for i in 0..SHOW_MAX as u64 + 7 {
            store::tests::clip(&d, &store::stem_for(T0 - 100_000 + i), 10, i + 1, false);
        }
        let (shown, older) = r.clips();
        assert_eq!((shown.len(), older), (SHOW_MAX, 7));
        assert_eq!(shown[0].stem, store::stem_for(T0 - 100_000 + 7), "the newest, oldest first");
        let _ = fs::remove_dir_all(d);
    }

    #[test]
    fn the_sidecar_says_what_is_missing() {
        assert_eq!(sidecar_text(T0, &Telemetry::default()), "-- km/h  no GNSS fix  2026-12-03 10:05:00 UTC");
        assert!(sidecar_text(T0, &Telemetry { pos: Some((-33.8688, -70.5)), kph: Some(0.2) }).starts_with("0 km/h  33.86880S 70.50000W"));
    }

    #[test]
    fn two_segments_in_one_second_get_distinct_names() {
        let (mut r, d) = rig("names");
        r.tick(T0, true, &fix());
        r.enc.rotate();
        r.enc.rotate();
        r.tick(T0, true, &fix());
        assert_eq!(stems(&d).len(), 3);
        let mut s = stems(&d);
        s.sort();
        s.dedup();
        assert_eq!(s.len(), 3);
        assert!(s.iter().all(|x| store::valid_stem(x)));
        let _ = fs::remove_dir_all(d);
    }
}
