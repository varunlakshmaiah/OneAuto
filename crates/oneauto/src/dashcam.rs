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
use oneauto_dashcam::recorder::{Encoder, Event, Namer, Recorder, Telemetry};
use oneauto_dashcam::store::UsbDrive;

/// The microphone's ALSA name when sound is on (the default capture device; a chosen card is a later step).
const MIC: &str = "default";

#[derive(Default)]
pub struct GstEncoder {
    cam: Option<Camera>,
    opening: Option<Receiver<Result<Camera, String>>>,
    inbox: Arc<Mutex<Vec<Event>>>,
}

impl Encoder for GstEncoder {
    fn start(&mut self, namer: Namer, s: &Settings) -> Result<(), String> {
        let device = oneauto_camera::resolve(&s.camera, std::path::Path::new("/sys"));
        if device.is_empty() {
            return Err("no camera found".into());
        }
        let desc = oneauto_dashcam::pipeline::dash_pipeline(&device, s, s.audio.then_some(MIC))?;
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

    fn stop(&mut self, limit: Duration) -> bool {
        self.opening = None; // an opener still running drops its camera when it finds nobody waiting
        self.cam.take().is_none_or(|c| c.finish(limit))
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
}

impl DashRun {
    /// Each display pass. `want` is: enabled, the ignition on, the first frame shown, the power machine running. Only
    /// the first call with `want` makes anything; a pass ticks the recorder once a second.
    pub fn tick(&mut self, s: &Settings, want: bool, now: Instant, unix: u64, t: &Telemetry, accel: &[[f64; 3]]) {
        if self.rec.is_none() {
            if !want {
                return;
            }
            self.rec = Some(Recorder::new(s.clone(), GstEncoder::default(), UsbDrive::real()));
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

    pub fn clips(&self) -> Vec<oneauto_dashcam::store::Clip> {
        self.rec.as_ref().map(Recorder::clips).unwrap_or_default()
    }

    pub fn protect(&self, stem: &str, on: bool) -> std::io::Result<()> {
        self.rec.as_ref().ok_or_else(|| std::io::Error::other("not started"))?.protect(stem, on)
    }

    pub fn delete(&self, stem: &str) -> std::io::Result<()> {
        self.rec.as_ref().ok_or_else(|| std::io::Error::other("not started"))?.delete(stem)
    }
}
