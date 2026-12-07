// SPDX-License-Identifier: GPL-3.0-or-later
//! The dashcam, off the display thread (load tier 3: nothing is made until the dashcam is enabled and the ignition is on,
//! or the Dashcam page is opened, after the first frame). The recorder (oneauto_dashcam::recorder) lives on a worker
//! thread of its own: it fdatasyncs two files every second, reads the drive's folder and starts and stops GStreamer
//! pipelines, any of which a stalled USB drive can hold for seconds, so none of it may run on the display thread. The
//! display thread hands the worker a snapshot once a second and reads back lock-free flags, the page's model and the
//! recording camera's newest frame; it never waits for the worker. `GstEncoder` runs oneauto_dashcam's pipeline
//! (hardware H.264 into MPEG-TS segments). See docs/design/cameras.md.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use oneauto_camera::cam::{Camera, Frame, Reader};
use oneauto_dashcam::Settings;
use oneauto_dashcam::recorder::{Encoder, Event, Namer, Recorder, State, Telemetry};
use oneauto_dashcam::store::{self, Candidate, Drive, UsbDrive};

/// The microphone's ALSA name when sound is on: the card chosen under Settings > Sound > Microphone (`mic`, as the
/// calls' microphone resolves it: a device named by hand in the file as it is, "card:<id>" while that card is plugged in
/// and records, else the first card that records). Err is why there is no sound: the clips are then made without it
/// (the pipeline would otherwise fail on a device that is not there, and no video either), and the page says so. A card
/// chosen and gone is not swapped for another: the owner chose that microphone.
pub fn mic_name(cards: &[crate::audio::out::Card], setting: &str) -> Result<String, String> {
    if !setting.is_empty() && !setting.starts_with("card:") {
        return Ok(setting.into());
    }
    if let Some(id) = setting.strip_prefix("card:")
        && !cards.iter().any(|c| c.capture && c.id == id)
    {
        return Err("The microphone chosen under Sound is not plugged in: recording without sound".into());
    }
    crate::audio::mic::mic_device(cards, setting, None).ok_or_else(|| "No microphone found: recording without sound".into())
}

#[derive(Default)]
pub struct GstEncoder {
    cam: Option<Camera>,
    opening: Option<Receiver<Result<Camera, String>>>,
    inbox: Arc<Mutex<Vec<Event>>>,
    /// The Sound setting's microphone (`Settings::mic`), as of the last pass.
    mic: String,
    /// The reverse camera's (mirror, flip): the shared branch is turned as the reverse view would be.
    flip: (bool, bool),
    /// A stop's EOS wait runs on a thread of its own; this is set while it does, and a start or a shutdown waits for it.
    closing: Arc<AtomicBool>,
    /// The recording camera's frames, for the display thread's reverse view.
    reader: Arc<Mutex<Option<Reader>>>,
    note: Option<String>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Encoder for GstEncoder {
    fn start(&mut self, namer: Namer, s: &Settings) -> Result<(), String> {
        let device = oneauto_camera::resolve(&s.camera, std::path::Path::new("/sys"));
        if device.is_empty() {
            return Err("no camera found".into());
        }
        let (mic, note) = if s.audio {
            match mic_name(&crate::audio::out::cards(), &self.mic) {
                Ok(m) => (Some(m), None),
                Err(why) => (None, Some(why)),
            }
        } else {
            (None, None)
        };
        self.note = note;
        let desc = oneauto_dashcam::pipeline::dash_pipeline(&device, s, mic.as_deref(), self.flip)?;
        self.wait_closed(SHUTDOWN_LIMIT + Duration::from_secs(1)); // ignition on again at once: the camera is not free yet (this is the worker's thread)
        crate::media::pipeline::init().map_err(|e| e.0)?; // the registry guard first
        let inbox = self.inbox.clone();
        let name = move || {
            let p = namer();
            lock(&inbox).push(Event::Opened(p.clone()));
            p.to_string_lossy().into_owned()
        };
        self.opening = Some(Camera::open_async_with(desc, true, Box::new(move |c| {
            c.set_namer(name);
        })));
        Ok(())
    }

    fn poll(&mut self) -> Vec<Event> {
        let mut out = std::mem::take(&mut *lock(&self.inbox));
        if let Some(rx) = &self.opening {
            match rx.try_recv() {
                Ok(Ok(c)) => {
                    *lock(&self.reader) = Some(c.reader());
                    (self.cam, self.opening) = (Some(c), None);
                }
                Ok(Err(e)) => {
                    self.opening = None;
                    out.push(Event::Failed(e));
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.opening = None;
                    out.push(Event::Failed("the camera's opener stopped".into()));
                }
            }
        }
        if let Some(c) = &self.cam {
            out.extend(c.fragments().into_iter().filter(|f| f.0).map(|f| Event::Closed(PathBuf::from(f.1))));
            if let Some(e) = c.error() {
                out.push(Event::Failed(e));
            }
        }
        out
    }

    /// True at once: the muxer finishes its file (EOS, at most `limit`) on a thread of its own, flagged by `closing`.
    fn stop(&mut self, limit: Duration) -> bool {
        self.opening = None; // an opener still running drops its camera when it finds nobody waiting
        *lock(&self.reader) = None;
        let Some(c) = self.cam.take() else { return true };
        let closing = self.closing.clone();
        closing.store(true, Ordering::SeqCst);
        let work = move || {
            if !c.finish(limit) {
                log::warn!("dashcam: the last segment was cut where it was (the muxer did not finish in {limit:?})");
            }
            closing.store(false, Ordering::SeqCst);
        };
        if let Err(e) = std::thread::Builder::new().name("dashcam-eos".into()).spawn(work) {
            log::warn!("dashcam: no thread to finish the file: {e}");
            self.closing.store(false, Ordering::SeqCst);
        }
        true
    }

    fn abort(&mut self) {
        self.opening = None;
        *lock(&self.reader) = None;
        // The drive may be gone: closing the files could block, so not on this thread.
        if let Some(c) = self.cam.take() {
            let _ = std::thread::Builder::new().name("dashcam-drop".into()).spawn(move || drop(c));
        }
    }

    fn wait_closed(&mut self, limit: Duration) -> bool {
        let t = Instant::now();
        while self.closing.load(Ordering::SeqCst) && t.elapsed() < limit {
            std::thread::sleep(Duration::from_millis(20));
        }
        !self.closing.load(Ordering::SeqCst)
    }

    fn note(&self) -> Option<String> {
        self.note.clone()
    }

    fn set_mic(&mut self, mic: &str) {
        self.mic = mic.into();
    }

    fn set_flip(&mut self, f: (bool, bool)) -> bool {
        std::mem::replace(&mut self.flip, f) != f
    }
}

/// How long recording gets to finish its file when the power is going.
pub const SHUTDOWN_LIMIT: Duration = Duration::from_secs(2);
/// The accelerometer samples kept for the worker between two of its looks (a stalled drive): the newest.
const ACCEL_KEEP: usize = 4096;

/// What the display thread tells the worker once a second.
struct Tick {
    settings: Settings,
    want: bool,
    unix: u64,
    t: Telemetry,
    /// Accelerometer samples as (seconds on the display thread's clock, m/s²).
    accel: Vec<(f64, [f64; 3])>,
}

enum Cmd {
    Do(DashCmd),
    /// The page wants a fresh model at this time, with these settings (only the newest such command counts).
    View(u64, Settings),
    Mic(String),
    Flip((bool, bool)),
    /// Recording ends; the reply, if asked for, comes when the file is finished (at most `limit`).
    Stop(Duration, Option<Sender<bool>>),
}

#[derive(Default)]
struct Inbox {
    tick: Option<Tick>,
    cmds: Vec<Cmd>,
    quit: bool,
}

#[derive(Default)]
struct Shared {
    inbox: Mutex<Inbox>,
    cv: Condvar,
    recording: AtomicBool,
    incident_until: AtomicU64,
    /// The page's model as the worker last built it, and the buttons' answers not yet read.
    view: Mutex<Option<View>>,
    replies: Mutex<Vec<Result<String, String>>>,
    closing: Arc<AtomicBool>,
    reader: Arc<Mutex<Option<Reader>>>,
}

impl Shared {
    fn post(&self, f: impl FnOnce(&mut Inbox)) {
        f(&mut lock(&self.inbox));
        self.cv.notify_one();
    }
}

/// The worker: owns the recorder, does what the display thread posted, publishes what it reads.
fn work<E: Encoder, D: Drive>(mut rec: Recorder<E, D>, sh: &Shared, candidate: PathBuf) {
    loop {
        let (tick, cmds, quit) = {
            let mut g = lock(&sh.inbox);
            while g.tick.is_none() && g.cmds.is_empty() && !g.quit {
                g = sh.cv.wait(g).unwrap_or_else(PoisonError::into_inner);
            }
            (g.tick.take(), std::mem::take(&mut g.cmds), g.quit)
        };
        for c in cmds {
            match c {
                Cmd::Do(c) => {
                    let r = apply(&mut rec, &c);
                    lock(&sh.replies).push(r);
                }
                Cmd::View(unix, s) => *lock(&sh.view) = Some(view(&rec, s, unix, &candidate)),
                Cmd::Mic(m) => rec.enc.set_mic(&m),
                // The shared branch is built with the turn: a recording running without it ends, the next start has it.
                Cmd::Flip(f) => {
                    if rec.enc.set_flip(f) {
                        rec.stop(Duration::from_secs(3));
                    }
                }
                Cmd::Stop(limit, reply) => {
                    let ok = if reply.is_some() { rec.finish(limit) } else { rec.stop(limit) };
                    if let Some(r) = reply {
                        let _ = r.send(ok);
                    }
                }
            }
        }
        if let Some(t) = tick {
            if rec.settings != t.settings {
                rec.set_settings(t.settings.clone());
            }
            t.accel.iter().for_each(|(at, a)| rec.feed_accel(*a, *at));
            rec.tick(t.unix, t.want, &t.t);
        }
        sh.recording.store(rec.recording(), Ordering::Relaxed);
        sh.incident_until.store(rec.incident_until(), Ordering::Relaxed);
        if quit {
            return;
        }
    }
}

fn apply<E: Encoder, D: Drive>(rec: &mut Recorder<E, D>, c: &DashCmd) -> Result<String, String> {
    let root = |rec: &Recorder<E, D>| rec.drive.root().ok_or_else(|| "The dashcam drive is not plugged in".to_string());
    match c {
        DashCmd::Incident => {
            if rec.mark_incident() {
                Ok("Incident marked: this clip and the one before it are being protected".into())
            } else {
                Err("Not recording: there is nothing to save".into())
            }
        }
        DashCmd::Protect(stem, on) => rec
            .protect(stem, *on)
            .map(|()| if *on { "Clip protected: it is never deleted to make room".into() } else { "Clip unprotected: it may be deleted to make room".to_string() })
            .map_err(|e| format!("Could not change the clip: {e}")),
        DashCmd::Delete(stem) => {
            root(rec)?;
            rec.delete(stem).map(|()| "Clip deleted".to_string()).map_err(|e| if e.kind() == std::io::ErrorKind::PermissionDenied { "That clip is being recorded".to_string() } else { format!("Could not delete the clip: {e}") })
        }
        DashCmd::Pair | DashCmd::Forget => {
            let (r, done) = if *c == DashCmd::Pair { (crate::power::Request::PairDashcam, "Using this drive for the dashcam") } else { (crate::power::Request::ForgetDashcam, "Drive forgotten: it is only read now") };
            crate::power::request(std::path::Path::new(crate::power::REQUEST_PATH), r).map(|()| done.to_string()).map_err(|e| format!("Could not ask for it: {e}"))
        }
    }
}

fn view<E: Encoder, D: Drive>(rec: &Recorder<E, D>, settings: Settings, unix: u64, candidate: &std::path::Path) -> View {
    let st = rec.status(unix);
    let (clips, older) = rec.clips();
    let drive = rec.drive.root().is_some();
    View {
        settings,
        state: st.state,
        current: st.current,
        drive,
        free: st.free,
        clips,
        older,
        used: st.used,
        incident: st.incident,
        incident_failed: st.incident_failed,
        note: st.note,
        // A labelled drive that is not the dashcam's is only offered while none is in use.
        candidate: store::candidate(candidate).filter(|_| !drive),
    }
}

/// The display thread's handle on the dashcam. Every method returns at once.
pub struct DashRun {
    w: Option<Arc<Shared>>,
    last: Option<Instant>,
    start: Option<Instant>,
    batch: Vec<(f64, [f64; 3])>,
    /// The Sound setting's microphone and the reverse camera's turn, for the encoder once there is one.
    mic: String,
    flip: (bool, bool),
}

impl Default for DashRun {
    fn default() -> Self {
        DashRun { w: None, last: None, start: None, batch: Vec::new(), mic: String::new(), flip: (false, false) }
    }
}

impl DashRun {
    fn spawn<E: Encoder + Send + 'static, D: Drive + Send + 'static>(&mut self, rec: Recorder<E, D>, sh: Arc<Shared>, candidate: PathBuf) {
        let w = sh.clone();
        if let Err(e) = std::thread::Builder::new().name("dashcam".into()).spawn(move || work(rec, &w, candidate)) {
            log::error!("dashcam: cannot start its thread: {e}");
            return;
        }
        self.w = Some(sh);
    }

    /// The worker, made on first need: when the dashcam is wanted, or a button or the page asks.
    fn shared(&mut self, s: &Settings) -> &Arc<Shared> {
        if self.w.is_none() {
            let sh = Arc::new(Shared::default());
            let enc = GstEncoder { mic: self.mic.clone(), flip: self.flip, closing: sh.closing.clone(), reader: sh.reader.clone(), ..Default::default() };
            self.spawn(Recorder::new(s.clone(), enc, UsbDrive::real()), sh.clone(), store::CANDIDATE.into());
            self.w.get_or_insert(sh);
        }
        self.w.as_ref().expect("made above")
    }

    /// Each display pass. `want` is: enabled, the ignition on, the first frame shown, the power machine running. Only
    /// the first call with `want` makes anything; once a second the worker is handed a snapshot (the display thread is
    /// never held by it).
    pub fn tick(&mut self, s: &Settings, want: bool, now: Instant, unix: u64, t: &Telemetry, accel: &[(Instant, [f64; 3])]) {
        if self.w.is_none() && !want {
            return;
        }
        let start = *self.start.get_or_insert(now);
        self.batch.extend(accel.iter().map(|(at, a)| (at.saturating_duration_since(start).as_secs_f64(), *a)));
        if self.batch.len() > ACCEL_KEEP {
            self.batch.drain(..self.batch.len() - ACCEL_KEEP);
        }
        if self.last.is_none_or(|l| now.saturating_duration_since(l) >= Duration::from_secs(1)) {
            self.last = Some(now);
            let sh = self.shared(s).clone();
            let accel = std::mem::take(&mut self.batch);
            sh.post(|i| {
                // A tick the worker has not taken yet (it is busy with a slow drive) is replaced, its samples kept.
                let old = i.tick.take().map(|o| o.accel).unwrap_or_default();
                let mut all = old;
                all.extend(accel);
                if all.len() > ACCEL_KEEP {
                    all.drain(..all.len() - ACCEL_KEEP);
                }
                i.tick = Some(Tick { settings: s.clone(), want, unix, t: *t, accel: all });
            });
        }
    }

    /// Recording ends cleanly within `limit` (ignition off): asked, not waited for; the power stays on while
    /// [`DashRun::closing`].
    pub fn stop(&mut self, limit: Duration) {
        if let Some(w) = &self.w {
            w.post(|i| i.cmds.push(Cmd::Stop(limit, None)));
        }
    }

    /// Ends recording and waits for the file, at most `limit` (and a little more): for a caller that may block.
    pub fn stop_and_wait(&mut self, limit: Duration) -> bool {
        let Some(w) = &self.w else { return true };
        let (tx, rx) = std::sync::mpsc::channel();
        w.post(|i| i.cmds.push(Cmd::Stop(limit, Some(tx))));
        rx.recv_timeout(limit + Duration::from_secs(1)).unwrap_or(false)
    }

    pub fn recording(&self) -> bool {
        self.w.as_ref().is_some_and(|w| w.recording.load(Ordering::Relaxed))
    }

    /// A stop's file is still being finished: the power machine holds the power for it (the OBD log's "recording is
    /// open" hold, bounded there).
    pub fn closing(&self) -> bool {
        self.w.as_ref().is_some_and(|w| w.closing.load(Ordering::SeqCst))
    }

    /// The recording camera's newest frame, for a reverse view of the same camera.
    pub fn frame(&self) -> Option<Frame> {
        let w = self.w.as_ref().filter(|w| w.recording.load(Ordering::Relaxed))?;
        lock(&w.reader).as_ref()?.latest()
    }

    /// A cheap look for the status bar: recording now, and an incident saved in the last seconds.
    pub fn flags(&self, unix: u64) -> (bool, bool) {
        self.w.as_ref().map_or((false, false), |w| {
            let rec = w.recording.load(Ordering::Relaxed);
            (rec, rec && unix < w.incident_until.load(Ordering::Relaxed))
        })
    }

    /// The Dashcam page's model: the one the worker last built (none before its first), and a new one asked for (the
    /// folder is read on the worker). Works while the dashcam is off: the clips on a plugged-in drive can still be
    /// played and deleted.
    pub fn view(&mut self, s: &Settings, unix: u64) -> Option<View> {
        let sh = self.shared(s).clone();
        sh.post(|i| {
            i.cmds.retain(|c| !matches!(c, Cmd::View(..)));
            i.cmds.push(Cmd::View(unix, s.clone()));
        });
        lock(&sh.view).clone().map(|v| View { settings: s.clone(), ..v })
    }

    /// The page's buttons: done on the worker; the answers come from [`DashRun::replies`].
    pub fn apply(&mut self, c: DashCmd, s: &Settings) {
        self.shared(s).clone().post(|i| i.cmds.push(Cmd::Do(c)));
    }

    /// The buttons' answers since the last call: Ok is a short line for the toast, Err the reason in plain words.
    pub fn replies(&self) -> Vec<Result<String, String>> {
        self.w.as_ref().map(|w| std::mem::take(&mut *lock(&w.replies))).unwrap_or_default()
    }

    /// The Sound setting's microphone, for the next start.
    pub fn set_mic(&mut self, mic: &str) {
        if self.mic != mic {
            self.mic = mic.into();
            if let Some(w) = &self.w {
                let m = self.mic.clone();
                w.post(|i| i.cmds.push(Cmd::Mic(m)));
            }
        }
    }

    /// The reverse camera's mirror and flip, which the recording's shared picture follows; a change while recording
    /// restarts the recording (the next start builds the pipeline with it).
    pub fn set_flip(&mut self, mirror: bool, flip: bool) {
        if self.flip != (mirror, flip) {
            self.flip = (mirror, flip);
            if let Some(w) = &self.w {
                w.post(|i| i.cmds.push(Cmd::Flip((mirror, flip))));
            }
        }
    }
}

impl Drop for DashRun {
    fn drop(&mut self) {
        if let Some(w) = &self.w {
            w.post(|i| i.quit = true);
        }
    }
}

/// What the Dashcam page's buttons ask (the clip is a `YYYYMMDD-HHMMSS` stem, checked again by the store).
#[derive(Clone, Debug, PartialEq)]
pub enum DashCmd {
    /// Save incident now: protect this segment and the one before it, as an impact does.
    Incident,
    Protect(String, bool),
    Delete(String),
    /// "Use this drive": the labelled drive plugged in is paired (root's storage helper records its volume id and
    /// mounts it read-write from then on).
    Pair,
    /// "Forget drive": the pairing is removed and the drive is only read.
    Forget,
}

/// What the Dashcam page shows: the settings, the recorder's state, the drive and the clips on it (oldest first).
#[derive(Clone, Debug, PartialEq)]
pub struct View {
    pub settings: Settings,
    pub state: State,
    /// The segment being written.
    pub current: Option<String>,
    /// The paired drive is mounted and writable.
    pub drive: bool,
    pub free: Option<u64>,
    /// The newest clips (at most `recorder::SHOW_MAX`), oldest first, and how many older ones are not listed.
    pub clips: Vec<oneauto_dashcam::store::Clip>,
    pub older: usize,
    /// The bytes all the clips hold (listed or not).
    pub used: u64,
    /// An incident was saved in the last seconds; or was asked for and the drive refused to protect it.
    pub incident: bool,
    pub incident_failed: bool,
    /// What the encoder says about its start (no sound, and why).
    pub note: Option<String>,
    /// A drive labelled OneAutoCam is plugged in and not paired.
    pub candidate: Option<Candidate>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::out::Card;
    use oneauto_dashcam::recorder::fake::{FakeDrive, FakeEncoder};

    fn card(id: &str, capture: bool) -> Card {
        Card { id: id.into(), driver: "USB-Audio".into(), name: id.into(), play: true, capture }
    }

    /// The dashcam's microphone is the Sound setting's, as the calls' microphone resolves it; a card chosen and gone is
    /// not swapped for another, and no card at all is no sound, not a pipeline that fails (M14).
    #[test]
    fn the_microphone_is_the_sound_settings_card() {
        let cards = [card("Dac", false), card("Mic", true), card("Cam", true)];
        assert_eq!(mic_name(&cards, "card:Cam").unwrap(), "plughw:CARD=Cam,DEV=0");
        assert_eq!(mic_name(&cards, "").unwrap(), "plughw:CARD=Mic,DEV=0", "automatic: the first that records");
        assert!(mic_name(&cards, "card:Gone").unwrap_err().contains("not plugged in"), "the chosen card is gone: no sound, said so");
        assert!(mic_name(&cards, "card:Dac").is_err(), "a card that cannot record is not a microphone");
        assert_eq!(mic_name(&cards, "hw:2,0").unwrap(), "hw:2,0", "named by hand in the file");
        assert!(mic_name(&[card("Dac", false)], "").unwrap_err().contains("No microphone"), "no card records: no sound, not 'default'");
        for c in ["card:Cam", ""] {
            assert!(oneauto_dashcam::pipeline::valid_audio(&mic_name(&cards, c).unwrap()));
        }
    }

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("oneauto-dashrun-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A drive whose every look takes `0` (a stalled USB drive).
    struct Slow(FakeDrive, Duration);

    impl Drive for Slow {
        fn root(&self) -> Option<PathBuf> {
            std::thread::sleep(self.1);
            self.0.root()
        }
        fn free(&self) -> Option<u64> {
            std::thread::sleep(self.1);
            self.0.free()
        }
    }

    fn until(what: &str, mut f: impl FnMut() -> bool) {
        let t = Instant::now();
        while !f() {
            assert!(t.elapsed() < Duration::from_secs(20), "{what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// M2: with a drive that takes 300 ms for every look, the display thread's calls (tick, flags, view, apply, stop,
    /// frame) still return at once; the worker catches up on its own time and the answers arrive later.
    #[test]
    fn a_stalled_drive_never_holds_the_display_thread() {
        let d = tmp("slow");
        let s = Settings { enabled: true, ..Default::default() };
        let rec = Recorder::new(s.clone(), FakeEncoder { bytes: 10, ..Default::default() }, Slow(FakeDrive::new(d.clone()), Duration::from_millis(300)));
        let mut run = DashRun::default();
        let sh = Arc::new(Shared::default());
        run.spawn(rec, sh, "/nonexistent".into());
        let slow = |what: &str, f: &mut dyn FnMut()| {
            let t = Instant::now();
            f();
            assert!(t.elapsed() < Duration::from_millis(100), "{what} took {:?}", t.elapsed());
        };
        let t0 = Instant::now();
        for pass in 0..5u64 {
            slow("tick", &mut || run.tick(&s, true, t0 + Duration::from_secs(pass), 1_796_292_300 + pass, &Telemetry::default(), &[(t0, [0.0, 0.0, 9.8])]));
        }
        slow("view", &mut || drop(run.view(&s, 1_796_292_300)));
        slow("apply", &mut || run.apply(DashCmd::Incident, &s));
        slow("flags", &mut || drop((run.flags(0), run.recording(), run.closing(), run.frame())));
        until("the worker records", || run.recording());
        until("the page's model arrives", || run.view(&s, 1_796_292_300).is_some());
        until("the button's answer arrives", || !run.replies().is_empty());
        slow("stop", &mut || run.stop(Duration::from_secs(1)));
        until("the worker stops", || !run.recording());
        let _ = std::fs::remove_dir_all(d);
    }

    /// With no worker (the dashcam is off) nothing is made by a tick or a flag read; a stop that waits returns at once.
    #[test]
    fn nothing_is_made_until_wanted() {
        let mut d = DashRun::default();
        d.tick(&Settings::default(), false, Instant::now(), 0, &Telemetry::default(), &[]);
        assert!(d.w.is_none() && !d.recording() && !d.closing());
        assert_eq!(d.flags(0), (false, false));
        assert!(d.stop_and_wait(Duration::from_millis(10)));
        assert!(d.replies().is_empty());
    }
}
