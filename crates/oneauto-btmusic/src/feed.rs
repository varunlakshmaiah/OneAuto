// SPDX-License-Identifier: GPL-3.0-or-later
//! The jitter buffer between the phone and the sound card. The phone sends at its own clock, in bursts; the card plays
//! at OneAuto's. The buffer starts playing once it holds `TARGET_MS`, and is read through a cubic resampler whose ratio
//! is the two nominal rates' times a small correction steered by how full it is: fuller than the target, it reads a
//! little faster, so a phone whose clock runs fast (or slow) is followed without a click (buffer steering).
//!
//! Counted for Diagnostics: underruns (it ran dry and rebuffers), overruns (more than `CAP_MS` came: the oldest went),
//! frames concealed (a lost packet played as silence) and packets lost beyond concealing. The ring is allocated once,
//! at the stream's start; neither side allocates after.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// What the buffer fills to before it plays, and keeps around: Bluetooth's bursts are tens of milliseconds.
pub const TARGET_MS: usize = 120;
/// What it holds at most: past it the oldest audio goes, back down to the target.
pub const CAP_MS: usize = 500;
/// The correction's limit, either way: 0.5 %, far past any crystal's drift, and inaudible as pitch.
const MAX_ADJ: f64 = 0.005;
/// The correction per unit of relative fill error: a 2 % fuller buffer reads 0.01 % faster.
const GAIN: f64 = 0.005;
/// The fill's smoothing, in seconds of output: Bluetooth's bursts mustn't wobble the pitch.
const SMOOTH_S: f64 = 1.0;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FeedStats {
    pub underruns: u64,
    pub overruns: u64,
    /// Frames played as silence for lost packets, and packets lost past concealing.
    pub concealed: u64,
    pub lost: u64,
    /// How full it is now, in ms, and the correction applied, in parts per million.
    pub fill_ms: u32,
    pub ppm: i32,
}

struct Jitter {
    /// Interleaved stereo S16 at `rate`; `pos` is how far past its first frame the reader is (0 to 1).
    q: VecDeque<i16>,
    rate: u32,
    target: usize,
    cap: usize,
    playing: bool,
    pos: f64,
    /// The frame before `q`'s first, for the cubic's left side.
    prev: (f32, f32),
    avg: f64,
    adj: f64,
    /// The sender stopped: what is queued plays out, and running dry after it is no underrun.
    ended: bool,
    stats: FeedStats,
}

/// The stream's buffer, shared by the receiving thread (`push`) and the audio thread (`take`).
#[derive(Clone)]
pub struct Feed(Arc<Mutex<Jitter>>);

impl std::fmt::Debug for Feed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Feed({} Hz)", self.rate())
    }
}

/// The same stream: the audio thread's messages compare feeds by identity.
impl PartialEq for Feed {
    fn eq(&self, other: &Feed) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Feed {
    /// A stream at `rate` (the transport's configuration), interleaved stereo.
    pub fn new(rate: u32) -> Feed {
        let frames = |ms: usize| rate as usize * ms / 1000;
        Feed(Arc::new(Mutex::new(Jitter {
            q: VecDeque::with_capacity(2 * frames(CAP_MS) + 1024),
            rate,
            target: frames(TARGET_MS),
            cap: frames(CAP_MS),
            playing: false,
            pos: 0.0,
            prev: (0.0, 0.0),
            avg: frames(TARGET_MS) as f64,
            adj: 0.0,
            ended: false,
            stats: FeedStats::default(),
        })))
    }

    fn lock(&self) -> MutexGuard<'_, Jitter> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn rate(&self) -> u32 {
        self.lock().rate
    }

    /// Decoded audio, interleaved stereo at the stream's rate (an odd trailing sample is dropped).
    pub fn push(&self, pcm: &[i16]) {
        let mut j = self.lock();
        j.ended = false;
        let pcm = &pcm[..pcm.len() & !1];
        let pcm = &pcm[pcm.len().saturating_sub(2 * j.cap)..]; // more than the cap at once: its newest
        if j.q.len() + pcm.len() > 2 * j.cap {
            // Over the cap: back down to the target, the oldest first.
            let keep = (2 * j.target).saturating_sub(pcm.len());
            let drop = j.q.len().saturating_sub(keep);
            j.q.drain(..drop);
            j.pos = 0.0;
            j.stats.overruns += 1;
        }
        let room = j.q.capacity() - j.q.len();
        j.q.extend(&pcm[..pcm.len().min(room)]);
    }

    /// `frames` of silence for audio a lost packet held.
    pub fn conceal(&self, frames: usize) {
        let mut j = self.lock();
        let n = frames.min(j.cap) * 2;
        let room = j.q.capacity() - j.q.len();
        j.q.extend(std::iter::repeat_n(0, n.min(room)));
        j.stats.concealed += frames as u64;
    }

    /// Packets lost past concealing.
    pub fn lost(&self, packets: u64) {
        self.lock().stats.lost += packets;
    }

    /// The sender stopped (the phone paused, or the link went): what is queued plays out.
    pub fn end(&self) {
        self.lock().ended = true;
    }

    pub fn stats(&self) -> FeedStats {
        let j = self.lock();
        let fill = (j.q.len() / 2) as f64 - j.pos;
        FeedStats { fill_ms: (fill.max(0.0) * 1000.0 / f64::from(j.rate)) as u32, ppm: (j.adj * 1e6) as i32, ..j.stats }
    }

    /// Fills `out` (interleaved stereo at `out_rate`, 16-bit scale) with the stream, silence where it has none. The
    /// audio thread's, once a period.
    pub fn take(&self, out_rate: u32, out: &mut [f32]) {
        let mut j = self.lock();
        let frames = out.len() / 2;
        // Steering, once a period, from the smoothed fill.
        let fill = (j.q.len() / 2) as f64 - j.pos;
        let k = (frames as f64 / (f64::from(out_rate) * SMOOTH_S)).min(1.0);
        j.avg += (fill - j.avg) * k;
        j.adj = if j.playing { (GAIN * (j.avg - j.target as f64) / j.target.max(1) as f64).clamp(-MAX_ADJ, MAX_ADJ) } else { 0.0 };
        let step = f64::from(j.rate) / f64::from(out_rate.max(1)) * (1.0 + j.adj);
        let (frames, rest) = out.as_chunks_mut::<2>();
        for f in frames {
            (f[0], f[1]) = j.next(step).unwrap_or((0.0, 0.0));
        }
        rest.fill(0.0);
    }
}

impl Jitter {
    fn frame(&self, i: usize) -> (f32, f32) {
        (f32::from(self.q[2 * i]), f32::from(self.q[2 * i + 1]))
    }

    /// The next output frame, `step` input frames on, or `None` (silence) while it buffers.
    fn next(&mut self, step: f64) -> Option<(f32, f32)> {
        let have = self.q.len() / 2;
        if !self.playing {
            // The target, or with the sender gone whatever is left.
            if have < 3 || have < self.target && !self.ended {
                return None;
            }
            (self.playing, self.pos, self.avg) = (true, 0.0, have as f64);
        }
        if have < 3 {
            (self.playing, self.pos, self.adj) = (false, 0.0, 0.0);
            if !self.ended {
                self.stats.underruns += 1;
            }
            return None;
        }
        // Catmull-Rom between q[0] and q[1], from prev, q[0], q[1], q[2].
        let (xm, x0, x1, x2) = (self.prev, self.frame(0), self.frame(1), self.frame(2));
        let t = self.pos as f32;
        let c = |m: f32, a: f32, b: f32, n: f32| a + 0.5 * t * (b - m + t * (2.0 * m - 5.0 * a + 4.0 * b - n + t * (3.0 * (a - b) + n - m)));
        let out = (c(xm.0, x0.0, x1.0, x2.0), c(xm.1, x0.1, x1.1, x2.1));
        self.pos += step;
        while self.pos >= 1.0 && self.q.len() >= 2 {
            self.prev = self.frame(0);
            self.q.drain(..2);
            self.pos -= 1.0;
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A sine of `hz` at `rate`, from frame `from`, `n` frames, both channels.
    fn sine(hz: f64, rate: f64, from: usize, n: usize) -> Vec<i16> {
        (from..from + n).flat_map(|i| [((i as f64 * hz / rate * std::f64::consts::TAU).sin() * 10_000.0) as i16; 2]).collect()
    }

    /// The phone's clock 300 ppm fast or slow, its packets 20 ms apart in bursts, for 60 s at the card's 48 kHz: the
    /// buffer settles near its target, with no underrun and no overrun.
    #[test]
    fn follows_a_drifting_phone_without_underrun_or_overrun() {
        for ppm in [300.0, -300.0] {
            let feed = Feed::new(44_100);
            let phone_rate = 44_100.0 * (1.0 + ppm / 1e6);
            let (mut sent, mut out) = (0usize, vec![0f32; 2 * 480]);
            for period in 0..6000 {
                // 10 ms of the card; the phone's packets come every 20 ms, two at once every 100 ms.
                let t = (period + 1) as f64 * 0.010;
                let due = (t * phone_rate) as usize;
                if period % 10 != 9 && (period % 2 == 1) {
                    feed.push(&sine(440.0, 44_100.0, sent, due - sent));
                    sent = due;
                }
                feed.take(48_000, &mut out);
            }
            let s = feed.stats();
            assert_eq!((s.underruns, s.overruns), (0, 0), "{ppm} ppm: {s:?}");
            assert!((80..=180).contains(&s.fill_ms), "{ppm} ppm: fill {s:?}");
            assert!((s.ppm as f64 - ppm).abs() < 150.0, "{ppm} ppm: the correction follows the drift: {s:?}");
        }
    }

    /// 44.1 kHz to 48 kHz keeps a tone's pitch and level: zero crossings and peak.
    #[test]
    fn resamples_a_tone_cleanly() {
        let feed = Feed::new(44_100);
        let (mut out, mut played) = (vec![0f32; 2 * 480], Vec::new());
        for i in 0..100 {
            feed.push(&sine(1000.0, 44_100.0, i * 441, 441));
            feed.take(48_000, &mut out);
            played.extend(out.chunks(2).map(|f| f[0]));
        }
        let played: Vec<f32> = played.into_iter().skip(48 * 130).take(48_000 / 2).collect();
        let crossings = played.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
        assert!((499..=501).contains(&crossings), "{crossings} rising crossings in 0.5 s");
        let peak = played.iter().fold(0f32, |m, v| m.max(v.abs()));
        assert!((9_900.0..=10_100.0).contains(&peak), "peak {peak}");
    }

    /// A lost packet's audio is silence the length the timestamps say; a stall underruns once and rebuffers.
    #[test]
    fn loss_and_underrun_are_counted() {
        let feed = Feed::new(48_000);
        feed.push(&sine(500.0, 48_000.0, 0, 48 * 130));
        feed.conceal(128);
        let mut out = vec![0f32; 2 * 48 * 200];
        feed.take(48_000, &mut out);
        let s = feed.stats();
        assert_eq!((s.underruns, s.concealed), (1, 128), "{s:?}");
        // After the sender ends, running dry is no underrun.
        feed.push(&sine(500.0, 48_000.0, 0, 48 * 130));
        feed.end();
        feed.take(48_000, &mut out);
        assert_eq!(feed.stats().underruns, 1);
    }

    /// More than the cap at once: the oldest goes, back down to the target, counted.
    #[test]
    fn an_overrun_drops_back_to_the_target() {
        let feed = Feed::new(48_000);
        for _ in 0..6 {
            feed.push(&sine(500.0, 48_000.0, 0, 48 * 100));
        }
        let s = feed.stats();
        assert_eq!(s.overruns, 1, "{s:?}");
        assert!(s.fill_ms <= 220, "{s:?}");
    }
}
