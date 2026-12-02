// SPDX-License-Identifier: GPL-3.0-or-later
//! Mixer: per-stream jitter buffers summed into interleaved stereo at 48 kHz, as i32 at full 32-bit scale
//! (R97): a 16-bit sample `s` is `s << 16`, so volume and ducking lose nothing to 16-bit truncation.
//! Media is S16LE stereo 48 kHz; Speech, System and a Bluetooth call are S16LE mono 16 kHz (upsampled x3). Local
//! music (M6) is i32 stereo at the mixer's own rate, 48 kHz or the file's (R150); the phone's streams exist only at 48 kHz.

use super::Stream;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

const RATE: usize = 48_000;
const START_MS: usize = 40;
const CAP_MS: usize = 250;
const DUCK_GAIN: f32 = 0.3;
const DUCK_DOWN_MS: f32 = 100.0;
const DUCK_UP_MS: f32 = 1000.0;
/// LIVI's focus rule (docs/protocol/input-audio-and-focus.md 3.4).
const FOCUS_GAIN: f32 = 0.2;
const FOCUS_DOWN_MS: f32 = 500.0;
const FOCUS_UP_MS: f32 = 1500.0;
/// RB8: media's level while a call plays, whatever the duck rule; down over DUCK_DOWN_MS.
const CALL_GAIN: f32 = 0.0;
/// The output gain goes from full to silence, or back, in this long (R39): no click.
const VOLUME_RAMP_MS: f32 = 20.0;

/// What ducks the media (docs/protocol/input-audio-and-focus.md 3.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Duck {
    /// Spec 7.7, the default: media at 30% while guidance or system audio plays.
    Streams,
    /// LIVI's rule, the fallback (`ONEAUTO_DUCK=focus`): media at 20% from a focus request of type 3
    /// until any other request.
    Focus,
}

impl Duck {
    /// From `ONEAUTO_DUCK`'s value: "focus", or anything else (or nothing) for the default.
    pub fn from_env(value: Option<&str>) -> Duck {
        if value == Some("focus") { Duck::Focus } else { Duck::Streams }
    }
}

/// Underruns since the process started, every mixer's: the display thread's session line reads it.
pub static UNDERRUNS: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MixStats {
    pub underruns: u64,
    pub dropped_samples: u64,
}

struct Buf {
    q: VecDeque<i16>,
    stereo: bool,
    start: usize,
    cap: usize,
    playing: bool,
    active: bool,
    phase: usize,
    carry: Vec<u8>,
}

impl Buf {
    fn new(stereo: bool) -> Buf {
        let per_ms = if stereo { RATE * 2 / 1000 } else { 16 };
        let cap = per_ms * CAP_MS;
        Buf {
            q: VecDeque::with_capacity(cap + per_ms * 40),
            stereo,
            start: per_ms * START_MS,
            cap,
            playing: false,
            active: false,
            phase: 0,
            carry: Vec::with_capacity(4),
        }
    }

    fn push(&mut self, pcm: &[u8], dropped: &mut u64) {
        let frame = if self.stereo { 4 } else { 2 };
        let mut data = pcm;
        let mut joined = Vec::new();
        if !self.carry.is_empty() {
            joined.extend_from_slice(&self.carry);
            joined.extend_from_slice(pcm);
            data = &joined;
            self.carry.clear();
        }
        let whole = data.len() / frame * frame;
        self.carry.extend_from_slice(&data[whole..]);
        self.q.extend(data[..whole].as_chunks::<2>().0.iter().map(|&b| i16::from_le_bytes(b)));
        if self.q.len() > self.cap {
            let n = self.q.len() - self.cap; // cap is even, so stereo stays aligned
            self.q.drain(..n);
            *dropped += n as u64;
            self.phase = 0;
        }
    }

    /// Next output frame at `rate`, or None (silence) when not playing or underrun. Mono is 16 kHz, interpolated to
    /// `rate` (x3 at 48 kHz; a Bluetooth call also plays at local music's rate, w1-calls).
    fn next(&mut self, rate: u32, underruns: &mut u64) -> Option<(i32, i32)> {
        if !self.playing {
            if self.q.len() < self.start {
                return None;
            }
            self.playing = true;
        }
        if self.stereo {
            let (Some(&l), Some(&r)) = (self.q.front(), self.q.get(1)) else {
                return self.underrun(underruns);
            };
            self.q.drain(..2);
            return Some((l as i32, r as i32));
        }
        let Some(&cur) = self.q.front() else {
            return self.underrun(underruns);
        };
        let next = self.q.get(1).copied().unwrap_or(cur); // holds the last sample at the edge
        let (c, n) = (i64::from(cur), i64::from(next));
        let v = (c + (n - c) * self.phase as i64 / i64::from(rate)) as i32;
        self.phase += 16_000;
        if self.phase >= rate as usize {
            self.phase -= rate as usize;
            self.q.pop_front();
        }
        Some((v, v))
    }

    /// Ran dry. Counted only between start and stop: every stream ends this way after its stop.
    fn underrun(&mut self, underruns: &mut u64) -> Option<(i32, i32)> {
        self.playing = false;
        self.phase = 0;
        *underruns += u64::from(self.active);
        UNDERRUNS.fetch_add(u64::from(self.active), Relaxed);
        None
    }
}

/// Local music: interleaved stereo at the mixer's rate, and where it is in its file (R151).
#[derive(Default)]
struct Local {
    q: VecDeque<i32>,
    /// The pts of the first sample pushed since the last flush, and the frames played (or dropped) since.
    pts: Option<(u64, u64)>,
    paused: bool,
    /// `end_local`: once the queue runs dry, the pts is gone.
    ending: bool,
}

pub struct Mixer {
    /// Frames per second: 48 kHz, or local music's rate while no session is up (R150).
    rate: u32,
    local: Local,
    /// R149: the phone's media stream is dropped while local music owns the output.
    media_muted: bool,
    media: Buf,
    speech: Buf,
    system: Buf,
    call: Buf,
    gain: f32,
    /// The output gain on the mix (R39), and where it ramps to.
    volume: f32,
    volume_target: f32,
    stats: MixStats,
    duck: Duck,
    /// The last focus request was of type 3 (`Duck::Focus` only).
    focus_ducked: bool,
    /// The call's samples of the last `fill`, at the volume, while it is kept apart (`set_call_apart`).
    call_apart: bool,
    call_out: Vec<i32>,
    /// O-3: Bluetooth music's feed (music like the phone's media: ducked and silenced the same), and a period of it.
    bt: Option<oneauto_btmusic::Feed>,
    bt_buf: Vec<f32>,
}

impl Default for Mixer {
    fn default() -> Self {
        Self::new()
    }
}

impl Mixer {
    pub fn new() -> Self {
        Self::with_duck(Duck::Streams)
    }

    pub fn with_duck(duck: Duck) -> Self {
        Self::with_rate(duck, RATE as u32)
    }

    pub fn with_rate(duck: Duck, rate: u32) -> Self {
        Mixer {
            rate,
            local: Local::default(),
            media_muted: false,
            media: Buf::new(true),
            speech: Buf::new(false),
            system: Buf::new(false),
            call: Buf::new(false),
            gain: 1.0,
            volume: 1.0,
            volume_target: 1.0,
            stats: MixStats::default(),
            duck,
            focus_ducked: false,
            call_apart: false,
            call_out: Vec::new(),
            bt: None,
            bt_buf: Vec::new(),
        }
    }

    /// The output gain for a volume of `percent` (at most 100), reached over `VOLUME_RAMP_MS` at most.
    /// The gain is its square (R54): steps of 5 then sound about even, not loud near 0 and flat near 100.
    pub fn set_volume(&mut self, percent: u32) {
        self.volume_target = (percent.min(100) as f32 / 100.0).powi(2);
    }

    /// A new mixer for the next session: no audio and no counts, the same duck rule, and the volume
    /// already at its target.
    pub fn renew(&self) -> Mixer {
        Mixer { volume: self.volume_target, volume_target: self.volume_target, ..Mixer::with_duck(self.duck) }
    }

    /// A session's end while local music plays on: the phone's streams and counts go, local stays (R150).
    pub fn reset_phone(&mut self) {
        let next = Mixer::with_rate(self.duck, self.rate);
        (self.media, self.speech, self.system, self.stats, self.focus_ducked) = (next.media, next.speech, next.system, next.stats, false);
    }

    pub fn rate(&self) -> u32 {
        self.rate
    }

    /// O-3: Bluetooth music plays from `feed` from now, or not at all.
    pub fn set_bt(&mut self, feed: Option<oneauto_btmusic::Feed>) {
        self.bt = feed;
    }

    /// O-3: a Bluetooth music stream is on.
    pub fn bt_active(&self) -> bool {
        self.bt.is_some()
    }

    /// A Bluetooth call's stream is started or still has samples to play (bug audit L3).
    pub fn call_active(&self) -> bool {
        self.call.active || self.call.playing
    }

    /// The device now runs at `rate`: local's queue (at the old rate) is dropped; pause and mute stay.
    pub fn set_rate(&mut self, rate: u32) {
        self.rate = rate;
        self.flush_local();
    }

    /// Buffers local music, interleaved stereo at the mixer's rate; `pts_us` is its first sample's when local
    /// had nothing queued, else it follows on. At most 1 s waits: past it the oldest is dropped.
    pub fn push_local(&mut self, pts_us: u64, samples: &[i32]) {
        let l = &mut self.local;
        l.pts.get_or_insert((pts_us, 0));
        l.ending = false;
        l.q.extend(&samples[..samples.len() & !1]);
        let over = l.q.len().saturating_sub(self.rate as usize * 2);
        if over > 0 {
            l.q.drain(..over);
            self.stats.dropped_samples += over as u64;
            if let Some((_, frames)) = &mut l.pts {
                *frames += over as u64 / 2;
            }
        }
    }

    /// Drops what local has queued (a seek or a stop): no pts until the next push.
    pub fn flush_local(&mut self) {
        let paused = self.local.paused;
        self.local = Local { paused, ..Local::default() };
    }

    /// Paused, local plays silence and its pts stands still.
    pub fn pause_local(&mut self, paused: bool) {
        self.local.paused = paused;
    }

    pub fn local_paused(&self) -> bool {
        self.local.paused
    }

    /// What is queued plays out; then there is no pts.
    pub fn end_local(&mut self) {
        self.local.ending = true;
        if self.local.q.is_empty() {
            self.local.pts = None;
        }
    }

    /// Nothing of local's is waiting to be mixed.
    pub fn local_empty(&self) -> bool {
        self.local.q.is_empty()
    }

    /// Local music has a pts: pushed since its last flush and not ended.
    pub fn local_active(&self) -> bool {
        self.local.pts.is_some()
    }

    /// The pts of the next local sample to be mixed (R151).
    pub fn local_pts_next(&self) -> Option<u64> {
        self.local.pts.map(|(base, frames)| base + frames * 1_000_000 / u64::from(self.rate))
    }

    pub fn mute_phone_media(&mut self, muted: bool) {
        self.media_muted = muted;
    }

    /// The next local frame, or None (silence) when paused or dry.
    fn local_next(&mut self) -> Option<(i32, i32)> {
        let l = &mut self.local;
        if l.paused {
            return None;
        }
        let (Some(&a), Some(&b)) = (l.q.front(), l.q.get(1)) else {
            if l.ending {
                (l.pts, l.ending) = (None, false);
            }
            return None;
        };
        l.q.drain(..2);
        if let Some((_, frames)) = &mut l.pts {
            *frames += 1;
        }
        Some((a, b))
    }

    /// An audio focus request of `request` type: under `Duck::Focus`, type 3 ducks and any other lifts.
    pub fn focus(&mut self, request: i32) {
        self.focus_ducked = request == 3;
    }

    fn buf(&mut self, s: Stream) -> &mut Buf {
        match s {
            Stream::Media => &mut self.media,
            Stream::Speech => &mut self.speech,
            Stream::System => &mut self.system,
            Stream::Call => &mut self.call,
        }
    }

    /// Buffers PCM whether or not the stream was started; a split frame is carried over.
    pub fn push(&mut self, s: Stream, pcm: &[u8]) {
        let mut dropped = 0;
        self.buf(s).push(pcm, &mut dropped);
        self.stats.dropped_samples += dropped;
    }

    /// Marks the stream active for ducking; buffered audio keeps playing out after `stop`.
    pub fn start(&mut self, s: Stream) {
        self.buf(s).active = true;
    }

    pub fn stop(&mut self, s: Stream) {
        let b = self.buf(s);
        b.active = false;
        // Play out even a buffer below the start threshold; it then underruns back to rebuffering.
        b.playing |= !b.q.is_empty();
    }

    pub fn stats(&self) -> MixStats {
        self.stats
    }

    /// The DSP stage is media's (w1-dsp): while it runs, `fill` leaves the call out of its mix and keeps the call's
    /// samples for `add_call`, which the audio thread calls after the stage, so no call goes through it.
    pub fn set_call_apart(&mut self, on: bool) {
        self.call_apart = on;
    }

    /// The call's samples the last `fill` kept apart, added into `out`; nothing unless the call is kept apart.
    pub fn add_call(&mut self, out: &mut [i32]) {
        out.iter_mut().zip(self.call_out.drain(..)).for_each(|(o, c)| *o = o.saturating_add(c));
    }

    /// `out` is interleaved stereo, `s << 16` for a 16-bit sample `s`; a trailing odd element is zeroed.
    pub fn fill(&mut self, out: &mut [i32]) {
        self.call_out.clear();
        let call = self.call.active || self.call.playing;
        let (ducked, level, down_ms, up_ms) = match self.duck {
            _ if call => (true, CALL_GAIN, DUCK_DOWN_MS, DUCK_UP_MS),
            Duck::Streams => ([&self.speech, &self.system].iter().any(|b| b.active || b.playing), DUCK_GAIN, DUCK_DOWN_MS, DUCK_UP_MS),
            Duck::Focus => (self.focus_ducked, FOCUS_GAIN, FOCUS_DOWN_MS, FOCUS_UP_MS),
        };
        let target = if ducked { level } else { 1.0 };
        let rate = self.rate as f32;
        let down = (1.0 - level) / (down_ms * rate / 1000.0);
        let up = (1.0 - level) / (up_ms * rate / 1000.0);
        let (volume, ramp) = (self.volume_target, 1.0 / (VOLUME_RAMP_MS * rate / 1000.0));
        if let Some(feed) = &self.bt {
            // Once a period, under one lock; the buffer grows only at the first.
            self.bt_buf.resize(out.len() & !1, 0.0);
            feed.take(self.rate, &mut self.bt_buf);
        }
        let (pairs, rest) = out.as_chunks_mut::<2>();
        for (i, f) in pairs.iter_mut().enumerate() {
            self.gain = if self.gain > target {
                (self.gain - down).max(target)
            } else {
                (self.gain + up).min(target)
            };
            // f32 at 16-bit scale: exact for the sum of 16-bit samples, and 24 bits of precision after a gain.
            let (mut l, mut r) = (0f32, 0f32);
            // Muted, the phone's media is still taken from its buffer, so it neither backs up nor plays late.
            if let Some((a, b)) = self.media.next(self.rate, &mut self.stats.underruns).filter(|_| !self.media_muted) {
                l += a as f32 * self.gain;
                r += b as f32 * self.gain;
            }
            if self.bt.is_some() {
                l += self.bt_buf[2 * i] * self.gain;
                r += self.bt_buf[2 * i + 1] * self.gain;
            }
            for b in [&mut self.speech, &mut self.system] {
                if let Some((a, c)) = b.next(self.rate, &mut self.stats.underruns) {
                    l += a as f32;
                    r += c as f32;
                }
            }
            let (cl, cr) = self.call.next(self.rate, &mut self.stats.underruns).map_or((0.0, 0.0), |(a, c)| (a as f32, c as f32));
            if !self.call_apart {
                (l, r) = (l + cl, r + cr);
            }
            self.volume = if self.volume > volume { (self.volume - ramp).max(volume) } else { (self.volume + ramp).min(volume) };
            // `as` saturates: a sum past full scale clips at i32's ends.
            match self.local_next() {
                None => {
                    f[0] = (l * self.volume * 65536.0).round() as i32;
                    f[1] = (r * self.volume * 65536.0).round() as i32;
                }
                // f64 at 32-bit scale: local's 24 or 32 bits reach the device exactly at 100% (R97), ducked like media.
                Some((a, b)) => {
                    let (g, v) = (f64::from(self.gain), f64::from(self.volume));
                    f[0] = ((f64::from(l) * 65536.0 + f64::from(a) * g) * v).round() as i32;
                    f[1] = ((f64::from(r) * 65536.0 + f64::from(b) * g) * v).round() as i32;
                }
            }
            if self.call_apart {
                self.call_out.extend([(cl * self.volume * 65536.0).round() as i32, (cr * self.volume * 65536.0).round() as i32]);
            }
        }
        rest.fill(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// O-3: Bluetooth music plays through the mixer at its rate, resampled, and ducks under guidance as media does.
    #[test]
    fn bluetooth_music_plays_and_ducks() {
        let mut m = Mixer::new();
        let feed = oneauto_btmusic::Feed::new(44_100);
        feed.push(&[1000i16; 44_100]); // 500 ms, the feed's most
        m.set_bt(Some(feed.clone()));
        let mut out = vec![0i16; 200 * MS48 * 2];
        fill16(&mut m, &mut out);
        assert!(out[150 * MS48 * 2..].iter().all(|&x| x == 1000), "{:?}", &out[150 * MS48 * 2..][..4]);
        m.start(Stream::Speech);
        m.push(Stream::Speech, &mono_bytes(std::iter::repeat_n(0, 16 * 50)));
        let mut out = vec![0i16; 150 * MS48 * 2];
        fill16(&mut m, &mut out);
        assert!(out.last().is_some_and(|&x| (299..=301).contains(&x)), "ducked to 30%: {:?}", out.last());
        assert!(m.bt_active());
        m.set_bt(None);
        assert!(!m.bt_active());
    }

    fn media_bytes(v: i16, frames: usize) -> Vec<u8> {
        v.to_le_bytes().repeat(frames * 2)
    }
    fn mono_bytes(samples: impl Iterator<Item = i16>) -> Vec<u8> {
        samples.flat_map(|s| s.to_le_bytes()).collect()
    }
    const MS48: usize = 48; // frames per ms

    /// `fill` at 16 bits, as an S16_LE device gets it.
    fn fill16(m: &mut Mixer, out: &mut [i16]) {
        let mut wide = vec![0i32; out.len()];
        m.fill(&mut wide);
        out.iter_mut().zip(wide).for_each(|(o, w)| *o = (w >> 16) as i16);
    }

    /// R97: one stream at 100% is the phone's samples shifted up, bit for bit: nothing between them and the DAC.
    #[test]
    fn full_volume_is_bit_exact() {
        let mut m = Mixer::new();
        let samples: Vec<i16> = (0..40 * MS48 as i32 * 2).map(|i| (i * 7919 % 65536 - 32768) as i16).collect();
        m.push(Stream::Media, &mono_bytes(samples.iter().copied()));
        let mut out = vec![0i32; samples.len()];
        m.fill(&mut out);
        assert!(out.iter().zip(&samples).all(|(&o, &s)| o == i32::from(s) << 16), "{:?} vs {:?}", &out[..4], &samples[..4]);
    }

    /// R97: a lower volume keeps the bits below 16 for a 24- or 32-bit device. 50% is a gain of 1/4: 1001 is 250.25.
    #[test]
    fn half_volume_keeps_the_low_bits() {
        let mut m = Mixer::new();
        m.set_volume(50);
        m = m.renew(); // at 50% from the start, no ramp
        m.push(Stream::Media, &media_bytes(1001, 40 * MS48));
        let mut out = vec![0i32; 2];
        m.fill(&mut out);
        assert_eq!(out, [1001 << 14; 2]);
    }

    #[test]
    fn media_passes_through_at_unity() {
        let mut m = Mixer::new();
        m.push(Stream::Media, &media_bytes(1000, 40 * MS48));
        let mut out = vec![0i16; 10 * MS48 * 2];
        fill16(&mut m, &mut out);
        assert!(out.iter().all(|&x| x == 1000));
    }

    #[test]
    fn speech_ducks_media_to_30_percent() {
        let mut m = Mixer::new();
        let mut out = vec![0i16; 10 * MS48 * 2];
        let feed = |m: &mut Mixer| m.push(Stream::Media, &media_bytes(10000, 10 * MS48));
        for _ in 0..4 {
            feed(&mut m);
        }
        m.start(Stream::Speech);
        m.push(Stream::Speech, &mono_bytes(std::iter::repeat_n(0, 640)));
        for _ in 0..10 {
            feed(&mut m);
            fill16(&mut m, &mut out);
        }
        let v = out[out.len() - 1] as f32;
        assert!((v - 3000.0).abs() <= 30.0, "{v}");
        m.stop(Stream::Speech);
        for _ in 0..100 {
            feed(&mut m);
            fill16(&mut m, &mut out);
        }
        let v = out[out.len() - 1] as f32;
        assert!((v - 10000.0).abs() <= 100.0, "{v}");
    }

    #[test]
    fn upsample_16k_mono_to_48k_stereo() {
        let mut m = Mixer::new();
        m.push(Stream::Speech, &mono_bytes((0..640).map(|i| (300 * i) as i16)));
        let mut out = [0i16; 10];
        fill16(&mut m, &mut out);
        assert_eq!(out, [0, 0, 100, 100, 200, 200, 300, 300, 400, 400]);
    }

    #[test]
    fn sum_saturates() {
        let mut m = Mixer::new();
        m.push(Stream::Media, &media_bytes(30000, 40 * MS48));
        m.push(Stream::System, &mono_bytes(std::iter::repeat_n(30000, 640)));
        let mut out = [0i16; 2];
        fill16(&mut m, &mut out); // gain is still ~1.0 on the first frame
        assert_eq!(out, [i16::MAX; 2]);
    }

    #[test]
    fn stall_gives_silence_then_rebuffers() {
        let mut m = Mixer::new();
        m.start(Stream::Media);
        m.push(Stream::Media, &media_bytes(1000, 40 * MS48));
        let mut out = vec![0i16; 60 * MS48 * 2];
        fill16(&mut m, &mut out);
        assert_eq!(m.stats().underruns, 1);
        assert_eq!(out[out.len() - 1], 0);
        m.push(Stream::Media, &media_bytes(1000, 20 * MS48));
        let mut o = [1i16; 20];
        fill16(&mut m, &mut o);
        assert!(o.iter().all(|&x| x == 0));
        m.push(Stream::Media, &media_bytes(1000, 20 * MS48));
        fill16(&mut m, &mut o);
        assert!(o.iter().all(|&x| x == 1000));
        assert_eq!(m.stats().underruns, 1);
    }

    /// The media level after `ms` more of output, media fed at 10000 all along.
    fn level_after(m: &mut Mixer, ms: usize) -> f32 {
        let mut out = vec![0i16; MS48 * 2];
        for _ in 0..ms {
            m.push(Stream::Media, &media_bytes(10000, MS48));
            fill16(m, &mut out);
        }
        out[out.len() - 1] as f32
    }

    /// `ONEAUTO_DUCK=focus`, LIVI's rule (docs/protocol/input-audio-and-focus.md 3.4): a focus request of type 3 ducks
    /// media to 20% over 500 ms; any other type brings it back over 1500 ms. Streams don't duck.
    #[test]
    fn focus_rule_ducks_on_type_3_until_another_request() {
        let mut m = Mixer::with_duck(Duck::Focus);
        m.push(Stream::Media, &media_bytes(10000, 40 * MS48));
        m.start(Stream::Speech);
        m.push(Stream::Speech, &mono_bytes(std::iter::repeat_n(0, 640)));
        assert_eq!(level_after(&mut m, 100), 10000.0, "speech alone does not duck under the focus rule");
        m.focus(3);
        let half = level_after(&mut m, 250);
        assert!((half - 6000.0).abs() <= 100.0, "half way down: {half}");
        let low = level_after(&mut m, 260);
        assert!((low - 2000.0).abs() <= 20.0, "{low}");
        m.focus(2); // gain transient: back up
        let half = level_after(&mut m, 750);
        assert!((half - 6000.0).abs() <= 100.0, "half way up: {half}");
        let full = level_after(&mut m, 760);
        assert!((full - 10000.0).abs() <= 100.0, "{full}");
        m.focus(3);
        level_after(&mut m, 510);
        m.focus(4); // a release brings it back too
        assert!((level_after(&mut m, 1510) - 10000.0).abs() <= 100.0);
    }

    /// R39: the volume is output gain, ramped over 20 ms each way, so a jump from 100 to 0 (or back)
    /// moves no sample further from the last than the ramp allows: no click. R54: the gain is the
    /// volume squared, closer to how loudness is heard: 50 is a quarter of full scale (-12 dB).
    #[test]
    fn volume_ramps_without_click() {
        let mut m = Mixer::new();
        m.push(Stream::Media, &media_bytes(30000, 200 * MS48));
        let mut out = vec![0i16; 10 * MS48 * 2];
        fill16(&mut m, &mut out);
        assert!(out.iter().all(|&x| x == 30000), "full volume first");
        let most = 30000 / (20 * MS48) as i32 + 1; // full scale to silence in 20 ms
        for (percent, end) in [(0, 0), (50, 7500), (100, 30000)] {
            let mut last = i32::from(out[out.len() - 1]);
            m.set_volume(percent);
            fill16(&mut m, &mut out);
            for &x in out.iter().step_by(2) {
                assert!((i32::from(x) - last).abs() <= most, "a step of {} to {x} at volume {percent}", i32::from(x) - last);
                last = i32::from(x);
            }
            fill16(&mut m, &mut out);
            fill16(&mut m, &mut out);
            assert!(out[2 * MS48 * 2..].iter().all(|&x| i32::from(x).abs_diff(end) <= 1), "at {percent}% after 20 ms: {:?}", &out[..4]);
        }
    }

    /// RB8: a call silences media (100 ms down), whatever the duck rule, and plays at 16 kHz like speech.
    #[test]
    fn call_silences_media_and_plays() {
        for duck in [Duck::Streams, Duck::Focus] {
            let mut m = Mixer::with_duck(duck);
            m.push(Stream::Media, &media_bytes(10000, 40 * MS48));
            m.start(Stream::Call);
            m.push(Stream::Call, &mono_bytes(std::iter::repeat_n(0, 16 * 200)));
            let level = level_after(&mut m, 50);
            assert!((level - 5000.0).abs() <= 100.0, "{duck:?}: half way down at 50 ms: {level}");
            assert_eq!(level_after(&mut m, 60), 0.0, "{duck:?}: silent within 100 ms");
            m.push(Stream::Call, &mono_bytes(std::iter::repeat_n(1234, 16 * 40)));
            assert_eq!(level_after(&mut m, 120), 1234.0, "{duck:?}: the call alone");
        }
    }

    /// The DSP stage runs between `fill` and `add_call`: with the call kept apart, `fill` leaves it out and
    /// `add_call` puts in exactly what `fill` would have mixed (w1-calls with w1-dsp).
    #[test]
    fn a_call_kept_apart_is_added_after() {
        let call = |apart: bool| {
            let mut m = Mixer::new();
            m.set_call_apart(apart);
            m.start(Stream::Call);
            m.push(Stream::Call, &mono_bytes(std::iter::repeat_n(1234, 16 * 40)));
            let mut out = vec![0i32; 2 * MS48 * 30];
            m.fill(&mut out);
            let before = out.clone();
            m.add_call(&mut out);
            (before, out)
        };
        let (together, again) = call(false);
        assert_eq!(together, again, "not kept apart: add_call adds nothing");
        assert!(together.iter().any(|&s| s != 0));
        let (without, with) = call(true);
        assert!(without.iter().all(|&s| s == 0), "kept apart: the mix fill leaves has no call in it");
        assert_eq!(with, together, "and add_call puts it back as it was");
    }

    /// w1-calls: a call during local music at 44.1 kHz plays at that rate: each 16 kHz sample lasts 44.1/16 frames, so
    /// 250 ms of call is 250 ms of output, and at 48 kHz the samples are the x3 interpolation as before.
    #[test]
    fn call_resampled_to_the_mixer_rate() {
        for (rate, frames) in [(44_100, 11_025), (48_000, 12_000), (96_000, 24_000)] {
            let mut m = Mixer::with_rate(Duck::Streams, rate);
            m.start(Stream::Call);
            m.push(Stream::Call, &mono_bytes(std::iter::repeat_n(1000, 16 * 250)));
            let mut out = vec![0i32; rate as usize]; // half a second, stereo
            m.fill(&mut out);
            let played = out.chunks(2).filter(|f| f[0] >> 16 == 1000).count();
            assert!(played.abs_diff(frames) <= 3, "{rate} Hz: {played} frames for 250 ms");
        }
        let mut m = Mixer::new();
        m.start(Stream::Call);
        m.push(Stream::Call, &mono_bytes([0, 300, 600].into_iter().chain(std::iter::repeat_n(600, 16 * 40))));
        let mut out = vec![0i32; 12];
        m.fill(&mut out);
        let got: Vec<i32> = out.chunks(2).map(|f| f[0] >> 16).collect();
        assert_eq!(got, [0, 100, 200, 300, 400, 500], "48 kHz: x3 linear, as before");
    }

    /// After the call, media comes back at the duck rule's own pace: 70 % a second under the stream rule.
    #[test]
    fn media_returns_after_the_call() {
        let mut m = Mixer::new();
        m.push(Stream::Media, &media_bytes(10000, 40 * MS48));
        m.start(Stream::Call);
        m.push(Stream::Call, &mono_bytes(std::iter::repeat_n(0, 16 * 50)));
        level_after(&mut m, 120);
        m.stop(Stream::Call);
        let half = level_after(&mut m, 500);
        assert!((half - 3500.0).abs() <= 150.0, "500 ms after the call: {half}");
        assert!((level_after(&mut m, 950) - 10000.0).abs() <= 100.0);
    }

    #[test]
    fn stream_rule_ignores_focus() {
        let mut m = Mixer::new();
        m.push(Stream::Media, &media_bytes(10000, 40 * MS48));
        m.focus(3);
        assert_eq!(level_after(&mut m, 600), 10000.0);
    }

    #[test]
    fn duck_mode_comes_from_oneauto_duck() {
        assert_eq!(Duck::from_env(Some("focus")), Duck::Focus);
        for other in [None, Some(""), Some("streams"), Some("Focus")] {
            assert_eq!(Duck::from_env(other), Duck::Streams, "{other:?}");
        }
    }

    /// A stream that plays out after its stop runs dry by design: that is not an underrun.
    #[test]
    fn stream_end_is_not_an_underrun() {
        let mut m = Mixer::new();
        m.start(Stream::Speech);
        m.push(Stream::Speech, &mono_bytes(std::iter::repeat_n(1000, 640)));
        m.stop(Stream::Speech);
        let mut out = vec![0i16; 60 * MS48 * 2];
        fill16(&mut m, &mut out);
        assert!(m.speech.q.is_empty());
        assert_eq!(m.stats().underruns, 0);
    }

    #[test]
    fn burst_beyond_cap_drops_oldest() {
        let mut m = Mixer::new();
        let pcm: Vec<u8> = (0..48000i32).flat_map(|i| [(i % 30000) as i16; 2]).flat_map(|s| s.to_le_bytes()).collect();
        m.push(Stream::Media, &pcm);
        assert!(m.media.q.len() <= 250 * MS48 * 2);
        assert!(m.stats().dropped_samples > 0);
        let mut out = [0i16; 2];
        fill16(&mut m, &mut out);
        assert_eq!(out[0], 6000); // sample 36000 = 48000 - 250 ms
    }

    #[test]
    fn odd_bytes_and_split_frames_stay_aligned() {
        let mut m = Mixer::new();
        let mut pcm = Vec::new();
        for _ in 0..(40 * MS48) {
            pcm.extend_from_slice(&100i16.to_le_bytes());
            pcm.extend_from_slice(&200i16.to_le_bytes());
        }
        m.push(Stream::Media, &pcm[..5]);
        m.push(Stream::Media, &pcm[5..]);
        let mut out = [0i16; 4];
        fill16(&mut m, &mut out);
        assert_eq!(out, [100, 200, 100, 200]);
        m.push(Stream::Speech, &[1]); // odd byte: no panic
    }

    #[test]
    fn stop_plays_out_a_short_buffer() {
        let mut m = Mixer::new();
        m.push(Stream::Speech, &mono_bytes(std::iter::repeat_n(1000, 320)));
        m.start(Stream::Speech);
        m.stop(Stream::Speech);
        let mut out = vec![0i16; 10 * MS48 * 2];
        fill16(&mut m, &mut out);
        assert!(out.iter().any(|&x| x != 0));
        let mut out = vec![0i16; 30 * MS48 * 2];
        fill16(&mut m, &mut out);
        assert!(m.speech.q.is_empty());
        assert!(out[out.len() - 100..].iter().all(|&x| x == 0));
        m.push(Stream::Speech, &mono_bytes(std::iter::repeat_n(1000, 160)));
        let mut out = vec![0i16; 10 * MS48 * 2];
        fill16(&mut m, &mut out);
        assert!(out.iter().all(|&x| x == 0));
    }
}
