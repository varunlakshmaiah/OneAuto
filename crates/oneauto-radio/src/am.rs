// SPDX-License-Identifier: GPL-3.0-or-later
//! The narrow receiver: AM broadcast (medium and short wave) from 240 kS/s of 8-bit I/Q, in process, f32, its buffers
//! made once: 48 kHz audio out (the same on both channels).
//!
//! 1. The station mixed to 0 Hz and decimated by 5 to 48 kHz (a 32-tap lowpass: only what would alias into the
//!    channel must go), then the channel filter at 48 kHz (±4.5 kHz: India's 9 kHz raster).
//! 2. Demodulation, synchronous: a second-order PLL locks to the carrier (it pulls in a tuning error of a few hundred
//!    Hz) and the audio is the in-phase part, which fades less than the envelope; while it is not locked, the envelope.
//! 3. Automatic gain: divided by the carrier's level (a slow average), so a weak and a strong station play alike;
//!    the carrier's DC removed; a soft mute when there is no carrier above the noise.

use crate::dsp::{CDecim, lowpass};
use crate::rx::iq;
use crate::synth::{Osc, fast_cis, wrap};

pub const IN_RATE: u32 = crate::arbiter::NARROW_RATE;
pub const AUDIO_RATE: u32 = 48_000;

/// The receiver's meter, each quarter second.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Meter {
    /// The channel's power in dBFS.
    pub level: f32,
    /// The carrier over the channel's noise, dB.
    pub cnr: f32,
    /// The PLL holds the carrier.
    pub locked: bool,
}

pub struct AmRx {
    nco: Osc,
    dec: CDecim,
    chan: CDecim,
    // The PLL.
    phase: f32,
    freq: f32,
    lock: f32,
    // The AGC's carrier level, the DC block, the mute.
    carrier: f32,
    dc: f32,
    gain: f32,
    // The meter.
    sum: f64,
    sum2: f64,
    sum_i: f64,
    sum_q2: f64,
    n: u32,
    meter: Meter,
}

impl AmRx {
    /// The station `offset` Hz from the dongle's centre.
    pub fn new(offset: f64) -> Self {
        AmRx {
            nco: Osc::new(-offset, f64::from(IN_RATE)),
            dec: CDecim::new(lowpass(32, 12_000.0, f64::from(IN_RATE)), 5),
            chan: CDecim::new(lowpass(127, 4_500.0, f64::from(AUDIO_RATE)), 1),
            phase: 0.0,
            freq: 0.0,
            lock: 0.0,
            carrier: 1e-3,
            dc: 0.0,
            gain: 0.0,
            sum: 0.0,
            sum2: 0.0,
            sum_i: 0.0,
            sum_q2: 0.0,
            n: 0,
            meter: Meter::default(),
        }
    }

    /// Another station in the same window.
    pub fn retune(&mut self, offset: f64) {
        self.nco = Osc::new(-offset, f64::from(IN_RATE));
        (self.phase, self.freq, self.lock, self.n, self.sum, self.sum2, self.sum_i, self.sum_q2) = (0.0, 0.0, 0.0, 0, 0.0, 0.0, 0.0, 0.0);
    }

    pub fn meter(&self) -> Meter {
        self.meter
    }

    /// One chunk: its audio appended to `pcm` (interleaved stereo); a meter reading when one is due.
    pub fn process(&mut self, buf: &[u8], pcm: &mut Vec<i16>) -> Option<Meter> {
        let mut reading = None;
        for s in buf.as_chunks::<2>().0 {
            let (i, q) = iq(s);
            let (c, sn) = self.nco.sample();
            let Some((a, b)) = self.dec.push(i * c - q * sn, i * sn + q * c) else { continue };
            let Some((zi, zq)) = self.chan.push(a, b) else { continue };
            let mag = (zi * zi + zq * zq).sqrt();
            // The PLL: rotate by -φ; the error is the angle left.
            let (pc, ps) = fast_cis(self.phase);
            let (ii, qq) = (zi * pc + zq * ps, zq * pc - zi * ps);
            self.sum += f64::from(mag);
            self.sum2 += f64::from(mag * mag);
            self.sum_i += f64::from(ii);
            self.sum_q2 += f64::from(qq * qq);
            self.n += 1;
            if self.n >= AUDIO_RATE / 4 {
                reading = Some(self.read_meter());
            }
            let err = qq.atan2(ii);
            self.freq = (self.freq + 0.000_02 * err).clamp(-0.1, 0.1);
            self.phase = wrap(self.phase + self.freq + 0.01 * err);
            self.lock += 0.0005 * ((ii / mag.max(1e-9)) - self.lock);
            let locked = self.lock > 0.8;
            // In phase while locked, else the envelope; the carrier's level the gain's reference.
            let x = if locked { ii } else { mag };
            self.carrier += 0.0002 * (x.abs() - self.carrier);
            let y = x / self.carrier.max(1e-6) - 1.0;
            self.dc += 0.0005 * (y - self.dc);
            let gain_to = ((self.meter.cnr - 6.0) / 6.0).clamp(0.0, 1.0);
            self.gain += 0.0005 * (gain_to - self.gain);
            let v = ((y - self.dc) * self.gain * 0.5 * 32767.0).clamp(-32767.0, 32767.0) as i16;
            pcm.extend([v, v]);
        }
        reading
    }

    fn read_meter(&mut self) -> Meter {
        let n = f64::from(self.n);
        let (mean, p) = (self.sum / n, self.sum2 / n);
        // Locked, the quadrature part is the noise alone and the in-phase mean the carrier; else the envelope's spread
        // (which the programme also moves: a low figure).
        let locked = self.lock > 0.8;
        let cnr = if locked {
            let i = self.sum_i / n;
            10.0 * (i * i / (2.0 * self.sum_q2 / n).max(1e-12)).log10()
        } else {
            10.0 * (mean * mean / (2.0 * (p - mean * mean).max(1e-12))).log10()
        };
        self.meter = Meter { level: (10.0 * p.max(1e-12).log10()) as f32, cnr: (cnr as f32).clamp(-10.0, 60.0), locked };
        (self.sum, self.sum2, self.sum_i, self.sum_q2, self.n) = (0.0, 0.0, 0.0, 0.0, 0);
        self.meter
    }
}
