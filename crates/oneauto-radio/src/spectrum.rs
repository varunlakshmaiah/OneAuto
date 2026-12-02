// SPDX-License-Identifier: GPL-3.0-or-later
//! The spectrum: an averaged power spectrum of the dongle's window (a radix-2 FFT under a Hann window), which the
//! scans and seeks read station by station, the spectrum view and waterfall show as rows, and the calibration and
//! the radio health readout read as a noise floor.

use std::f32::consts::PI;

use crate::rx::iq;

/// FFT length: at 2.4 MS/s, 1.17 kHz a bin.
pub const N: usize = 2048;

/// In-place radix-2 FFT of `re`/`im` (length a power of two).
pub fn fft(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let ang = -2.0 * PI / len as f32;
        let (wr, wi) = (ang.cos(), ang.sin());
        for start in (0..n).step_by(len) {
            let (mut cr, mut ci) = (1.0f32, 0.0f32);
            for k in 0..len / 2 {
                let (a, b) = (start + k, start + k + len / 2);
                let (tr, ti) = (re[b] * cr - im[b] * ci, re[b] * ci + im[b] * cr);
                (re[b], im[b]) = (re[a] - tr, im[a] - ti);
                (re[a], im[a]) = (re[a] + tr, im[a] + ti);
                (cr, ci) = (cr * wr - ci * wi, cr * wi + ci * wr);
            }
        }
        len <<= 1;
    }
}

/// Averaged power spectra of 8-bit I/Q, DC in the middle (bin N/2), in linear power per bin.
pub struct Averager {
    re: Vec<f32>,
    im: Vec<f32>,
    win: Vec<f32>,
    pub power: Vec<f32>,
    pub frames: u32,
    fill: usize,
}

impl Default for Averager {
    fn default() -> Self {
        let win = (0..N).map(|i| 0.5 - 0.5 * (2.0 * PI * i as f32 / N as f32).cos()).collect();
        Averager { re: vec![0.0; N], im: vec![0.0; N], win, power: vec![0.0; N], frames: 0, fill: 0 }
    }
}

impl Averager {
    pub fn clear(&mut self) {
        self.power.iter_mut().for_each(|p| *p = 0.0);
        (self.frames, self.fill) = (0, 0);
    }

    pub fn feed(&mut self, buf: &[u8]) {
        for s in buf.as_chunks::<2>().0 {
            let (i, q) = iq(s);
            (self.re[self.fill], self.im[self.fill]) = (i * self.win[self.fill], q * self.win[self.fill]);
            self.fill += 1;
            if self.fill == N {
                self.fill = 0;
                fft(&mut self.re, &mut self.im);
                // The Hann window's power gain (3/8) and the FFT's N², so a full-scale tone reads 0 dB.
                let k = 1.0 / (N as f32 * N as f32 * 0.25);
                for b in 0..N {
                    let src = (b + N / 2) % N;
                    self.power[b] += (self.re[src] * self.re[src] + self.im[src] * self.im[src]) * k;
                }
                self.frames += 1;
            }
        }
    }

    /// The average in dB per bin.
    pub fn db(&self) -> Vec<f32> {
        let f = self.frames.max(1) as f32;
        self.power.iter().map(|p| 10.0 * (p / f).max(1e-15).log10()).collect()
    }

    /// `bins` dB values across the window (each the strongest of the bins it covers): a spectrum row.
    pub fn row(&self, bins: usize) -> Vec<f32> {
        let db = self.db();
        db.chunks(N / bins).map(|c| c.iter().copied().fold(f32::MIN, f32::max)).collect()
    }
}

/// The median of `x`: a robust noise floor.
pub fn median(x: &[f32]) -> f32 {
    let mut v = x.to_vec();
    v.sort_by(f32::total_cmp);
    v.get(v.len() / 2).copied().unwrap_or(-120.0)
}

/// Stations in a window: the channels of a band's raster (`first`, `step`, up to `last`) inside the window's usable
/// part, each with its power (dB, over `width` Hz) and its height over the window's floor; those at least `over` dB
/// above it and stronger than both neighbours. The window is `centre` and `rate`; its outer 10 % and ±`dc` Hz
/// around the centre are not used.
pub fn stations(db: &[f32], centre: u32, rate: u32, raster: (u32, u32, u32), width: u32, over: f32) -> Vec<(u32, f32)> {
    let (first, step, last) = raster;
    let hz_per_bin = f64::from(rate) / N as f64;
    let bin = |hz: f64| ((hz - f64::from(centre)) / hz_per_bin + (N / 2) as f64).round() as i64;
    let half = (f64::from(width) / 2.0 / hz_per_bin).max(1.0) as i64;
    let lo = f64::from(centre) - f64::from(rate) * 0.40;
    let hi = f64::from(centre) + f64::from(rate) * 0.40;
    let dc = (f64::from(step) / 2.0).max(25_000.0);
    let mut ch: Vec<(u32, f32)> = Vec::new();
    let mut f = first;
    while f <= last {
        let x = f64::from(f);
        if x >= lo && x <= hi && (x - f64::from(centre)).abs() > dc {
            let b = bin(x);
            let s: f32 = (b - half..=b + half).filter_map(|i| db.get(usize::try_from(i).ok()?)).map(|d| 10f32.powf(d / 10.0)).sum();
            ch.push((f, 10.0 * s.max(1e-15).log10()));
        }
        f += step;
    }
    let floor = median(&ch.iter().map(|c| c.1).collect::<Vec<_>>());
    (0..ch.len())
        .filter(|&i| {
            let p = ch[i].1;
            p - floor >= over && (i == 0 || ch[i - 1].1 < p) && (i + 1 == ch.len() || ch[i + 1].1 <= p)
        })
        .map(|i| (ch[i].0, ch[i].1 - floor))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::{Band, Kind, SimIq, Station};
    use std::io::Read;
    use std::sync::Arc;

    #[test]
    fn a_tone_lands_in_its_bin_at_its_level() {
        let tone = Station { hz: 100_300_000, db: -10.0, kind: Kind::Tone, ps: "", rt: "", pty: 0, pi: 0, stereo: false };
        let mut s = SimIq::new(Arc::new(Band { stations: vec![tone], noise_db: -50.0, prog: None }), 100_000_000, 2_400_000, false);
        let mut b = vec![0u8; N * 2 * 8];
        s.read_exact(&mut b).unwrap();
        let mut a = Averager::default();
        a.feed(&b);
        assert_eq!(a.frames, 8);
        let db = a.db();
        let peak = (0..N).max_by(|&x, &y| db[x].total_cmp(&db[y])).unwrap();
        let want = N / 2 + (300_000.0 / (2_400_000.0 / N as f64)).round() as usize;
        assert!(peak.abs_diff(want) <= 1, "{peak} {want}");
        assert!((db[peak] + 10.0).abs() < 2.0, "{}", db[peak]);
        assert!(median(&db) < -70.0, "the floor per bin: {}", median(&db));
    }

    #[test]
    fn fm_stations_are_found_on_their_raster() {
        let band = Arc::new(Band::default());
        let mut s = SimIq::new(band, 103_550_000, 2_400_000, false);
        let mut b = vec![0u8; N * 2 * 16];
        s.read_exact(&mut b).unwrap();
        let mut a = Averager::default();
        a.feed(&b);
        let found = stations(&a.db(), 103_550_000, 2_400_000, (87_500_000, 100_000, 108_000_000), 150_000, 10.0);
        let hz: Vec<u32> = found.iter().map(|f| f.0).collect();
        assert_eq!(hz, [102_600_000, 104_000_000], "the weak one too: {found:?}");
    }
}
