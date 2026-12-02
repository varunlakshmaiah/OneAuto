// SPDX-License-Identifier: GPL-3.0-or-later
//! The receivers' building blocks, f32 and allocation-free once made: FIR design (windowed sinc), decimating FIR
//! filters for real and complex samples, a rational polyphase resampler, and de-emphasis. Each `process` takes and
//! fills slices the caller owns.

use std::f64::consts::PI;

/// A lowpass's taps: a sinc cut at `cutoff` (Hz) for `rate`, under a Blackman window, `n` taps, unity gain at DC.
pub fn lowpass(n: usize, cutoff: f64, rate: f64) -> Vec<f32> {
    let fc = cutoff / rate;
    let m = (n - 1) as f64;
    let mut h: Vec<f64> = (0..n)
        .map(|i| {
            let x = i as f64 - m / 2.0;
            let sinc = if x == 0.0 { 2.0 * fc } else { (2.0 * PI * fc * x).sin() / (PI * x) };
            let w = 0.42 - 0.5 * (2.0 * PI * i as f64 / m).cos() + 0.08 * (4.0 * PI * i as f64 / m).cos();
            sinc * w
        })
        .collect();
    let sum: f64 = h.iter().sum();
    h.iter_mut().for_each(|v| *v /= sum);
    h.into_iter().map(|v| v as f32).collect()
}

/// A delay line kept twice over, so the newest `n` samples are always one contiguous slice.
#[derive(Clone)]
struct Line<T: Copy + Default> {
    buf: Vec<T>,
    n: usize,
    at: usize,
}

impl<T: Copy + Default> Line<T> {
    fn new(n: usize) -> Self {
        Line { buf: vec![T::default(); 2 * n], n, at: 0 }
    }
    #[inline]
    fn push(&mut self, x: T) {
        self.buf[self.at] = x;
        self.buf[self.at + self.n] = x;
        self.at = (self.at + 1) % self.n;
    }
    /// Oldest first.
    #[inline]
    fn window(&self) -> &[T] {
        &self.buf[self.at..self.at + self.n]
    }
}

/// A decimating FIR for real samples: one output every `down` inputs.
#[derive(Clone)]
pub struct Decim {
    taps: Vec<f32>,
    line: Line<f32>,
    down: usize,
    phase: usize,
}

impl Decim {
    pub fn new(taps: Vec<f32>, down: usize) -> Self {
        let mut taps = taps;
        taps.reverse(); // the window is oldest first
        Decim { line: Line::new(taps.len()), taps, down, phase: 0 }
    }

    #[inline]
    pub fn push(&mut self, x: f32) -> Option<f32> {
        self.line.push(x);
        self.phase += 1;
        if self.phase < self.down {
            return None;
        }
        self.phase = 0;
        Some(dot(self.line.window(), &self.taps))
    }

    /// Filters `input` into `out`; how many outputs.
    pub fn process(&mut self, input: &[f32], out: &mut [f32]) -> usize {
        let mut k = 0;
        for &x in input {
            if let Some(y) = self.push(x) {
                out[k] = y;
                k += 1;
            }
        }
        k
    }
}

#[inline]
pub fn dot(a: &[f32], b: &[f32]) -> f32 {
    // Four lanes: the compiler vectorises this.
    let (mut s0, mut s1, mut s2, mut s3) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
    let ((ca, ra), (cb, rb)) = (a.as_chunks::<4>(), b.as_chunks::<4>());
    for (x, y) in ca.iter().zip(cb) {
        s0 += x[0] * y[0];
        s1 += x[1] * y[1];
        s2 += x[2] * y[2];
        s3 += x[3] * y[3];
    }
    let mut s = s0 + s1 + s2 + s3;
    for (x, y) in ra.iter().zip(rb) {
        s += x * y;
    }
    s
}

/// A decimating FIR for complex samples (real taps): two real lines.
#[derive(Clone)]
pub struct CDecim {
    re: Decim,
    im: Decim,
}

impl CDecim {
    pub fn new(taps: Vec<f32>, down: usize) -> Self {
        CDecim { re: Decim::new(taps.clone(), down), im: Decim::new(taps, down) }
    }
    #[inline]
    pub fn push(&mut self, i: f32, q: f32) -> Option<(f32, f32)> {
        match (self.re.push(i), self.im.push(q)) {
            (Some(a), Some(b)) => Some((a, b)),
            _ => None,
        }
    }
}

/// A rational resampler by `up`/`down` (polyphase): the prototype lowpass runs at `up` times the input rate.
#[derive(Clone)]
pub struct Resampler {
    /// The taps of each phase, reversed (oldest first), `per` each.
    phases: Vec<Vec<f32>>,
    line: Line<f32>,
    up: usize,
    down: usize,
    /// Where the next output falls, in units of 1/up input sample.
    t: usize,
}

impl Resampler {
    /// `cutoff` in Hz at the input's `rate`; `per` taps per phase.
    pub fn new(up: usize, down: usize, cutoff: f64, rate: f64, per: usize) -> Self {
        let proto = lowpass(up * per, cutoff, rate * up as f64);
        let phases = (0..up)
            .map(|p| {
                let mut v: Vec<f32> = (0..per).map(|k| proto[p + k * up] * up as f32).collect();
                v.reverse();
                v
            })
            .collect();
        Resampler { phases, line: Line::new(per), up, down, t: 0 }
    }

    /// Resamples `input` into `out`; how many outputs (at most `input.len() * up / down + 1`).
    pub fn process(&mut self, input: &[f32], out: &mut [f32]) -> usize {
        let mut k = 0;
        for &x in input {
            self.line.push(x);
            // Every output whose time falls before the next input.
            while self.t < self.up {
                if k < out.len() {
                    out[k] = dot(self.line.window(), &self.phases[self.t]);
                    k += 1;
                }
                self.t += self.down;
            }
            self.t -= self.up;
        }
        k
    }
}

/// FM de-emphasis: a one-pole lowpass with time constant τ (50 µs in India and Europe, 75 µs in the Americas).
#[derive(Clone, Copy)]
pub struct DeEmphasis {
    a: f32,
    y: f32,
}

impl DeEmphasis {
    pub fn new(us: u32, rate: f64) -> Self {
        DeEmphasis { a: (1.0 - (-1.0 / (f64::from(us) * 1e-6 * rate)).exp()) as f32, y: 0.0 }
    }
    #[inline]
    pub fn next(&mut self, x: f32) -> f32 {
        self.y += self.a * (x - self.y);
        self.y
    }
}

/// A tone's amplitude in `x` at `hz` for `rate` (a single-bin DFT): the tests' meter.
pub fn tone(x: &[f32], hz: f64, rate: f64) -> f64 {
    let (mut re, mut im) = (0.0f64, 0.0f64);
    for (n, v) in x.iter().enumerate() {
        let p = 2.0 * PI * hz * n as f64 / rate;
        re += f64::from(*v) * p.cos();
        im += f64::from(*v) * p.sin();
    }
    (re * re + im * im).sqrt() * 2.0 / x.len().max(1) as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(hz: f64, rate: f64, n: usize) -> Vec<f32> {
        (0..n).map(|i| (2.0 * PI * hz * i as f64 / rate).sin() as f32).collect()
    }

    #[test]
    fn the_lowpass_passes_below_and_stops_above() {
        let mut d = Decim::new(lowpass(63, 15_000.0, 228_000.0), 1);
        let mut out = vec![0.0; 22_800];
        d.process(&sine(1000.0, 228_000.0, 22_800), &mut out);
        assert!((tone(&out[1000..], 1000.0, 228_000.0) - 1.0).abs() < 0.01);
        d.process(&sine(60_000.0, 228_000.0, 22_800), &mut out);
        assert!(tone(&out[1000..], 60_000.0, 228_000.0) < 0.003);
    }

    #[test]
    fn the_resampler_keeps_a_tone_and_its_frequency() {
        // 57 kHz to 48 kHz: 16/19.
        let mut r = Resampler::new(16, 19, 16_000.0, 57_000.0, 48);
        let x = sine(1000.0, 57_000.0, 57_000);
        let mut out = vec![0.0; 48_100];
        let n = r.process(&x, &mut out);
        assert!((47_999..=48_001).contains(&n), "{n}");
        assert!((tone(&out[2000..n], 1000.0, 48_000.0) - 1.0).abs() < 0.01, "{}", tone(&out[2000..n], 1000.0, 48_000.0));
        let mut r = Resampler::new(16, 19, 16_000.0, 57_000.0, 48);
        let n = r.process(&sine(19_000.0, 57_000.0, 57_000), &mut out);
        assert!(tone(&out[2000..n], 19_000.0, 48_000.0) < 0.002, "the pilot stopped");
    }

    #[test]
    fn de_emphasis_is_minus_three_db_at_its_corner() {
        let rate = 48_000.0;
        let mut d = DeEmphasis::new(50, rate);
        let corner = 1.0 / (2.0 * PI * 50e-6);
        let y: Vec<f32> = sine(corner, rate, 48_000).into_iter().map(|x| d.next(x)).collect();
        let g = tone(&y[4800..], corner, rate);
        assert!((g - 0.707).abs() < 0.05, "{g}");
    }
}
