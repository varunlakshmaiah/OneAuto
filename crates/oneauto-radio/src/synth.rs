// SPDX-License-Identifier: GPL-3.0-or-later
//! The synthetic transmitters (the tests' and the demo's): each makes one station's complex baseband at its offset
//! from the dongle's centre, amplitude 1, at the dongle's rate. crate::sim sums them over a noise floor and quantises
//! to the dongle's 8 bits.
//!
//! - FM broadcast: the stereo multiplex (L+R; the 19 kHz pilot at 9%; L-R on a 38 kHz suppressed carrier; RDS at
//!   57 kHz, 4%, biphase-coded groups 0A, 2A and 4A from crate::rds), pre-emphasised (50 µs), at 75 kHz deviation.
//!   A mono station sends L+R and RDS only.
//! - AM: the carrier, 80% modulated.
//! - A tone: the plain carrier (the spectrum view's, a calibration reference).
//! - Narrow FM (5 kHz deviation) and single sideband, for the general receiver.
//!
//! Oscillators are rotating phasors and the carrier's phase a fast sine, so a station costs a few multiplications a
//! sample: the demo runs at the real rate on the Pi.

use std::f32::consts::{PI, TAU};

use crate::rds;
use crate::sim::{Kind, Station};

/// sin(x) for x in [-π, π], within 0.001 (spurs below the 8-bit samples' own noise).
#[inline]
pub fn fast_sin(x: f32) -> f32 {
    let y = 1.273_239_5 * x - 0.405_284_73 * x * x.abs();
    0.225 * (y * y.abs() - y) + y
}

/// A phase wrapped into [-π, π].
#[inline]
pub fn wrap(p: f32) -> f32 {
    if p > PI { p - TAU } else if p < -PI { p + TAU } else { p }
}

/// (cos, sin) of a phase in [-π, π].
#[inline]
pub fn fast_cis(p: f32) -> (f32, f32) {
    (fast_sin(wrap(p + PI / 2.0)), fast_sin(p))
}

/// A unit phasor turning at a fixed frequency.
#[derive(Clone, Copy)]
pub struct Osc {
    re: f32,
    im: f32,
    w_re: f32,
    w_im: f32,
    n: u32,
}

impl Osc {
    pub fn new(hz: f64, rate: f64) -> Self {
        let w = std::f64::consts::TAU * hz / rate;
        Osc { re: 1.0, im: 0.0, w_re: w.cos() as f32, w_im: w.sin() as f32, n: 0 }
    }
    /// (cos, sin) now, then a step.
    #[inline]
    pub fn sample(&mut self) -> (f32, f32) {
        let out = (self.re, self.im);
        (self.re, self.im) = (self.re * self.w_re - self.im * self.w_im, self.re * self.w_im + self.im * self.w_re);
        self.n += 1;
        if self.n & 1023 == 0 {
            let g = 1.0 / (self.re * self.re + self.im * self.im).sqrt();
            (self.re, self.im) = (self.re * g, self.im * g);
        }
        out
    }
}

/// What a station plays: two tones (left, right; 0 Hz is silence), or a little melody (the demo's).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Programme {
    Tones { left: f32, right: f32 },
    Melody(u8),
}

/// The programme's audio, left and right, each within ±0.4.
struct Audio {
    prog: Programme,
    rate: f32,
    l: Osc,
    r: Osc,
    t: u32,
    note: u32,
}

/// A pentatonic scale over two octaves.
const NOTES: [f32; 10] = [262.0, 294.0, 330.0, 392.0, 440.0, 523.0, 587.0, 659.0, 784.0, 880.0];

impl Audio {
    fn new(prog: Programme, rate: u32) -> Self {
        let (l, r) = match prog {
            Programme::Tones { left, right } => (left, right),
            Programme::Melody(_) => (NOTES[0], NOTES[2]),
        };
        Audio { prog, rate: rate as f32, l: Osc::new(f64::from(l), f64::from(rate)), r: Osc::new(f64::from(r), f64::from(rate)), t: 0, note: u32::MAX }
    }

    #[inline]
    fn sample(&mut self) -> (f32, f32) {
        match self.prog {
            Programme::Tones { left, right } => {
                let (l, r) = (self.l.sample().1, self.r.sample().1);
                (if left > 0.0 { 0.4 * l } else { 0.0 }, if right > 0.0 { 0.4 * r } else { 0.0 })
            }
            Programme::Melody(seed) => {
                // A note every 0.3 s, chosen by a hash of its number; the right channel a third above; an envelope.
                let per = (0.3 * self.rate) as u32;
                let n = self.t / per;
                if n != self.note {
                    self.note = n;
                    let h = (n.wrapping_mul(2_654_435_761) ^ u32::from(seed).wrapping_mul(40_503)) >> 7;
                    let i = (h % 8) as usize;
                    self.l = Osc::new(f64::from(NOTES[i]), f64::from(self.rate));
                    self.r = Osc::new(f64::from(NOTES[i + 2]), f64::from(self.rate));
                }
                let env = 1.0 - (self.t % per) as f32 / per as f32 * 0.8;
                self.t = self.t.wrapping_add(1);
                (0.4 * env * self.l.sample().1, 0.3 * env * self.r.sample().1)
            }
        }
    }
}

/// FM broadcast's pre-emphasis (the receiver's de-emphasis undoes it): y = x + τ·dx/dt.
struct PreEmphasis {
    k: f32,
    last: f32,
}

impl PreEmphasis {
    fn new(us: u32, rate: u32) -> Self {
        PreEmphasis { k: us as f32 * 1e-6 * rate as f32, last: 0.0 }
    }
    #[inline]
    fn next(&mut self, x: f32) -> f32 {
        let y = x + self.k * (x - self.last);
        self.last = x;
        y
    }
}

/// The RDS waveform: biphase symbols of the differentially coded bits, each chip a half sine.
struct RdsWave {
    enc: rds::Encoder,
    /// Samples per chip (half a bit), and where in the chip we are.
    per_chip: f64,
    at: f64,
    chip: u8,
    /// The coded level of the current bit and of the last.
    level: bool,
}

impl RdsWave {
    fn new(enc: rds::Encoder, rate: u32) -> Self {
        RdsWave { enc, per_chip: f64::from(rate) / (2.0 * rds::BIT_RATE), at: 0.0, chip: 1, level: false }
    }

    #[inline]
    fn next(&mut self) -> f32 {
        if self.at >= self.per_chip {
            self.at -= self.per_chip;
            self.chip ^= 1;
            if self.chip == 0 {
                // A new bit: differential coding (a 1 changes the level), then biphase.
                self.level ^= self.enc.next_bit();
            }
        }
        let shape = fast_sin((self.at / self.per_chip) as f32 * PI);
        self.at += 1.0;
        let sign = if self.level == (self.chip == 0) { 1.0 } else { -1.0 };
        sign * shape
    }
}

pub struct Fm {
    audio: Audio,
    pre: (PreEmphasis, PreEmphasis),
    pilot: Osc,
    rds: Option<RdsWave>,
    stereo: bool,
    /// Radians a sample per unit of the multiplex (75 kHz), and the carrier's offset.
    dev: f32,
    step: f32,
    phase: f32,
}

impl Fm {
    /// `unix` the station's clock (RDS CT); `deviation` 75 kHz for broadcast, 5 kHz for narrow FM (no pilot, no RDS).
    pub fn new(st: &Station, prog: Programme, offset: f64, rate: u32, unix: i64, deviation: f32) -> Self {
        let broadcast = deviation > 20_000.0;
        let enc = rds::Encoder::new(rds::Station { pi: st.pi, pty: st.pty, ps: st.ps.into(), rt: st.rt.into() }, unix, 330);
        Fm {
            audio: Audio::new(prog, rate),
            pre: (PreEmphasis::new(if broadcast { 50 } else { 0 }, rate), PreEmphasis::new(if broadcast { 50 } else { 0 }, rate)),
            pilot: Osc::new(19_000.0, f64::from(rate)),
            rds: (broadcast && st.pi != 0).then(|| RdsWave::new(enc, rate)),
            stereo: broadcast && st.stereo,
            dev: TAU * deviation / rate as f32,
            step: (std::f64::consts::TAU * offset / f64::from(rate)) as f32,
            phase: 0.0,
        }
    }

    /// The next multiplex sample (75 kHz deviation is 1.0).
    #[inline]
    pub fn mpx(&mut self) -> f32 {
        let (l, r) = self.audio.sample();
        let (l, r) = (self.pre.0.next(l), self.pre.1.next(r));
        let (c, s) = self.pilot.sample();
        let rds = self.rds.as_mut().map_or(0.0, |w| w.next() * s * (3.0 - 4.0 * s * s)); // sin 3θ
        if self.stereo {
            let s2 = 2.0 * s * c; // sin 2θ
            0.9 * ((l + r) * 0.5 + (l - r) * 0.5 * s2) + 0.09 * s + 0.04 * rds
        } else {
            0.9 * (l + r) * 0.5 + 0.04 * rds
        }
    }

    #[inline]
    pub fn sample(&mut self) -> (f32, f32) {
        let m = self.mpx();
        self.phase = wrap(self.phase + self.step + self.dev * m);
        fast_cis(self.phase)
    }
}

/// AM (and, with `side`, single sideband: +1 upper, -1 lower, by the phasing method with a 90° shift of the tones).
pub struct Am {
    audio: Audio,
    carrier: Osc,
    side: i8,
    /// The quadrature tones for SSB.
    q: Audio,
}

impl Am {
    pub fn new(prog: Programme, offset: f64, rate: u32, side: i8) -> Self {
        let mut q = Audio::new(prog, rate);
        // The Hilbert transform of a tone: a quarter period behind (three quarters ahead), so i + jq is the upper
        // sideband (for tones; the melody's is close enough).
        let f = match prog {
            Programme::Tones { left, .. } => left,
            Programme::Melody(_) => NOTES[0],
        };
        for _ in 0..(rate as f32 / f * 0.75) as u32 {
            q.sample();
        }
        Am { audio: Audio::new(prog, rate), carrier: Osc::new(offset, f64::from(rate)), side, q }
    }

    #[inline]
    pub fn sample(&mut self) -> (f32, f32) {
        let (c, s) = self.carrier.sample();
        let a = self.audio.sample().0;
        if self.side == 0 {
            let env = (1.0 + 2.0 * a) / 1.8; // 80% at the audio's 0.4 peak
            (env * c, env * s)
        } else {
            // (a + j·â)·e^{jωt} is the upper sideband; its conjugate's the lower.
            let (i, q) = (2.0 * a, 2.0 * self.q.sample().0 * f32::from(self.side));
            (i * c - q * s, i * s + q * c)
        }
    }
}

/// A looped data baseband (APRS audio, a sonde's bits) at 48 kHz, frequency modulated.
pub struct Data {
    loop_: Vec<f32>,
    dev: f32,
    step: f32,
    phase: f32,
    /// Samples made so far, and the output rate (the loop's position is exact integer arithmetic).
    k: u64,
    rate: u64,
}

impl Data {
    pub fn new(loop_: Vec<f32>, deviation: f32, offset: f64, rate: u32) -> Self {
        Data { loop_, dev: TAU * deviation / rate as f32, step: (std::f64::consts::TAU * offset / f64::from(rate)) as f32, phase: 0.0, k: 0, rate: u64::from(rate) }
    }
    #[inline]
    pub fn sample(&mut self) -> (f32, f32) {
        let m = self.loop_[(self.k * 48_000 / self.rate) as usize % self.loop_.len()];
        self.k += 1;
        self.phase = wrap(self.phase + self.step + self.dev * m);
        fast_cis(self.phase)
    }
}

/// The APRS station's loop: three position reports a few seconds apart, with silence between.
fn aprs_loop() -> Vec<f32> {
    let mut v = vec![0.0; 24_000];
    for (i, info) in [&b"!1305.20N/08016.00E>OneAuto demo car"[..], b"=1258.10N/07738.50E-Demo home station", b"!1301.50N/08017.20E#Demo relay"].iter().enumerate() {
        let call = ["VU3DEM-9", "VU2HOM", "VU3REL-1"][i];
        v.extend(crate::aprs::modulate(&crate::aprs::ax25(call, "APRS", &["WIDE1-1"], info), 25).iter().map(|x| 0.7 * x));
        v.extend(vec![0.0; 48_000]);
    }
    v
}

/// The sonde's loop: three frames a second apart, climbing.
fn sonde_loop() -> Vec<f32> {
    let mut v = Vec::new();
    for i in 0..3u16 {
        let fix = crate::sonde::Fix { serial: "N1230001".into(), frame: 100 + i, lat: 13.2 + 0.001 * f64::from(i), lon: 80.3, alt_m: 9_000.0 + 25.0 * f64::from(i), climb: 5.0, sats: 10 };
        let mut f = crate::sonde::frame_samples(&crate::sonde::make_frame(&fix), 4_800);
        f.resize(48_000, 0.0);
        v.extend(f);
    }
    v
}

pub enum Tx {
    Fm(Box<Fm>),
    Am(Am),
    Tone(Osc),
    Data(Box<Data>),
}

impl Tx {
    /// A station's transmitter at `offset` Hz from the centre, at `rate`; `unix` its clock; `prog` what it plays (a
    /// melody of its own by default).
    pub fn new(st: &Station, offset: f64, rate: u32, unix: i64, prog: Option<Programme>) -> Tx {
        let prog = prog.unwrap_or(Programme::Melody((st.hz / 1000 % 251) as u8));
        match st.kind {
            Kind::Fm => Tx::Fm(Box::new(Fm::new(st, prog, offset, rate, unix, 75_000.0))),
            Kind::Am => Tx::Am(Am::new(prog, offset, rate, 0)),
            Kind::Nfm => Tx::Fm(Box::new(Fm::new(st, prog, offset, rate, unix, 5_000.0))),
            Kind::Usb => Tx::Am(Am::new(Programme::Tones { left: 1000.0, right: 0.0 }, offset, rate, 1)),
            Kind::Tone => Tx::Tone(Osc::new(offset, f64::from(rate))),
            Kind::Aprs => Tx::Data(Box::new(Data::new(aprs_loop(), 3_000.0, offset, rate))),
            Kind::Sonde => Tx::Data(Box::new(Data::new(sonde_loop(), 2_400.0, offset, rate))),
        }
    }

    #[inline]
    pub fn sample(&mut self) -> (f32, f32) {
        match self {
            Tx::Fm(f) => f.sample(),
            Tx::Am(a) => a.sample(),
            Tx::Tone(o) => o.sample(),
            Tx::Data(d) => d.sample(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fast_sine_is_close() {
        for i in -1000..=1000 {
            let x = i as f32 * PI / 1000.0;
            assert!((fast_sin(x) - x.sin()).abs() < 0.0011, "{x}");
        }
        let mut o = Osc::new(1000.0, 48_000.0);
        let v: Vec<(f32, f32)> = (0..48_000).map(|_| o.sample()).collect();
        assert!((v[47_999].0 - 1.0).abs() < 0.01 && (v[12].0 - (std::f32::consts::TAU * 12.0 / 48.0).cos()).abs() < 1e-4);
    }

    /// The multiplex has its parts where they belong: the pilot at 19 kHz, the stereo difference around 38 kHz, RDS
    /// around 57 kHz (measured by correlation over a second at 228 kHz).
    #[test]
    fn the_multiplex_has_pilot_stereo_and_rds() {
        let st = Station { hz: 98_300_000, db: 0.0, kind: Kind::Fm, ps: "DEMO FM", rt: "Hi", pty: 10, pi: 0x4103, stereo: true };
        let rate = 228_000;
        let mut f = Fm::new(&st, Programme::Tones { left: 1000.0, right: 0.0 }, 0.0, rate, 0, 75_000.0);
        let x: Vec<f32> = (0..rate).map(|_| f.mpx()).collect();
        let power_at = |hz: f64| {
            let (mut re, mut im) = (0.0f64, 0.0f64);
            for (n, v) in x.iter().enumerate() {
                let p = std::f64::consts::TAU * hz * n as f64 / f64::from(rate);
                re += f64::from(*v) * p.cos();
                im += f64::from(*v) * p.sin();
            }
            (re * re + im * im).sqrt() * 2.0 / x.len() as f64
        };
        assert!((power_at(19_000.0) - 0.09).abs() < 0.005, "pilot {}", power_at(19_000.0));
        assert!(power_at(1000.0) > 0.08, "L+R");
        assert!(power_at(37_000.0) > 0.08 && power_at(39_000.0) > 0.08, "L-R sidebands");
        assert!(power_at(38_000.0) < 0.005, "suppressed carrier");
        // RDS: with no programme, the multiplex times sin 3θ, averaged over each chip (96 samples), is the biphase
        // signal at half its 4 % (a half sine's mean is 2/π).
        let mut f = Fm::new(&st, Programme::Tones { left: 0.0, right: 0.0 }, 0.0, rate, 0, 75_000.0);
        let y: Vec<f32> = (0..rate as usize).map(|n| f.mpx() * (3.0 * std::f32::consts::TAU * 19_000.0 * n as f32 / rate as f32).sin()).collect();
        let chips: Vec<f32> = y.chunks(96).map(|c| c.iter().sum::<f32>() / 96.0).collect();
        let level = chips.iter().map(|c| c.abs()).sum::<f32>() / chips.len() as f32;
        assert!((level - 0.02 * 0.637).abs() < 0.003, "RDS {level}");
        let mono = Station { stereo: false, ..st };
        let mut f = Fm::new(&mono, Programme::Tones { left: 1000.0, right: 0.0 }, 0.0, rate, 0, 75_000.0);
        let peak = (0..rate).map(|_| f.mpx().abs()).fold(0.0f32, f32::max);
        assert!(peak < 1.0, "never over-deviates: {peak}");
    }
}
