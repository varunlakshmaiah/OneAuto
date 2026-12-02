// SPDX-License-Identifier: GPL-3.0-or-later
//! Picks which decoded frame goes on screen at each vblank: a FIFO jitter buffer with depth
//! control. Frames play in order, one per vblank (held longer for slower content, re-checked at
//! every vblank so a late frame does not cut the hold short); the buffer starts at `START_DEPTH`
//! frames, or with fewer once the oldest has waited `START_DEPTH` vblanks (a phone sends a lone
//! frame on a screen change), re-buffers after an underrun, trims overruns and sheds latency that
//! drift added.
//!
//! A vblank with nothing new to show once a hold is over is a repeat only if the stream is late:
//! the next frame's pts says it was due by then. A phone sends nothing while its screen does not
//! change, so until that frame comes the vblank is pending, and then counted as a repeat or idle.
//! A frame that came on time and waits out the prebuffer is not late either: that wait is idle.
//! B-M3: such a frame, on time after a hold that ran out, or more than a hold after the last one (a
//! sparse, idle-screen stream), shows at the next vblank instead of waiting out the prebuffer; only a
//! late frame of a dense stream re-buffers, which keeps 60 fps smooth. `Stats::late` counts frames,
//! `repeats` the vblanks they cost.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

pub const START_DEPTH: usize = 2;
pub const CAPACITY: usize = 6;
pub const MAX_DEPTH: usize = 5;
/// A pts gap bigger than this means a new timeline.
pub const RESYNC_AFTER: Duration = Duration::from_millis(500);
/// Vblanks over which the minimum queue depth is tracked for latency catch-up.
const CATCH_UP_WINDOW: u32 = 120;
/// Longest a frame is held on screen, in vblanks.
const MAX_HOLD: u64 = 4;

#[derive(Debug, Default, PartialEq)]
pub struct Stats {
    pub shown: u64,
    pub repeats: u64,
    pub drops: u64,
    /// Vblanks with nothing new to show because the phone sent nothing new: not repeats.
    pub idle: u64,
    /// Frames that came after the vblank their pts made them due, so the one before stayed up longer (B-M3): frames,
    /// where `repeats` counts the vblanks they cost.
    pub late: u64,
}

pub struct Pacer<F> {
    refresh_us: u64,
    queue: VecDeque<(u64, F)>,
    last_pts: Option<u64>,
    playing: bool,
    /// pts of the frame on screen, if it is part of the current run.
    shown_pts: Option<u64>,
    /// Vblanks the frame on screen has been up, and how many it should get at least.
    since: u64,
    last_gap: u64,
    /// pts of the last frame shown since reset, and the vblanks since it was shown.
    last_shown: Option<u64>,
    after_show: u64,
    /// Vblanks just before this one with nothing new to show, not yet counted as repeats or idle.
    pending: u64,
    /// Vblanks the oldest queued frame has waited while buffering.
    waited: u64,
    /// pts of the last frame counted late, so a frame is counted once however long it waits.
    late_pts: Option<u64>,
    /// Minimum queue depth in the current catch-up window, and how many vblanks it has seen.
    min_depth: usize,
    window: u32,
    trim: bool,
    stats: Stats,
}

impl<F> Pacer<F> {
    pub fn new(refresh: Duration) -> Self {
        Self {
            refresh_us: (refresh.as_micros() as u64).max(1),
            queue: VecDeque::new(),
            last_pts: None,
            playing: false,
            shown_pts: None,
            since: 0,
            last_gap: 1,
            last_shown: None,
            after_show: 0,
            pending: 0,
            waited: 0,
            late_pts: None,
            min_depth: usize::MAX,
            window: 0,
            trim: false,
            stats: Stats::default(),
        }
    }

    pub fn push(&mut self, pts_us: u64, frame: F, _now: Instant) {
        if self.last_pts == Some(pts_us) {
            self.stats.drops += 1; // a duplicate, not a new timeline
            return;
        }
        let resync = self.last_pts.is_some_and(|last| {
            pts_us < last || pts_us.checked_sub(last).is_none_or(|gap| gap > RESYNC_AFTER.as_micros() as u64)
        });
        if resync {
            self.stats.drops += self.queue.len() as u64;
            self.queue.clear();
            self.stop();
        }
        self.last_pts = Some(pts_us);
        if self.queue.len() == CAPACITY {
            self.queue.pop_front();
            self.stats.drops += 1;
        }
        self.queue.push_back((pts_us, frame));
        self.classify();
    }

    /// Nothing new to show at this vblank, though a hold is over and something was shown.
    fn stall(&mut self) {
        self.pending += 1;
        self.classify();
    }

    /// The vblank, counted from the last frame shown, that a frame `gap` µs of pts after it is due by: the first at or
    /// after its pts, less a quarter vblank for the pts' own rounding (B-M3: rounding to the nearest made a frame of an
    /// 11 fps stream, 5.4 vblanks after the last, late whenever it came after the fifth).
    fn due(&self, gap: u64) -> u64 {
        (gap.saturating_add(self.refresh_us * 3 / 4) / self.refresh_us).max(1)
    }

    /// The vblanks since the last frame shown up to the queued frame's arrival, not counting the wait after it.
    fn arrived(&self) -> u64 {
        self.after_show.saturating_sub(self.waited)
    }

    /// Counts the pending vblanks once the next frame is known: those at or after the vblank its
    /// pts makes it due (counted from the last frame shown) are repeats, the rest idle. Vblanks it
    /// waits through in the buffer are repeats only if it came after that vblank.
    fn classify(&mut self) {
        let (Some(&(next, _)), Some(last)) = (self.queue.front(), self.last_shown) else { return };
        let due = next.checked_sub(last).map_or(u64::MAX, |gap| self.due(gap));
        let late = self.arrived().saturating_add(1).saturating_sub(due).min(self.pending);
        self.stats.repeats += late;
        self.stats.idle += self.pending - late;
        self.pending = 0;
        if late > 0 && self.late_pts.replace(next) != Some(next) {
            self.stats.late += 1;
        }
    }

    /// The queued frame plays at once: it came by the vblank its pts made it due (the stream was idle, not late), or
    /// more than a hold after the last one (a sparse stream, which a buffer would only delay). A pts that went back is
    /// a new stream, which buffers afresh.
    fn at_once(&self) -> bool {
        let (Some(&(next, _)), Some(last)) = (self.queue.front(), self.last_shown) else { return false };
        next.checked_sub(last).is_some_and(|gap| self.arrived() < self.due(gap) || self.due(gap) > MAX_HOLD)
    }

    /// Back to buffering: forget the run and the catch-up window.
    fn stop(&mut self) {
        self.playing = false;
        self.shown_pts = None;
        self.waited = 0;
        self.min_depth = usize::MAX;
        self.window = 0;
        self.trim = false;
    }

    pub fn on_vblank(&mut self, _at: Instant) -> Option<F> {
        let r = self.refresh_us;
        let vblanks = |gap: u64| ((gap + r / 2) / r).clamp(1, MAX_HOLD);
        self.after_show = self.after_show.saturating_add(1);
        if !self.playing {
            self.waited += u64::from(!self.queue.is_empty());
            if self.queue.len() < START_DEPTH && self.waited < START_DEPTH as u64 && !self.at_once() {
                if self.last_shown.is_some() {
                    self.stall();
                }
                return None;
            }
            self.playing = true;
        } else {
            self.since += 1;
            self.min_depth = self.min_depth.min(self.queue.len());
            self.window += 1;
            if self.window == CATCH_UP_WINDOW {
                self.trim = self.min_depth > START_DEPTH;
                self.min_depth = usize::MAX;
                self.window = 0;
            }
            let wanted = match (self.queue.front(), self.shown_pts) {
                (Some(&(next, _)), Some(shown)) => vblanks(next - shown),
                (Some(_), None) => 1,
                (None, _) => self.last_gap,
            };
            if self.since < wanted {
                return None;
            }
            if self.queue.is_empty() {
                self.stall(); // playing implies something was shown
                self.stop();
                return None;
            }
        }
        if std::mem::take(&mut self.trim) && self.queue.len() > START_DEPTH {
            self.queue.pop_front();
            self.stats.drops += 1;
        }
        while self.queue.len() > MAX_DEPTH {
            self.queue.pop_front();
            self.stats.drops += 1;
        }
        let (pts, frame) = self.queue.pop_front()?;
        let behind = self.shown_pts.map_or(1, |shown| vblanks(pts - shown));
        self.last_gap = self.queue.front().map_or(behind, |&(next, _)| vblanks(next - pts)).max(behind);
        self.shown_pts = Some(pts);
        self.since = 0;
        self.stats.shown += 1;
        (self.last_shown, self.after_show) = (Some(pts), 0);
        Some(frame)
    }

    /// Frames queued right now.
    pub fn depth(&self) -> usize {
        self.queue.len()
    }

    pub fn take_stats(&mut self) -> Stats {
        std::mem::take(&mut self.stats)
    }

    pub fn reset(&mut self) {
        self.queue.clear();
        self.last_pts = None;
        self.stop();
        // The stream ended: no next frame will say whether the pending vblanks were late.
        self.stats.idle += std::mem::take(&mut self.pending);
        self.last_shown = None;
    }
}
