// SPDX-License-Identifier: GPL-3.0-or-later
//! f-install: the reverse camera on the display thread (load tier 3: nothing is made until reverse is first selected
//! with a camera added, or the Camera tile is opened). Each pass: reverse and the manual camera decide whether it
//! shows (oneauto_camera::Shown), the capture is started on a thread of its own and its newest frame goes to the KMS
//! video plane by the local video's software-frame path (`Display::raw_frame`). After its first use the capture stays
//! warm (READY: the device open, nothing streaming), so the next reverse only starts the stream.

use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

use oneauto_camera::cam::{Camera, Frame};
use oneauto_camera::{Settings, Shown, Why, pipeline_for};

/// A capture that did not start is tried again this long after.
const RETRY: Duration = Duration::from_secs(2);
/// Shown this long with no frame: the screen says so.
const NO_PICTURE: Duration = Duration::from_millis(1500);
/// M2: above this speed (a fresh OBD reading) reverse takes no screen.
pub const MAX_KPH: f64 = 15.0;

#[derive(Default)]
pub struct CameraRun {
    shown: Shown,
    /// The capture, playing or warm, and one starting.
    cam: Option<Camera>,
    opening: Option<Receiver<Result<Camera, String>>>,
    playing: bool,
    /// The last start failed at this time, and why.
    failed: Option<(Instant, String)>,
    /// When it was last asked to show, and whether its first frame since has come (the latency line).
    asked: Option<Instant>,
    framed: bool,
    /// The capture opening is the warm start's: READY, not playing; and the warm start was tried (once a run).
    warming: bool,
    warm_tried: bool,
    /// M5: the capture as MJPEG (hardware JPEG decoder) rather than raw: tried after a raw capture fails, and back.
    mjpeg: bool,
    /// The dashcam is recording from this same camera: its frames are the picture, and this opens nothing.
    pub shared: bool,
    /// "auto" as last resolved, and when (sysfs is read every few seconds, not every pass).
    auto: Option<(Instant, String)>,
}

impl CameraRun {
    /// The Camera tile, the Devices preview, or Back from it (M2: Back puts a reverse's picture away too, until reverse
    /// goes off and on again).
    pub fn manual(&mut self, on: bool) {
        if on {
            self.shown.manual(true);
        } else {
            self.shown.dismiss();
        }
    }

    /// Warm start, once, after the first frame (the shell loaded) with a camera added: the pipeline made and taken to
    /// READY on its own thread (GStreamer's init and plugins loaded, the device open, nothing streaming), so the first
    /// reverse costs only the stream's start. Measured on the test pattern: 1.3 s cold against under 10 ms warm.
    /// Not when the dashcam records from this same camera (`dash_has_it`): a warm pipeline holds the device open at READY,
    /// and the dashcam's own open would then find it "in use" (libcamera allows one) and fail every retry.
    pub fn warm_up(&mut self, s: &Settings, dash_has_it: bool) {
        if std::mem::replace(&mut self.warm_tried, true) || dash_has_it || self.cam.is_some() || self.opening.is_some() {
            return;
        }
        if let Ok(d) = pipeline_for(s, self.mjpeg) {
            crate::media::pipeline::init().map_or_else(|e| log::warn!("camera: {}", e.0), drop);
            self.opening = Some(Camera::open_async(d, false));
            self.warming = true;
        }
    }

    /// The dashcam wants this camera: a capture kept warm (READY, or still opening for the warm start) lets go of the
    /// device so the dashcam can open it. A capture that is playing (reverse is on screen now) is left to its owner.
    /// Dropped on a thread of its own: closing a device can take a while. True if something was released.
    pub fn release_for_dashcam(&mut self) -> bool {
        let mut released = false;
        if self.warming && self.opening.take().is_some() {
            self.warming = false;
            released = true;
        }
        if !self.playing && let Some(c) = self.cam.take() {
            let _ = std::thread::Builder::new().name("camera-drop".into()).spawn(move || drop(c));
            released = true;
        }
        released
    }

    /// Whether the capture holds the device open at all (warm or playing).
    pub fn holds_device(&self) -> bool {
        self.cam.is_some() || self.opening.is_some()
    }

    /// One pass: `reverse` as the wired input says now. Returns why the camera is on screen, starting or stopping
    /// the capture to match. Reverse counts only with a camera added: without one it takes no screen. M2 (security
    /// review 0.12.0): nor while `fast` (a fresh OBD speed above `MAX_KPH`): no takeover while driving forward.
    pub fn tick(&mut self, reverse: Option<bool>, fast: bool, s: &Settings, now: Instant) -> Option<Why> {
        let resolved;
        let s = if s.device == oneauto_camera::AUTO {
            if self.auto.as_ref().is_none_or(|a| now.saturating_duration_since(a.0) >= Duration::from_secs(3)) {
                self.auto = Some((now, oneauto_camera::resolve(&s.device, std::path::Path::new("/sys"))));
            }
            resolved = Settings { device: self.auto.as_ref().map(|a| a.1.clone()).unwrap_or_default(), ..s.clone() };
            &resolved
        } else {
            s
        };
        self.shown.reverse(reverse.filter(|_| s.added()).map(|r| r && !fast), now);
        let why = self.shown.why(now, Duration::from_secs(s.keep_s.into()));
        self.finish_open(now);
        if let Some(e) = self.cam.as_ref().and_then(Camera::error) {
            log::warn!("{e}");
            (self.cam, self.playing, self.failed) = (None, false, Some((now, e)));
            self.mjpeg = !self.mjpeg; // the other format at the next try (the test pattern has only one)
        }
        match why.filter(|_| !self.shared) {
            Some(_) => {
                let desc = pipeline_for(s, self.mjpeg);
                if self.asked.is_none() {
                    (self.asked, self.framed) = (Some(now), false);
                }
                match desc {
                    Err(e) => self.failed = Some((now, e)),
                    // A settings change (mirror, another device) while shown: a new capture.
                    Ok(d) if self.cam.as_ref().is_some_and(|c| c.desc != d) => (self.cam, self.playing) = (None, false),
                    Ok(d) if self.cam.is_none() && self.opening.is_none() && self.failed.as_ref().is_none_or(|f| now.saturating_duration_since(f.0) >= RETRY) => {
                        crate::media::pipeline::init().map_or_else(|e| log::warn!("camera: {}", e.0), drop); // the registry guard first
                        self.opening = Some(Camera::open_async(d, true));
                    }
                    Ok(_) if !self.playing && self.opening.is_none() => {
                        if let Some(c) = &self.cam {
                            match c.play() {
                                Ok(()) => self.playing = true,
                                Err(e) => (self.cam, self.failed) = (None, Some((now, e))),
                            }
                        }
                    }
                    Ok(_) => {}
                }
            }
            None => {
                if let Some(c) = self.cam.as_ref().filter(|_| self.playing) {
                    c.stop(true); // warm: the device stays open, nothing streams
                    self.playing = false;
                }
                (self.asked, self.failed) = (None, None);
            }
        }
        why
    }

    fn finish_open(&mut self, now: Instant) {
        let Some(rx) = &self.opening else { return };
        match rx.try_recv() {
            Err(TryRecvError::Empty) => {}
            Ok(Ok(c)) => (self.cam, self.playing, self.opening, self.failed) = (Some(c), !std::mem::take(&mut self.warming), None, None),
            Ok(Err(e)) => {
                log::warn!("camera: {e}");
                (self.opening, self.failed, self.warming, self.mjpeg) = (None, Some((now, e)), false, !self.mjpeg);
            }
            Err(TryRecvError::Disconnected) => (self.opening, self.failed) = (None, Some((now, "camera: its opener stopped".into()))),
        }
    }

    /// The newest frame, if one came since the last pass; the first after being asked is logged with its delay.
    pub fn frame(&mut self) -> Option<Frame> {
        let f = self.cam.as_ref().filter(|_| self.playing)?.latest()?;
        if !std::mem::replace(&mut self.framed, true)
            && let Some(at) = self.asked
        {
            log::info!("camera: first frame {} ms after it was asked for", at.elapsed().as_millis());
        }
        Some(f)
    }

    /// The screen's problem line: none while it works.
    pub fn note(&self, s: &Settings, now: Instant) -> String {
        if !s.added() {
            return "No camera added: Settings › Vehicle › Devices › Reverse camera".into();
        }
        if let Some((_, e)) = &self.failed {
            return format!("No picture: {e}");
        }
        match self.asked {
            Some(at) if !self.framed && now.saturating_duration_since(at) >= NO_PICTURE => "No picture from the camera yet".into(),
            _ => String::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait_frame(c: &mut CameraRun, s: &Settings) -> Duration {
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(5) {
            c.tick(None, false, s, Instant::now());
            if c.frame().is_some() {
                return t.elapsed();
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("no frame from the test pattern");
    }

    /// The test pattern through the runtime: reverse with no camera added takes no screen; the Camera tile shows it,
    /// cold then warm, each time measured.
    #[test]
    fn manual_camera_on_the_test_pattern() {
        let mut c = CameraRun::default();
        let none = Settings::default();
        assert_eq!(c.tick(Some(true), false, &none, Instant::now()), None, "no camera added: reverse takes no screen");
        assert!(c.note(&none, Instant::now()).starts_with("No camera added"));
        let s = Settings { device: oneauto_camera::TEST.into(), keep_s: 0, ..Default::default() };
        c.manual(true);
        assert_eq!(c.tick(None, false, &s, Instant::now()), Some(Why::Manual));
        let cold = wait_frame(&mut c, &s);
        c.manual(false);
        assert_eq!(c.tick(None, false, &s, Instant::now()), None);
        assert!(c.cam.is_some() && !c.playing, "kept warm");
        c.manual(true);
        let warm = wait_frame(&mut c, &s);
        eprintln!("camera runtime (test pattern): cold {cold:?}, warm {warm:?}");
        assert!(c.note(&s, Instant::now()).is_empty());
        // The warm start: READY after the first frame, then the camera plays from it.
        let mut w = CameraRun::default();
        w.warm_up(&s, false);
        let t = Instant::now();
        while w.cam.is_none() && t.elapsed() < Duration::from_secs(5) {
            w.tick(None, false, &s, Instant::now());
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(w.cam.is_some() && !w.playing, "warm: made, not streaming");
        w.manual(true);
        let warm_first = wait_frame(&mut w, &s);
        eprintln!("camera runtime (test pattern): after the warm start, first frame in {warm_first:?}");
        // M6: the dashcam records from the same camera: no warm start at all, and a warm capture is let go (reverse
        // playing is not).
        let mut shared = CameraRun::default();
        shared.warm_up(&s, true);
        assert!(!shared.holds_device(), "no warm start while the dashcam has the camera");
        assert!(w.playing, "reverse is playing from the warm start");
        assert!(!w.release_for_dashcam() && w.holds_device(), "a playing capture is its owner's");
        w.manual(false);
        w.tick(None, false, &s, Instant::now());
        assert!(!w.playing && w.holds_device(), "back to READY: the device is held");
        assert!(w.release_for_dashcam() && !w.holds_device(), "released for the dashcam");
        let mut opening = CameraRun::default();
        opening.warm_up(&s, false);
        assert!(opening.holds_device());
        assert!(opening.release_for_dashcam() && !opening.holds_device(), "a warm start still opening is dropped too");
        // A device that is not there: said on the screen, and not retried at every pass.
        let gone = Settings { device: "/dev/video999".into(), ..s.clone() };
        let t = Instant::now();
        while c.failed.is_none() && t.elapsed() < Duration::from_secs(5) {
            c.tick(None, false, &gone, Instant::now());
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(c.note(&gone, Instant::now()).starts_with("No picture: "), "{}", c.note(&gone, Instant::now()));
        c.tick(None, false, &gone, Instant::now());
        assert!(c.opening.is_none(), "not again before RETRY");
    }
}
