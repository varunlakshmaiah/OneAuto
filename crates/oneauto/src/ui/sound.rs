// SPDX-License-Identifier: GPL-3.0-or-later
//! w1-dsp: the model behind Settings › Sound's DSP pages, the Equaliser (the 10 bands' gains and the presets) and
//! Speakers (each channel's level, distance, high-pass and low-pass), and the "bit-perfect" or "DSP" the status bar
//! and Now Playing show. Built on `oneauto_dsp::settings` (w2-dsp's seam(ui-shell)). Tier 2, with the shell: these are
//! numbers and strings, and nothing of the DSP stage itself (tier 3, the audio thread's).

use oneauto_dsp::{BANDS, CHANNELS, Cmd, DspSettings, Field, Kind, MAX_USER_PRESETS};

use super::Screen;
use crate::audio::out::{Card, pick_cards};
use super::app::ButtonId;

/// fx-dsp: a DSP page's panel: the Equaliser's Presets, or a page's Reset.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Panel {
    Presets,
    Reset,
}

/// The sliders of a DSP page, in the knob's order: the Equaliser's bands low to high, or in its advanced view `band`'s
/// frequency, gain and Q, then the preamp; Speakers' channels, each its level, distance, high-pass and low-pass. None
/// on any other page.
pub fn fields(screen: Screen, band: Option<usize>) -> Vec<Field> {
    match (screen, band) {
        (Screen::Equaliser, Some(i)) => vec![Field::Freq(i), Field::Gain(i), Field::Q(i), Field::Preamp],
        (Screen::Equaliser, None) => (0..BANDS).map(Field::Gain).collect(),
        (Screen::Speakers, _) => (0..CHANNELS).flat_map(|c| [Field::ChannelGain(c), Field::Delay(c), Field::Highpass(c), Field::Lowpass(c)]).collect(),
        _ => Vec::new(),
    }
}

/// A band's centre as the bands' captions say it: "31", "1k".
fn centre(i: usize) -> String {
    match oneauto_dsp::FREQS[i.min(BANDS - 1)] {
        hz if hz >= 1000.0 => format!("{}k", hz / 1000.0),
        hz => format!("{hz}"),
    }
}

/// A slider's caption: the band's centre ("31", "1k"), or in the advanced view (`detail`) the value's name
/// ("Frequency"); the channel's value's name ("Level").
pub fn caption(field: Field, detail: bool) -> String {
    match field {
        Field::Freq(_) if detail => "Frequency".into(),
        Field::Gain(_) if detail => "Gain".into(),
        Field::Q(_) if detail => "Width (Q)".into(),
        Field::Gain(i) | Field::Freq(i) | Field::Q(i) => centre(i),
        Field::ChannelGain(_) => "Level".into(),
        Field::Delay(_) => "Distance".into(),
        Field::Highpass(_) => "High-pass".into(),
        Field::Lowpass(_) => "Low-pass".into(),
        Field::Preamp => "Preamp".into(),
        Field::LoudnessRef => "Loudness".into(),
    }
}

/// The response curve's columns: ten octaves across from 22 Hz, one a band's slider wide, so each band's ISO centre
/// sits over its slider. A column is (the line's low and high, its fill), fractions of ±`CURVE_DB` from the foot.
const CURVE_COLS: usize = 100;
const CURVE_DB: f64 = 18.0;

/// Where `hz` falls across the curve, 0 to 1.
pub fn across(hz: f64) -> f32 {
    (((hz / 31.25).log2() + 0.5) / 10.0).clamp(0.0, 1.0) as f32
}

/// The Equaliser's response with loudness at `volume`, column by column.
pub fn curve(d: &DspSettings, volume: u32) -> Vec<(f32, f32, f32)> {
    let edges: Vec<f64> = (0..=CURVE_COLS).map(|i| 31.25 * 2f64.powf(i as f64 * 10.0 / CURVE_COLS as f64 - 0.5)).collect();
    let y = |db: f64| ((db + CURVE_DB) / (2.0 * CURVE_DB)).clamp(0.0, 1.0) as f32;
    d.curve(volume, &edges).windows(2).map(|w| (y(w[0].min(w[1])), y(w[0].max(w[1])), y((w[0] + w[1]) / 2.0))).collect()
}

/// The loudest the DSP makes a full-scale signal at full volume, in dB: the response's top (band centres included,
/// where a narrow peak is), the preamp and the louder channel's level. Full volume is the worst case: loudness adds at
/// most 0.54 dB of bass for each dB the volume takes off. Over 0 dB the limiter holds it down.
pub fn peak_db(d: &DspSettings) -> f64 {
    let hz: Vec<f64> = (0..=240).map(|i| 20.0 * 1000f64.powf(f64::from(i) / 240.0)).chain(d.bands.iter().map(|b| b.freq)).collect();
    let top = d.curve(100, &hz).into_iter().fold(f64::NEG_INFINITY, f64::max);
    top + d.preamp_db + d.channels.iter().map(|c| c.gain_db).fold(f64::NEG_INFINITY, f64::max)
}

/// The curve's line on the peak, and whether it warns: over full scale, the preamp that makes room.
pub fn peak_line(d: &DspSettings) -> (String, bool) {
    match peak_db(d) {
        p if p > 0.05 => (format!("Full-volume peak {p:+.1} dB may clip: preamp {:+.1} dB", d.preamp_db - p), true),
        p => (format!("Full-volume peak {p:+.1} dB"), false),
    }
}

/// The advanced view's band row: which band, where.
pub fn band_text(d: &DspSettings, i: usize) -> String {
    format!("Band {} · {}", i + 1, Field::Freq(i).show(d.bands[i.min(BANDS - 1)].freq))
}

/// A band's filter types: the outer bands' a shelf or a peak; the others a peak only.
fn kinds(i: usize) -> &'static [Kind] {
    match i {
        0 => &[Kind::Peak, Kind::LowShelf],
        i if i == BANDS - 1 => &[Kind::Peak, Kind::HighShelf],
        _ => &[Kind::Peak],
    }
}

/// The type row's text, and whether the band has a choice.
pub fn kind_text(d: &DspSettings, i: usize) -> (String, bool) {
    let name = match d.bands[i.min(BANDS - 1)].kind {
        Kind::Peak => "Peak",
        Kind::LowShelf => "Low shelf",
        Kind::HighShelf => "High shelf",
    };
    (name.into(), kinds(i).len() > 1)
}

/// A step of the type row: the band's next type, if it has one.
pub fn next_kind(d: &DspSettings, i: usize, by: i32) -> Option<Cmd> {
    let k = kinds(i);
    let at = k.iter().position(|&x| x == d.bands[i.min(BANDS - 1)].kind).unwrap_or(0) as i32;
    (k.len() > 1).then(|| Cmd::Kind(i, k[(at + by).rem_euclid(k.len() as i32) as usize]))
}

/// The panel's title and its choices top to bottom (button, label, what it does); Cancel last.
pub fn choices(screen: Screen, panel: Panel, d: &DspSettings) -> (String, Vec<(ButtonId, &'static str, String)>) {
    let mut c = match (screen, panel) {
        (Screen::Equaliser, Panel::Presets) => {
            let mut c = Vec::new();
            if let Some(n) = new_preset_name(d) {
                c.push((ButtonId::SavePreset, "Save as new…", format!("type its name, or Done for \"{n}\"")));
            }
            if let Some(n) = user_preset(d) {
                c.push((ButtonId::RenamePreset, "Rename…", format!("type a new name for \"{n}\"")));
                c.push((ButtonId::DeletePreset, "Delete", format!("remove \"{n}\"")));
            }
            let full = if c.first().is_some_and(|c| c.0 == ButtonId::SavePreset) { "" } else { ": 8 saved, delete one to save another" };
            return (format!("Preset: {}{full}", d.preset_label()), c.into_iter().chain([(ButtonId::PanelCancel, "Cancel", String::new())]).collect());
        }
        (Screen::Equaliser, Panel::Reset) => vec![
            (ButtonId::ResetFlat, "Flat", "every band and the preamp to 0 dB; the bands stay where they are".into()),
            (ButtonId::ResetDefault, "Default", "the equaliser as shipped: the Flat preset. Your presets stay".into()),
        ],
        _ => vec![
            (ButtonId::ResetLevels, "Levels", "both speakers to 0 dB".into()),
            (ButtonId::ResetDistances, "Distances", "no delay on either".into()),
            (ButtonId::ResetCrossovers, "Crossovers", "high-pass and low-pass off".into()),
            (ButtonId::ResetAll, "All of them", "levels, distances and crossovers".into()),
        ],
    };
    c.push((ButtonId::PanelCancel, "Cancel", String::new()));
    let title = if screen == Screen::Equaliser { "Reset the equaliser to" } else { "Reset which speaker settings?" };
    (title.into(), c)
}

/// The reset a panel's choice asks for.
pub fn reset_of(b: ButtonId) -> Option<oneauto_dsp::Reset> {
    use oneauto_dsp::Reset;
    Some(match b {
        ButtonId::ResetFlat => Reset::Flat,
        ButtonId::ResetDefault => Reset::Default,
        ButtonId::ResetLevels => Reset::Levels,
        ButtonId::ResetDistances => Reset::Distances,
        ButtonId::ResetCrossovers => Reset::Crossovers,
        ButtonId::ResetAll => Reset::Speakers,
        _ => return None,
    })
}

/// A log field's steps from its range's bottom to its top (the last one held at the top), and whether its far end
/// is one more notch: off.
fn notches(field: Field) -> (f64, Option<bool>) {
    let r = field.range();
    let steps = ((r.max / r.min).log2() / r.step - 1e-9).ceil();
    let off = match field {
        Field::Highpass(_) => Some(true), // off at the bottom
        Field::Lowpass(_) => Some(false), // off at the top
        _ => None,
    };
    (steps, off)
}

/// The value at `f` along a slider (0 at its bottom or left, 1 at its top or right), on the field's step grid: 0.5 dB,
/// 0.05 ms, or a sixth of an octave for a frequency. A crossover is off at its end: a high-pass at 0, a low-pass at 1.
pub fn value(field: Field, f: f32) -> f64 {
    let r = field.range();
    let f = if f.is_nan() { 0.0 } else { f64::from(f.clamp(0.0, 1.0)) };
    if !r.log {
        return r.min + (f * (r.max - r.min) / r.step).round() * r.step;
    }
    let (steps, off) = notches(field);
    let n = steps + if off.is_some() { 1.0 } else { 0.0 };
    let k = (f * n).round();
    let k = match off {
        Some(true) if k == 0.0 => return 0.0,
        Some(true) => k - 1.0,
        Some(false) if k == n => return 0.0,
        _ => k,
    };
    (r.min * 2f64.powf(k * r.step)).min(r.max)
}

/// Where `v` sits along a slider: `value`'s inverse, 0 to 1.
pub fn pos(field: Field, v: f64) -> f32 {
    let r = field.range();
    if !r.log {
        return ((v.clamp(r.min, r.max) - r.min) / (r.max - r.min)) as f32;
    }
    let (steps, off) = notches(field);
    let n = steps + if off.is_some() { 1.0 } else { 0.0 };
    let k = match off {
        Some(true) if v == 0.0 => 0.0,
        Some(false) if v == 0.0 => n,
        _ => ((v.clamp(r.min, r.max) / r.min).log2() / r.step).round().min(steps) + if off == Some(true) { 1.0 } else { 0.0 },
    };
    (k / n) as f32
}

/// The preset a step `by` of the Equaliser's preset row asks for: the built-ins, then the user's, round; from
/// "Custom" (a band changed by hand) a step up is the first, a step down the last.
pub fn next_preset(d: &DspSettings, by: i32) -> String {
    let names = d.presets();
    let at = names.iter().position(|(n, _)| *n == d.preset).map_or(if by > 0 { -1 } else { 0 }, |i| i as i32);
    names[(at + by).rem_euclid(names.len() as i32) as usize].0.clone()
}

/// The name Save gives the bands when none is typed: the lowest free "User N"; none once the user presets are full.
pub fn new_preset_name(d: &DspSettings) -> Option<String> {
    (d.user_presets.len() < MAX_USER_PRESETS).then(|| (1..).map(|i| format!("User {i}")).find(|n| d.user_presets.iter().all(|p| p.name != *n)))?
}

/// The preset shown, if it is the user's own (Delete removes it); none for a built-in or Custom.
pub fn user_preset(d: &DspSettings) -> Option<&str> {
    d.user_presets.iter().find(|p| p.name == d.preset).map(|p| p.name.as_str())
}

/// O-9: the Loudness row's references, weakest first: the volume at which the system plays at a normal level, 30 %
/// to 100 % (as the mixer's gain, the volume squared: 40 log10), then above full volume for a volume knob outside
/// OneAuto, where the row's dB are how far below a normal level the system plays with OneAuto at 100 %.
const REF_PERCENT: [u32; 8] = [30, 40, 50, 60, 70, 80, 90, 100];
const REF_OUTSIDE: [(f64, &str); 3] = [(10.0, "light"), (20.0, "medium"), (30.0, "strong")];

fn loudness_refs() -> impl Iterator<Item = f64> {
    REF_PERCENT.iter().map(|&p| 40.0 * (f64::from(p) / 100.0).log10()).chain(REF_OUTSIDE.iter().map(|r| r.0))
}

/// The reference nearest `db`'s place among `loudness_refs`.
fn ref_index(db: f64) -> usize {
    loudness_refs().enumerate().min_by(|a, b| (a.1 - db).abs().total_cmp(&(b.1 - db).abs())).map_or(0, |(i, _)| i)
}

/// The Loudness row's text: off, or on with its reference.
pub fn loudness_label(d: &DspSettings) -> String {
    let i = ref_index(d.loudness_ref_db);
    match REF_OUTSIDE.get(i.wrapping_sub(REF_PERCENT.len())) {
        _ if !d.loudness => "Loudness: off".into(),
        Some((_, name)) => format!("Loudness: outside volume knob, {name}"),
        None => format!("Loudness: normal level at {} %", REF_PERCENT[i.min(REF_PERCENT.len() - 1)]),
    }
}

/// The note under it, with the DSP on.
pub fn loudness_note(d: &DspSettings) -> &'static str {
    match (d.loudness, ref_index(d.loudness_ref_db) >= REF_PERCENT.len()) {
        (false, _) => "bass and treble for quiet listening, after ISO 226",
        (true, false) => "set where it plays at a normal level: more bass and treble below",
        (true, true) => "a fixed boost for a quiet system at full volume, more below",
    }
}

/// A step `by` of the Loudness row: from off, on at its reference; on, the next reference, off past either end.
pub fn loudness_step(d: &DspSettings, by: i32) -> Cmd {
    let refs: Vec<f64> = loudness_refs().collect();
    let next = ref_index(d.loudness_ref_db) as i32 + by.signum();
    match usize::try_from(next).ok().and_then(|i| refs.get(i)) {
        _ if !d.loudness => Cmd::Loudness(true),
        Some(&db) => Cmd::Set(Field::LoudnessRef, db),
        None => Cmd::Loudness(false),
    }
}

/// What the status bar says of the audio path, from `audio::out::status_line`: "DSP" while the DSP stage runs,
/// "Bit-perfect" when the device takes the stream as it is; nothing when resampled or with no device.
pub fn audio_mode(line: &str) -> &'static str {
    match line {
        // pre2: an External DSP output resamples everything to its one rate.
        l if l.ends_with(crate::audio::out::TO_EXTERNAL) => "48 kHz to external DSP",
        l if l.ends_with("DSP") => "DSP",
        l if l.ends_with("bit-perfect") => "Bit-perfect",
        _ => "",
    }
}

/// pre2: Settings › Sound › Output and microphone, a role's choices: automatic first ("auto" for the output, "" for
/// the microphone), then each card that can do the job (an output best first, as automatic would take them), then the
/// saved card while it isn't plugged in, so a step keeps it.
pub fn role_choices(cards: &[Card], saved: &str, mic: bool) -> Vec<String> {
    let able: Vec<&Card> = if mic { cards.iter().filter(|c| c.capture).collect() } else { pick_cards(cards, "auto").into_iter().map(|(c, _)| c).collect() };
    let mut c: Vec<String> = std::iter::once(if mic { "" } else { "auto" }.to_string()).chain(able.iter().map(|c| format!("card:{}", c.id))).collect();
    if saved.starts_with("card:") && !c.iter().any(|x| x == saved) {
        c.push(saved.to_string());
    }
    c
}

/// A role's row: "Output: Automatic", the saved card's name, or its id and "not plugged in"; and its note, the cards
/// that can do the job with the one in use (`now`, a card's name) marked, or what happens while the saved one is away.
pub fn role_row(cards: &[Card], saved: &str, mic: bool, now: Option<&str>) -> (String, String) {
    let what = if mic { "Microphone" } else { "Output" };
    let names: Vec<String> = role_choices(cards, "", mic).iter().filter_map(|k| cards.iter().find(|c| Some(c.id.as_str()) == k.strip_prefix("card:"))).map(|c| if Some(c.name.as_str()) == now { format!("{} (in use)", c.name) } else { c.name.clone() }).collect();
    let list = match names.is_empty() {
        true if mic => "No card can record: no microphone".to_string(),
        true => "No sound card found".to_string(),
        false => names.join(" · "),
    };
    match saved.strip_prefix("card:") {
        None => (format!("{what}: Automatic"), list),
        Some(id) => match cards.iter().find(|c| c.id == id && if mic { c.capture } else { c.play }) {
            Some(c) => (format!("{what}: {}", c.name), list),
            None => (format!("{what}: {id}, not plugged in"), format!("Automatic until it is plugged in again{}", now.map(|n| format!(" · now: {n}")).unwrap_or_default())),
        },
    }
}

/// Now Playing's format line with the DSP running: "DSP" where it said "bit-perfect", or after the rest.
pub fn with_dsp(format: &str, dsp: bool) -> String {
    match format.strip_suffix("bit-perfect") {
        _ if !dsp || format.is_empty() => format.to_string(),
        Some(head) => format!("{head}DSP"),
        None => format!("{format} · DSP"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oneauto_dsp::CHANNEL_NAMES;

    #[test]
    fn the_pages_sliders() {
        assert_eq!(fields(Screen::Equaliser, None), (0..BANDS).map(Field::Gain).collect::<Vec<_>>());
        assert_eq!(fields(Screen::Equaliser, Some(3)), [Field::Freq(3), Field::Gain(3), Field::Q(3), Field::Preamp]);
        let speakers: Vec<Field> = (0..CHANNELS).flat_map(|c| [Field::ChannelGain(c), Field::Delay(c), Field::Highpass(c), Field::Lowpass(c)]).collect();
        assert_eq!(fields(Screen::Speakers, None), speakers);
        assert!(fields(Screen::Settings, None).is_empty() && fields(Screen::Home, Some(1)).is_empty());
        let bands: Vec<String> = (0..BANDS).map(|i| caption(Field::Gain(i), false)).collect();
        assert_eq!(bands, ["31", "63", "125", "250", "500", "1k", "2k", "4k", "8k", "16k"]);
        assert_eq!([Field::ChannelGain(0), Field::Delay(1), Field::Highpass(0), Field::Lowpass(1)].map(|f| caption(f, false)), ["Level", "Distance", "High-pass", "Low-pass"]);
        assert_eq!(fields(Screen::Equaliser, Some(0)).into_iter().map(|f| caption(f, true)).collect::<Vec<_>>(), ["Frequency", "Gain", "Width (Q)", "Preamp"]);
        assert_eq!(CHANNEL_NAMES, ["Left", "Right"]);
    }

    /// A slider's ends are its range's, every value it gives is on the step grid, and `pos` takes a value back to
    /// where `value` found it; a crossover's far end is off.
    #[test]
    fn sliders_map_both_ways_on_the_grid() {
        assert_eq!((value(Field::Gain(0), 0.0), value(Field::Gain(0), 0.5), value(Field::Gain(0), 1.0)), (-15.0, 0.0, 15.0));
        assert_eq!(value(Field::Gain(0), 0.51), 0.5, "0.5 dB steps");
        assert_eq!((value(Field::ChannelGain(0), 0.0), value(Field::ChannelGain(0), 1.0)), (-20.0, 6.0));
        assert_eq!((value(Field::Delay(0), 0.0), value(Field::Delay(0), 1.0)), (0.0, 20.0));
        assert!((value(Field::Delay(0), 0.1234) - 2.45).abs() < 1e-9, "{}", value(Field::Delay(0), 0.1234));
        assert_eq!((value(Field::Highpass(0), 0.0), value(Field::Lowpass(0), 1.0)), (0.0, 0.0), "off at the far end");
        assert_eq!((value(Field::Highpass(0), 1.0), value(Field::Lowpass(0), 0.0)), (5000.0, 40.0));
        assert!((value(Field::Highpass(0), 0.03) - 20.0).abs() < 1e-9, "the first notch past off: 20 Hz");
        assert_eq!(value(Field::Freq(9), 1.0), 20_000.0);
        assert_eq!((value(Field::Gain(0), -3.0), value(Field::Gain(0), 9.0), value(Field::Gain(0), f32::NAN)), (-15.0, 15.0, -15.0), "held in range");
        for field in [Field::Gain(3), Field::ChannelGain(1), Field::Delay(0), Field::Highpass(1), Field::Lowpass(0), Field::Freq(2)] {
            let r = field.range();
            for i in 0..=400 {
                let v = value(field, i as f32 / 400.0);
                assert!(v == 0.0 || (r.min..=r.max).contains(&v), "{field:?}: {v}");
                if !r.log {
                    assert!(((v / r.step) - (v / r.step).round()).abs() < 1e-6, "{field:?}: {v} is off the grid");
                }
                assert!((value(field, pos(field, v)) - v).abs() < 1e-9, "{field:?}: {v} at {} back as {}", pos(field, v), value(field, pos(field, v)));
            }
        }
        assert_eq!((pos(Field::Gain(0), 0.0), pos(Field::Gain(0), 15.0), pos(Field::Gain(0), 99.0)), (0.5, 1.0, 1.0));
        assert_eq!((pos(Field::Highpass(0), 0.0), pos(Field::Lowpass(0), 0.0)), (0.0, 1.0), "off at its end");
        // A knob's step of a crossover lands on the slider's notches: Step and the slider agree.
        let mut d = DspSettings::default();
        d.apply(Cmd::Step(Field::Highpass(0), 1));
        d.apply(Cmd::Step(Field::Highpass(0), 6));
        assert!((d.channels[0].highpass_hz - 40.0).abs() < 1e-9);
        assert!((value(Field::Highpass(0), pos(Field::Highpass(0), 40.0)) - 40.0).abs() < 1e-9);
    }

    /// fx-dsp: the curve puts a band's boost over its slider; the peak counts the preamp and the louder channel and
    /// warns over 0 dB; only the outer bands change type; the panels' choices.
    #[test]
    fn curve_peak_types_and_panels() {
        use ButtonId::{Back, DeletePreset, PanelCancel, RenamePreset, ResetAll, ResetCrossovers, ResetDefault, ResetDistances, ResetFlat, ResetLevels, SavePreset};
        let mut d = DspSettings::default();
        assert!(curve(&d, 80).iter().all(|c| c.0 == 0.5 && c.1 == 0.5 && c.2 == 0.5), "flat: the 0 dB line");
        d.apply(Cmd::Set(Field::Gain(5), 9.0));
        let c = curve(&d, 80);
        let top = c.iter().enumerate().max_by(|a, b| a.1.1.total_cmp(&b.1.1)).unwrap().0;
        assert_eq!(top * BANDS / c.len(), 5, "the 1k band's top is over its slider");
        assert!((across(1000.0) - 0.55).abs() < 1e-3);
        assert!((peak_db(&d) - 9.0).abs() < 0.05, "{}", peak_db(&d));
        assert!(peak_line(&d).1, "+9 dB may clip: {:?}", peak_line(&d));
        d.apply(Cmd::Set(Field::Preamp, -9.0));
        assert!(!peak_line(&d).1 && peak_db(&d).abs() < 0.05, "{:?}", peak_line(&d));
        d.channels[1].gain_db = 2.0;
        assert!((peak_db(&d) - 2.0).abs() < 0.05, "the louder channel");
        d.loudness = true;
        assert!((peak_db(&d) - 2.0).abs() < 0.05, "loudness adds nothing at full volume with the reference at 100 %");
        d.apply(Cmd::Set(Field::LoudnessRef, 20.0));
        assert!(peak_db(&d) > 3.0, "but does for an outside volume knob (+10 dB at 20 Hz): {}", peak_db(&d));
        assert_eq!((kind_text(&d, 0).1, kind_text(&d, 4).1, kind_text(&d, 9).1), (true, false, true));
        assert_eq!(next_kind(&d, 0, 1), Some(Cmd::Kind(0, Kind::LowShelf)));
        assert_eq!(next_kind(&d, 9, -1), Some(Cmd::Kind(9, Kind::HighShelf)));
        assert_eq!(next_kind(&d, 4, 1), None);
        let ids = |s, p, d: &DspSettings| choices(s, p, d).1.into_iter().map(|c| c.0).collect::<Vec<_>>();
        assert_eq!(ids(Screen::Equaliser, Panel::Presets, &d), [SavePreset, PanelCancel], "Custom: save only");
        d.apply(Cmd::SavePreset("Mine".into()));
        assert_eq!(ids(Screen::Equaliser, Panel::Presets, &d), [SavePreset, RenamePreset, DeletePreset, PanelCancel]);
        (1..8).for_each(|i| d.apply(Cmd::SavePreset(format!("p{i}"))));
        assert_eq!(ids(Screen::Equaliser, Panel::Presets, &d), [RenamePreset, DeletePreset, PanelCancel], "full: no Save");
        assert!(choices(Screen::Equaliser, Panel::Presets, &d).0.contains("8 saved"));
        assert_eq!(ids(Screen::Equaliser, Panel::Reset, &d), [ResetFlat, ResetDefault, PanelCancel]);
        assert_eq!(ids(Screen::Speakers, Panel::Reset, &d), [ResetLevels, ResetDistances, ResetCrossovers, ResetAll, PanelCancel]);
        assert_eq!([ResetFlat, ResetAll, Back].map(reset_of), [Some(oneauto_dsp::Reset::Flat), Some(oneauto_dsp::Reset::Speakers), None]);
    }

    #[test]
    fn presets_step_round_and_save_numbered() {
        let mut d = DspSettings::default();
        assert_eq!((next_preset(&d, 1), next_preset(&d, -1)), ("Bass".to_string(), "Night".to_string()));
        assert_eq!(user_preset(&d), None);
        assert_eq!(new_preset_name(&d).as_deref(), Some("User 1"));
        d.apply(Cmd::Step(Field::Gain(0), 1));
        assert_eq!(d.preset_label(), "Custom");
        assert_eq!((next_preset(&d, 1), next_preset(&d, -1)), ("Flat".to_string(), "Night".to_string()), "from Custom");
        d.apply(Cmd::SavePreset(new_preset_name(&d).unwrap()));
        assert_eq!((d.preset_label(), user_preset(&d)), ("User 1", Some("User 1")));
        assert_eq!((next_preset(&d, 1), next_preset(&d, -1)), ("Flat".to_string(), "Night".to_string()), "after the last, the first");
        d.apply(Cmd::SavePreset("User 3".into()));
        assert_eq!(new_preset_name(&d).as_deref(), Some("User 2"), "the lowest free number");
        d.apply(Cmd::Preset("Vocal".into()));
        assert_eq!(user_preset(&d), None, "a built-in is not the user's");
        while let Some(name) = new_preset_name(&d) {
            d.apply(Cmd::SavePreset(name));
        }
        assert_eq!(d.user_presets.len(), MAX_USER_PRESETS, "Save stops when they are full");
    }

    #[test]
    fn bit_perfect_or_dsp() {
        assert_eq!(audio_mode("audio: USB Audio DAC (usb) 96000 Hz S32_LE bit-perfect"), "Bit-perfect");
        assert_eq!(audio_mode("audio: USB Audio DAC (usb) 96000 Hz S32_LE DSP"), "DSP");
        assert_eq!(audio_mode("audio: USB Audio DAC (usb) 48000 Hz S32_LE resampled, DSP"), "DSP");
        assert_eq!(audio_mode("audio: HDMI (hdmi) 48000 Hz S16_LE resampled"), "");
        assert_eq!(audio_mode(""), "");
        assert_eq!(audio_mode("audio: S.M.S.L PO100 (usb) 48000 Hz S32_LE to external DSP"), "48 kHz to external DSP", "never bit-perfect");
        assert_eq!(with_dsp("FLAC · 24-bit · 96 kHz · bit-perfect", true), "FLAC · 24-bit · 96 kHz · DSP");
        assert_eq!(with_dsp("FLAC · 24-bit · 96 kHz · bit-perfect", false), "FLAC · 24-bit · 96 kHz · bit-perfect");
        assert_eq!(with_dsp("MP3 · 44.1 kHz → 48 kHz resampled", true), "MP3 · 44.1 kHz → 48 kHz resampled · DSP");
        assert_eq!(with_dsp("", true), "", "nothing playing");
    }

    /// pre2: the roles' rows with the maintainer's two cards (the S.M.S.L for output, a CM108-type card recording only): the
    /// cards that can do each job listed with the one in use marked; a saved card away says automatic meanwhile.
    #[test]
    fn output_and_microphone_rows() {
        let card = |id: &str, name: &str, play, capture| Card { id: id.into(), driver: "USB-Audio".into(), name: name.into(), play, capture };
        let cards = [card("Device", "USB Audio Device", false, true), card("PO100", "S.M.S.L PO100", true, false)];
        assert_eq!(role_choices(&cards, "auto", false), ["auto", "card:PO100"], "the recording-only card is no output");
        assert_eq!(role_choices(&cards, "", true), ["", "card:Device"]);
        assert_eq!(role_row(&cards, "auto", false, Some("S.M.S.L PO100")), ("Output: Automatic".into(), "S.M.S.L PO100 (in use)".into()));
        assert_eq!(role_row(&cards, "card:PO100", false, Some("S.M.S.L PO100")).0, "Output: S.M.S.L PO100");
        assert_eq!(role_row(&cards, "card:Device", true, None), ("Microphone: USB Audio Device".into(), "USB Audio Device".into()));
        let away = role_row(&cards[..1], "card:PO100", false, Some("vc4-hdmi-0"));
        assert_eq!(away, ("Output: PO100, not plugged in".into(), "Automatic until it is plugged in again · now: vc4-hdmi-0".into()));
        assert_eq!(role_choices(&cards[..1], "card:PO100", false), ["auto", "card:PO100"], "kept while away");
        assert_eq!(role_row(&cards[1..], "", true, None).1, "No card can record: no microphone");
    }
}
