// SPDX-License-Identifier: GPL-3.0-or-later
//! Local video's pacer (R151): at each vblank, the newest decoded frame whose pts is due by the media clock (the
//! audio's, or a wall clock for a video without sound) goes on screen. Older due frames are dropped, nothing new is a
//! hold, and with no clock (nothing playing yet) it holds. Unlike Android Auto's `Pacer`, which smooths a live stream's
//! arrival jitter, the frames here wait for their time. Tier 3: made when a local video starts.

use std::collections::VecDeque;

use super::pacer::Stats;

/// Frames queued at most: about 170 ms at 24 fps. The decoder waits meanwhile (`wants`), within the hardware pool's
/// `HELD_DOWNSTREAM`.
pub const CAPACITY: usize = 4;
/// A frame is due once its pts is within this of the clock: half a 60 Hz vblank, so it lands on the nearest one.
pub const LEAD_US: u64 = 8_000;
/// R151's banner: more than 10 % of the frames dropped over this much media time.
const HEAVY_WINDOW_US: u64 = 5_000_000;

pub struct ClockPacer<F> {
    queue: VecDeque<(u64, F)>,
    /// A frame went on screen since the last reset: an empty queue is now an underrun.
    shown: bool,
    stats: Stats,
    /// The vblank before showed a repeat: the next frame shown is a late one (B-M3).
    repeating: bool,
    /// The banner's window: its start on the clock, and the frames shown and dropped in it.
    window: Option<(u64, u64, u64)>,
    heavy: bool,
}

impl<F> Default for ClockPacer<F> {
    fn default() -> Self {
        Self::new()
    }
}

impl<F> ClockPacer<F> {
    pub fn new() -> Self {
        Self { queue: VecDeque::new(), shown: false, stats: Stats::default(), repeating: false, window: None, heavy: false }
    }

    /// Room for another frame: the display thread pulls from the decoder only then.
    pub fn wants(&self) -> bool {
        self.queue.len() < CAPACITY
    }

    /// Queues a decoded frame, in pts order; a full queue drops its oldest.
    pub fn push(&mut self, pts_us: u64, f: F) {
        let at = self.queue.partition_point(|(p, _)| *p <= pts_us);
        self.queue.insert(at, (pts_us, f));
        if self.queue.len() > CAPACITY {
            self.queue.pop_front();
            self.count_drops(1);
        }
    }

    fn count_drops(&mut self, n: u64) {
        self.stats.drops += n;
        if let Some(w) = &mut self.window {
            w.2 += n;
        }
    }

    /// The frame to show at this vblank, if a new one is due by `clock_us` (None: hold the one on screen).
    /// Counts the frames shown, the late ones dropped, the vblanks a frame was due but none decoded (repeats), and
    /// the others (idle: a frame held for its time, or no clock).
    pub fn on_vblank(&mut self, clock_us: Option<u64>) -> Option<F> {
        let Some(clock) = clock_us else {
            self.stats.idle += 1;
            return None;
        };
        match &mut self.window {
            Some(w) if clock >= w.0 => {}
            w => *w = Some((clock, 0, 0)), // the first vblank, or the clock went back
        }
        let due = self.queue.partition_point(|(p, _)| *p <= clock.saturating_add(LEAD_US));
        let shown = match due {
            0 => {
                if self.queue.is_empty() && self.shown {
                    (self.stats.repeats, self.repeating) = (self.stats.repeats + 1, true);
                } else {
                    self.stats.idle += 1;
                }
                None
            }
            n => {
                self.queue.drain(..n - 1);
                self.count_drops(n as u64 - 1);
                self.stats.shown += 1;
                self.stats.late += u64::from(std::mem::take(&mut self.repeating));
                self.shown = true;
                if let Some(w) = &mut self.window {
                    w.1 += 1;
                }
                self.queue.pop_front().map(|(_, f)| f)
            }
        };
        if let Some((start, shown, drops)) = self.window
            && clock.saturating_sub(start) >= HEAVY_WINDOW_US
        {
            self.heavy |= drops * 10 > shown + drops;
            self.window = Some((clock, 0, 0));
        }
        shown
    }

    pub fn take_stats(&mut self) -> Stats {
        std::mem::take(&mut self.stats)
    }

    /// After a seek or a new segment: the queued frames are from before it. The banner, once raised, stays for the file.
    pub fn reset(&mut self) {
        self.queue.clear();
        (self.shown, self.window, self.repeating) = (false, None, false);
    }

    /// R151: more than 10 % of frames dropped over 5 s of playing; raised once, kept until the pacer is made anew.
    pub fn too_heavy(&self) -> bool {
        self.heavy
    }
}
