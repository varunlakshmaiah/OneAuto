// SPDX-License-Identifier: GPL-3.0-or-later
//! Second-order sections from Robert Bristow-Johnson's Audio EQ Cookbook, the formulas CamillaDSP's biquads use too,
//! run in transposed direct form II on f64.

use std::f64::consts::PI;

/// The Butterworth Q: a Linkwitz-Riley LR4 crossover is two of these in a row.
pub const BUTTERWORTH_Q: f64 = std::f64::consts::FRAC_1_SQRT_2;

/// A section's coefficients, normalised (a0 = 1).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Coefs {
    pub b0: f64,
    pub b1: f64,
    pub b2: f64,
    pub a1: f64,
    pub a2: f64,
}

impl Coefs {
    pub const IDENTITY: Coefs = Coefs { b0: 1.0, b1: 0.0, b2: 0.0, a1: 0.0, a2: 0.0 };

    /// cos(w0) and alpha for `f0` at `fs`. f0 stays below 0.45 fs, so the poles stay inside the unit circle at every rate.
    fn w0(fs: f64, f0: f64, q: f64) -> (f64, f64) {
        let w0 = 2.0 * PI * f0.clamp(1.0, 0.45 * fs) / fs;
        (w0.cos(), w0.sin() / (2.0 * q.max(0.05)))
    }

    fn norm(b: [f64; 3], a: [f64; 3]) -> Coefs {
        Coefs { b0: b[0] / a[0], b1: b[1] / a[0], b2: b[2] / a[0], a1: a[1] / a[0], a2: a[2] / a[0] }
    }

    pub fn peaking(fs: f64, f0: f64, q: f64, gain_db: f64) -> Coefs {
        let a = 10f64.powf(gain_db / 40.0);
        let (c, al) = Self::w0(fs, f0, q);
        Self::norm([1.0 + al * a, -2.0 * c, 1.0 - al * a], [1.0 + al / a, -2.0 * c, 1.0 - al / a])
    }

    pub fn low_shelf(fs: f64, f0: f64, q: f64, gain_db: f64) -> Coefs {
        let a = 10f64.powf(gain_db / 40.0);
        let (c, al) = Self::w0(fs, f0, q);
        let k = 2.0 * a.sqrt() * al;
        Self::norm(
            [a * ((a + 1.0) - (a - 1.0) * c + k), 2.0 * a * ((a - 1.0) - (a + 1.0) * c), a * ((a + 1.0) - (a - 1.0) * c - k)],
            [(a + 1.0) + (a - 1.0) * c + k, -2.0 * ((a - 1.0) + (a + 1.0) * c), (a + 1.0) + (a - 1.0) * c - k],
        )
    }

    pub fn high_shelf(fs: f64, f0: f64, q: f64, gain_db: f64) -> Coefs {
        let a = 10f64.powf(gain_db / 40.0);
        let (c, al) = Self::w0(fs, f0, q);
        let k = 2.0 * a.sqrt() * al;
        Self::norm(
            [a * ((a + 1.0) + (a - 1.0) * c + k), -2.0 * a * ((a - 1.0) + (a + 1.0) * c), a * ((a + 1.0) + (a - 1.0) * c - k)],
            [(a + 1.0) - (a - 1.0) * c + k, 2.0 * ((a - 1.0) - (a + 1.0) * c), (a + 1.0) - (a - 1.0) * c - k],
        )
    }

    pub fn lowpass(fs: f64, f0: f64, q: f64) -> Coefs {
        let (c, al) = Self::w0(fs, f0, q);
        Self::norm([(1.0 - c) / 2.0, 1.0 - c, (1.0 - c) / 2.0], [1.0 + al, -2.0 * c, 1.0 - al])
    }

    pub fn highpass(fs: f64, f0: f64, q: f64) -> Coefs {
        let (c, al) = Self::w0(fs, f0, q);
        Self::norm([(1.0 + c) / 2.0, -(1.0 + c), (1.0 + c) / 2.0], [1.0 + al, -2.0 * c, 1.0 - al])
    }

    /// The response's magnitude at `f`, in dB.
    pub fn gain_db(&self, fs: f64, f: f64) -> f64 {
        let w = 2.0 * PI * f / fs;
        let (c1, s1, c2, s2) = (w.cos(), w.sin(), (2.0 * w).cos(), (2.0 * w).sin());
        let (br, bi) = (self.b0 + self.b1 * c1 + self.b2 * c2, self.b1 * s1 + self.b2 * s2);
        let (ar, ai) = (1.0 + self.a1 * c1 + self.a2 * c2, self.a1 * s1 + self.a2 * s2);
        10.0 * ((br * br + bi * bi) / (ar * ar + ai * ai)).log10()
    }

    /// Both poles inside the unit circle (the stability triangle).
    pub fn stable(&self) -> bool {
        self.a2.abs() < 1.0 && self.a1.abs() < 1.0 + self.a2
    }
}

/// A section with its state.
#[derive(Clone, Copy, Debug)]
pub struct Biquad {
    pub c: Coefs,
    s1: f64,
    s2: f64,
}

impl Default for Biquad {
    fn default() -> Self {
        Biquad::new(Coefs::IDENTITY)
    }
}

/// A state this small is silence: a decaying filter is set to zero before it reaches the denormals, which are slow on
/// x86. Full scale is 1.0, so 1e-20 is 200 dB below a 32-bit output's lowest bit.
const TINY: f64 = 1e-20;

impl Biquad {
    pub fn new(c: Coefs) -> Biquad {
        Biquad { c, s1: 0.0, s2: 0.0 }
    }

    #[inline]
    pub fn run(&mut self, x: f64) -> f64 {
        let c = &self.c;
        let y = c.b0 * x + self.s1;
        let (s1, s2) = (c.b1 * x - c.a1 * y + self.s2, c.b2 * x - c.a2 * y);
        // Both at once: zeroing one alone kicks a section with poles near DC back up, about 1e5 times over.
        (self.s1, self.s2) = if s1.abs() < TINY && s2.abs() < TINY { (0.0, 0.0) } else { (s1, s2) };
        y
    }

    pub fn reset(&mut self) {
        (self.s1, self.s2) = (0.0, 0.0);
    }

    /// Its state: for the denormal tests.
    pub fn state(&self) -> [f64; 2] {
        [self.s1, self.s2]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATES: [f64; 6] = [44_100.0, 48_000.0, 88_200.0, 96_000.0, 176_400.0, 192_000.0];

    fn close(got: f64, want: f64, what: &str) {
        // 1e-6 dB: a shelf's DC gain is a ratio of two small numbers when f0 is low.
        assert!((got - want).abs() < 1e-6, "{what}: {got} dB, want {want} dB");
    }

    /// The cookbook's exact points, at every rate: a peak's gain at f0 and 0 dB at DC and Nyquist; a shelf's full gain
    /// on its side, 0 dB on the other and half at f0; a Butterworth low- or high-pass at -3.0103 dB at f0.
    #[test]
    fn known_values_at_every_rate() {
        let bw = 20.0 * BUTTERWORTH_Q.log10(); // -3.0103
        for fs in RATES {
            let nyq = fs / 2.0;
            for (f0, q, g) in [(1000.0, 1.41, 6.0), (63.0, 0.5, -12.0), (16_000.0, 4.0, 3.0)] {
                let p = Coefs::peaking(fs, f0, q, g);
                close(p.gain_db(fs, f0), g, "peak at f0");
                close(p.gain_db(fs, 0.0), 0.0, "peak at DC");
                close(p.gain_db(fs, nyq), 0.0, "peak at Nyquist");
                let lo = Coefs::low_shelf(fs, f0, BUTTERWORTH_Q, g);
                close(lo.gain_db(fs, 0.0), g, "low shelf at DC");
                close(lo.gain_db(fs, nyq), 0.0, "low shelf at Nyquist");
                close(lo.gain_db(fs, f0), g / 2.0, "low shelf at f0");
                let hi = Coefs::high_shelf(fs, f0, BUTTERWORTH_Q, g);
                close(hi.gain_db(fs, nyq), g, "high shelf at Nyquist");
                close(hi.gain_db(fs, 0.0), 0.0, "high shelf at DC");
                close(hi.gain_db(fs, f0), g / 2.0, "high shelf at f0");
            }
            for f0 in [40.0, 80.0, 2500.0, 18_000.0] {
                let (lp, hp) = (Coefs::lowpass(fs, f0, BUTTERWORTH_Q), Coefs::highpass(fs, f0, BUTTERWORTH_Q));
                close(lp.gain_db(fs, f0), bw, "low-pass at f0");
                close(hp.gain_db(fs, f0), bw, "high-pass at f0");
                close(lp.gain_db(fs, 0.0), 0.0, "low-pass at DC");
                close(hp.gain_db(fs, nyq), 0.0, "high-pass at Nyquist");
            }
        }
    }

    /// An LR4 crossover (two Butterworth sections each side) is -6.02 dB on each side at the crossover, and its two
    /// sides sum to a flat 0 dB at every frequency.
    #[test]
    fn lr4_crossover_sums_flat() {
        let fs = 48_000.0;
        let (lp, hp) = (Coefs::lowpass(fs, 2000.0, BUTTERWORTH_Q), Coefs::highpass(fs, 2000.0, BUTTERWORTH_Q));
        close(2.0 * lp.gain_db(fs, 2000.0), -6.020_599_913_279_624, "LR4 low side");
        close(2.0 * hp.gain_db(fs, 2000.0), -6.020_599_913_279_624, "LR4 high side");
        let (mut l, mut h) = ([Biquad::new(lp); 2], [Biquad::new(hp); 2]);
        let mut sum = [0.0; 8192];
        for (i, s) in sum.iter_mut().enumerate() {
            let x = if i == 0 { 1.0 } else { 0.0 };
            let (lo, hi) = (l[0].run(x), h[0].run(x));
            *s = l[1].run(lo) + h[1].run(hi);
        }
        // The impulse response's spectrum: flat within 0.001 dB.
        for f in [20.0, 200.0, 1000.0, 2000.0, 5000.0, 15_000.0] {
            let w = 2.0 * PI * f / fs;
            let (re, im) = sum.iter().enumerate().fold((0.0, 0.0), |(r, m), (n, &v)| (r + v * (w * n as f64).cos(), m - v * (w * n as f64).sin()));
            let db = 10.0 * (re * re + im * im).log10();
            assert!(db.abs() < 1e-3, "{f} Hz: {db} dB");
        }
    }

    /// The running filter does what its coefficients say: a sine at f0 through a +6 dB peak comes out 6 dB up.
    #[test]
    fn sine_through_a_peak_matches_its_response() {
        for fs in RATES {
            let mut b = Biquad::new(Coefs::peaking(fs, 1000.0, 1.41, 6.0));
            let n = fs as usize; // 1 s: settled after the first half
            let peak = (0..n).map(|i| b.run((2.0 * PI * 1000.0 * i as f64 / fs).sin() * 0.25)).skip(n / 2).fold(0.0f64, |m, y| m.max(y.abs()));
            let db = 20.0 * (peak / 0.25).log10();
            assert!((db - 6.0).abs() < 0.01, "{fs}: {db} dB");
        }
    }

    /// Every corner of the settings' ranges, at every rate, is stable.
    #[test]
    fn extremes_are_stable() {
        for fs in RATES {
            for f0 in [1.0, 20.0, 20_000.0, 96_000.0] {
                for q in [0.05, 0.2, 10.0] {
                    for g in [-15.0, 15.0, -30.0, 30.0] {
                        for c in [Coefs::peaking(fs, f0, q, g), Coefs::low_shelf(fs, f0, q, g), Coefs::high_shelf(fs, f0, q, g), Coefs::lowpass(fs, f0, q), Coefs::highpass(fs, f0, q)] {
                            assert!(c.stable(), "{fs} Hz, f0 {f0}, q {q}, {g} dB: {c:?}");
                        }
                    }
                }
            }
        }
    }

    /// An impulse into the sharpest, slowest section, then silence: the state reaches exactly zero, never a denormal.
    #[test]
    fn decays_to_zero_not_to_denormals() {
        let mut b = Biquad::new(Coefs::peaking(192_000.0, 20.0, 10.0, 15.0));
        b.run(1.0);
        for i in 0..30 * 192_000 {
            b.run(0.0);
            assert!(b.state().iter().all(|s| *s == 0.0 || s.is_normal()), "a denormal after {i} samples: {:?}", b.state());
        }
        assert_eq!(b.state(), [0.0; 2], "silence after 30 s");
    }
}
