// SPDX-License-Identifier: GPL-3.0-or-later
//! The capture: a GStreamer pipeline from [`crate::pipeline`] into an appsink. The display thread takes the newest
//! frame at each vblank, never blocking; opening runs on a thread of its own ([`Camera::open_async`]), so the display
//! thread never waits on a device.
//!
//! Warm start: [`Camera::warm`] takes a pipeline to READY (the device opened, nothing streaming: no USB bandwidth, no
//! CPU) so reverse only has to start the stream. Measured on the test pattern (this module's test, on the server): a
//! cold open to the first frame about 1.3 s, nearly all of it GStreamer's first init and plugin loading; from READY
//! to the first frame under 10 ms. A real camera's own stream start is the hardware check in CHANGELOG.md.

use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;

pub struct Camera {
    pipeline: gst::Pipeline,
    sink: gst_app::AppSink,
    /// The description it was made from, so a settings change makes a new one.
    pub desc: String,
}

/// A newest frame: I420, its size, and the sample holding it.
pub struct Frame {
    pub w: u32,
    pub h: u32,
    pub pts_us: u64,
    pub sample: gst::Sample,
}

/// A camera's frame source (its appsink), for another thread.
#[derive(Clone)]
pub struct Reader(gst_app::AppSink);

impl Reader {
    /// The newest frame waiting, if any (older ones are dropped); never blocks.
    pub fn latest(&self) -> Option<Frame> {
        let mut last = None;
        while let Some(s) = self.0.try_pull_sample(gst::ClockTime::ZERO) {
            last = Some(s);
        }
        let sample = last?;
        let s = sample.caps()?.structure(0)?;
        let (w, h) = (s.get::<i32>("width").ok()? as u32, s.get::<i32>("height").ok()? as u32);
        let pts_us = sample.buffer().and_then(|b| b.pts()).map_or(0, |t| t.useconds());
        Some(Frame { w, h, pts_us, sample })
    }
}

impl Camera {
    /// Makes the pipeline, in NULL. `gst::init` is the caller's (OneAuto's runs its registry guard first).
    pub fn make(desc: &str) -> Result<Camera, String> {
        gst::init().map_err(|e| e.to_string())?;
        let pipeline = gst::parse::launch(desc).map_err(|e| format!("camera pipeline: {e}"))?.downcast::<gst::Pipeline>().map_err(|_| "camera: not a pipeline".to_string())?;
        let sink = pipeline.by_name(crate::SINK).ok_or("camera: no appsink")?.downcast::<gst_app::AppSink>().map_err(|_| "camera: the sink is not an appsink".to_string())?;
        Ok(Camera { pipeline, sink, desc: desc.to_string() })
    }

    /// READY: the device is opened, nothing streams.
    pub fn warm(&self) -> Result<(), String> {
        self.pipeline.set_state(gst::State::Ready).map(drop).map_err(|_| self.error().unwrap_or_else(|| "camera: the device did not open".into()))
    }

    pub fn play(&self) -> Result<(), String> {
        self.pipeline.set_state(gst::State::Playing).map(drop).map_err(|_| self.error().unwrap_or_else(|| "camera: it did not start".into()))
    }

    /// Back to READY (warm) or NULL (the device closed).
    pub fn stop(&self, keep_warm: bool) {
        let _ = self.pipeline.set_state(if keep_warm { gst::State::Ready } else { gst::State::Null });
    }

    /// Makes `desc` and starts it (or only warms it: READY) on a thread of its own; the result arrives on the receiver.
    pub fn open_async(desc: String, play: bool) -> Receiver<Result<Camera, String>> {
        Camera::open_async_with(desc, play, Box::new(|_| {}))
    }

    /// `open_async`, with `setup` run on the made pipeline before it starts (the dashcam's segment namer).
    pub fn open_async_with(desc: String, play: bool, setup: Box<dyn FnOnce(&Camera) + Send>) -> Receiver<Result<Camera, String>> {
        let (tx, rx) = channel();
        let open = move || {
            let r = Camera::make(&desc).and_then(|c| {
                setup(&c);
                if play { c.play() } else { c.warm() }.map(|()| c)
            });
            let _ = tx.send(r);
        };
        if let Err(e) = std::thread::Builder::new().name("camera-open".into()).spawn(open) {
            log::error!("camera: cannot start its opener: {e}");
        }
        rx
    }

    /// The newest frame waiting, if any (older ones are dropped); never blocks.
    pub fn latest(&self) -> Option<Frame> {
        self.reader().latest()
    }

    /// A handle that reads this camera's frames from another thread (the dashcam's pipeline lives on its worker, the
    /// reverse view on the display thread).
    pub fn reader(&self) -> Reader {
        Reader(self.sink.clone())
    }

    /// The pipeline's first error, if it has one (a camera unplugged, a format it cannot give).
    pub fn error(&self) -> Option<String> {
        let bus = self.pipeline.bus()?;
        while let Some(m) = bus.pop_filtered(&[gst::MessageType::Error]) {
            if let gst::MessageView::Error(e) = m.view() {
                return Some(format!("camera: {}", e.error()));
            }
        }
        None
    }

    /// The dashcam's pipeline has a `splitmuxsink name=mux`: `name` is asked for each segment's file name. False if
    /// this pipeline has none.
    pub fn set_namer(&self, name: impl Fn() -> String + Send + Sync + 'static) -> bool {
        let Some(mux) = self.pipeline.by_name("mux") else { return false };
        mux.connect("format-location", false, move |_| Some(name().to_value()));
        true
    }

    /// `splitmuxsink`'s segment messages since the last call: (closed, file). A segment is closed when its muxer has
    /// finished the file.
    pub fn fragments(&self) -> Vec<(bool, String)> {
        let Some(bus) = self.pipeline.bus() else { return Vec::new() };
        let mut out = Vec::new();
        while let Some(m) = bus.pop_filtered(&[gst::MessageType::Element]) {
            if let gst::MessageView::Element(e) = m.view()
                && let Some(st) = e.structure()
                && let Some(closed) = st.name().strip_prefix("splitmuxsink-fragment-").map(|k| k == "closed")
                && let Ok(loc) = st.get::<String>("location")
            {
                out.push((closed, loc));
            }
        }
        out
    }

    /// Ends the stream cleanly: EOS, so the muxer finishes the file it is writing, waited for up to `limit`; then NULL.
    /// True if the end was reached in time (else the file is cut where it was, which MPEG-TS survives).
    pub fn finish(&self, limit: Duration) -> bool {
        self.pipeline.send_event(gst::event::Eos::new());
        let ns = gst::ClockTime::from_nseconds(limit.as_nanos() as u64);
        let ok = self.pipeline.bus().and_then(|b| b.timed_pop_filtered(ns, &[gst::MessageType::Eos, gst::MessageType::Error])).is_some_and(|m| matches!(m.view(), gst::MessageView::Eos(_)));
        let _ = self.pipeline.set_state(gst::State::Null);
        ok
    }

    /// Waits up to `limit` for the first frame (tests and the Devices preview's timing).
    pub fn first_frame(&self, limit: Duration) -> Option<Duration> {
        let t = Instant::now();
        self.sink.try_pull_sample(gst::ClockTime::from_nseconds(limit.as_nanos() as u64)).map(|_| t.elapsed())
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Settings, TEST, pipeline};

    /// The simulator's open time, cold and warm, measured: the numbers the design notes quote for the test pattern (a real
    /// camera adds its own stream start, a hardware check).
    #[test]
    fn test_pattern_opens_and_gives_frames() {
        let mut s = Settings { device: TEST.into(), ..Default::default() };
        let desc = pipeline(&s).unwrap();
        let t = Instant::now();
        let cam = Camera::make(&desc).unwrap();
        cam.play().unwrap();
        let first = cam.first_frame(Duration::from_secs(5)).expect("a frame from the test pattern");
        let cold = t.elapsed();
        std::thread::sleep(Duration::from_millis(100));
        let f = cam.latest().expect("frames keep coming");
        assert_eq!((f.w, f.h), (640, 480));
        // Warm: READY, then reverse starts it again.
        cam.stop(true);
        let t = Instant::now();
        cam.play().unwrap();
        cam.first_frame(Duration::from_secs(5)).expect("a frame after a warm start");
        let warm = t.elapsed();
        eprintln!("camera (test pattern): cold open to first frame {cold:?} ({first:?} waiting), warm {warm:?}");
        assert!(cold < Duration::from_millis(1500) && warm < Duration::from_millis(1000), "cold {cold:?}, warm {warm:?}");
        assert!(cam.error().is_none());
        drop(cam);
        // Mirrored and flipped: the same frames.
        (s.mirror, s.flip) = (true, true);
        let rx = Camera::open_async(pipeline(&s).unwrap(), true);
        let cam = rx.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
        assert!(cam.first_frame(Duration::from_secs(5)).is_some());
    }

    #[test]
    fn a_missing_device_is_an_error_not_a_hang() {
        let s = Settings { device: "/dev/video999".into(), ..Default::default() };
        let rx = Camera::open_async(pipeline(&s).unwrap(), true);
        let r = rx.recv_timeout(Duration::from_secs(10)).expect("an answer");
        assert!(r.is_err(), "no /dev/video999");
    }
}
