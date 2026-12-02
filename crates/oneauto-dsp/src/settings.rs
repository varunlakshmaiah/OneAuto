// SPDX-License-Identifier: GPL-3.0-or-later
//! The DSP's settings, as `settings.toml`'s `[dsp]` table, and the model a DSP screen needs (seam(ui-shell)): the
//! values (`DspSettings`), what each slider or stepper moves (`Field`, its `Range` and `show`), the presets
//! (`presets`), the EQ's curve (`curve`), and the commands (`Cmd`, sent as `SettingChange::Dsp`).

use serde::{Deserialize, Serialize};

use crate::biquad::Coefs;
use crate::{BANDS, CHANNELS, MAX_DELAY_MS};

/// The bands' default centres: ISO octaves.
pub const FREQS: [f64; BANDS] = [31.0, 63.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16_000.0];
/// About an octave wide.
const DEFAULT_Q: f64 = 1.41;
pub const CHANNEL_NAMES: [&str; CHANNELS] = ["Left", "Right"];
pub const MAX_USER_PRESETS: usize = 8;
const MAX_NAME: usize = 32;
/// Path difference per ms: sound at 20 °C, 343 m/s.
pub const CM_PER_MS: f64 = 34.3;

/// The built-in presets' gains over the default bands, in dB. Night keeps the bass and the top down for quiet listening.
const BUILTIN: [(&str, [f64; BANDS]); 4] = [
    ("Flat", [0.0; BANDS]),
    ("Bass", [6.0, 5.0, 3.5, 1.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
    ("Vocal", [-2.0, -2.0, -1.0, 0.0, 1.0, 2.5, 3.0, 2.0, 0.0, -1.0]),
    ("Night", [-5.0, -4.0, -2.0, 0.0, 0.0, 1.0, 1.5, 0.5, -2.0, -4.0]),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Peak,
    LowShelf,
    HighShelf,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Band {
    pub kind: Kind,
    pub freq: f64,
    pub gain_db: f64,
    pub q: f64,
}

impl Default for Band {
    fn default() -> Self {
        Band { kind: Kind::Peak, freq: 1000.0, gain_db: 0.0, q: DEFAULT_Q }
    }
}

impl Band {
    /// Its section at `fs`; `None` at 0 dB, where it does nothing.
    pub fn coefs(&self, fs: f64) -> Option<Coefs> {
        (self.gain_db != 0.0).then(|| match self.kind {
            Kind::Peak => Coefs::peaking(fs, self.freq, self.q, self.gain_db),
            Kind::LowShelf => Coefs::low_shelf(fs, self.freq, self.q, self.gain_db),
            Kind::HighShelf => Coefs::high_shelf(fs, self.freq, self.q, self.gain_db),
        })
    }
}

/// One output channel: its gain, its delay (time alignment) and its crossover, an LR4 high- and low-pass (0: off).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Channel {
    pub gain_db: f64,
    pub delay_ms: f64,
    pub highpass_hz: f64,
    pub lowpass_hz: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Preset {
    pub name: String,
    pub bands: [Band; BANDS],
}

impl Default for Preset {
    fn default() -> Self {
        Preset { name: String::new(), bands: flat() }
    }
}

fn flat() -> [Band; BANDS] {
    FREQS.map(|freq| Band { freq, ..Band::default() })
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DspSettings {
    /// Off, the default, is today's bit-perfect path: no DSP stage exists.
    pub on: bool,
    /// The preset the bands are, or "" once a band is changed by hand (shown as "Custom").
    pub preset: String,
    pub bands: [Band; BANDS],
    pub channels: [Channel; CHANNELS],
    /// Bass and treble shelves that grow as the volume goes below `loudness_ref_db` (`crate::loudness_db`).
    pub loudness: bool,
    pub user_presets: Vec<Preset>,
    /// O-7: a gain before everything, to make room for the bands' boosts.
    pub preamp_db: f64,
    /// O-9: the volume's gain (0 dB at 100%) at which the system plays at a normal level: loudness boosts below it.
    /// Above 0 dB when the volume is turned on the amplifier or the DAC, with OneAuto's left high.
    pub loudness_ref_db: f64,
}

impl Default for DspSettings {
    fn default() -> Self {
        let channels = [Channel::default(); CHANNELS];
        DspSettings { on: false, preset: "Flat".into(), bands: flat(), channels, loudness: false, user_presets: Vec::new(), preamp_db: 0.0, loudness_ref_db: 0.0 }
    }
}

/// One value a slider or stepper moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Gain(usize),
    Freq(usize),
    Q(usize),
    ChannelGain(usize),
    Delay(usize),
    Highpass(usize),
    Lowpass(usize),
    Preamp,
    LoudnessRef,
}

/// A field's range, and a step's size: in octaves for a `log` field.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Range {
    pub min: f64,
    pub max: f64,
    pub step: f64,
    pub log: bool,
}

const fn range(min: f64, max: f64, step: f64, log: bool) -> Range {
    Range { min, max, step, log }
}

impl Field {
    pub fn range(self) -> Range {
        match self {
            Field::Gain(_) => range(-15.0, 15.0, 0.5, false),
            Field::Freq(_) => range(20.0, 20_000.0, 1.0 / 6.0, true),
            Field::Q(_) => range(0.2, 10.0, 1.0 / 6.0, true),
            Field::ChannelGain(_) => range(-20.0, 6.0, 0.5, false),
            Field::Delay(_) => range(0.0, MAX_DELAY_MS, 0.05, false),
            Field::Highpass(_) => range(20.0, 5000.0, 1.0 / 6.0, true),
            Field::Lowpass(_) => range(40.0, 20_000.0, 1.0 / 6.0, true),
            Field::Preamp => range(-20.0, 6.0, 0.5, false),
            Field::LoudnessRef => range(-30.0, 30.0, 1.0, false),
        }
    }

    /// Its value as shipped: a band's centre, Q 1.41, else 0 (a crossover's off).
    pub fn default(self) -> f64 {
        match self {
            Field::Freq(i) => FREQS[i.min(BANDS - 1)],
            Field::Q(_) => DEFAULT_Q,
            _ => 0.0,
        }
    }

    /// A crossover's: 0 is off, below its range for a high-pass and above it for a low-pass.
    fn off_at(self) -> Option<f64> {
        match self {
            Field::Highpass(_) => Some(f64::NEG_INFINITY),
            Field::Lowpass(_) => Some(f64::INFINITY),
            _ => None,
        }
    }

    /// `v` for the screen: "+3.0 dB", "1.0 kHz", "Q 1.41", "0.50 ms (17 cm)", "Off".
    pub fn show(self, v: f64) -> String {
        let hz = |v: f64| if v >= 1000.0 { format!("{:.1} kHz", v / 1000.0) } else { format!("{v:.0} Hz") };
        match self {
            Field::Gain(_) | Field::ChannelGain(_) | Field::Preamp | Field::LoudnessRef => format!("{v:+.1} dB"),
            Field::Q(_) => format!("Q {v:.2}"),
            Field::Delay(_) => format!("{v:.2} ms ({:.0} cm)", v * CM_PER_MS),
            Field::Highpass(_) | Field::Lowpass(_) if v == 0.0 => "Off".into(),
            Field::Freq(_) | Field::Highpass(_) | Field::Lowpass(_) => hz(v),
        }
    }
}

/// What a Reset returns to its default (O-7, O-8): the Equaliser's curve (Flat: every gain and the preamp at 0 dB,
/// the bands where they are) or the whole Equaliser as shipped (Default: the Flat preset's bands, the preamp at 0 dB);
/// the speakers' levels, distances or crossovers, or all three.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reset {
    Flat,
    Default,
    Levels,
    Distances,
    Crossovers,
    Speakers,
}

/// A change from a DSP screen.
#[derive(Clone, Debug, PartialEq)]
pub enum Cmd {
    On(bool),
    Loudness(bool),
    /// A built-in or user preset by name: its bands replace the current ones.
    Preset(String),
    Kind(usize, Kind),
    /// A slider: clamped to the field's range (a crossover at 0 or past its end is off).
    Set(Field, f64),
    /// A stepper or a knob: `by` steps of the field's range.
    Step(Field, i32),
    /// The bands as a user preset of this name, replacing one of the same name. At most 8; a built-in name is refused.
    SavePreset(String),
    DeletePreset(String),
    /// A user preset's new name (old, new); refused as Save refuses it, or when another preset has it.
    RenamePreset(String, String),
    Reset(Reset),
}

impl DspSettings {
    /// The built-in presets, then the user's: (name, built in).
    pub fn presets(&self) -> Vec<(String, bool)> {
        BUILTIN.iter().map(|(n, _)| (n.to_string(), true)).chain(self.user_presets.iter().map(|p| (p.name.clone(), false))).collect()
    }

    /// The preset's name for the screen.
    pub fn preset_label(&self) -> &str {
        if self.preset.is_empty() { "Custom" } else { &self.preset }
    }

    fn preset_bands(&self, name: &str) -> Option<[Band; BANDS]> {
        let builtin = BUILTIN.iter().find(|(n, _)| *n == name).map(|(_, g)| {
            let mut b = flat();
            b.iter_mut().zip(g).for_each(|(b, g)| b.gain_db = *g);
            b
        });
        builtin.or_else(|| self.user_presets.iter().find(|p| p.name == name).map(|p| p.bands))
    }

    pub fn get(&self, f: Field) -> f64 {
        match f {
            Field::Gain(i) => self.bands[i].gain_db,
            Field::Freq(i) => self.bands[i].freq,
            Field::Q(i) => self.bands[i].q,
            Field::ChannelGain(c) => self.channels[c].gain_db,
            Field::Delay(c) => self.channels[c].delay_ms,
            Field::Highpass(c) => self.channels[c].highpass_hz,
            Field::Lowpass(c) => self.channels[c].lowpass_hz,
            Field::Preamp => self.preamp_db,
            Field::LoudnessRef => self.loudness_ref_db,
        }
    }

    fn slot(&mut self, f: Field) -> &mut f64 {
        match f {
            Field::Gain(i) => &mut self.bands[i].gain_db,
            Field::Freq(i) => &mut self.bands[i].freq,
            Field::Q(i) => &mut self.bands[i].q,
            Field::ChannelGain(c) => &mut self.channels[c].gain_db,
            Field::Delay(c) => &mut self.channels[c].delay_ms,
            Field::Highpass(c) => &mut self.channels[c].highpass_hz,
            Field::Lowpass(c) => &mut self.channels[c].lowpass_hz,
            Field::Preamp => &mut self.preamp_db,
            Field::LoudnessRef => &mut self.loudness_ref_db,
        }
    }

    fn in_bounds(f: Field) -> bool {
        match f {
            Field::Gain(i) | Field::Freq(i) | Field::Q(i) => i < BANDS,
            Field::ChannelGain(c) | Field::Delay(c) | Field::Highpass(c) | Field::Lowpass(c) => c < CHANNELS,
            Field::Preamp | Field::LoudnessRef => true,
        }
    }

    /// `v` into `f`, held in its range; a crossover past its end is off.
    fn put(&mut self, f: Field, v: f64) {
        let r = f.range();
        *self.slot(f) = match f.off_at() {
            Some(off) if v == 0.0 || (off < 0.0 && v < r.min) || (off > 0.0 && v > r.max) => 0.0,
            _ => v.clamp(r.min, r.max),
        };
    }

    pub fn apply(&mut self, c: Cmd) {
        let bands = self.bands;
        match c {
            Cmd::On(on) => self.on = on,
            Cmd::Loudness(on) => self.loudness = on,
            Cmd::Preset(name) => {
                if let Some(b) = self.preset_bands(&name) {
                    (self.bands, self.preset) = (b, name);
                }
                return;
            }
            Cmd::Kind(i, k) if i < BANDS => self.bands[i].kind = k,
            Cmd::Set(f, v) if Self::in_bounds(f) && v.is_finite() => self.put(f, v),
            Cmd::Step(f, by) if Self::in_bounds(f) => {
                let (r, v) = (f.range(), self.get(f));
                let next = match f.off_at() {
                    // Off steps on to the range's near end: a high-pass from the bottom, a low-pass from the top.
                    Some(off) if v == 0.0 => match (off < 0.0, by > 0) {
                        (true, true) => r.min,
                        (false, false) => r.max,
                        _ => 0.0,
                    },
                    _ if r.log => v * 2f64.powf(f64::from(by) * r.step),
                    _ => ((v + f64::from(by) * r.step) / r.step).round() * r.step,
                };
                self.put(f, next);
            }
            Cmd::SavePreset(name) => {
                let name = clean_name(&name);
                let taken = self.user_presets.iter().position(|p| p.name == name);
                if name.is_empty() || BUILTIN.iter().any(|(n, _)| *n == name) || (taken.is_none() && self.user_presets.len() >= MAX_USER_PRESETS) {
                    return;
                }
                let p = Preset { name: name.clone(), bands: self.bands };
                match taken {
                    Some(i) => self.user_presets[i] = p,
                    None => self.user_presets.push(p),
                }
                self.preset = name;
                return;
            }
            Cmd::RenamePreset(old, new) => {
                let new = clean_name(&new);
                let refused = new.is_empty() || BUILTIN.iter().any(|(n, _)| *n == new) || self.user_presets.iter().any(|p| p.name == new);
                if let Some(p) = self.user_presets.iter_mut().find(|p| p.name == old).filter(|_| !refused) {
                    p.name = new.clone();
                    if self.preset == old {
                        self.preset = new;
                    }
                }
                return;
            }
            Cmd::Reset(Reset::Flat) => {
                self.bands.iter_mut().for_each(|b| b.gain_db = 0.0);
                self.preamp_db = 0.0;
                self.preset = if self.bands == flat() { "Flat".into() } else { String::new() };
                return;
            }
            Cmd::Reset(Reset::Default) => {
                (self.bands, self.preamp_db, self.preset) = (flat(), 0.0, "Flat".into());
                return;
            }
            Cmd::Reset(r) => self.channels.iter_mut().for_each(|c| match r {
                Reset::Levels => c.gain_db = 0.0,
                Reset::Distances => c.delay_ms = 0.0,
                Reset::Crossovers => (c.highpass_hz, c.lowpass_hz) = (0.0, 0.0),
                _ => *c = Channel::default(),
            }),
            Cmd::DeletePreset(name) => {
                self.user_presets.retain(|p| p.name != name);
                if self.preset == name {
                    self.preset.clear();
                }
                return;
            }
            Cmd::Kind(..) | Cmd::Set(..) | Cmd::Step(..) => {}
        }
        if self.bands != bands {
            self.preset.clear();
        }
    }

    /// Holds every value in its range, as `load` must for a file anyone may have written: NaN takes the default, a
    /// preset name it doesn't know is "Custom", and the user presets are capped. True if anything changed.
    pub fn sanitize(&mut self) -> bool {
        let before = self.clone();
        let fields = (0..BANDS).flat_map(|i| [Field::Gain(i), Field::Freq(i), Field::Q(i)]);
        let fields = fields.chain((0..CHANNELS).flat_map(|c| [Field::ChannelGain(c), Field::Delay(c), Field::Highpass(c), Field::Lowpass(c)]));
        let fields = fields.chain([Field::Preamp, Field::LoudnessRef]);
        for f in fields {
            let (v, fallback) = (self.get(f), f.default());
            // A crossover below its range is clamped on, not off: only 0 is off.
            let v = if !v.is_finite() { fallback } else if f.off_at().is_some() && v != 0.0 { v.clamp(f.range().min, f.range().max) } else { v };
            self.put(f, v);
        }
        let mut kept: Vec<String> = Vec::new();
        self.user_presets.retain_mut(|p| {
            p.name = clean_name(&p.name);
            let keep = !p.name.is_empty() && !BUILTIN.iter().any(|(n, _)| *n == p.name) && !kept.contains(&p.name) && kept.len() < MAX_USER_PRESETS;
            if keep {
                kept.push(p.name.clone());
                let mut d = DspSettings { bands: p.bands, ..Default::default() };
                d.sanitize();
                p.bands = d.bands;
            }
            keep
        });
        if !self.preset.is_empty() && self.preset_bands(&self.preset).is_none() {
            self.preset.clear();
        }
        *self != before
    }

    /// The EQ's response with loudness at `volume`, in dB, at each of `hz`, for a screen's graph. At 48 kHz, the
    /// phone's rate. The preamp and the channels' gains are not in it: flat offsets.
    pub fn curve(&self, volume: u32, hz: &[f64]) -> Vec<f64> {
        let fs = 48_000.0;
        let secs = crate::eq_sections(fs, &self.bands, if self.loudness { crate::loudness_db(volume, self.loudness_ref_db) } else { (0.0, 0.0) });
        hz.iter().map(|&f| secs.iter().flatten().map(|c| c.gain_db(fs, f)).sum()).collect()
    }
}

/// Trimmed and cut to `MAX_NAME` characters, with no control characters.
fn clean_name(name: &str) -> String {
    name.trim().chars().filter(|c| !c.is_control()).take(MAX_NAME).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_and_custom() {
        let mut s = DspSettings::default();
        assert_eq!((s.on, s.preset_label()), (false, "Flat"), "off by default");
        assert_eq!(s.presets().iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(), ["Flat", "Bass", "Vocal", "Night"]);
        s.apply(Cmd::Preset("Bass".into()));
        assert_eq!((s.preset_label(), s.bands[0].gain_db, s.bands[0].freq), ("Bass", 6.0, 31.0));
        s.apply(Cmd::Step(Field::Gain(9), 1));
        assert_eq!((s.preset_label(), s.bands[9].gain_db), ("Custom", 0.5), "a band by hand is Custom");
        s.apply(Cmd::SavePreset("  Mine\n".into()));
        assert_eq!(s.preset_label(), "Mine");
        assert_eq!(s.presets().last(), Some(&("Mine".to_string(), false)));
        s.apply(Cmd::Preset("Flat".into()));
        s.apply(Cmd::Preset("Mine".into()));
        assert_eq!((s.bands[0].gain_db, s.bands[9].gain_db), (6.0, 0.5));
        s.apply(Cmd::SavePreset("Night".into()));
        assert_eq!(s.user_presets.len(), 1, "a built-in name is refused");
        for i in 0..10 {
            s.apply(Cmd::SavePreset(format!("p{i}")));
        }
        assert_eq!(s.user_presets.len(), 8, "at most 8");
        s.apply(Cmd::SavePreset("Mine".into()));
        assert_eq!(s.user_presets.len(), 8, "the same name replaces");
        s.apply(Cmd::DeletePreset("Mine".into()));
        assert_eq!((s.user_presets.len(), s.preset_label()), (7, "Custom"));
        s.apply(Cmd::Preset("nosuch".into()));
        assert_eq!(s.preset_label(), "Custom");
    }

    #[test]
    fn steps_and_sliders_hold_their_ranges() {
        let mut s = DspSettings::default();
        s.apply(Cmd::Set(Field::Gain(0), 99.0));
        assert_eq!(s.bands[0].gain_db, 15.0);
        s.apply(Cmd::Set(Field::Gain(0), f64::NAN));
        assert_eq!(s.bands[0].gain_db, 15.0, "NaN is ignored");
        s.apply(Cmd::Step(Field::Freq(5), 6));
        assert!((s.bands[5].freq - 2000.0).abs() < 1e-9, "six steps are an octave");
        s.apply(Cmd::Step(Field::Freq(9), 100));
        assert_eq!(s.bands[9].freq, 20_000.0);
        s.apply(Cmd::Step(Field::Delay(1), 3));
        assert!((s.channels[1].delay_ms - 0.15).abs() < 1e-12);
        s.apply(Cmd::Set(Field::Delay(1), 1e9));
        assert_eq!(s.channels[1].delay_ms, MAX_DELAY_MS);
        // A high-pass: off steps up to 20 Hz, and down from 20 Hz is off again.
        s.apply(Cmd::Step(Field::Highpass(0), 1));
        assert_eq!(s.channels[0].highpass_hz, 20.0);
        s.apply(Cmd::Step(Field::Highpass(0), -1));
        assert_eq!(s.channels[0].highpass_hz, 0.0);
        // A low-pass: off steps down to 20 kHz, and up from it is off.
        s.apply(Cmd::Step(Field::Lowpass(0), -1));
        assert_eq!(s.channels[0].lowpass_hz, 20_000.0);
        s.apply(Cmd::Step(Field::Lowpass(0), 1));
        assert_eq!(s.channels[0].lowpass_hz, 0.0);
        s.apply(Cmd::Set(Field::Lowpass(0), 80.0));
        assert_eq!(s.channels[0].lowpass_hz, 80.0);
        // Out of bounds: nothing, no panic.
        let before = s.clone();
        s.apply(Cmd::Set(Field::Gain(BANDS), 1.0));
        s.apply(Cmd::Step(Field::Delay(CHANNELS), 1));
        s.apply(Cmd::Kind(BANDS, Kind::LowShelf));
        assert_eq!(s, before);
        assert_eq!(Field::Delay(0).show(0.5), "0.50 ms (17 cm)");
        assert_eq!((Field::Freq(0).show(1000.0), Field::Freq(0).show(63.0), Field::Highpass(0).show(0.0)), ("1.0 kHz".into(), "63 Hz".into(), "Off".into()));
        assert_eq!(Field::Gain(0).show(3.0), "+3.0 dB");
    }

    #[test]
    fn sanitize_fixes_anything() {
        let mut s = DspSettings::default();
        s.bands[2] = Band { kind: Kind::HighShelf, freq: f64::NAN, gain_db: f64::INFINITY, q: -1.0 };
        s.channels[0] = Channel { gain_db: -1e9, delay_ms: 1e9, highpass_hz: 5.0, lowpass_hz: 1e9 };
        s.preset = "gone".into();
        (s.preamp_db, s.loudness_ref_db) = (f64::NAN, 1e9);
        s.user_presets = (0..20).map(|i| Preset { name: format!("{}", i % 12), ..Default::default() }).collect();
        s.user_presets.push(Preset { name: "Flat".into(), ..Default::default() });
        assert!(s.sanitize());
        assert_eq!(s.bands[2], Band { kind: Kind::HighShelf, freq: 125.0, gain_db: 0.0, q: 0.2 });
        assert_eq!(s.channels[0], Channel { gain_db: -20.0, delay_ms: MAX_DELAY_MS, highpass_hz: 20.0, lowpass_hz: 20_000.0 });
        assert_eq!(s.preset, "");
        assert_eq!((s.preamp_db, s.loudness_ref_db), (0.0, 30.0));
        assert_eq!(s.user_presets.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["0", "1", "2", "3", "4", "5", "6", "7"]);
        assert!(!s.sanitize(), "idempotent");
        assert!(!DspSettings::default().sanitize(), "the defaults are clean");
    }

    /// O-7, O-8: Flat zeroes the gains and the preamp and keeps where the bands are; Default is the shipped equaliser;
    /// the speakers' levels, distances and crossovers reset each alone or all together; the user's presets stay.
    #[test]
    fn resets() {
        let mut s = DspSettings::default();
        s.apply(Cmd::Preset("Bass".into()));
        s.apply(Cmd::SavePreset("Mine".into()));
        s.apply(Cmd::Set(Field::Preamp, -3.0));
        s.apply(Cmd::Reset(Reset::Flat));
        assert!(s.bands.iter().all(|b| b.gain_db == 0.0) && s.preamp_db == 0.0);
        assert_eq!(s.preset_label(), "Flat", "the shipped bands at 0 dB are Flat");
        s.apply(Cmd::Set(Field::Freq(3), 300.0));
        s.apply(Cmd::Kind(0, Kind::LowShelf));
        s.apply(Cmd::Set(Field::Gain(3), 4.0));
        s.apply(Cmd::Reset(Reset::Flat));
        assert_eq!((s.bands[3].freq, s.bands[3].gain_db, s.bands[0].kind, s.preset_label()), (300.0, 0.0, Kind::LowShelf, "Custom"), "Flat keeps the bands' places");
        s.apply(Cmd::Set(Field::Preamp, -3.0));
        s.apply(Cmd::Reset(Reset::Default));
        assert_eq!((s.bands, s.preamp_db, s.preset_label()), (DspSettings::default().bands, 0.0, "Flat"));
        assert_eq!(s.user_presets.len(), 1, "the user's presets stay");
        let tuned = Channel { gain_db: -2.0, delay_ms: 1.5, highpass_hz: 80.0, lowpass_hz: 12_000.0 };
        for (what, want) in [
            (Reset::Levels, Channel { gain_db: 0.0, ..tuned }),
            (Reset::Distances, Channel { delay_ms: 0.0, ..tuned }),
            (Reset::Crossovers, Channel { highpass_hz: 0.0, lowpass_hz: 0.0, ..tuned }),
            (Reset::Speakers, Channel::default()),
        ] {
            s.channels = [tuned; CHANNELS];
            s.apply(Cmd::Reset(what));
            assert_eq!(s.channels, [want; CHANNELS], "{what:?}");
        }
        assert_eq!(s.bands, DspSettings::default().bands, "the speakers' resets leave the bands");
    }

    /// Rename: the preset and the current name follow; a built-in's name, another preset's, or nothing is refused.
    #[test]
    fn rename_a_user_preset() {
        let mut s = DspSettings::default();
        s.apply(Cmd::SavePreset("Mine".into()));
        s.apply(Cmd::SavePreset("Other".into()));
        s.apply(Cmd::Preset("Mine".into()));
        s.apply(Cmd::RenamePreset("Mine".into(), "  Road trip\n".into()));
        assert_eq!((s.preset_label(), s.user_presets[0].name.as_str()), ("Road trip", "Road trip"));
        let before = s.clone();
        for to in ["Bass", "Other", "  ", ""] {
            s.apply(Cmd::RenamePreset("Road trip".into(), to.into()));
            assert_eq!(s, before, "{to:?} refused");
        }
        s.apply(Cmd::RenamePreset("nosuch".into(), "New".into()));
        s.apply(Cmd::RenamePreset("Flat".into(), "New".into()));
        assert_eq!(s, before, "only a user preset");
        s.apply(Cmd::RenamePreset("Road trip".into(), "Road trip".into()));
        assert_eq!(s, before, "the same name: nothing");
    }

    /// Each value's default, for a double tap and the resets; Q moves in sixths of an octave, as a frequency does.
    #[test]
    fn defaults_and_q_steps() {
        assert_eq!([Field::Freq(3), Field::Q(0), Field::Gain(2), Field::Preamp, Field::Lowpass(1)].map(Field::default), [250.0, 1.41, 0.0, 0.0, 0.0]);
        let mut s = DspSettings::default();
        s.apply(Cmd::Step(Field::Q(0), 6));
        assert!((s.bands[0].q - 2.82).abs() < 1e-9, "{}", s.bands[0].q);
        s.apply(Cmd::Step(Field::Q(0), -100));
        assert_eq!(s.bands[0].q, 0.2);
    }

    #[test]
    fn curve_shows_the_bands() {
        let mut s = DspSettings::default();
        let hz = [20.0, 100.0, 1000.0, 10_000.0, 20_000.0];
        assert!(s.curve(80, &hz).iter().all(|&db| db == 0.0), "flat");
        s.apply(Cmd::Set(Field::Gain(5), 6.0));
        let c = s.curve(80, &hz);
        assert!((c[2] - 6.0).abs() < 1e-6 && c[0].abs() < 0.1, "{c:?}");
        s.loudness = true;
        assert!(s.curve(50, &hz)[0] > 5.0, "loudness at 50 %: {:?}", s.curve(50, &hz));
    }
}
