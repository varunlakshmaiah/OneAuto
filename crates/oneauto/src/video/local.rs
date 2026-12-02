// SPDX-License-Identifier: GPL-3.0-or-later
//! Local video, from the media thread to the display thread (R151, R154): a playing file's frames and its clock. The
//! media thread opens the pipeline and sends `LocalVideo::Start` with its `Feed`; the display thread pulls the frames
//! itself at its vblanks, so a frame crosses no other thread. Tier 3: nothing here exists until a video is played.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use crate::audio::MediaClock;
use crate::media::pipeline::MediaFrame;
use crate::media::subs::{Cue, Cues};

/// Where the display thread takes a local video's decoded frames and embedded cues from, never blocking.
pub trait LocalFrames: Send {
    fn frame(&mut self) -> Option<MediaFrame>;
    fn cue(&mut self) -> Option<Cue>;
}

/// A playing local video, for the display thread.
pub struct Feed {
    pub frames: Box<dyn LocalFrames>,
    pub clock: VideoClock,
    /// An external subtitle file's cues (R155); embedded cues are added as `frames` delivers them.
    pub cues: Cues,
}

pub enum LocalVideo {
    /// A video was opened (or reopened at a position: a track switch): the Video screen shows it.
    Start(Feed),
    Paused(bool),
    /// After a seek: the frames queued are from before it (R151's pacer reset).
    Flush,
    /// Other subtitles chosen: these cues, none for off.
    Cues(Cues),
    /// The video was closed: its end, or the next item is music.
    Stop,
}

/// The media thread's end: `send` never blocks, and the display thread takes what came at its next pass.
#[derive(Clone, Default)]
pub struct LocalVideoLink(Arc<Mutex<Vec<LocalVideo>>>);

impl LocalVideoLink {
    pub fn send(&self, m: LocalVideo) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).push(m);
    }

    pub fn take(&self) -> Vec<LocalVideo> {
        std::mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

/// R151's master clock for a video: the audio's, or, for a file without sound, a monotonic one from play.
#[derive(Clone)]
pub enum VideoClock {
    Audio(MediaClock),
    Wall(WallClock),
}

impl VideoClock {
    /// µs on the file's timeline; None: not playing yet.
    pub fn get(&self) -> Option<u64> {
        match self {
            VideoClock::Audio(c) => c.get(),
            VideoClock::Wall(c) => c.get(Instant::now()),
        }
    }
}

/// A video-only file's clock: runs from `play`, frozen by `pause`, moved by `seek`. The media thread drives it.
#[derive(Clone, Default)]
pub struct WallClock(Arc<Mutex<Wall>>);

#[derive(Default)]
struct Wall {
    /// The position when it last started or stopped, and since when it runs.
    base_us: u64,
    running: Option<Instant>,
    started: bool,
}

impl WallClock {
    fn with<T>(&self, f: impl FnOnce(&mut Wall) -> T) -> T {
        f(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }

    pub fn play(&self, now: Instant) {
        self.with(|w| {
            w.started = true;
            w.running.get_or_insert(now);
        });
    }

    pub fn pause(&self, now: Instant) {
        self.with(|w| {
            if let Some(t) = w.running.take() {
                w.base_us = w.base_us.saturating_add(now.saturating_duration_since(t).as_micros() as u64);
            }
        });
    }

    /// The position becomes `us`; running or not as before.
    pub fn seek(&self, us: u64, now: Instant) {
        self.with(|w| {
            w.base_us = us;
            if w.running.is_some() {
                w.running = Some(now);
            }
        });
    }

    pub fn get(&self, now: Instant) -> Option<u64> {
        self.with(|w| {
            let run = w.running.map_or(0, |t| now.saturating_duration_since(t).as_micros() as u64);
            w.started.then(|| w.base_us.saturating_add(run))
        })
    }
}
