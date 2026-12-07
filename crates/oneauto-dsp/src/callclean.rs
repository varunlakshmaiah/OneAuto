// SPDX-License-Identifier: GPL-3.0-or-later
//! Call clean-up for the in-car phone call: the mic's signal in, the same signal without the speakers' echo and with
//! less steady noise out. Three stages, all f32 and allocation-free after `new`:
//!
//! 1. a one-pole high-pass (about 100 Hz) against road rumble;
//! 2. an NLMS echo canceller whose reference is the far end (what the phone sends to the speakers), with a Geigel
//!    double-talk detector that freezes the adaptation while the near end talks;
//! 3. a spectral-gate noise suppressor (128-point FFT, 50 % overlap, minimum-statistics noise floor per bin).
//!
//! The canceller's filter covers `AEC_MS` of speaker-to-mic path including the playout buffer; far-end samples are
//! queued by `far` and consumed one per mic sample, so the two streams need no common clock beyond the sample rate.
//! Cost is about 2 * taps multiply-adds per sample (1024 taps at 16 kHz: roughly 33 MMAC/s). The noise suppressor adds
//! `FRAME` samples of latency. Constants are a first guess; tuning needs a real car.

use std::f32::consts::PI;

use crate::mic_eq::{BANDS, MicEq};

/// Echo path length the filter models.
pub const AEC_MS: usize = 64;
const FRAME: usize = 128;
const HOP: usize = FRAME / 2;
const BINS: usize = FRAME / 2 + 1;
/// Far-end samples waited for at most: more than this are dropped, oldest first.
const FAR_MAX: usize = 1024;
/// NLMS step size; small for stability, regularised by `EPS`.
const MU: f32 = 0.3;
const EPS: f32 = 1e3;
/// Mean far-end power (i16 units squared) below which the far end counts as silent.
const ACTIVE: f32 = 100.0;
/// Geigel: the near end talks when |mic| exceeds this share of the far end's recent peak.
const GEIGEL: f32 = 0.7;
/// Samples the adaptation stays frozen after a double-talk sample.
const HANG: u32 = 400;
/// The suppressor's gain floor (-16 dB), the noise over-estimate (a minimum reads low), and the noise floor's window:
/// `SUBS` spans of `SPAN` frames (64 samples each), about 0.6 s at 16 kHz.
const GAIN_MIN: f32 = 0.15;
const OVER: f32 = 1.8;
const SUBS: usize = 4;
const SPAN: usize = 40;

pub struct CallCleaner {
    rate: u32,
    eq: MicEq,
    eq_gains: [i8; BANDS],
    taps: usize,
    hp: f32,
    hp_x: f32,
    hp_y: f32,
    // Echo canceller: `hist` holds the far end twice over, so the last `taps` samples (newest first) are one slice.
    w: Vec<f32>,
    hist: Vec<f32>,
    pos: usize,
    energy: f32,
    peak: f32,
    count: usize,
    hang: u32,
    far: Box<[f32; FAR_MAX]>,
    far_head: usize,
    far_len: usize,
    // Noise suppressor.
    inb: [f32; FRAME],
    in_n: usize,
    acc: [f32; FRAME],
    out: [f32; HOP],
    win: [f32; FRAME],
    re: [f32; FRAME],
    im: [f32; FRAME],
    tw: [(f32, f32); FRAME / 2],
    pow: [f32; BINS],
    /// Minimum-statistics noise floor: the lowest smoothed power of each of the last `SUBS` spans of `SPAN` frames.
    subs: [[f32; BINS]; SUBS],
    span_n: usize,
    gain: [f32; BINS],
}

impl CallCleaner {
    /// For a call at `rate` Hz (8000 or 16000): sized once here, no allocation afterwards.
    pub fn new(rate: u32) -> Box<CallCleaner> {
        let taps = (AEC_MS * rate as usize / 1000).max(64);
        let mut win = [0.0; FRAME];
        for (i, w) in win.iter_mut().enumerate() {
            *w = (PI * i as f32 / FRAME as f32).sin(); // sqrt of the periodic Hann
        }
        let mut tw = [(0.0, 0.0); FRAME / 2];
        for (k, t) in tw.iter_mut().enumerate() {
            let a = -2.0 * PI * k as f32 / FRAME as f32;
            *t = (a.cos(), a.sin());
        }
        let mut c = Box::new(CallCleaner {
            rate,
            eq: MicEq::new(rate, &[0; BANDS]),
            eq_gains: [0; BANDS],
            taps,
            hp: 1.0 - 2.0 * PI * 100.0 / rate as f32,
            hp_x: 0.0,
            hp_y: 0.0,
            w: vec![0.0; taps],
            hist: vec![0.0; 2 * taps],
            pos: 0,
            energy: 0.0,
            peak: 0.0,
            count: 0,
            hang: 0,
            far: Box::new([0.0; FAR_MAX]),
            far_head: 0,
            far_len: 0,
            inb: [0.0; FRAME],
            in_n: 0,
            acc: [0.0; FRAME],
            out: [0.0; HOP],
            win,
            re: [0.0; FRAME],
            im: [0.0; FRAME],
            tw,
            pow: [0.0; BINS],
            subs: [[f32::MAX; BINS]; SUBS],
            span_n: 0,
            gain: [1.0; BINS],
        });
        c.reset();
        c
    }

    /// A new call: forgets the echo path, the noise floor and any queued far end.
    pub fn reset(&mut self) {
        self.w.fill(0.0);
        self.hist.fill(0.0);
        (self.hp_x, self.hp_y, self.energy, self.peak, self.count, self.hang) = (0.0, 0.0, 0.0, 0.0, 0, 0);
        (self.far_head, self.far_len, self.in_n) = (0, 0, 0);
        self.inb.fill(0.0);
        self.acc.fill(0.0);
        self.out.fill(0.0);
        self.pow.fill(0.0);
        self.subs = [[f32::MAX; BINS]; SUBS];
        self.span_n = 0;
        self.gain.fill(1.0);
    }

    /// The microphone's correction (`mic_eq`), applied before everything else. Nothing is rebuilt when it did not change;
    /// it survives `reset` (it belongs to the microphone, not to the call).
    pub fn set_mic_eq(&mut self, gains: &[i8; BANDS]) {
        if *gains != self.eq_gains {
            self.eq = MicEq::new(self.rate, gains);
            self.eq_gains = *gains;
        }
    }

    /// Queues what is sent to the speakers (same rate as the mic). Never blocks; the oldest is dropped past `FAR_MAX`.
    pub fn far(&mut self, pcm: &[i16]) {
        let pcm = &pcm[pcm.len().saturating_sub(FAR_MAX)..];
        let over = (self.far_len + pcm.len()).saturating_sub(FAR_MAX);
        self.far_head = (self.far_head + over) % FAR_MAX;
        self.far_len -= over;
        for &s in pcm {
            self.far[(self.far_head + self.far_len) % FAR_MAX] = s as f32;
            self.far_len += 1;
        }
    }

    /// Only the microphone's correction, in place (the call's clean-up is off but the correction is not).
    pub fn equalise(&mut self, mic: &mut [i16]) {
        if !self.eq.is_flat() {
            for m in mic {
                *m = self.eq.run(*m as f32).round().clamp(-32768.0, 32767.0) as i16;
            }
        }
    }

    /// Cleans the mic's samples in place.
    pub fn process(&mut self, mic: &mut [i16]) {
        for m in mic {
            let x = if self.eq.is_flat() { *m as f32 } else { self.eq.run(*m as f32) };
            let d = self.high_pass(x);
            let e = self.echo(d);
            *m = self.suppress(e).round().clamp(-32768.0, 32767.0) as i16;
        }
    }

    fn high_pass(&mut self, x: f32) -> f32 {
        let y = x - self.hp_x + self.hp * self.hp_y;
        (self.hp_x, self.hp_y) = (x, y);
        y
    }

    fn echo(&mut self, d: f32) -> f32 {
        let f = if self.far_len > 0 {
            let f = self.far[self.far_head];
            self.far_head = (self.far_head + 1) % FAR_MAX;
            self.far_len -= 1;
            f
        } else {
            0.0
        };
        let n = self.taps;
        self.pos = (self.pos + n - 1) % n;
        let old = std::mem::replace(&mut self.hist[self.pos], f);
        self.hist[self.pos + n] = f;
        self.energy += f * f - old * old;
        self.count += 1;
        if self.count >= 128 {
            // Recomputed, so the running sum cannot drift; and the peak the double-talk test needs.
            self.count = 0;
            let x = &self.hist[self.pos..self.pos + n];
            self.energy = x.iter().map(|v| v * v).sum();
            self.peak = x.iter().fold(0.0, |m, v| v.abs().max(m));
        }
        let x = &self.hist[self.pos..self.pos + n];
        let y: f32 = self.w.iter().zip(x).map(|(a, b)| a * b).sum();
        let e = d - y;
        if d.abs() > GEIGEL * self.peak.max(f.abs()) {
            self.hang = HANG;
        } else {
            self.hang = self.hang.saturating_sub(1);
        }
        // Adapt only with a far end playing and the near end quiet.
        if self.hang == 0 && self.energy > ACTIVE * n as f32 {
            let g = MU * e / (self.energy + EPS);
            for (w, v) in self.w.iter_mut().zip(x) {
                *w += g * v;
            }
        }
        e
    }

    fn suppress(&mut self, x: f32) -> f32 {
        let o = self.out[self.in_n];
        self.inb[HOP + self.in_n] = x;
        self.in_n += 1;
        if self.in_n == HOP {
            self.in_n = 0;
            self.frame();
        }
        o
    }

    fn frame(&mut self) {
        for i in 0..FRAME {
            self.re[i] = self.inb[i] * self.win[i];
            self.im[i] = 0.0;
        }
        self.inb.copy_within(HOP.., 0);
        self.fft();
        for k in 0..BINS {
            let p = self.re[k] * self.re[k] + self.im[k] * self.im[k];
            self.pow[k] = 0.9 * self.pow[k] + 0.1 * p;
            let pw = self.pow[k];
            self.subs[0][k] = self.subs[0][k].min(pw);
            let fl = self.subs.iter().fold(f32::MAX, |m, s| m.min(s[k]));
            let g = (1.0 - OVER * fl / pw.max(1e-3)).clamp(GAIN_MIN, 1.0);
            self.gain[k] = 0.5 * self.gain[k] + 0.5 * g;
        }
        self.span_n += 1;
        if self.span_n == SPAN {
            self.span_n = 0;
            self.subs.rotate_right(1);
            self.subs[0] = [f32::MAX; BINS];
        }
        for k in 0..FRAME {
            let g = self.gain[k.min(FRAME - k)];
            self.re[k] *= g;
            self.im[k] *= g;
        }
        // Inverse by conjugation: swap re and im, forward, and the result is in `im`.
        std::mem::swap(&mut self.re, &mut self.im);
        self.fft();
        for i in 0..FRAME {
            self.acc[i] += self.im[i] * self.win[i] / FRAME as f32;
        }
        self.out.copy_from_slice(&self.acc[..HOP]);
        self.acc.copy_within(HOP.., 0);
        self.acc[HOP..].fill(0.0);
    }

    /// In-place radix-2 FFT of `re`, `im`.
    fn fft(&mut self) {
        let n = FRAME;
        for i in 1..n - 1 {
            let j = i.reverse_bits() >> (usize::BITS - n.trailing_zeros());
            if j > i {
                self.re.swap(i, j);
                self.im.swap(i, j);
            }
        }
        let mut len = 2;
        while len <= n {
            let step = n / len;
            for s in (0..n).step_by(len) {
                for k in 0..len / 2 {
                    let (c, sn) = self.tw[k * step];
                    let (a, b) = (s + k, s + k + len / 2);
                    let (tr, ti) = (self.re[b] * c - self.im[b] * sn, self.re[b] * sn + self.im[b] * c);
                    (self.re[b], self.im[b]) = (self.re[a] - tr, self.im[a] - ti);
                    (self.re[a], self.im[a]) = (self.re[a] + tr, self.im[a] + ti);
                }
            }
            len *= 2;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    struct Rng(u32);
    impl Rng {
        fn next(&mut self) -> f32 {
            self.0 = self.0.wrapping_mul(1664525).wrapping_add(1013904223);
            (self.0 >> 8) as f32 / (1u32 << 23) as f32 - 1.0
        }
    }

    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt()
    }
    fn db(a: f32, b: f32) -> f32 {
        20.0 * (a / b).log10()
    }

    /// Far end: coloured noise with a slow envelope.
    fn far_end(n: usize, seed: u32) -> Vec<i16> {
        let (mut r, mut lp) = (Rng(seed), 0.0f32);
        (0..n)
            .map(|i| {
                lp = 0.6 * lp + r.next();
                let env = 0.6 + 0.4 * (i as f32 / 2000.0).sin();
                (lp * 5000.0 * env) as i16
            })
            .collect()
    }

    /// The echo: far end delayed with a short smear, gain 0.4.
    fn echo_of(far: &[i16], delay: usize) -> Vec<f32> {
        (0..far.len()).map(|i| if i >= delay + 3 { 0.4 * far[i - delay] as f32 + 0.15 * far[i - delay - 3] as f32 } else { 0.0 }).collect()
    }

    /// Runs `mic` through the cleaner in 160-sample periods, the far end queued alongside.
    fn run(c: &mut CallCleaner, far: &[i16], mic: &[f32]) -> Vec<f32> {
        let mut out = Vec::new();
        for (f, m) in far.chunks(160).zip(mic.chunks(160)) {
            c.far(f);
            let mut p: Vec<i16> = m.iter().map(|v| *v as i16).collect();
            c.process(&mut p);
            out.extend(p.iter().map(|v| *v as f32));
        }
        out
    }

    #[test]
    fn echo_is_cut_by_over_15_db() {
        let n = 16000 * 6;
        let (far, mut c) = (far_end(n, 1), CallCleaner::new(16000));
        let mic = echo_of(&far, 640);
        let out = run(&mut c, &far, &mic);
        let erle = db(rms(&mic[n - 16000..]), rms(&out[n - 16000..]));
        assert!(erle >= 15.0, "ERLE {erle:.1} dB");
    }

    #[test]
    fn near_end_survives_double_talk() {
        let n = 16000 * 8;
        let (far, mut c) = (far_end(n, 2), CallCleaner::new(16000));
        let echo = echo_of(&far, 640);
        // Echo alone for 4 s, then the near talker (a 700 Hz tone with a 3 Hz envelope) joins.
        let near: Vec<f32> = (0..n)
            .map(|i| if i < 16000 * 4 { 0.0 } else { 4000.0 * (2.0 * PI * 700.0 * i as f32 / 16000.0).sin() * (0.6 + 0.4 * (i as f32 * 3.0 * 2.0 * PI / 16000.0).sin()) })
            .collect();
        let mic: Vec<f32> = echo.iter().zip(&near).map(|(e, v)| e + v).collect();
        let out = run(&mut c, &far, &mic);
        let (a, b) = (16000 * 5, n - 200);
        let loss = db(rms(&near[a..b]), rms(&out[a + 128..b + 128]));
        assert!(loss <= 3.0, "near end lost {loss:.1} dB");
    }

    #[test]
    fn stationary_noise_is_reduced() {
        let (mut c, mut r) = (CallCleaner::new(16000), Rng(3));
        let mic: Vec<f32> = (0..16000 * 5).map(|_| r.next() * 1500.0).collect();
        let out = run(&mut c, &vec![0; mic.len()], &mic);
        let drop = db(rms(&mic[40000..]), rms(&out[40000..]));
        assert!(drop >= 8.0, "noise only down {drop:.1} dB");
    }

    #[test]
    fn speech_over_noise_keeps_the_speech() {
        let (mut c, mut r) = (CallCleaner::new(16000), Rng(4));
        let n = 16000 * 6;
        // Words: 500 Hz for 0.5 s, then 0.2 s of pause, over steady noise. A minimum-statistics floor needs the pauses.
        let on = |i: usize| i % 11200 < 8000;
        let tone = |i: usize| if on(i) { 5000.0 * (2.0 * PI * 500.0 * i as f32 / 16000.0).sin() } else { 0.0 };
        let mic: Vec<f32> = (0..n).map(|i| r.next() * 600.0 + tone(i)).collect();
        let out = run(&mut c, &vec![0; n], &mic);
        // The words after the first 3 s, without their edges (the output lags by 128 samples).
        let (mut want, mut got) = (vec![], vec![]);
        for i in (16000 * 3..n - 128).filter(|i| on(*i) && on(i + 600) && on(i - 600)) {
            want.push(tone(i));
            got.push(out[i + 128]);
        }
        let loss = db(rms(&want), rms(&got));
        assert!(loss <= 3.0, "speech lost {loss:.1} dB");
    }

    #[test]
    fn silence_stays_silent_and_finite() {
        for rate in [8000, 16000] {
            let mut c = CallCleaner::new(rate);
            let mut p = [0i16; 160];
            for _ in 0..500 {
                c.far(&[0; 160]);
                c.process(&mut p);
            }
            assert!(p.iter().all(|s| *s == 0));
            assert!(c.w.iter().all(|v| v.is_finite()));
        }
    }

    #[test]
    fn works_at_8_khz_and_after_a_reset() {
        let n = 8000 * 6;
        let (far, mut c) = (far_end(n, 5), CallCleaner::new(8000));
        let mic = echo_of(&far, 160);
        c.reset();
        let out = run(&mut c, &far, &mic);
        let erle = db(rms(&mic[n - 8000..]), rms(&out[n - 8000..]));
        assert!(erle >= 15.0, "ERLE {erle:.1} dB at 8 kHz");
    }

    #[test]
    fn the_mic_eq_costs_next_to_nothing_and_changes_only_when_set() {
        let (far, mut c) = (far_end(16000, 6), CallCleaner::new(16000));
        c.set_mic_eq(&[3, -3, 2, 0, 4, -2, 0]);
        let mic = echo_of(&far, 640);
        let t = Instant::now();
        let out = run(&mut c, &far, &mic);
        // Debug builds on a busy CI machine (the other tests run beside this one): only a pathological cost fails; tests/cost.rs measures it optimised.
        assert!(t.elapsed().as_secs_f32() < 4.0, "1 s of audio with the mic EQ on");
        assert!(out.iter().all(|v| v.is_finite()));
        c.set_mic_eq(&[0; BANDS]);
        assert!(c.eq.is_flat());
    }

    #[test]
    fn equalise_applies_the_correction_without_the_clean_up() {
        let mut c = CallCleaner::new(16000);
        let tone: Vec<i16> = (0..1600).map(|i| ((i as f32 * 0.2).sin() * 8000.0) as i16).collect();
        let mut flat = tone.clone();
        c.equalise(&mut flat);
        assert_eq!(flat, tone, "flat: bit-exact");
        c.set_mic_eq(&[0, 0, 0, 0, 9, 9, 9]);
        let mut eq = tone.clone();
        c.equalise(&mut eq);
        assert_ne!(eq, tone, "the correction runs on its own");
        assert!(c.far_len == 0 && c.count == 0, "none of the clean-up ran");
    }

    #[test]
    fn a_second_of_call_audio_costs_a_fraction_of_a_second() {
        let (far, mut c) = (far_end(16000, 6), CallCleaner::new(16000));
        let mic = echo_of(&far, 640);
        let t = Instant::now();
        run(&mut c, &far, &mic);
        let took = t.elapsed().as_secs_f32();
        // Unoptimised, and beside the other tests on a busy CI machine, one second of audio must still cost under 4 s: only a
        // pathological cost fails here; optimised it is a few percent of a core (tests/cost.rs measures that).
        assert!(took < 4.0, "1 s of audio took {took:.2} s");
    }
}
