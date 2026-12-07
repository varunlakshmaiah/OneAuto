// SPDX-License-Identifier: GPL-3.0-or-later
//! OneAuto's audio DSP, a stage between the mixer and the device: a 10-band parametric EQ with presets, per-channel
//! gain, delay (time alignment) and LR4 crossovers, loudness tied to the volume, and a limiter. It works on the
//! mixer's own format, interleaved i32 at 32-bit scale, in f64.
//!
//! Load tier 3: nothing of it exists until the audio thread plays its first period with the DSP setting on
//! (`Dsp::new`), and it goes again once switched off and faded out. Off, the default, the output is the mixer's
//! bit for bit. `process`, `set` and `set_rate` allocate nothing and take no lock.
//!
//! The filters are RBJ's cookbook biquads (`biquad`), the maths CamillaDSP uses. CamillaDSP itself is not linked:
//! its crate is a whole program (its own capture and playback threads, websocket, YAML, resampler, about 40
//! dependencies) where OneAuto needs a few hundred lines inside its own mixer's thread.

mod biquad;
mod callclean;
mod mic_eq;
mod settings;

pub use biquad::{BUTTERWORTH_Q, Biquad, Coefs};
pub use callclean::CallCleaner;
pub use mic_eq::{MicEq, Refused as MicEqRefused, Target as MicEqTarget, design as mic_eq_design, format_gains as mic_eq_format, measure as mic_eq_measure, parse_gains as mic_eq_parse};
pub use settings::{Band, CHANNEL_NAMES, CM_PER_MS, Channel, Cmd, DspSettings, FREQS, Field, Kind, MAX_USER_PRESETS, Preset, Range, Reset};

/// Output channels. More later: raise it, and add a routing matrix in front of the lines.
pub const CHANNELS: usize = 2;
pub const BANDS: usize = 10;
/// Per channel: 6.9 m of path difference, more than any car's.
pub const MAX_DELAY_MS: f64 = 20.0;
/// The delay lines are made for the highest rate, so a rate switch allocates nothing.
const MAX_RATE: f64 = 192_000.0;
/// Every change (on, off, a preset, a slider) crossfades over this long, so none clicks.
const FADE_MS: f64 = 20.0;
const RELEASE_MS: f64 = 100.0;
/// The mixer's full scale.
const SCALE: f64 = 2_147_483_648.0;
/// Each channel's sections: the bands, loudness's two shelves, then two each for the LR4 high- and low-pass.
const SECTIONS: usize = BANDS + 2 + 4;

/// Loudness (O-9): the extra bass and treble a quieter level needs to sound as balanced as a normal one, from the
/// equal-loudness contours of ISO 226:2003 with an 80-phon reference (a normal, fairly loud level). Below the
/// reference by `d` dB, the contours ask for about 0.5 dB more per dB at 31 Hz, 0.38 at 63 Hz, 0.28 at 125 Hz and
/// 0.16 at 250 Hz, and from 10 kHz up a little, relative to 1 kHz. A low shelf at 120 Hz (Q 0.4) of `0.54 d` dB and a
/// high shelf at 10 kHz (Q 1) of `0.16 d` dB fit them within 0.5 dB from 20 Hz to 12.5 kHz at 10, 20 and 30 dB down
/// (the test checks 1 dB). The first curve, CamillaDSP's shelves at 70 Hz and 3.5 kHz, put the bass below what car
/// speakers play (+1 dB at 125 Hz where the contours want +5.5) and lifted 3 to 6 kHz, where they want none.
const LOUD_LOW: (f64, f64, f64) = (120.0, 0.4, 0.54); // (Hz, Q, dB per dB below the reference)
const LOUD_HIGH: (f64, f64, f64) = (10_000.0, 1.0, 0.16);
/// The contours are measured to 40 dB below; past 30 dB is background listening, and the bass shelf stays at 16 dB.
const LOUD_MAX_DB: f64 = 30.0;

/// Loudness's (low, high) shelf boosts in dB at `volume` percent, for a reference of `ref_db`: the volume's gain at
/// which the system plays at a normal level, above 0 dB when the real volume knob is outside OneAuto (so it boosts at
/// 100% too). The mixer's gain is the volume squared (R54): 100% is 0 dB, 50% is -12 dB.
pub fn loudness_db(volume: u32, ref_db: f64) -> (f64, f64) {
    let gain_db = 40.0 * (f64::from(volume.min(100)) / 100.0).log10(); // -inf at 0: the deepest
    let below = (ref_db - gain_db).clamp(0.0, LOUD_MAX_DB);
    (LOUD_LOW.2 * below, LOUD_HIGH.2 * below)
}

/// The EQ's sections at `fs`: the bands, then loudness's shelves (`None` where one does nothing).
fn eq_sections(fs: f64, bands: &[Band; BANDS], (low, high): (f64, f64)) -> [Option<Coefs>; BANDS + 2] {
    let mut s = [None; BANDS + 2];
    s.iter_mut().zip(bands).for_each(|(s, b)| *s = b.coefs(fs));
    s[BANDS] = (low != 0.0).then(|| Coefs::low_shelf(fs, LOUD_LOW.0, LOUD_LOW.1, low));
    s[BANDS + 1] = (high != 0.0).then(|| Coefs::high_shelf(fs, LOUD_HIGH.0, LOUD_HIGH.1, high));
    s
}

/// What a chain runs: the setting's sound with loudness at the volume. `Copy`, so changing it allocates nothing.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Sound {
    bands: [Band; BANDS],
    channels: [Channel; CHANNELS],
    loudness: (f64, f64),
    preamp_db: f64,
}

impl Sound {
    /// `None` when the DSP is off: dry.
    fn of(s: &DspSettings, volume: u32) -> Option<Sound> {
        let loudness = if s.loudness { loudness_db(volume, s.loudness_ref_db) } else { (0.0, 0.0) };
        s.on.then_some(Sound { bands: s.bands, channels: s.channels, loudness, preamp_db: s.preamp_db })
    }
}

/// One channel's sections, gain and delay line.
struct Line {
    sec: [Biquad; SECTIONS],
    /// The sections that do something, in order; the rest are skipped.
    on: [usize; SECTIONS],
    n: usize,
    gain: f64,
    delay: usize,
    /// Written every sample, so a new delay has its history at once.
    buf: Vec<f64>,
    pos: usize,
}

impl Line {
    fn new() -> Line {
        let len = (MAX_DELAY_MS * MAX_RATE / 1000.0) as usize + 1;
        Line { sec: [Biquad::default(); SECTIONS], on: [0; SECTIONS], n: 0, gain: 1.0, delay: 0, buf: vec![0.0; len], pos: 0 }
    }

    /// Takes `sound`'s coefficients for channel `ch` at `fs`, keeping the state: what plays carries on.
    fn set(&mut self, fs: f64, sound: &Sound, ch: usize) {
        let c = &sound.channels[ch];
        let mut coefs = [None; SECTIONS];
        coefs[..BANDS + 2].copy_from_slice(&eq_sections(fs, &sound.bands, sound.loudness));
        if c.highpass_hz > 0.0 {
            coefs[BANDS + 2..BANDS + 4].fill(Some(Coefs::highpass(fs, c.highpass_hz, BUTTERWORTH_Q)));
        }
        if c.lowpass_hz > 0.0 {
            coefs[BANDS + 4..].fill(Some(Coefs::lowpass(fs, c.lowpass_hz, BUTTERWORTH_Q)));
        }
        self.n = 0;
        for (i, c) in coefs.into_iter().enumerate() {
            match c {
                Some(c) => {
                    self.sec[i].c = c;
                    self.on[self.n] = i;
                    self.n += 1;
                }
                None => self.sec[i] = Biquad::default(), // zero state for when it comes back
            }
        }
        self.gain = 10f64.powf((c.gain_db + sound.preamp_db) / 20.0);
        self.delay = ((c.delay_ms * fs / 1000.0).round() as usize).min(self.buf.len() - 1);
    }

    #[inline]
    fn run(&mut self, mut x: f64) -> f64 {
        for &i in &self.on[..self.n] {
            x = self.sec[i].run(x);
        }
        let len = self.buf.len();
        self.buf[self.pos] = x * self.gain;
        let y = self.buf[if self.pos >= self.delay { self.pos - self.delay } else { self.pos + len - self.delay }];
        self.pos = if self.pos + 1 == len { 0 } else { self.pos + 1 };
        y
    }

    fn copy_from(&mut self, o: &Line) {
        (self.sec, self.on, self.n, self.gain, self.delay, self.pos) = (o.sec, o.on, o.n, o.gain, o.delay, o.pos);
        self.buf.copy_from_slice(&o.buf);
    }

    fn reset(&mut self) {
        self.sec.iter_mut().for_each(Biquad::reset);
        self.buf.fill(0.0);
    }
}

/// Every channel's line; dry passes the input through.
struct Chain {
    lines: [Line; CHANNELS],
    dry: bool,
}

impl Chain {
    fn new() -> Chain {
        Chain { lines: std::array::from_fn(|_| Line::new()), dry: true }
    }

    #[inline]
    fn run(&mut self, x: [f64; CHANNELS]) -> [f64; CHANNELS] {
        if self.dry {
            return x;
        }
        std::array::from_fn(|c| self.lines[c].run(x[c]))
    }

    fn set(&mut self, fs: f64, sound: Option<&Sound>) {
        match sound {
            None => self.dry = true,
            Some(s) => {
                if std::mem::replace(&mut self.dry, false) {
                    self.lines.iter_mut().for_each(Line::reset); // its state is from before it went dry
                }
                self.lines.iter_mut().enumerate().for_each(|(c, l)| l.set(fs, s, c));
            }
        }
    }

    fn copy_from(&mut self, o: &Chain) {
        self.dry = o.dry;
        self.lines.iter_mut().zip(&o.lines).for_each(|(a, b)| a.copy_from(b));
    }
}

/// The DSP stage.
pub struct Dsp {
    fs: f64,
    /// What plays, and while a fade runs, what played before it.
    live: Chain,
    old: Chain,
    sound: Option<Sound>,
    /// Frames left of the fade from `old` to `live`, of `fade_len`.
    fade: usize,
    fade_len: usize,
    /// A change that came during a fade: taken when it ends.
    next: Option<Option<Sound>>,
    /// The limiter's gain, and its release per frame.
    gain: f64,
    release: f64,
}

impl Dsp {
    /// The stage at `rate`, fading in from dry to `s` (at `volume`, for loudness). Allocates its delay lines (about
    /// 120 KB): make it at the first audio with the DSP on, not before.
    pub fn new(rate: u32, s: &DspSettings, volume: u32) -> Box<Dsp> {
        let mut d = Box::new(Dsp { fs: 0.0, live: Chain::new(), old: Chain::new(), sound: None, fade: 0, fade_len: 0, next: None, gain: 1.0, release: 0.0 });
        d.set_rate(rate);
        d.set(s, volume);
        d
    }

    /// Takes `s` at `volume`: a crossfade from what plays to it; off fades to dry. One that comes during a fade
    /// waits for its end, and only the last such waits.
    pub fn set(&mut self, s: &DspSettings, volume: u32) {
        self.change(Sound::of(s, volume));
    }

    fn change(&mut self, sound: Option<Sound>) {
        if self.fade > 0 {
            self.next = Some(sound);
            return;
        }
        if sound == self.sound {
            return;
        }
        self.old.copy_from(&self.live);
        self.live.set(self.fs, sound.as_ref());
        (self.sound, self.fade) = (sound, self.fade_len);
    }

    /// The device runs at `rate` now; it was drained or closed, so nothing plays across the switch. The coefficients
    /// are made again for it, and the state and delay lines start from silence: none of the last track's tail comes
    /// out at the new rate. A change waiting for a fade is taken.
    pub fn set_rate(&mut self, rate: u32) {
        self.fs = f64::from(rate);
        self.fade_len = (FADE_MS * self.fs / 1000.0) as usize;
        self.release = 1.0 - (-1000.0 / (RELEASE_MS * self.fs)).exp();
        let sound = self.next.take().unwrap_or(self.sound);
        (self.fade, self.gain) = (0, 1.0);
        self.live.lines.iter_mut().for_each(Line::reset);
        self.live.dry = true;
        self.live.set(self.fs, sound.as_ref());
        self.sound = sound;
    }

    /// Off and faded out, with nothing waiting and the limiter let go: the stage can be dropped without a step.
    pub fn done(&self) -> bool {
        self.sound.is_none() && self.fade == 0 && self.next.is_none() && self.gain > 1.0 - 1e-6
    }

    /// Interleaved frames of `CHANNELS`, in place; a trailing part frame is left as it is.
    pub fn process(&mut self, buf: &mut [i32]) {
        for f in buf.as_chunks_mut::<CHANNELS>().0 {
            let x: [f64; CHANNELS] = std::array::from_fn(|c| f64::from(f[c]) / SCALE);
            let mut y = self.live.run(x);
            if self.fade > 0 {
                let t = self.fade as f64 / self.fade_len as f64; // old's share, 1 down to 0
                let o = self.old.run(x);
                y.iter_mut().zip(o).for_each(|(y, o)| *y += (o - *y) * t);
                self.fade -= 1;
                if self.fade == 0
                    && let Some(next) = self.next.take()
                {
                    self.change(next);
                }
            }
            // The limiter: both channels together, an instant attack and a 100 ms release; nothing leaves above
            // full scale, so no boost clips.
            self.gain += (1.0 - self.gain) * self.release;
            let peak = y.iter().fold(0.0f64, |m, v| m.max(v.abs()));
            if peak * self.gain > 1.0 {
                self.gain = 1.0 / peak;
            }
            f.iter_mut().zip(y).for_each(|(o, y)| *o = (y * self.gain * SCALE).round() as i32); // `as` saturates
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::PI;

    const RATES: [u32; 6] = [44_100, 48_000, 88_200, 96_000, 176_400, 192_000];

    fn on(f: impl FnOnce(&mut DspSettings)) -> DspSettings {
        let mut s = DspSettings { on: true, ..Default::default() };
        f(&mut s);
        s
    }

    /// `frames` of a stereo sine at `hz` and `amp` of full scale, from frame `from`.
    fn sine(rate: u32, hz: f64, amp: f64, from: usize, frames: usize) -> Vec<i32> {
        (from..from + frames).flat_map(|i| [((2.0 * PI * hz * i as f64 / f64::from(rate)).sin() * amp * SCALE) as i32; 2]).collect()
    }

    fn peak(buf: &[i32]) -> f64 {
        buf.iter().fold(0.0f64, |m, &v| m.max(f64::from(v).abs())) / SCALE
    }

    /// Runs `buf` through in 10 ms periods, as the audio thread does.
    fn run(d: &mut Dsp, rate: u32, buf: &mut [i32]) {
        buf.chunks_mut(rate as usize / 100 * 2).for_each(|p| d.process(p));
    }

    /// The largest step between neighbouring samples of one channel.
    fn max_step(buf: &[i32]) -> f64 {
        buf.chunks(2).zip(buf.chunks(2).skip(1)).map(|(a, b)| (f64::from(b[0]) - f64::from(a[0])).abs()).fold(0.0, f64::max) / SCALE
    }

    /// On but flat (no band, no delay, unity gain), the stage passes the mixer's samples through untouched, full scale
    /// included: the limiter only acts above it.
    #[test]
    fn flat_is_an_identity() {
        let mut d = Dsp::new(48_000, &on(|_| {}), 100);
        let input: Vec<i32> = (0..96_000i32).map(|i| if i % 7 == 0 { i32::MIN } else { i.wrapping_mul(7919) }).chain([i32::MAX, i32::MIN]).collect();
        let mut out = input.clone();
        run(&mut d, 48_000, &mut out);
        assert_eq!(out, input);
    }

    /// The running stage at every rate: a +6 dB band at 1 kHz lifts a 1 kHz tone by 6 dB, and leaves 100 Hz alone.
    #[test]
    fn band_response_at_every_rate() {
        for rate in RATES {
            let s = on(|s| s.apply(Cmd::Set(Field::Gain(5), 6.0)));
            for (hz, want) in [(1000.0, 6.0), (100.0, 0.0)] {
                let mut d = Dsp::new(rate, &s, 100);
                let mut buf = sine(rate, hz, 0.1, 0, rate as usize);
                run(&mut d, rate, &mut buf);
                let db = 20.0 * (peak(&buf[buf.len() / 2..]) / 0.1).log10();
                assert!((db - want).abs() < 0.05, "{rate} Hz, {hz} Hz tone: {db} dB, want {want}");
            }
        }
    }

    /// +15 dB on every band, +6 dB of channel gain and loudness at 0%, into a full-scale tone: the limiter holds the
    /// output at full scale, never past it, and lets go once the tone goes.
    #[test]
    fn boosts_never_clip() {
        let s = on(|s| {
            (0..BANDS).for_each(|i| s.apply(Cmd::Set(Field::Gain(i), 15.0)));
            (0..CHANNELS).for_each(|c| s.apply(Cmd::Set(Field::ChannelGain(c), 6.0)));
            s.loudness = true;
        });
        let mut d = Dsp::new(48_000, &s, 0);
        let mut buf = sine(48_000, 63.0, 0.99, 0, 48_000);
        run(&mut d, 48_000, &mut buf);
        assert!(peak(&buf) <= 1.0 && peak(&buf[48_000..]) > 0.99, "held at full scale: {}", peak(&buf));
        assert!(d.gain < 0.1, "limiting by more than 20 dB: {}", d.gain);
        let mut quiet = sine(48_000, 1000.0, 0.001, 0, 48_000);
        run(&mut d, 48_000, &mut quiet);
        assert!(d.gain > 0.9, "released after 1 s: {}", d.gain);
    }

    /// Time alignment: a channel's delay in samples at every rate, and the other channel unmoved.
    #[test]
    fn delay_in_samples() {
        for rate in RATES {
            let mut d = Dsp::new(rate, &on(|s| s.channels[1].delay_ms = 2.5), 100);
            let mut buf = vec![0i32; rate as usize / 10 * 2];
            buf[0] = 1 << 30;
            buf[1] = 1 << 30;
            d.fade = 0; // no fade in, for the impulse's own value
            run(&mut d, rate, &mut buf);
            let at = |c: usize| buf.iter().skip(c).step_by(2).position(|&v| v != 0).unwrap();
            assert_eq!((at(0), at(1)), (0, (2.5 * f64::from(rate) / 1000.0).round() as usize), "{rate}");
        }
    }

    /// Every change crossfades: switching on, a preset, a delay jump, the preamp and switching off move no sample further
    /// from the last than the tone itself does, so nothing clicks. Off, it fades out and is done.
    #[test]
    fn changes_do_not_click() {
        let rate = 48_000;
        let tone = |from| sine(rate, 200.0, 0.3, from, rate as usize / 100);
        let steady = max_step(&tone(0)) * 4.0; // the Bass preset lifts 200 Hz a little; the fade bends a little
        let mut d = Dsp::new(rate, &on(|_| {}), 100);
        let mut s = on(|_| {});
        let mut last = Vec::new();
        let mut at = 0;
        for (period, change) in (0..200).map(|p| (p, p % 25 == 0)) {
            if change {
                match period / 25 {
                    1 => s.apply(Cmd::Preset("Bass".into())),
                    2 => s.apply(Cmd::Set(Field::Delay(0), 7.3)),
                    3 => s.apply(Cmd::Set(Field::Lowpass(1), 300.0)),
                    4 => s.apply(Cmd::Preset("Night".into())),
                    5 => s.apply(Cmd::Set(Field::Preamp, -6.0)),
                    6 => s.apply(Cmd::On(false)),
                    _ => {}
                }
                d.set(&s, 100);
            }
            let mut p = tone(at);
            at += p.len() / 2;
            d.process(&mut p);
            let joined: Vec<i32> = last.iter().chain(&p).copied().collect();
            assert!(max_step(&joined) <= steady, "a click in period {period}: {} > {steady}", max_step(&joined));
            last = p[p.len() - 2..].to_vec();
        }
        assert!(d.done(), "off, faded out and let go");
    }

    /// A rate switch (the device drained and reopened): the coefficients are for the new rate, the last track's tail
    /// in the delay line does not come out, and the new track starts with no burst.
    #[test]
    fn rate_switch_recomputes_and_starts_clean() {
        let s = on(|s| {
            s.apply(Cmd::Set(Field::Gain(5), 6.0));
            s.channels[0].delay_ms = 10.0;
        });
        let mut d = Dsp::new(44_100, &s, 100);
        let mut a = sine(44_100, 1000.0, 0.5, 0, 44_100);
        run(&mut d, 44_100, &mut a);
        d.set_rate(96_000);
        let mut b = sine(96_000, 1000.0, 0.1, 0, 96_000);
        run(&mut d, 96_000, &mut b);
        assert!(b[..960 * 2].iter().step_by(2).all(|&v| v == 0), "10 ms of silence on the delayed channel, not A's tail");
        let db = 20.0 * (peak(&b[b.len() / 2..]) / 0.1).log10();
        assert!((db - 6.0).abs() < 0.05, "+6 dB at 1 kHz at 96 kHz too: {db}");
        assert!(peak(&b) <= peak(&b[b.len() / 2..]) * 1.05, "no burst at the start: {} vs {}", peak(&b), peak(&b[b.len() / 2..]));
    }

    /// Loudness (O-9): nothing at the reference or above; below it, bass and treble in proportion to how far below,
    /// up to 30 dB; the reference may be above full volume (the volume knob is outside OneAuto), so it boosts at 100%.
    #[test]
    fn loudness_follows_volume_and_its_reference() {
        assert_eq!(loudness_db(100, 0.0), (0.0, 0.0));
        assert_eq!(loudness_db(71, -6.0), (0.0, 0.0), "71% is -5.9 dB: above a -6 dB reference");
        let (low, high) = loudness_db(50, 0.0); // -12.04 dB
        assert!((low - 0.54 * 12.04).abs() < 0.01 && (high - 0.16 * 12.04).abs() < 0.01, "{low} {high}");
        assert_eq!(loudness_db(100, 20.0), (0.54 * 20.0, 0.16 * 20.0), "20 dB above full volume: as if 20 dB below at 100%");
        assert_eq!(loudness_db(0, 0.0), (0.54 * 30.0, 0.16 * 30.0), "no deeper than 30 dB below");
        assert_eq!(loudness_db(10, 0.0), loudness_db(0, 0.0), "-40 dB: past the deepest");
        // Off, or with loudness off, a volume change is no change: no fade.
        let mut d = Dsp::new(48_000, &on(|_| {}), 100);
        d.fade = 0;
        d.set(&on(|_| {}), 20);
        assert_eq!(d.fade, 0);
        d.set(&on(|s| s.loudness = true), 20);
        assert!(d.fade > 0);
        // A new reference at the same volume is a change.
        d.fade = 0;
        d.set(&on(|s| (s.loudness, s.loudness_ref_db) = (true, -6.0)), 20);
        assert!(d.fade > 0);
    }

    /// The loudness curve against the contours it is made from: ISO 226:2003's equal-loudness contours (its formula
    /// and Table 1), the extra level each frequency needs, relative to 1 kHz, to sound as loud at 10, 20 and 30 dB below
    /// an 80-phon reference as at it. Within 1 dB at every point, from 31.5 Hz to 12.5 kHz.
    #[test]
    fn loudness_matches_the_equal_loudness_contours() {
        const HZ: [f64; 9] = [31.5, 63.0, 125.0, 250.0, 500.0, 1000.0, 4000.0, 10_000.0, 12_500.0];
        const ISO: [(f64, [f64; 9]); 3] = [
            (10.0, [4.7, 3.8, 2.8, 1.6, 0.6, 0.0, -0.4, 0.7, 1.6]),
            (20.0, [9.4, 7.6, 5.5, 3.2, 1.2, 0.0, -0.7, 1.4, 3.2]),
            (30.0, [14.0, 11.2, 8.1, 4.7, 1.7, 0.0, -1.2, 2.0, 4.7]),
        ];
        let fs = 48_000.0;
        let flat = DspSettings::default().bands;
        for (below, want) in ISO {
            let secs = eq_sections(fs, &flat, loudness_db(100, below));
            for (hz, want) in HZ.iter().zip(want) {
                let got: f64 = secs.iter().flatten().map(|c| c.gain_db(fs, *hz)).sum();
                assert!((got - want).abs() < 1.0, "{below} dB below, {hz} Hz: {got:.2} dB, ISO 226 {want}");
            }
        }
    }

    /// The preamp: the whole sound by its gain, before the limiter; at 0 dB nothing (`flat_is_an_identity`).
    #[test]
    fn preamp_scales_the_sound() {
        let mut d = Dsp::new(48_000, &on(|s| s.apply(Cmd::Set(Field::Preamp, -6.0))), 100);
        let mut buf = sine(48_000, 1000.0, 0.5, 0, 48_000);
        run(&mut d, 48_000, &mut buf);
        let db = 20.0 * (peak(&buf[buf.len() / 2..]) / 0.5).log10();
        assert!((db + 6.0).abs() < 0.01, "{db}");
    }

    /// Off is the mixer's samples bit for bit at every rate, whatever else is set: bands, preamp, loudness and its
    /// reference, the channels. No section, gain or limiter runs.
    #[test]
    fn off_is_bit_exact_whatever_is_set() {
        let mut s = DspSettings::default();
        s.apply(Cmd::Preset("Bass".into()));
        (0..CHANNELS).for_each(|c| {
            s.apply(Cmd::Set(Field::ChannelGain(c), 6.0));
            s.apply(Cmd::Set(Field::Delay(c), 3.0));
            s.apply(Cmd::Set(Field::Highpass(c), 80.0));
        });
        s.apply(Cmd::Set(Field::Preamp, -9.0));
        s.apply(Cmd::Set(Field::LoudnessRef, 20.0));
        s.loudness = true;
        assert!(!s.on);
        for rate in RATES {
            let mut d = Dsp::new(rate, &s, 0);
            let input: Vec<i32> = (0..rate as i32).map(|i| if i % 5 == 0 { i32::MAX } else { i.wrapping_mul(-7919) }).collect();
            let mut out = input.clone();
            run(&mut d, rate, &mut out);
            assert_eq!(out, input, "{rate} Hz");
            assert!(d.done());
        }
    }

    /// Extreme settings at every rate: full-scale noise in, then 8 s of silence: the output decays (every section is
    /// stable), and no state or delay line holds a denormal. `biquad` tests the decay to exactly zero.
    #[test]
    fn extremes_are_stable_and_decay_to_zero() {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut noise = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as i32
        };
        for rate in RATES {
            for (g, q) in [(15.0, 10.0), (-15.0, 0.2), (15.0, 0.2), (-15.0, 10.0)] {
                let s = on(|s| {
                    for i in 0..BANDS {
                        s.bands[i] = Band { kind: [Kind::Peak, Kind::LowShelf, Kind::HighShelf][i % 3], freq: [20.0, 20_000.0][i % 2], gain_db: g, q };
                    }
                    s.channels = [Channel { gain_db: 6.0, delay_ms: MAX_DELAY_MS, highpass_hz: 5000.0, lowpass_hz: 40.0 }, Channel { gain_db: -20.0, delay_ms: 0.0, highpass_hz: 20.0, lowpass_hz: 20_000.0 }];
                    s.loudness = true;
                });
                let mut d = Dsp::new(rate, &s, 0);
                let mut buf: Vec<i32> = (0..rate as usize / 2).map(|_| noise()).collect();
                run(&mut d, rate, &mut buf);
                assert!(peak(&buf) <= 1.0);
                let mut silence = vec![0i32; rate as usize * 2 * 8];
                run(&mut d, rate, &mut silence);
                let sec = rate as usize * 2;
                let (first, last) = (peak(&silence[..sec]), peak(&silence[7 * sec..]));
                assert!(last == 0.0 || last < first / 1000.0, "{rate} Hz {g} dB Q {q}: {first} in the first second, {last} in the eighth");
                for l in &d.live.lines {
                    let states = l.sec.iter().flat_map(|b| b.state());
                    assert!(states.chain(l.buf.iter().copied()).all(|v| v == 0.0 || v.is_normal()), "{rate} Hz {g} dB Q {q}: a denormal");
                }
            }
        }
    }
}
