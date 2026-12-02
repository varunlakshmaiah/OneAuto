// SPDX-License-Identifier: GPL-3.0-or-later
//! The FM broadcast receiver, in process, f32, allocation-free once made (its buffers grow only if a larger chunk
//! comes): 912 kS/s of 8-bit I/Q in, 48 kHz stereo S16 out.
//!
//! 1. Channel: the station mixed to 0 Hz (it sits 10 % to 36 % of the rate off the dongle's centre), a 96-tap lowpass
//!    at 118 kHz, decimated by 4 to the multiplex rate, 228 kHz (12 x 19 kHz).
//! 2. Demodulation: the angle between successive samples (a polar discriminator), scaled so 75 kHz deviation is 1.0.
//!    The channel's envelope gives the level and the carrier-to-noise ratio (its spread around its mean).
//! 3. Pilot: the multiplex correlated with a fixed 19 kHz (a 12-step table at this rate) and lowpassed (~36 Hz): its
//!    size says whether there is a pilot, its angle the pilot's phase; sin 2θ from it demodulates L−R.
//! 4. Audio: L+R and L−R lowpassed and decimated by 4 (57 kHz), resampled by 16/19 to 48 kHz through a 15 kHz lowpass
//!    that also removes the pilot; matrixed with the blend (mono below 15 dB C/N or without a pilot, full stereo
//!    above 25 dB), de-emphasised (50 µs, a setting), a DC block, a soft mute below 10 dB C/N.
//! 5. RDS from the multiplex (crate::rds::Demod).

use crate::dsp::{CDecim, DeEmphasis, Decim, Resampler, lowpass};
use crate::rx::iq;
use crate::synth::Osc;

pub const IN_RATE: u32 = crate::arbiter::FM_RATE;
pub const MPX_RATE: u32 = 228_000;
pub const AUDIO_RATE: u32 = 48_000;
/// Radians a multiplex sample at full deviation.
const FULL: f32 = std::f32::consts::TAU * 75_000.0 / MPX_RATE as f32;

/// e^{-j 2π n/12}: 19 kHz at 228 kHz.
const PILOT: [(f32, f32); 12] = {
    let mut t = [(0.0, 0.0); 12];
    // cos and -sin of 30° steps.
    let c = [1.0, 0.866_025_4, 0.5, 0.0, -0.5, -0.866_025_4, -1.0, -0.866_025_4, -0.5, 0.0, 0.5, 0.866_025_4];
    let mut i = 0;
    while i < 12 {
        t[i] = (c[i], -c[(i + 9) % 12]);
        i += 1;
    }
    t
};

/// The receiver's meters, each quarter second.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Meter {
    /// The channel's power in dBFS.
    pub level: f32,
    /// Carrier to noise in the channel, dB.
    pub cnr: f32,
    /// The pilot's size (0.09 is a full one).
    pub pilot: f32,
    /// The stereo blend, 0 (mono) to 1.
    pub blend: f32,
    /// The carrier's mean offset from where it is tuned, Hz (the multiplex's DC).
    pub offset: f32,
}

pub struct FmRx {
    nco: Osc,
    chan: CDecim,
    last: (f32, f32),
    pn: usize,
    pz: (f32, f32),
    pu: (f32, f32),
    dm: Decim,
    ds: Decim,
    rm: Resampler,
    rs: Resampler,
    de: (DeEmphasis, DeEmphasis),
    dc: [(f32, f32); 2],
    // The meters' sums and the blend's and mute's smoothed values.
    sum: f64,
    sum2: f64,
    mean: f64,
    n: u32,
    meter: Meter,
    blend: f32,
    gain: f32,
    // The chunk's stages.
    m: Vec<f32>,
    s: Vec<f32>,
    m57: Vec<f32>,
    s57: Vec<f32>,
    m48: Vec<f32>,
    s48: Vec<f32>,
    /// RDS from the multiplex.
    pub rds: crate::rds::Demod,
}

impl FmRx {
    /// The station `offset` Hz from the dongle's centre; de-emphasis `us` (50 or 75).
    pub fn new(offset: f64, us: u32) -> Self {
        FmRx {
            nco: Osc::new(-offset, f64::from(IN_RATE)),
            chan: CDecim::new(lowpass(96, 118_000.0, f64::from(IN_RATE)), 4),
            last: (1.0, 0.0),
            pn: 0,
            pz: (0.0, 0.0),
            pu: (1.0, 0.0),
            dm: Decim::new(lowpass(31, 17_000.0, f64::from(MPX_RATE)), 4),
            ds: Decim::new(lowpass(31, 17_000.0, f64::from(MPX_RATE)), 4),
            rm: Resampler::new(16, 19, 16_500.0, 57_000.0, 48),
            rs: Resampler::new(16, 19, 16_500.0, 57_000.0, 48),
            de: (DeEmphasis::new(us, f64::from(AUDIO_RATE)), DeEmphasis::new(us, f64::from(AUDIO_RATE))),
            dc: [(0.0, 0.0); 2],
            sum: 0.0,
            sum2: 0.0,
            mean: 0.0,
            n: 0,
            meter: Meter::default(),
            blend: 0.0,
            gain: 0.0,
            m: Vec::new(),
            s: Vec::new(),
            m57: Vec::new(),
            s57: Vec::new(),
            m48: Vec::new(),
            s48: Vec::new(),
            rds: crate::rds::Demod::new(),
        }
    }

    /// Another station in the same window (a digital retune): the meters and RDS start again.
    pub fn retune(&mut self, offset: f64) {
        self.nco = Osc::new(-offset, f64::from(IN_RATE));
        (self.pz, self.sum, self.sum2, self.n, self.meter, self.blend) = ((0.0, 0.0), 0.0, 0.0, 0, Meter::default(), 0.0);
        self.rds = crate::rds::Demod::new();
    }

    pub fn deemphasis(&mut self, us: u32) {
        self.de = (DeEmphasis::new(us, f64::from(AUDIO_RATE)), DeEmphasis::new(us, f64::from(AUDIO_RATE)));
    }

    pub fn meter(&self) -> Meter {
        self.meter
    }

    /// One chunk of 8-bit I/Q: its audio appended to `pcm` (interleaved stereo); a meter reading when one is due.
    pub fn process(&mut self, buf: &[u8], pcm: &mut Vec<i16>) -> Option<Meter> {
        let want = buf.len() / 8 + 2;
        if self.m.len() < want {
            for v in [&mut self.m, &mut self.s, &mut self.m57, &mut self.s57, &mut self.m48, &mut self.s48] {
                v.resize(want, 0.0);
            }
        }
        let mut k = 0;
        let mut reading = None;
        for s in buf.as_chunks::<2>().0 {
            let (i, q) = iq(s);
            let (c, sn) = self.nco.sample();
            let Some((zi, zq)) = self.chan.push(i * c - q * sn, i * sn + q * c) else { continue };
            // Meters.
            let p = zi * zi + zq * zq;
            self.sum += f64::from(p.sqrt());
            self.sum2 += f64::from(p);
            self.n += 1;
            if self.n >= MPX_RATE / 4 {
                reading = Some(self.read_meter());
            }
            // Discriminator: the angle of z·conj(last).
            let (li, lq) = self.last;
            let mpx = (zq * li - zi * lq).atan2(zi * li + zq * lq) / FULL;
            self.mean += f64::from(mpx);
            self.last = (zi, zq);
            // Pilot: correlate, lowpass, and its unit phasor now and then.
            let (oc, os) = PILOT[self.pn];
            self.pn = if self.pn == 11 { 0 } else { self.pn + 1 };
            self.pz.0 += 0.001 * (mpx * oc - self.pz.0);
            self.pz.1 += 0.001 * (mpx * os - self.pz.1);
            if self.n & 63 == 0 {
                let a = (self.pz.0 * self.pz.0 + self.pz.1 * self.pz.1).sqrt().max(1e-9);
                self.pu = (-self.pz.1 / a, self.pz.0 / a); // j·pz/|pz|: e^{jφ}
            }
            // The pilot's phasor: conj(table)·e^{jφ}; sin 2θ = 2 Re Im.
            let (pr, pi) = (oc * self.pu.0 + os * self.pu.1, oc * self.pu.1 - os * self.pu.0);
            self.m[k] = mpx;
            self.s[k] = 2.0 * mpx * 2.0 * pr * pi;
            k += 1;
            self.rds.push(mpx);
        }
        let n57 = self.dm.process(&self.m[..k], &mut self.m57);
        self.ds.process(&self.s[..k], &mut self.s57);
        let n48 = self.rm.process(&self.m57[..n57], &mut self.m48);
        self.rs.process(&self.s57[..n57], &mut self.s48);
        // Blend and mute follow the meter smoothly.
        let blend_to = if self.meter.pilot > 0.03 { ((self.meter.cnr - 15.0) / 10.0).clamp(0.0, 1.0) } else { 0.0 };
        let gain_to = ((self.meter.cnr - 4.0) / 6.0).clamp(0.0, 1.0);
        for j in 0..n48 {
            self.blend += 0.0005 * (blend_to - self.blend);
            self.gain += 0.0005 * (gain_to - self.gain);
            let (m, s) = (self.m48[j], self.s48[j] * self.blend);
            let (l, r) = (self.de.0.next(m + s), self.de.1.next(m - s));
            let mut out = [l, r];
            for (o, d) in out.iter_mut().zip(self.dc.iter_mut()) {
                // DC block (a frequency error is DC in the multiplex): y = x - x1 + 0.9995 y1.
                let y = *o - d.0 + 0.9995 * d.1;
                *d = (*o, y);
                *o = y;
            }
            for o in out {
                pcm.push((o * self.gain * 1.1 * 32767.0).clamp(-32767.0, 32767.0) as i16);
            }
        }
        reading
    }

    fn read_meter(&mut self) -> Meter {
        let n = f64::from(self.n);
        let (mean, p) = (self.sum / n, self.sum2 / n);
        let var = (p - mean * mean).max(1e-12);
        let pilot = 2.0 * (self.pz.0 * self.pz.0 + self.pz.1 * self.pz.1).sqrt();
        let offset = (self.mean / n * 75_000.0) as f32;
        self.meter = Meter { level: (10.0 * p.max(1e-12).log10()) as f32, cnr: ((10.0 * (mean * mean / (2.0 * var)).log10()) as f32).clamp(-10.0, 60.0), pilot, blend: self.blend, offset };
        (self.sum, self.sum2, self.mean, self.n) = (0.0, 0.0, 0.0, 0);
        self.meter
    }
}
