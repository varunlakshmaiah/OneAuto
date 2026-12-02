// SPDX-License-Identifier: GPL-3.0-or-later
//! The general-coverage receiver (docs/design/radio-design.md §12, the emergency and off-grid receiving): any frequency the
//! dongle reaches, tuned by hand, with narrow FM, single sideband (upper or lower) or AM (crate::am's), and a squelch.
//! From 240 kS/s of 8-bit I/Q to 48 kHz audio, f32, its buffers made once.
//!
//! - Narrow FM (12.5 and 25 kHz channels: marine VHF, amateur, weather): ±8 kHz channel, a polar discriminator scaled
//!   to 5 kHz deviation, a 3 kHz audio lowpass.
//! - SSB: the wanted side moved to 0 Hz (±1.7 kHz), a ±1.35 kHz lowpass, moved back: 300 to 3050 Hz of audio; an
//!   automatic gain on the peak envelope (fast attack, slow release).
//! - The squelch: the channel's power over the noise in it, the noise measured beside the channel (the 48 kHz band
//!   outside it, scaled to the channel's width); shut below the setting (dB; 0 is always open).

use crate::am::AmRx;
use crate::arbiter::Demod;
use crate::dsp::{CDecim, lowpass};
use crate::rx::iq;
use crate::synth::Osc;

pub const IN_RATE: u32 = crate::arbiter::NARROW_RATE;
pub const AUDIO_RATE: u32 = 48_000;
/// SSB's shift: the middle of the 300 to 3050 Hz voice band.
const SHIFT: f64 = 1_700.0;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Meter {
    pub level: f32,
    /// The channel's power over its noise floor, dB.
    pub snr: f32,
    pub open: bool,
}

pub struct GeneralRx {
    demod: Demod,
    am: Option<AmRx>,
    nco: Osc,
    dec: CDecim,
    chan: CDecim,
    shift: Osc,
    back: Osc,
    last: (f32, f32),
    audio_lp: f32,
    peak: f32,
    // The squelch.
    pub squelch_db: f32,
    power: f32,
    wide: f32,
    /// The channel's share of the 48 kHz band.
    share: f32,
    open: f32,
    // The meter.
    sum: f64,
    n: u32,
    meter: Meter,
    am_pcm: Vec<i16>,
}

impl GeneralRx {
    pub fn new(offset: f64, demod: Demod, squelch_db: f32) -> Self {
        let rate = f64::from(AUDIO_RATE);
        let side = if demod == Demod::Lsb { -1.0 } else { 1.0 };
        let cut = match demod {
            Demod::Nfm => 8_000.0,
            _ => 1_350.0,
        };
        GeneralRx {
            demod,
            am: (demod == Demod::Am).then(|| AmRx::new(offset)),
            nco: Osc::new(-offset, f64::from(IN_RATE)),
            // Wide (18 kHz, flat to ±16) so the noise beside the channel is measured: the squelch's reference.
            dec: CDecim::new(lowpass(48, 18_000.0, f64::from(IN_RATE)), 5),
            chan: CDecim::new(lowpass(127, cut, rate), 1),
            shift: Osc::new(-side * SHIFT, rate),
            back: Osc::new(side * SHIFT, rate),
            last: (1.0, 0.0),
            audio_lp: 0.0,
            peak: 1e-3,
            squelch_db,
            power: 1e-9,
            wide: 1e-9,
            share: (2.0 * cut / rate) as f32,
            open: 0.0,
            sum: 0.0,
            n: 0,
            meter: Meter::default(),
            am_pcm: Vec::new(),
        }
    }

    pub fn meter(&self) -> Meter {
        self.meter
    }

    /// One chunk: its audio appended to `pcm` (interleaved stereo); a meter reading when one is due.
    pub fn process(&mut self, buf: &[u8], pcm: &mut Vec<i16>) -> Option<Meter> {
        if let Some(am) = self.am.as_mut() {
            // AM: crate::am's receiver, gated by the squelch on its own meter.
            self.am_pcm.clear();
            let m = am.process(buf, &mut self.am_pcm);
            if let Some(m) = m {
                let open = self.squelch_db <= 0.0 || m.cnr >= self.squelch_db;
                self.meter = Meter { level: m.level, snr: m.cnr, open };
            }
            let open = self.meter.open;
            pcm.extend(self.am_pcm.iter().map(|&s| if open { s } else { 0 }));
            return m.map(|_| self.meter);
        }
        let mut reading = None;
        for s in buf.as_chunks::<2>().0 {
            let (i, q) = iq(s);
            let (c, sn) = self.nco.sample();
            let Some((a, b)) = self.dec.push(i * c - q * sn, i * sn + q * c) else { continue };
            self.wide += 0.001 * (a * a + b * b - self.wide);
            // SSB: the wanted side to 0 Hz before the channel filter.
            let (a, b) = if self.demod == Demod::Nfm {
                (a, b)
            } else {
                let (c, s) = self.shift.sample();
                (a * c - b * s, a * s + b * c)
            };
            let Some((zi, zq)) = self.chan.push(a, b) else { continue };
            let p = zi * zi + zq * zq;
            // The squelch: the channel's power (about 20 ms) over the noise beside it, scaled to the channel.
            self.power += 0.001 * (p - self.power);
            let noise = ((self.wide - self.power).max(1e-12) / (1.0 - self.share)) * self.share;
            let snr = 10.0 * (self.power / noise).max(1e-12).log10();
            let open_to = if self.squelch_db <= 0.0 || snr >= self.squelch_db { 1.0 } else { 0.0 };
            self.open += 0.002 * (open_to - self.open);
            self.sum += f64::from(p);
            self.n += 1;
            if self.n >= AUDIO_RATE / 4 {
                let level = (10.0 * (self.sum / f64::from(self.n)).max(1e-12).log10()) as f32;
                self.meter = Meter { level, snr, open: open_to > 0.5 };
                (self.sum, self.n) = (0.0, 0);
                reading = Some(self.meter);
            }
            let x = match self.demod {
                Demod::Nfm => {
                    let (li, lq) = self.last;
                    self.last = (zi, zq);
                    let d = (zq * li - zi * lq).atan2(zi * li + zq * lq) / (std::f32::consts::TAU * 5_000.0 / AUDIO_RATE as f32);
                    self.audio_lp += 0.33 * (d - self.audio_lp); // about 3 kHz
                    self.audio_lp * 0.5
                }
                _ => {
                    let (c, s) = self.back.sample();
                    let y = zi * c - zq * s;
                    let e = y.abs();
                    self.peak = if e > self.peak { self.peak + 0.01 * (e - self.peak) } else { self.peak * 0.999_95 };
                    0.5 * y / self.peak.max(1e-4)
                }
            };
            let v = (x * self.open * 32767.0).clamp(-32767.0, 32767.0) as i16;
            pcm.extend([v, v]);
        }
        reading
    }
}
