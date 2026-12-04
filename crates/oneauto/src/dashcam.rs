// SPDX-License-Identifier: GPL-3.0-or-later
//! The dashcam on the display thread (load tier 3: nothing is made until the dashcam is enabled and the ignition is on,
//! after the first frame). `GstEncoder` runs oneauto_dashcam's pipeline (hardware H.264 into MPEG-TS segments) on a
//! thread of its own for opening, so the display thread never waits on the camera; the recorder's policy
//! (oneauto_dashcam::recorder) does the rest, once a second. See docs/design/cameras.md.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oneauto_camera::cam::{Camera, Frame};
use oneauto_dashcam::Settings;
use oneauto_dashcam::recorder::{Encoder, Event, Namer, Recorder, State, Telemetry};
use oneauto_dashcam::store::UsbDrive;

/// The microphone's ALSA name when sound is on: the card chosen under Settings > Sound > Microphone (`mic`, as the
/// calls' microphone resolves it: a device named by hand in the file as it is, "card:<id>" while that card is plugged in
/// and records, else the first card that records), else the default capture device.
pub fn mic_name(cards: &[crate::audio::out::Card], setting: &str) -> String {
    if !setting.is_empty() && !setting.starts_with("card:") {
        return setting.into();
    }
    crate::audio::mic::mic_device(cards, setting, None).unwrap_or_else(|| "default".into())
}

#[derive(Default)]
pub struct GstEncoder {
    cam: Option<Camera>,
    opening: Option<Receiver<Result<Camera, String>>>,
    inbox: Arc<Mutex<Vec<Event>>>,
    /// The Sound setting's microphone (`Settings::mic`), as of the last pass.
    mic: String,
    /// A stop's EOS wait runs on a thread of its own (the display thread never waits on the muxer); a start waits for it.
    closing: Option<Receiver<bool>>,
}

impl Encoder for GstEncoder {
    fn start(&mut self, namer: Namer, s: &Settings) -> Result<(), String> {
        let device = oneauto_camera::resolve(&s.camera, std::path::Path::new("/sys"));
        if device.is_empty() {
            return Err("no camera found".into());
        }
        let mic = s.audio.then(|| mic_name(&crate::audio::out::cards(), &self.mic));
        let desc = oneauto_dashcam::pipeline::dash_pipeline(&device, s, mic.as_deref())?;
        if let Some(rx) = self.closing.take() {
            let _ = rx.recv_timeout(SHUTDOWN_LIMIT + Duration::from_secs(1)); // ignition on again at once: the camera is not free yet
        }
        crate::media::pipeline::init().map_err(|e| e.0)?; // the registry guard first
        let inbox = self.inbox.clone();
        let name = move || {
            let p = namer();
            inbox.lock().unwrap().push(Event::Opened(p.clone()));
            p.to_string_lossy().into_owned()
        };
        self.opening = Some(Camera::open_async_with(desc, true, Box::new(move |c| {
            c.set_namer(name);
        })));
        Ok(())
    }

    fn poll(&mut self) -> Vec<Event> {
        let mut out = std::mem::take(&mut *self.inbox.lock().unwrap());
        if let Some(rx) = &self.opening {
            match rx.try_recv() {
                Ok(Ok(c)) => (self.cam, self.opening) = (Some(c), None),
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

    /// True at once: the muxer finishes its file (EOS, at most `limit`) on a worker thread, never on the display thread.
    fn stop(&mut self, limit: Duration) -> bool {
        self.opening = None; // an opener still running drops its camera when it finds nobody waiting
        let Some(c) = self.cam.take() else { return true };
        let (tx, rx) = std::sync::mpsc::channel();
        let work = move || {
            let clean = c.finish(limit);
            if !clean {
                log::warn!("dashcam: the last segment was cut where it was (the muxer did not finish in {limit:?})");
            }
            let _ = tx.send(clean);
        };
        match std::thread::Builder::new().name("dashcam-eos".into()).spawn(work) {
            Ok(_) => self.closing = Some(rx),
            Err(e) => log::warn!("dashcam: no thread to finish the file: {e}"),
        }
        true
    }

    fn abort(&mut self) {
        self.opening = None;
        // The drive may be gone: closing the files could block, so not on the display thread.
        if let Some(c) = self.cam.take() {
            let _ = std::thread::Builder::new().name("dashcam-drop".into()).spawn(move || drop(c));
        }
    }
}

impl GstEncoder {
    /// The newest picture of the recording's camera (the reverse view reads it when it is the same camera).
    pub fn frame(&self) -> Option<Frame> {
        self.cam.as_ref()?.latest()
    }
}

/// How long recording gets to finish its file when the power is going.
pub const SHUTDOWN_LIMIT: Duration = Duration::from_secs(2);

#[derive(Default)]
pub struct DashRun {
    rec: Option<Recorder<GstEncoder, UsbDrive>>,
    last: Option<Instant>,
    start: Option<Instant>,
    /// The Sound setting's microphone, for the encoder once there is one.
    mic: String,
}

impl DashRun {
    /// Each display pass. `want` is: enabled, the ignition on, the first frame shown, the power machine running. Only
    /// the first call with `want` makes anything; a pass ticks the recorder once a second.
    pub fn tick(&mut self, s: &Settings, want: bool, now: Instant, unix: u64, t: &Telemetry, accel: &[[f64; 3]]) {
        if self.rec.is_none() {
            if !want {
                return;
            }
            self.rec = Some(Recorder::new(s.clone(), GstEncoder { mic: self.mic.clone(), ..Default::default() }, UsbDrive::real()));
        }
        let start = *self.start.get_or_insert(now);
        let Some(r) = self.rec.as_mut() else { return };
        if r.settings != *s {
            r.set_settings(s.clone());
        }
        let t0 = now.saturating_duration_since(start).as_secs_f64();
        accel.iter().enumerate().for_each(|(i, a)| r.feed_accel(*a, t0 + i as f64 * 0.01));
        if self.last.is_none_or(|l| now.saturating_duration_since(l) >= Duration::from_secs(1)) {
            self.last = Some(now);
            r.tick(unix, want, t);
        }
    }

    /// Recording ends cleanly within `limit` (shutdown, ignition off).
    pub fn stop(&mut self, limit: Duration) -> bool {
        self.rec.as_mut().is_none_or(|r| r.stop(limit))
    }

    pub fn recording(&self) -> bool {
        self.rec.as_ref().is_some_and(Recorder::recording)
    }

    pub fn status(&self, unix: u64) -> Option<oneauto_dashcam::recorder::Status> {
        self.rec.as_ref().map(|r| r.status(unix))
    }

    /// The recording camera's newest frame, for a reverse view of the same camera.
    pub fn frame(&self) -> Option<Frame> {
        self.rec.as_ref().filter(|r| r.recording()).and_then(|r| r.enc.frame())
    }

    /// A cheap look for the status bar (no folder is read): recording now, and an incident saved in the last seconds.
    pub fn flags(&self, unix: u64) -> (bool, bool) {
        self.rec.as_ref().map_or((false, false), |r| (r.recording(), r.incident_active(unix)))
    }

    /// The Dashcam page's model (reads the drive's folder: once a second while the page shows). Works before a
    /// recorder exists (the dashcam is off): the clips on a plugged-in drive can still be played and deleted.
    pub fn view(&self, s: &Settings, unix: u64) -> View {
        match &self.rec {
            Some(r) => {
                let st = r.status(unix);
                View { settings: s.clone(), state: st.state, current: st.current, drive: r.drive.root().is_some(), free: st.free, clips: r.clips(), incident: st.incident }
            }
            None => {
                let drive = UsbDrive::real();
                let root = oneauto_dashcam::store::Drive::root(&drive);
                let clips = root.as_deref().map(oneauto_dashcam::store::list).unwrap_or_default();
                View { settings: s.clone(), state: State::Idle, current: None, drive: root.is_some(), free: oneauto_dashcam::store::Drive::free(&drive).filter(|_| root.is_some()), clips, incident: false }
            }
        }
    }

    /// The page's buttons. Ok is a short line for the toast, Err the reason in plain words.
    pub fn apply(&mut self, c: &DashCmd) -> Result<String, String> {
        let root = || oneauto_dashcam::store::Drive::root(&UsbDrive::real()).ok_or_else(|| "The dashcam drive is not plugged in".to_string());
        match c {
            DashCmd::Incident => match self.rec.as_mut() {
                Some(r) if r.mark_incident() => Ok("Incident saved: this clip and the one before it are protected".into()),
                _ => Err("Not recording: there is nothing to save".into()),
            },
            DashCmd::Protect(stem, on) => {
                match &self.rec {
                    Some(r) => r.protect(stem, *on),
                    None => if *on { oneauto_dashcam::store::protect(&root()?, stem) } else { oneauto_dashcam::store::unprotect(&root()?, stem) },
                }
                .map(|()| if *on { "Clip protected: it is never deleted to make room".into() } else { "Clip unprotected: it may be deleted to make room".to_string() })
                .map_err(|e| format!("Could not change the clip: {e}"))
            }
            DashCmd::Delete(stem) => {
                match &self.rec {
                    Some(r) => r.delete(stem),
                    None => oneauto_dashcam::store::delete(&root()?, stem, true),
                }
                .map(|()| "Clip deleted".to_string())
                .map_err(|e| if e.kind() == std::io::ErrorKind::PermissionDenied { "That clip is being recorded".to_string() } else { format!("Could not delete the clip: {e}") })
            }
        }
    }

    /// The Sound setting's microphone, for the next start.
    pub fn set_mic(&mut self, mic: &str) {
        if self.mic != mic {
            self.mic = mic.into();
            if let Some(r) = self.rec.as_mut() {
                r.enc.mic = mic.into();
            }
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
}

/// What the Dashcam page shows: the settings, the recorder's state, the drive and the clips on it (oldest first).
#[derive(Clone, Debug, PartialEq)]
pub struct View {
    pub settings: Settings,
    pub state: State,
    /// The segment being written.
    pub current: Option<String>,
    /// The drive labelled OneAutoCam is mounted and writable.
    pub drive: bool,
    pub free: Option<u64>,
    pub clips: Vec<oneauto_dashcam::store::Clip>,
    /// An incident was saved in the last seconds.
    pub incident: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::out::Card;

    fn card(id: &str, capture: bool) -> Card {
        Card { id: id.into(), driver: "USB-Audio".into(), name: id.into(), play: true, capture }
    }

    /// The dashcam's microphone is the Sound setting's, as the calls' microphone resolves it.
    #[test]
    fn the_microphone_is_the_sound_settings_card() {
        let cards = [card("Dac", false), card("Mic", true), card("Cam", true)];
        assert_eq!(mic_name(&cards, "card:Cam"), "plughw:CARD=Cam,DEV=0");
        assert_eq!(mic_name(&cards, ""), "plughw:CARD=Mic,DEV=0", "automatic: the first that records");
        assert_eq!(mic_name(&cards, "card:Gone"), "plughw:CARD=Mic,DEV=0", "unplugged: automatic");
        assert_eq!(mic_name(&cards, "hw:2,0"), "hw:2,0", "named by hand in the file");
        assert_eq!(mic_name(&[card("Dac", false)], ""), "default", "no card records");
        for c in ["card:Cam", ""] {
            assert!(oneauto_dashcam::pipeline::valid_audio(&mic_name(&cards, c)));
        }
    }

    /// With no recorder (the dashcam is off) the page's buttons still answer in words, and nothing is created.
    #[test]
    fn buttons_answer_when_nothing_records() {
        let mut d = DashRun::default();
        assert!(d.apply(&DashCmd::Incident).unwrap_err().starts_with("Not recording"));
        assert_eq!(d.flags(0), (false, false));
        assert!(d.apply(&DashCmd::Delete("not a clip".into())).is_err());
    }
}
