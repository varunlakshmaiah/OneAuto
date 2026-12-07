// SPDX-License-Identifier: GPL-3.0-or-later
//! The in-process receiver: what the engine does with raw I/Q in an in-process mode. FM (crate::fm) plays and says
//! what RDS sends; AM (crate::am) plays medium and short wave; the other
//! in-process modes report the signal level until their receivers are built.

use crate::arbiter::{Mode, Profile};
use crate::engine::{Out, pcm_buf, recycle};
use crate::am::AmRx;
use crate::fm::FmRx;
use crate::general::GeneralRx;
use crate::proto::{Cmd, Event};
use crate::aprs::AprsRx;
use crate::sonde::SondeRx;

/// A signal report this often (in input samples: a quarter of a second).
const REPORT_DIV: u32 = 4;

pub struct Rx {
    mode: Option<Mode>,
    profile: Option<Profile>,
    fm: Option<FmRx>,
    am: Option<AmRx>,
    general: Option<GeneralRx>,
    /// The hobby decoders: APRS taps the general receiver's audio; the sonde's is its own receiver.
    aprs: Option<AprsRx>,
    sonde: Option<SondeRx>,
    /// DRM: the decoder's input (crate::drm), made at `set` from `drm_tx` (the engine hands it the FIFO's writer).
    drm: Option<crate::drm::Feed>,
    pub drm_tx: Option<std::sync::mpsc::SyncSender<Vec<u8>>>,
    /// The general receiver's squelch, dB over the noise (0 open).
    squelch: f32,
    /// FM de-emphasis in µs.
    deemph: u32,
    power: f64,
    n: u32,
    aprs_frames: u32,
}

impl Default for Rx {
    fn default() -> Self {
        Rx { mode: None, profile: None, fm: None, am: None, general: None, aprs: None, sonde: None, drm: None, drm_tx: None, squelch: 10.0, deemph: 50, power: 0.0, n: 0, aprs_frames: 0 }
    }
}

/// One 8-bit I/Q sample pair as rtl_sdr gives it (offset binary) to f32 in -1..1.
#[inline]
pub fn iq(b: &[u8; 2]) -> (f32, f32) {
    ((f32::from(b[0]) - 127.5) / 127.5, (f32::from(b[1]) - 127.5) / 127.5)
}

impl Rx {
    /// A new mode or frequency; in the same window, a digital retune.
    pub fn set(&mut self, mode: Mode, p: Profile) {
        let same = self.profile == Some(p);
        match mode {
            Mode::Fm { hz } => {
                let off = f64::from(hz) - f64::from(p.hz);
                match self.fm.as_mut() {
                    Some(f) if same => f.retune(off),
                    _ => self.fm = Some(FmRx::new(off, self.deemph)),
                }
            }
            Mode::Am { hz } => {
                self.fm = None;
                let off = f64::from(hz) - f64::from(p.hz);
                match self.am.as_mut() {
                    Some(a) if same => a.retune(off),
                    _ => self.am = Some(AmRx::new(off)),
                }
            }
            _ => (self.fm, self.am) = (None, None),
        }
        if !matches!(mode, Mode::Am { .. }) {
            self.am = None;
        }
        // The general receiver: a new one at each channel (its filters differ by demodulator).
        self.general = match mode {
            Mode::General { hz, demod } => Some(GeneralRx::new(f64::from(hz) - f64::from(p.hz), demod, self.squelch)),
            // APRS: narrow FM with the squelch open (the decoder needs the noise too).
            Mode::Aprs { hz } => Some(GeneralRx::new(f64::from(hz) - f64::from(p.hz), crate::arbiter::Demod::Nfm, 0.0)),
            _ => None,
        };
        self.drm = match (mode, self.drm_tx.take()) {
            (Mode::Drm { hz }, Some(tx)) => Some(crate::drm::Feed::new(f64::from(hz) - f64::from(p.hz), tx)),
            _ => None,
        };
        self.aprs = matches!(mode, Mode::Aprs { .. }).then(AprsRx::default);
        self.sonde = match mode {
            Mode::Sonde { hz } => Some(SondeRx::new(f64::from(hz) - f64::from(p.hz))),
            _ => None,
        };
        (self.mode, self.profile) = (Some(mode), Some(p));
    }

    /// The DRM decoder is gone: its feed stops (the receiver goes on measuring).
    pub fn drm_off(&mut self) {
        (self.drm, self.drm_tx) = (None, None);
    }

    /// Nothing in process any more.
    pub fn clear(&mut self) {
        (self.mode, self.profile, self.fm, self.am, self.general, self.aprs, self.sonde) = (None, None, None, None, None, None, None);
        (self.drm, self.drm_tx) = (None, None);
    }

    /// The FM carrier's offset from where it is tuned, in Hz (the calibration's frequency correction).
    pub fn fm_offset(&self) -> f32 {
        self.fm.as_ref().map_or(0.0, |f| f.meter().offset)
    }

    /// The commands the receiver itself answers.
    pub fn cmd(&mut self, c: Cmd) {
        if let Cmd::Squelch(db) = c {
            self.squelch = db;
            if let Some(g) = self.general.as_mut() {
                g.squelch_db = db;
            }
        }
        if let Cmd::Deemph(us) = c {
            self.deemph = us;
            if let Some(f) = self.fm.as_mut() {
                f.deemphasis(us);
            }
        }
    }

    pub fn feed(&mut self, buf: &[u8], out: &mut dyn FnMut(Out)) {
        let (Some(mode), Some(p)) = (self.mode, self.profile) else { return };
        let hz = mode.hz().unwrap_or(p.hz);
        if let Some(f) = self.fm.as_mut() {
            let mut pcm = pcm_buf();
            if let Some(m) = f.process(buf, &mut pcm) {
                out(Out::Line(Event::Signal { hz, level: m.level, snr: m.cnr, stereo: (m.blend * 100.0).round() as u8 }.encode()));
            }
            for r in f.rds.take() {
                out(Out::Line(Event::Rds(r).encode()));
            }
            if pcm.is_empty() { recycle(pcm) } else { out(Out::Pcm(pcm)) }
            return;
        }
        if let Some(g) = self.general.as_mut() {
            let mut pcm = pcm_buf();
            if let Some(m) = g.process(buf, &mut pcm) {
                // The stereo field says whether the squelch is open (100) or shut (0).
                out(Out::Line(Event::Signal { hz, level: m.level, snr: m.snr, stereo: if m.open { 100 } else { 0 } }.encode()));
            }
            if let Some(a) = self.aprs.as_mut() {
                let mut heard = Vec::new();
                for s in pcm.as_chunks::<2>().0 {
                    a.push(f32::from(s[0]) / 16384.0, &mut heard);
                }
                for st in heard {
                    out(Out::Line(Event::Station(st).encode()));
                }
                if a.heard() != self.aprs_frames {
                    self.aprs_frames = a.heard();
                    out(Out::Line(Event::Frames { heard: a.heard(), ok: a.frames }.encode()));
                }
            }
            if pcm.is_empty() { recycle(pcm) } else { out(Out::Pcm(pcm)) }
            return;
        }
        if let Some(sd) = self.sonde.as_mut() {
            let mut fixes = Vec::new();
            let (before, level) = (sd.heard, sd.level);
            sd.feed(buf, &mut fixes);
            for f in fixes {
                out(Out::Line(Event::Sonde(f).encode()));
            }
            if sd.heard != before {
                out(Out::Line(Event::Frames { heard: sd.heard, ok: sd.decoded }.encode()));
            }
            if sd.level != level {
                // No noise figure for a sonde: a negative snr means "none" (the page shows the level only).
                out(Out::Line(Event::Signal { hz, level: sd.level, snr: -1.0, stereo: 0 }.encode()));
            }
            return;
        }
        if let Some(a) = self.am.as_mut() {
            let mut pcm = pcm_buf();
            if let Some(m) = a.process(buf, &mut pcm) {
                out(Out::Line(Event::Signal { hz, level: m.level, snr: m.cnr, stereo: 0 }.encode()));
            }
            if pcm.is_empty() { recycle(pcm) } else { out(Out::Pcm(pcm)) }
            return;
        }
        if let Some(d) = self.drm.as_mut() {
            d.push(buf);
        }
        for s in buf.as_chunks::<2>().0 {
            let (i, q) = iq(s);
            self.power += f64::from(i * i + q * q);
            self.n += 1;
            if self.n >= p.rate / REPORT_DIV {
                let level = (10.0 * (self.power / f64::from(self.n)).max(1e-12).log10()) as f32;
                (self.power, self.n) = (0.0, 0);
                out(Out::Line(Event::Signal { hz, level, snr: 0.0, stereo: 0 }.encode()));
            }
        }
    }
}
