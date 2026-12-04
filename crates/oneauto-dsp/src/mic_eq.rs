// SPDX-License-Identifier: GPL-3.0-or-later
//! Microphone auto-EQ for calls: a guided "tap and talk" calibration measures the mic's octave-band spectrum while the
//! owner reads a sentence aloud (or plays pink noise from the phone), compares it with a target shape, and returns whole-dB
//! gains for seven peaking filters. The filters run in front of the call clean-up (`CallCleaner::set_mic_eq`).
//!
//! Safety limits: at most +-9 dB per band, no change of overall level (the median correction is removed), bands too close
//! to the Nyquist frequency are left alone, and a capture that is too short, too quiet or clipped is refused with the reason
//! (nothing is guessed from bad data). The speech target is a smooth long-term speech shape (flat to 500 Hz, falling about
//! 6 dB per octave above it, a gentle low roll-off): an approximation good to a few dB, not a measured standard, and the
//! results need a real car and a real microphone to judge.

use std::f64::consts::PI;

use crate::biquad::{Biquad, Coefs};

/// Octave bands, Hz.
pub const FREQS: [f64; 7] = [125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0];
pub const BANDS: usize = FREQS.len();
pub const MAX_DB: i8 = 9;
const N: usize = 512;
/// At least this many samples at the call's rate are needed: two seconds.
const MIN_SECONDS: usize = 2;
/// Below this RMS (i16 units) the capture is too quiet to tell from the noise floor.
const MIN_RMS: f64 = 80.0;

/// What the spectrum should look like.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// Pink noise played near the mic: the same energy in every octave band.
    Pink,
    /// The owner talking normally for several seconds.
    Speech,
}

impl Target {
    /// The band levels the target wants, dB relative to the 500 Hz band.
    fn shape(self) -> [f64; BANDS] {
        match self {
            Target::Pink => [0.0; BANDS],
            Target::Speech => [-9.0, -2.0, 0.0, -4.0, -8.0, -13.0, -19.0],
        }
    }
}

/// Why a capture could not be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    Short,
    Quiet,
    Clipped,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Refused::Short => "too short: talk for at least two seconds",
            Refused::Quiet => "too quiet: speak up or move closer to the microphone",
            Refused::Clipped => "the microphone is clipping: speak softer or further away",
        })
    }
}

/// Octave-band levels, dB (relative values only), of a mono capture at `rate` Hz.
pub fn measure(pcm: &[i16], rate: u32) -> Result<[f64; BANDS], Refused> {
    if pcm.len() < MIN_SECONDS * rate as usize {
        return Err(Refused::Short);
    }
    let rms = (pcm.iter().map(|&s| f64::from(s).powi(2)).sum::<f64>() / pcm.len() as f64).sqrt();
    if rms < MIN_RMS {
        return Err(Refused::Quiet);
    }
    if pcm.iter().filter(|s| s.unsigned_abs() >= 32700).count() * 100 > pcm.len() {
        return Err(Refused::Clipped);
    }
    // Welch average of Hann-windowed 512-point DFTs (a plain DFT: this runs once, on a button press).
    let win: Vec<f64> = (0..N).map(|i| 0.5 - 0.5 * (2.0 * PI * i as f64 / N as f64).cos()).collect();
    let cs: Vec<(f64, f64)> = (0..N).map(|i| ((2.0 * PI * i as f64 / N as f64).cos(), (2.0 * PI * i as f64 / N as f64).sin())).collect();
    let mut pow = vec![0.0f64; N / 2 + 1];
    let mut frames = 0;
    // At most 64 frames, spread over the whole capture: enough to average, and cheap.
    let step = (pcm.len() / N / 64).max(1);
    for chunk in pcm.as_chunks::<N>().0.iter().step_by(step) {
        let x: Vec<f64> = chunk.iter().zip(&win).map(|(&s, w)| f64::from(s) * w).collect();
        for (k, p) in pow.iter_mut().enumerate() {
            let (mut re, mut im) = (0.0, 0.0);
            for (i, v) in x.iter().enumerate() {
                let (c, s) = cs[(i * k) % N];
                re += v * c;
                im -= v * s;
            }
            *p += re * re + im * im;
        }
        frames += 1;
    }
    let bin = f64::from(rate) / N as f64;
    let mut out = [f64::NEG_INFINITY; BANDS];
    for (o, f) in out.iter_mut().zip(FREQS) {
        let (lo, hi) = (f / 2f64.sqrt(), f * 2f64.sqrt());
        if hi > f64::from(rate) * 0.45 {
            continue; // too near Nyquist: no measurement, no correction
        }
        let e: f64 = pow.iter().enumerate().filter(|(k, _)| (*k as f64 * bin) >= lo && (*k as f64 * bin) < hi).map(|(_, p)| *p).sum();
        *o = 10.0 * (e / f64::from(frames) + 1e-9).log10();
    }
    Ok(out)
}

/// Whole-dB gains that move `measured` toward `target`, without changing the overall level.
pub fn design(measured: &[f64; BANDS], target: Target) -> [i8; BANDS] {
    let want = target.shape();
    let live: Vec<usize> = (0..BANDS).filter(|&i| measured[i].is_finite()).collect();
    let mut diff: Vec<f64> = live.iter().map(|&i| want[i] - measured[i]).collect();
    // Level is not part of the shape: remove the median difference.
    let mut sorted = diff.clone();
    sorted.sort_by(f64::total_cmp);
    let med = sorted.get(sorted.len() / 2).copied().unwrap_or(0.0);
    for d in &mut diff {
        *d -= med;
    }
    let mut g = [0i8; BANDS];
    for (&i, d) in live.iter().zip(diff) {
        g[i] = d.round().clamp(-f64::from(MAX_DB), f64::from(MAX_DB)) as i8;
    }
    g
}

/// The setting's text, "0,0,-3,2,0,4,0" (seven whole dB, each within the cap); an empty text is flat. Anything else is `None`.
pub fn parse_gains(s: &str) -> Option<[i8; BANDS]> {
    if s.is_empty() {
        return Some([0; BANDS]);
    }
    let v: Vec<i8> = s.split(',').map(|p| p.trim().parse::<i8>().ok().filter(|g| g.abs() <= MAX_DB)).collect::<Option<_>>()?;
    v.try_into().ok()
}

/// The setting's text for `g`: empty when flat.
pub fn format_gains(g: &[i8; BANDS]) -> String {
    if g.iter().all(|&v| v == 0) { String::new() } else { g.iter().map(i8::to_string).collect::<Vec<_>>().join(",") }
}

/// The seven peaking filters at `rate`; an all-zero set is a bit-exact pass-through (no filter is run).
pub struct MicEq {
    f: [Biquad; BANDS],
    on: [bool; BANDS],
}

impl MicEq {
    pub fn new(rate: u32, gains: &[i8; BANDS]) -> MicEq {
        let mut on = [false; BANDS];
        let f = std::array::from_fn(|i| {
            let g = gains[i].clamp(-MAX_DB, MAX_DB);
            on[i] = g != 0 && FREQS[i] * 2f64.sqrt() <= f64::from(rate) * 0.45;
            Biquad::new(if on[i] { Coefs::peaking(f64::from(rate), FREQS[i], 1.0, f64::from(g)) } else { Coefs::IDENTITY })
        });
        MicEq { f, on }
    }

    pub fn is_flat(&self) -> bool {
        !self.on.iter().any(|&b| b)
    }

    pub fn run(&mut self, x: f32) -> f32 {
        let mut v = f64::from(x);
        for (f, on) in self.f.iter_mut().zip(self.on) {
            if on {
                v = f.run(v);
            }
        }
        v as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> f64 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((self.0 >> 33) as f64 / (1u64 << 31) as f64) - 0.5
        }
    }

    /// White noise through a filter chain, `secs` long, scaled to an RMS of about 3000.
    fn noise(rate: u32, secs: usize, through: &mut dyn FnMut(f64) -> f64) -> Vec<i16> {
        let mut r = Rng(7);
        let v: Vec<f64> = (0..rate as usize * secs).map(|_| through(r.next())).collect();
        let rms = (v.iter().map(|x| x * x).sum::<f64>() / v.len() as f64).sqrt();
        v.iter().map(|x| (x / rms * 3000.0) as i16).collect()
    }

    /// Pink noise: white noise through the Voss-McCartney-like three-pole approximation (Paul Kellet's filter).
    fn pink(rate: u32, secs: usize, mic: &mut dyn FnMut(f64) -> f64) -> Vec<i16> {
        let (mut b0, mut b1, mut b2) = (0.0, 0.0, 0.0);
        noise(rate, secs, &mut |w| {
            b0 = 0.99765 * b0 + w * 0.0990460;
            b1 = 0.96300 * b1 + w * 0.2965164;
            b2 = 0.57000 * b2 + w * 1.0526913;
            mic(b0 + b1 + b2 + w * 0.1848)
        })
    }

    fn within(g: &[i8; BANDS], f: impl Fn(usize) -> f64, tol: f64) -> bool {
        (0..BANDS).all(|i| (f64::from(g[i]) - f(i)).abs() <= tol)
    }

    #[test]
    fn a_flat_mic_gets_a_flat_eq() {
        let m = measure(&pink(16000, 6, &mut |x| x), 16000).unwrap();
        let g = design(&m, Target::Pink);
        assert!(g.iter().all(|v| v.abs() <= 2), "{g:?}");
    }

    #[test]
    fn a_dull_mic_is_brightened_and_the_error_shrinks() {
        // A mic that loses highs: a one-pole low-pass at 1.5 kHz and a bump of +6 dB at 250 Hz.
        let rate = 16000;
        let (mut lp, a) = (0.0, (-2.0 * PI * 1500.0 / f64::from(rate)).exp());
        let mut bump = Biquad::new(Coefs::peaking(f64::from(rate), 250.0, 1.0, 6.0));
        let mut mic = |x: f64| {
            lp = (1.0 - a) * x + a * lp;
            bump.run(lp)
        };
        let pcm = pink(rate, 8, &mut mic);
        let m = measure(&pcm, rate).unwrap();
        let g = design(&m, Target::Pink);
        assert!(g[1] <= -3, "the 250 Hz bump is cut: {g:?}");
        assert!(g[4] >= 2 && g[5] >= 5, "the lost highs are lifted: {g:?}");
        // Run the capture through the designed EQ and measure again: the spread of the band levels shrinks.
        let mut eq = MicEq::new(rate, &g);
        let fixed: Vec<i16> = pcm.iter().map(|&s| eq.run(f32::from(s)).clamp(-32000.0, 32000.0) as i16).collect();
        let spread = |m: &[f64; BANDS]| {
            let v: Vec<f64> = m.iter().copied().filter(|x| x.is_finite()).collect();
            v.iter().fold(f64::MIN, |a, &b| a.max(b)) - v.iter().fold(f64::MAX, |a, &b| a.min(b))
        };
        let (before, after) = (spread(&m), spread(&measure(&fixed, rate).unwrap()));
        assert!(after < before * 0.6, "spread {before:.1} dB -> {after:.1} dB");
    }

    #[test]
    fn corrections_are_capped_and_keep_the_level() {
        let mut m = [60.0; BANDS];
        m[0] = 20.0;
        m[6] = 100.0;
        let g = design(&m, Target::Pink);
        assert_eq!((g[0], g[6]), (MAX_DB, -MAX_DB));
        assert!(within(&design(&[50.0; BANDS], Target::Pink), |_| 0.0, 0.0), "a flat spectrum at any level: no change");
        assert!(within(&design(&[10.0; BANDS], Target::Pink), |_| 0.0, 0.0));
    }

    #[test]
    fn the_setting_text_round_trips_and_rejects_nonsense() {
        let g = [0, -3, 2, 0, 9, -9, 1];
        assert_eq!(parse_gains(&format_gains(&g)), Some(g));
        assert_eq!(format_gains(&[0; BANDS]), "");
        assert_eq!(parse_gains(""), Some([0; BANDS]));
        for bad in ["1,2,3", "0,0,0,0,0,0,10", "a,b,c,d,e,f,g", "0,0,0,0,0,0,0,0", "999999999999,0,0,0,0,0,0"] {
            assert_eq!(parse_gains(bad), None, "{bad}");
        }
    }

    #[test]
    fn bad_captures_are_refused_with_a_reason() {
        let ok = pink(16000, 4, &mut |x| x);
        assert_eq!(measure(&ok[..16000], 16000), Err(Refused::Short));
        assert_eq!(measure(&vec![5i16; 16000 * 3], 16000), Err(Refused::Quiet));
        let clipped: Vec<i16> = (0..16000 * 3).map(|i| if i % 2 == 0 { 32767 } else { -32768 }).collect();
        assert_eq!(measure(&clipped, 16000), Err(Refused::Clipped));
    }

    #[test]
    fn at_8_khz_the_top_bands_are_left_alone() {
        let m = measure(&pink(8000, 6, &mut |x| x), 8000).unwrap();
        assert!(!m[5].is_finite() && !m[6].is_finite());
        let g = design(&m, Target::Speech);
        assert_eq!((g[5], g[6]), (0, 0));
        let mut eq = MicEq::new(8000, &[0, 0, 0, 0, 0, 5, 5]);
        assert!(eq.is_flat());
        assert_eq!(eq.run(123.0), 123.0);
    }

    #[test]
    fn the_filters_are_stable_and_cheap() {
        let mut eq = MicEq::new(16000, &[9, -9, 9, -9, 9, -9, 9]);
        let t = std::time::Instant::now();
        let mut x = 0.0f32;
        for i in 0..16000 {
            x = eq.run(((i * 7919) % 2000) as f32 - 1000.0);
            assert!(x.is_finite() && x.abs() < 40000.0);
        }
        let _ = x;
        assert!(t.elapsed().as_secs_f32() < 0.2, "1 s of audio through seven filters");
    }
}
