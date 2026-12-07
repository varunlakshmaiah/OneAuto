// SPDX-License-Identifier: GPL-3.0-or-later
//! The phrase layer: a manoeuvre, the distance to it and the speed become the text OneAuto speaks, in the user's units.
//! A language is one `Language` impl (its words and word order); `English` is the first, `for_lang` finds one by the tag
//! the helper's voice carries. Each prompt has a `key` that names the manoeuvre and the stage, so the queue says each
//! stage once however often it is asked.

use oneauto_navtypes::{Maneuver, Turn};

use crate::proto::MAX_TEXT;

/// The user's distance units (the app maps `units::Dist` to this: it holds no unit logic of its own).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Units {
    Metric,
    Imperial,
}

/// How near the manoeuvre is: `Prepare` says the distance, `Now` says only what to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Prepare,
    Now,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Spoken {
    /// Names the manoeuvre (its index in the route) and the stage: the queue's dedupe key.
    pub key: String,
    pub text: String,
    pub stage: Stage,
}

/// One language's words. Each method returns a whole phrase, so a language may order the words as it needs.
pub trait Language: Sync {
    /// The voice's tag, one of `proto::LANGS`.
    fn tag(&self) -> &'static str;
    /// "In 500 metres, turn left onto MG Road".
    fn prepare(&self, distance: f64, units: Units, turn: Turn, street: Option<&str>) -> String;
    /// "Turn left onto MG Road".
    fn now(&self, turn: Turn, street: Option<&str>) -> String;
    fn recalculating(&self) -> String;
    /// An intermediate stop of a multi-stop route was reached.
    fn stop_reached(&self) -> String;
    /// Over the posted limit (km/h), only said when the driver turned the alert on.
    fn speeding(&self, limit_kmh: u16) -> String;
}

/// The language for a tag ("en", "en-US"), if there is one.
pub fn for_lang(tag: &str) -> Option<&'static dyn Language> {
    match tag {
        "en" | "en-US" => Some(&English),
        "hi" => Some(&crate::indic::HINDI),
        "kn" => Some(&crate::indic::KANNADA),
        "ta" => Some(&crate::indic::TAMIL),
        "te" => Some(&crate::indic::TELUGU),
        _ => None,
    }
}

pub struct English;

fn ordinal(n: u8) -> String {
    const W: [&str; 10] = ["first", "second", "third", "fourth", "fifth", "sixth", "seventh", "eighth", "ninth", "tenth"];
    match n {
        1..=10 => W[n as usize - 1].into(),
        n => format!("{n}th"),
    }
}

impl English {
    /// The action alone ("turn left", "at the roundabout, take the second exit"), without the street.
    fn action(turn: Turn) -> String {
        match turn {
            Turn::Depart => "start driving".into(),
            Turn::Straight => "continue straight".into(),
            Turn::SlightLeft => "keep left".into(),
            Turn::Left => "turn left".into(),
            Turn::SharpLeft => "turn sharp left".into(),
            Turn::SlightRight => "keep right".into(),
            Turn::Right => "turn right".into(),
            Turn::SharpRight => "turn sharp right".into(),
            Turn::UTurn => "make a U-turn".into(),
            Turn::Roundabout(n) => format!("at the roundabout, take the {} exit", ordinal(n)),
            Turn::Merge => "merge".into(),
            Turn::Arrive => "you will arrive at your destination".into(),
        }
    }

    fn with_street(action: String, turn: Turn, street: Option<&str>) -> String {
        match street.map(clean_street).filter(|s| !s.is_empty()) {
            Some(s) if turn == Turn::Straight => format!("{action} on {s}"),
            Some(s) if !matches!(turn, Turn::Arrive | Turn::Depart) => format!("{action} onto {s}"),
            _ => action,
        }
    }
}

/// A street's name as it is spoken: no control or markup characters, one space between words, at most 60 characters and 120 bytes (Indic scripts are 3 bytes a character, and a long
/// name must not push the whole phrase past the helper's bound).
pub(crate) fn clean_street(s: &str) -> String {
    let t: String = s.chars().map(|c| if c.is_control() || "[]<>&\"".contains(c) { ' ' } else { c }).collect();
    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
    let end = t.char_indices().nth(60).map_or(t.len(), |(i, _)| i).min(120);
    let end = (0..=end).rev().find(|&i| t.is_char_boundary(i)).unwrap_or(0);
    t[..end].trim_end().to_string()
}

fn capital(mut s: String) -> String {
    if let Some(c) = s.get(..1).map(|c| c.to_uppercase()) {
        s.replace_range(..1, &c);
    }
    s
}

impl Language for English {
    fn tag(&self) -> &'static str {
        "en"
    }

    fn prepare(&self, distance: f64, units: Units, turn: Turn, street: Option<&str>) -> String {
        let a = Self::with_street(Self::action(turn), turn, street);
        let d = distance_words(distance, units);
        format!("In {d}, {a}")
    }

    fn now(&self, turn: Turn, street: Option<&str>) -> String {
        if turn == Turn::Arrive {
            return "You have arrived".into();
        }
        capital(Self::with_street(Self::action(turn), turn, street))
    }

    fn recalculating(&self) -> String {
        "Recalculating".into()
    }

    fn stop_reached(&self) -> String {
        "Stop reached".into()
    }

    fn speeding(&self, limit_kmh: u16) -> String {
        format!("Speed limit {limit_kmh}")
    }
}

/// A distance rounded the way a driver wants to hear it, before any language says it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dist {
    Metres(u32),
    /// Whole kilometres, and a further 500 m when `half`.
    Km { whole: u32, half: bool },
    Feet(u32),
    HalfMile,
    /// Miles and tenths of a mile.
    Miles { whole: u32, tenth: u32 },
}

/// Metric: to 10 m below 100 m, to 50 m below 1 km, then to half a kilometre below 10 km, whole above. Imperial: to 50 ft
/// below 300 ft, to 100 ft below 1000 ft, then to a tenth of a mile below a mile, half a mile below 10 miles, whole above.
pub fn distance_parts(metres: f64, units: Units) -> Dist {
    let m = metres.max(0.0);
    let round = |v: f64, step: f64| (v / step).round() * step;
    match units {
        Units::Metric => {
            let r = if m < 100.0 { round(m, 10.0).max(10.0) } else if m < 975.0 { round(m, 50.0) } else { round(m / 1000.0, if m < 9750.0 { 0.5 } else { 1.0 }) * 1000.0 };
            let r = r as u32;
            if r < 1000 { Dist::Metres(r) } else { Dist::Km { whole: r / 1000, half: r % 1000 == 500 } }
        }
        Units::Imperial => {
            let ft = m / crate::M_PER_FT;
            let r = if ft < 300.0 { round(ft, 50.0).max(50.0) } else if ft < 950.0 { round(ft, 100.0) } else { f64::MAX };
            if r < 1000.0 {
                return Dist::Feet(r as u32);
            }
            let mi = m / crate::M_PER_MI;
            let v = if mi < 1.0 { round(mi, 0.1) } else if mi < 9.75 { round(mi, 0.5) } else { round(mi, 1.0) };
            let tenths = (v * 10.0).round() as u32;
            if tenths == 5 { Dist::HalfMile } else { Dist::Miles { whole: tenths / 10, tenth: tenths % 10 } }
        }
    }
}

/// "500 metres", "1.5 kilometres", "300 feet", "half a mile".
pub fn distance_words(metres: f64, units: Units) -> String {
    let plural = |n: u32, one: &str, many: &str| if n == 1 { format!("1 {one}") } else { format!("{n} {many}") };
    match distance_parts(metres, units) {
        Dist::Metres(n) => format!("{n} metres"),
        Dist::Km { whole, half: false } => plural(whole, "kilometre", "kilometres"),
        Dist::Km { whole, half: true } => format!("{whole}.5 kilometres"),
        Dist::Feet(n) => format!("{n} feet"),
        Dist::HalfMile => "half a mile".into(),
        Dist::Miles { whole, tenth: 0 } => plural(whole, "mile", "miles"),
        Dist::Miles { whole, tenth } => format!("{whole}.{tenth} miles"),
    }
}

/// The distances at which a manoeuvre is announced, from the speed: `Now` within about 4 s of it (at least 40 m),
/// `Prepare` within about 40 s (300 m to 1.2 km). Beyond `Prepare` nothing is said.
pub fn stage_for(distance_m: f64, speed_mps: f64) -> Option<Stage> {
    let v = speed_mps.max(0.0);
    let now = (4.0 * v).max(40.0);
    let prepare = (40.0 * v).clamp(300.0, 1200.0);
    if distance_m <= now {
        Some(Stage::Now)
    } else if distance_m <= prepare {
        Some(Stage::Prepare)
    } else {
        None
    }
}

/// What to say for manoeuvre `m`, `to_m` metres ahead, at `speed_mps`: nothing when it is further than its first stage.
/// The text never exceeds the helper's bound (a long street name is cut).
pub fn for_maneuver(lang: &dyn Language, m: &Maneuver, to_m: f64, speed_mps: f64, units: Units) -> Option<Spoken> {
    let stage = stage_for(to_m, speed_mps)?;
    let street = m.street.as_deref();
    let (tag, text) = match stage {
        Stage::Prepare => ('p', lang.prepare(to_m, units, m.turn, street)),
        Stage::Now => ('n', lang.now(m.turn, street)),
    };
    let text = if text.len() > MAX_TEXT { lang.now(m.turn, None) } else { text };
    Some(Spoken { key: format!("m{}:{tag}", m.at), text, stage })
}

pub fn recalculating(lang: &dyn Language) -> Spoken {
    Spoken { key: "recalculating".into(), text: lang.recalculating(), stage: Stage::Now }
}

pub fn stop_reached(lang: &dyn Language) -> Spoken {
    Spoken { key: "stop-reached".into(), text: lang.stop_reached(), stage: Stage::Now }
}

pub fn speeding(lang: &dyn Language, limit_kmh: u16) -> Spoken {
    Spoken { key: "speeding".into(), text: lang.speeding(limit_kmh), stage: Stage::Now }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn man(turn: Turn, street: Option<&str>) -> Maneuver {
        Maneuver { turn, at: 7, distance_m: 0.0, street: street.map(Into::into) }
    }

    #[test]
    fn distances_are_rounded_for_the_ear_in_both_units() {
        let table: &[(f64, Units, &str)] = &[
            (4.0, Units::Metric, "10 metres"),
            (62.0, Units::Metric, "60 metres"),
            (120.0, Units::Metric, "100 metres"),
            (130.0, Units::Metric, "150 metres"),
            (480.0, Units::Metric, "500 metres"),
            (512.0, Units::Metric, "500 metres"),
            (970.0, Units::Metric, "950 metres"),
            (990.0, Units::Metric, "1 kilometre"),
            (1_240.0, Units::Metric, "1 kilometre"),
            (1_300.0, Units::Metric, "1.5 kilometres"),
            (2_100.0, Units::Metric, "2 kilometres"),
            (12_400.0, Units::Metric, "12 kilometres"),
            (40.0, Units::Imperial, "150 feet"),
        ];
        for &(m, u, want) in table {
            assert_eq!(distance_words(m, u), want, "{m} m {u:?}");
        }
        let ft = |f: f64| distance_words(f * crate::M_PER_FT, Units::Imperial);
        assert_eq!(ft(20.0), "50 feet");
        assert_eq!(ft(120.0), "100 feet");
        assert_eq!(ft(280.0), "300 feet");
        assert_eq!(ft(440.0), "400 feet");
        assert_eq!(ft(900.0), "900 feet");
        let mi = |v: f64| distance_words(v * crate::M_PER_MI, Units::Imperial);
        assert_eq!(mi(0.25), "0.3 miles");
        assert_eq!(mi(0.5), "half a mile");
        assert_eq!(mi(0.97), "1 mile");
        assert_eq!(mi(1.6), "1.5 miles");
        assert_eq!(mi(3.0), "3 miles");
        assert_eq!(mi(14.2), "14 miles");
    }

    #[test]
    fn the_prompts_in_english() {
        let e = &English;
        let say = |turn, street: Option<&str>, to: f64, v: f64, u| for_maneuver(e, &man(turn, street), to, v, u).map(|s| s.text);
        #[allow(clippy::type_complexity)]
        let t: &[(Turn, Option<&str>, f64, f64, Units, &str)] = &[
            (Turn::Left, Some("MG Road"), 500.0, 14.0, Units::Metric, "In 500 metres, turn left onto MG Road"),
            (Turn::Left, Some("MG Road"), 30.0, 14.0, Units::Metric, "Turn left onto MG Road"),
            (Turn::Right, None, 25.0, 5.0, Units::Metric, "Turn right"),
            (Turn::SlightLeft, None, 300.0, 14.0, Units::Metric, "In 300 metres, keep left"),
            (Turn::SlightLeft, None, 20.0, 14.0, Units::Metric, "Keep left"),
            (Turn::SharpRight, Some("Hosur Road"), 280.0, 14.0, Units::Metric, "In 300 metres, turn sharp right onto Hosur Road"),
            (Turn::UTurn, None, 150.0, 10.0, Units::Metric, "In 150 metres, make a U-turn"),
            (Turn::Straight, Some("Outer Ring Road"), 400.0, 20.0, Units::Metric, "In 400 metres, continue straight on Outer Ring Road"),
            (Turn::Merge, Some("NH 44"), 600.0, 28.0, Units::Metric, "In 600 metres, merge onto NH 44"),
            (Turn::Roundabout(2), None, 25.0, 8.0, Units::Metric, "At the roundabout, take the second exit"),
            (Turn::Roundabout(1), Some("Brigade Road"), 200.0, 8.0, Units::Metric, "In 200 metres, at the roundabout, take the first exit onto Brigade Road"),
            (Turn::Arrive, None, 20.0, 5.0, Units::Metric, "You have arrived"),
            (Turn::Arrive, Some("Home"), 180.0, 5.0, Units::Metric, "In 200 metres, you will arrive at your destination"),
        ];
        for (i, &(turn, street, to, v, u, want)) in t.iter().enumerate() {
            assert_eq!(say(turn, street, to, v, u).as_deref(), Some(want), "row {i}");
        }
        // The same left turn 500 m ahead in miles and feet: 500 m is 0.3 mile, so it is said in tenths of a mile.
        assert_eq!(say(Turn::Left, Some("MG Road"), 500.0, 14.0, Units::Imperial).as_deref(), Some("In 0.3 miles, turn left onto MG Road"));
        assert_eq!(say(Turn::Left, Some("MG Road"), 90.0, 5.0, Units::Imperial).as_deref(), Some("In 300 feet, turn left onto MG Road"));
        assert_eq!(say(Turn::Right, None, 2000.0, 14.0, Units::Metric), None, "too far to say anything");
        assert_eq!(recalculating(e).text, "Recalculating");
        assert_eq!(stop_reached(e).text, "Stop reached");
        assert_eq!(speeding(e, 50).text, "Speed limit 50");
        assert_eq!(for_lang("en-US").unwrap().tag(), "en");
        assert!(for_lang("hi").is_some() && for_lang("fr").is_none());
    }

    #[test]
    fn stages_follow_the_speed() {
        // 30 km/h in town: now at 40 m, prepare within 332 m. 100 km/h: now at 111 m, prepare within 1112 m.
        let (town, road) = (8.3, 27.8);
        for (d, v, want) in [(340.0, town, None), (300.0, town, Some(Stage::Prepare)), (45.0, town, Some(Stage::Prepare)), (39.0, town, Some(Stage::Now)), (1200.0, road, None), (1100.0, road, Some(Stage::Prepare)), (110.0, road, Some(Stage::Now)), (30.0, 0.0, Some(Stage::Now)), (1200.0, 40.0, Some(Stage::Prepare)), (1300.0, 40.0, None)] {
            assert_eq!(stage_for(d, v), want, "{d} m at {v} m/s");
        }
    }

    #[test]
    fn keys_name_the_manoeuvre_and_the_stage_and_ignore_the_distance() {
        let m = man(Turn::Left, None);
        let k = |to| for_maneuver(&English, &m, to, 14.0, Units::Metric).unwrap().key;
        assert_eq!((k(480.0), k(470.0), k(30.0)), ("m7:p".into(), "m7:p".into(), "m7:n".into()));
    }

    #[test]
    fn street_names_are_cleaned_and_the_text_stays_inside_the_helpers_bound() {
        let s = for_maneuver(&English, &man(Turn::Left, Some("A [[bad]]\n<b>Road</b>")), 20.0, 5.0, Units::Metric).unwrap();
        assert_eq!(s.text, "Turn left onto A bad b Road /b");
        let long = "Very Long Street Name ".repeat(40);
        let s = for_maneuver(&English, &man(Turn::Roundabout(3), Some(&long)), 400.0, 14.0, Units::Imperial).unwrap();
        assert!(s.text.len() <= MAX_TEXT && s.text.starts_with("In "), "{} {}", s.text.len(), s.text);
        assert_eq!(for_maneuver(&English, &man(Turn::Left, Some("   ")), 20.0, 5.0, Units::Metric).unwrap().text, "Turn left");
        let multibyte = "Çok Uzun Sokak Adı ".repeat(30);
        assert!(for_maneuver(&English, &man(Turn::Left, Some(&multibyte)), 20.0, 5.0, Units::Metric).unwrap().text.len() <= MAX_TEXT);
    }
}
