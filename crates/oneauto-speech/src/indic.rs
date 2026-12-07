// SPDX-License-Identifier: GPL-3.0-or-later
//! Hindi, Kannada, Tamil and Telugu prompts, in each language's own script, for the espeak-ng voices `hi`, `kn`, `ta` and
//! `te` (the image carries their data). One table of words per language and one implementation of `Language` over it:
//! the four share their shape (the distance first, the manoeuvre last; the street before the verb), so a language is its
//! words, not its code.
//!
//! Numbers are written as digits: espeak-ng reads them in the voice's own language (its number tables for hi, kn, ta
//! and te), so no number-to-words is needed here. Distances are metres or kilometres (a half kilometre is "1 kilometre
//! 500 metres", never a decimal, which a voice would read as "point five" in English), and feet or miles with a spoken
//! "point" for a tenth. The words were written for this table, not machine-translated; a native speaker's review is
//! owed (docs/user/languages.md says so).
//!
//! Not translated: the street's name (spoken as it is in the map data, whatever its script).

use oneauto_navtypes::Turn;

use crate::phrases::{Dist, Language, Units, clean_street, distance_parts};

pub struct Words {
    tag: &'static str,
    /// "In {d}, {a}": the distance, then the action.
    after: &'static str,
    /// An action on a street: "{s}" and "{a}".
    street: &'static str,
    depart: &'static str,
    straight: &'static str,
    slight_left: &'static str,
    left: &'static str,
    sharp_left: &'static str,
    slight_right: &'static str,
    right: &'static str,
    sharp_right: &'static str,
    u_turn: &'static str,
    merge: &'static str,
    /// "At the roundabout, take the {o} exit".
    roundabout: &'static str,
    /// The first ten exits; past them `exit_n`'s "{n}".
    ordinals: [&'static str; 10],
    exit_n: &'static str,
    arrive_soon: &'static str,
    arrived: &'static str,
    recalculating: &'static str,
    stop_reached: &'static str,
    /// "Speed limit {n}".
    speed_limit: &'static str,
    metres: &'static str,
    kilometres: &'static str,
    feet: &'static str,
    miles: &'static str,
    half_mile: &'static str,
    /// The spoken decimal point ("0 point 3 miles").
    point: &'static str,
}

pub static HINDI: Words = Words {
    tag: "hi",
    after: "{d} बाद, {a}",
    street: "{s} पर {a}",
    depart: "गाड़ी चलाना शुरू करें",
    straight: "सीधे चलते रहें",
    slight_left: "बाएँ रहें",
    left: "बाएँ मुड़ें",
    sharp_left: "तीखा बाएँ मुड़ें",
    slight_right: "दाएँ रहें",
    right: "दाएँ मुड़ें",
    sharp_right: "तीखा दाएँ मुड़ें",
    u_turn: "यू-टर्न लें",
    merge: "आगे सड़क में मिल जाएँ",
    roundabout: "गोल चक्कर पर {o} निकास लें",
    ordinals: ["पहला", "दूसरा", "तीसरा", "चौथा", "पाँचवाँ", "छठा", "सातवाँ", "आठवाँ", "नौवाँ", "दसवाँ"],
    exit_n: "{n} नंबर का",
    arrive_soon: "आप अपनी मंज़िल पर पहुँच जाएँगे",
    arrived: "आप अपनी मंज़िल पर पहुँच गए हैं",
    recalculating: "रास्ता फिर से तय किया जा रहा है",
    stop_reached: "आप पड़ाव पर पहुँच गए हैं",
    speed_limit: "गति सीमा {n}",
    metres: "मीटर",
    kilometres: "किलोमीटर",
    feet: "फ़ीट",
    miles: "मील",
    half_mile: "आधा मील",
    point: "पॉइंट",
};

pub static KANNADA: Words = Words {
    tag: "kn",
    after: "{d} ನಂತರ, {a}",
    street: "{s} ಕಡೆಗೆ {a}",
    depart: "ಚಾಲನೆ ಪ್ರಾರಂಭಿಸಿ",
    straight: "ನೇರವಾಗಿ ಮುಂದುವರಿಯಿರಿ",
    slight_left: "ಎಡಕ್ಕೆ ಇರಿ",
    left: "ಎಡಕ್ಕೆ ತಿರುಗಿ",
    sharp_left: "ತೀಕ್ಷ್ಣವಾಗಿ ಎಡಕ್ಕೆ ತಿರುಗಿ",
    slight_right: "ಬಲಕ್ಕೆ ಇರಿ",
    right: "ಬಲಕ್ಕೆ ತಿರುಗಿ",
    sharp_right: "ತೀಕ್ಷ್ಣವಾಗಿ ಬಲಕ್ಕೆ ತಿರುಗಿ",
    u_turn: "ಯು-ಟರ್ನ್ ತೆಗೆದುಕೊಳ್ಳಿ",
    merge: "ವಿಲೀನಗೊಳ್ಳಿ",
    roundabout: "ವೃತ್ತದಲ್ಲಿ {o} ನಿರ್ಗಮನ ತೆಗೆದುಕೊಳ್ಳಿ",
    ordinals: ["ಮೊದಲ", "ಎರಡನೇ", "ಮೂರನೇ", "ನಾಲ್ಕನೇ", "ಐದನೇ", "ಆರನೇ", "ಏಳನೇ", "ಎಂಟನೇ", "ಒಂಬತ್ತನೇ", "ಹತ್ತನೇ"],
    exit_n: "{n}ನೇ",
    arrive_soon: "ನೀವು ನಿಮ್ಮ ಗಮ್ಯಸ್ಥಾನ ತಲುಪುತ್ತೀರಿ",
    arrived: "ನೀವು ನಿಮ್ಮ ಗಮ್ಯಸ್ಥಾನ ತಲುಪಿದ್ದೀರಿ",
    recalculating: "ಮಾರ್ಗವನ್ನು ಮತ್ತೆ ಲೆಕ್ಕ ಹಾಕಲಾಗುತ್ತಿದೆ",
    stop_reached: "ನೀವು ನಿಲುಗಡೆ ತಲುಪಿದ್ದೀರಿ",
    speed_limit: "ವೇಗ ಮಿತಿ {n}",
    metres: "ಮೀಟರ್",
    kilometres: "ಕಿಲೋಮೀಟರ್",
    feet: "ಅಡಿ",
    miles: "ಮೈಲಿ",
    half_mile: "ಅರ್ಧ ಮೈಲಿ",
    point: "ಪಾಯಿಂಟ್",
};

pub static TAMIL: Words = Words {
    tag: "ta",
    after: "{d} தொலைவில், {a}",
    street: "{s} நோக்கி {a}",
    depart: "வாகனத்தை ஓட்டத் தொடங்குங்கள்",
    straight: "நேராகத் தொடருங்கள்",
    slight_left: "இடதுபுறம் இருங்கள்",
    left: "இடதுபுறம் திரும்புங்கள்",
    sharp_left: "கூர்மையாக இடதுபுறம் திரும்புங்கள்",
    slight_right: "வலதுபுறம் இருங்கள்",
    right: "வலதுபுறம் திரும்புங்கள்",
    sharp_right: "கூர்மையாக வலதுபுறம் திரும்புங்கள்",
    u_turn: "யூ-டர்ன் எடுங்கள்",
    merge: "சாலையில் இணையுங்கள்",
    roundabout: "ரவுண்டானாவில் {o} வெளியேற்றத்தை எடுங்கள்",
    ordinals: ["முதல்", "இரண்டாவது", "மூன்றாவது", "நான்காவது", "ஐந்தாவது", "ஆறாவது", "ஏழாவது", "எட்டாவது", "ஒன்பதாவது", "பத்தாவது"],
    exit_n: "{n}வது",
    arrive_soon: "நீங்கள் உங்கள் இலக்கை அடைவீர்கள்",
    arrived: "நீங்கள் உங்கள் இலக்கை அடைந்துவிட்டீர்கள்",
    recalculating: "பாதை மீண்டும் கணக்கிடப்படுகிறது",
    stop_reached: "நீங்கள் நிறுத்தத்தை அடைந்துவிட்டீர்கள்",
    speed_limit: "வேக வரம்பு {n}",
    metres: "மீட்டர்",
    kilometres: "கிலோமீட்டர்",
    feet: "அடி",
    miles: "மைல்",
    half_mile: "அரை மைல்",
    point: "பாயிண்ட்",
};

pub static TELUGU: Words = Words {
    tag: "te",
    after: "{d} తర్వాత, {a}",
    street: "{s} వైపు {a}",
    depart: "డ్రైవింగ్ ప్రారంభించండి",
    straight: "నేరుగా కొనసాగండి",
    slight_left: "ఎడమ వైపు ఉండండి",
    left: "ఎడమకు తిరగండి",
    sharp_left: "తీవ్రంగా ఎడమకు తిరగండి",
    slight_right: "కుడి వైపు ఉండండి",
    right: "కుడికి తిరగండి",
    sharp_right: "తీవ్రంగా కుడికి తిరగండి",
    u_turn: "యు-టర్న్ తీసుకోండి",
    merge: "రోడ్డులో కలవండి",
    roundabout: "రౌండ్అబౌట్ వద్ద {o} నిష్క్రమణ తీసుకోండి",
    ordinals: ["మొదటి", "రెండవ", "మూడవ", "నాలుగవ", "ఐదవ", "ఆరవ", "ఏడవ", "ఎనిమిదవ", "తొమ్మిదవ", "పదవ"],
    exit_n: "{n}వ",
    arrive_soon: "మీరు మీ గమ్యాన్ని చేరుకుంటారు",
    arrived: "మీరు మీ గమ్యాన్ని చేరుకున్నారు",
    recalculating: "మార్గాన్ని మళ్లీ లెక్కిస్తున్నాము",
    stop_reached: "మీరు ఆగే చోటుకు చేరుకున్నారు",
    speed_limit: "వేగ పరిమితి {n}",
    metres: "మీటర్లు",
    kilometres: "కిలోమీటర్లు",
    feet: "అడుగులు",
    miles: "మైళ్లు",
    half_mile: "అర మైలు",
    point: "పాయింట్",
};

impl Words {
    fn distance(&self, metres: f64, units: Units) -> String {
        match distance_parts(metres, units) {
            Dist::Metres(n) => format!("{n} {}", self.metres),
            Dist::Km { whole, half: false } => format!("{whole} {}", self.kilometres),
            Dist::Km { whole, half: true } => format!("{whole} {} 500 {}", self.kilometres, self.metres),
            Dist::Feet(n) => format!("{n} {}", self.feet),
            Dist::HalfMile => self.half_mile.into(),
            Dist::Miles { whole, tenth: 0 } => format!("{whole} {}", self.miles),
            Dist::Miles { whole, tenth } => format!("{whole} {} {tenth} {}", self.point, self.miles),
        }
    }

    fn action(&self, turn: Turn) -> String {
        match turn {
            Turn::Depart => self.depart.into(),
            Turn::Straight => self.straight.into(),
            Turn::SlightLeft => self.slight_left.into(),
            Turn::Left => self.left.into(),
            Turn::SharpLeft => self.sharp_left.into(),
            Turn::SlightRight => self.slight_right.into(),
            Turn::Right => self.right.into(),
            Turn::SharpRight => self.sharp_right.into(),
            Turn::UTurn => self.u_turn.into(),
            Turn::Roundabout(n) => {
                let o = match n {
                    1..=10 => self.ordinals[n as usize - 1].to_string(),
                    n => self.exit_n.replace("{n}", &n.to_string()),
                };
                self.roundabout.replace("{o}", &o)
            }
            Turn::Merge => self.merge.into(),
            Turn::Arrive => self.arrive_soon.into(),
        }
    }

    /// The action, on the street where there is one (not for the start or the arrival).
    fn with_street(&self, turn: Turn, street: Option<&str>) -> String {
        let a = self.action(turn);
        match street.map(clean_street).filter(|s| !s.is_empty()) {
            Some(s) if !matches!(turn, Turn::Arrive | Turn::Depart) => self.street.replace("{a}", &a).replace("{s}", &s),
            _ => a,
        }
    }
}

impl Language for Words {
    fn tag(&self) -> &'static str {
        self.tag
    }
    fn prepare(&self, distance: f64, units: Units, turn: Turn, street: Option<&str>) -> String {
        self.after.replace("{d}", &self.distance(distance, units)).replace("{a}", &self.with_street(turn, street))
    }
    fn now(&self, turn: Turn, street: Option<&str>) -> String {
        if turn == Turn::Arrive {
            return self.arrived.into();
        }
        self.with_street(turn, street)
    }
    fn recalculating(&self) -> String {
        self.recalculating.into()
    }
    fn stop_reached(&self) -> String {
        self.stop_reached.into()
    }
    fn speeding(&self, limit_kmh: u16) -> String {
        self.speed_limit.replace("{n}", &limit_kmh.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::phrases::{for_lang, for_maneuver};
    use crate::proto::{LANGS, MAX_TEXT};
    use oneauto_navtypes::Maneuver;

    const TURNS: [Turn; 12] = [
        Turn::Depart,
        Turn::Straight,
        Turn::SlightLeft,
        Turn::Left,
        Turn::SharpLeft,
        Turn::SlightRight,
        Turn::Right,
        Turn::SharpRight,
        Turn::UTurn,
        Turn::Roundabout(2),
        Turn::Merge,
        Turn::Arrive,
    ];

    fn words() -> [(&'static str, &'static Words); 4] {
        [("hi", &HINDI), ("kn", &KANNADA), ("ta", &TAMIL), ("te", &TELUGU)]
    }

    /// Nothing left of a template, no stray ASCII braces, and the text is in the language's own script (a letter of
    /// the script is there), not an English fallback.
    fn clean(tag: &str, text: &str) {
        assert!(!text.trim().is_empty(), "{tag}: empty");
        assert!(!text.contains('{') && !text.contains('}'), "{tag}: placeholder left in {text:?}");
        assert!(text.len() <= MAX_TEXT, "{tag}: {} bytes: {text:?}", text.len());
        let block = match tag {
            "hi" => 0x0900..=0x097F,
            "kn" => 0x0C80..=0x0CFF,
            "ta" => 0x0B80..=0x0BFF,
            _ => 0x0C00..=0x0C7F,
        };
        assert!(text.chars().any(|c| block.contains(&(c as u32))), "{tag}: no {tag} script in {text:?}");
        assert_eq!(text, text.trim(), "{tag}: stray space");
        assert!(!text.contains("  "), "{tag}: double space in {text:?}");
    }

    #[test]
    fn every_language_is_found_by_its_tag_and_the_image_carries_its_voice() {
        for (tag, w) in words() {
            assert_eq!(for_lang(tag).map(|l| l.tag()), Some(tag));
            assert_eq!(w.tag, tag);
            assert!(LANGS.contains(&tag), "{tag} has no voice data in the image");
        }
    }

    #[test]
    fn every_phrase_of_every_language_is_whole() {
        for (tag, w) in words() {
            for turn in TURNS {
                for street in [None, Some("MG Road")] {
                    clean(tag, &w.now(turn, street));
                    for (m, units) in [(500.0, Units::Metric), (35.0, Units::Metric), (1_300.0, Units::Metric), (12_400.0, Units::Metric), (500.0, Units::Imperial), (90.0, Units::Imperial)] {
                        clean(tag, &w.prepare(m, units, turn, street));
                    }
                }
            }
            for n in [1u8, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 14] {
                let t = w.now(Turn::Roundabout(n), None);
                clean(tag, &t);
                assert!(t.contains(&n.to_string()) || n <= 10, "{tag}: exit {n} past the ordinals says its number: {t}");
            }
            for t in [w.recalculating(), w.stop_reached(), w.now(Turn::Arrive, None), w.speeding(50)] {
                clean(tag, &t);
            }
        }
    }

    #[test]
    fn the_numbers_are_in_the_text_and_the_ordinals_differ() {
        for (tag, w) in words() {
            let p = |m: f64| w.prepare(m, Units::Metric, Turn::Left, Some("MG Road"));
            assert!(p(500.0).contains("500") && p(500.0).contains("MG Road"), "{tag}: {}", p(500.0));
            assert!(p(1_300.0).contains("1 ") && p(1_300.0).contains("500"), "{tag}: a kilometre and a half: {}", p(1_300.0));
            assert!(p(12_400.0).contains("12"), "{tag}: {}", p(12_400.0));
            assert!(p(35.0).contains("40"), "{tag}: {}", p(35.0));
            assert!(w.speeding(50).contains("50") && w.speeding(100).contains("100"), "{tag}");
            let ord: std::collections::HashSet<_> = (1..=10).map(|n| w.now(Turn::Roundabout(n), None)).collect();
            assert_eq!(ord.len(), 10, "{tag}: every exit has its own word");
            // The turns are all different, and left is not right.
            let acts: std::collections::HashSet<_> = TURNS.iter().map(|&t| w.now(t, None)).collect();
            assert_eq!(acts.len(), TURNS.len(), "{tag}: two turns say the same");
            // Imperial: a tenth of a mile is spoken with the point and its digit.
            let mi = w.prepare(500.0, Units::Imperial, Turn::Left, None);
            assert!(mi.contains(w.point) && mi.contains('3'), "{tag}: {mi}");
            assert!(w.prepare(805.0, Units::Imperial, Turn::Left, None).contains(w.half_mile), "{tag}: half a mile");
        }
    }

    /// For listening: every phrase of every language, one `tag|key|text` line each, in $ONEAUTO_RENDER_DIR/languages/phrases.txt
    /// (tools/speech-wav.sh turns them into WAVs with espeak-ng where a host has it).
    #[test]
    #[ignore = "writes a file to $ONEAUTO_RENDER_DIR"]
    fn write_every_phrase_for_listening() {
        let Some(dir) = std::env::var_os("ONEAUTO_RENDER_DIR").map(|d| std::path::PathBuf::from(d).join("languages")) else { return };
        std::fs::create_dir_all(&dir).unwrap();
        let mut out = String::new();
        for (tag, w) in words() {
            let mut line = |key: &str, text: String| out += &format!("{tag}|{key}|{text}\n");
            for (i, turn) in TURNS.iter().enumerate() {
                line(&format!("now-{i}"), w.now(*turn, None));
                line(&format!("street-{i}"), w.now(*turn, Some("MG Road")));
                line(&format!("500m-{i}"), w.prepare(500.0, Units::Metric, *turn, Some("MG Road")));
            }
            line("1500m", w.prepare(1_300.0, Units::Metric, Turn::Right, None));
            line("12km", w.prepare(12_400.0, Units::Metric, Turn::SlightLeft, None));
            line("exit-3", w.now(Turn::Roundabout(3), None));
            line("exit-12", w.now(Turn::Roundabout(12), None));
            line("miles", w.prepare(500.0, Units::Imperial, Turn::Left, None));
            line("arrived", w.now(Turn::Arrive, None));
            line("recalculating", w.recalculating());
            line("stop", w.stop_reached());
            line("limit", w.speeding(50));
        }
        std::fs::write(dir.join("phrases.txt"), out).unwrap();
    }

    #[test]
    fn the_prompt_pipeline_speaks_them_in_the_stage_and_inside_the_helpers_bound() {
        let long = "Very Long Street Name ".repeat(40);
        for (tag, _) in words() {
            let l = for_lang(tag).unwrap();
            let m = |turn, street: Option<&str>| Maneuver { turn, at: 3, distance_m: 0.0, street: street.map(Into::into) };
            let far = for_maneuver(l, &m(Turn::Left, Some("MG Road")), 400.0, 14.0, Units::Metric).unwrap();
            let near = for_maneuver(l, &m(Turn::Left, Some("MG Road")), 20.0, 5.0, Units::Metric).unwrap();
            assert!(far.text.contains("400") || far.text.contains("350") || far.text.contains("450"), "{tag}: {}", far.text);
            assert!(!near.text.chars().any(|c| c.is_ascii_digit()), "{tag}: the Now stage says only what to do: {}", near.text);
            let capped = for_maneuver(l, &m(Turn::Roundabout(3), Some(&long)), 400.0, 14.0, Units::Imperial).unwrap();
            assert!(capped.text.len() <= MAX_TEXT, "{tag}: {} bytes", capped.text.len());
            clean(tag, &capped.text);
        }
    }

    /// A long Telugu street (3 bytes a character) must not cost the driver the distance: the phrase keeps it, with the
    /// street cut. And a street named like a template slot must not be substituted into again.
    #[test]
    fn a_long_indic_street_keeps_the_distance_and_a_slot_named_street_is_literal() {
        let street = "ఆంధ్రప్రదేశ్ రాష్ట్ర రహదారి సంఖ్య ఏడు ".repeat(3);
        let l = for_lang("te").unwrap();
        let m = |street: &str| Maneuver { turn: Turn::Roundabout(3), at: 3, distance_m: 0.0, street: Some(street.into()) };
        let s = for_maneuver(l, &m(&street), 400.0, 14.0, Units::Metric).unwrap();
        assert!(s.text.len() <= MAX_TEXT && ["400", "350", "450"].iter().any(|d| s.text.contains(d)), "{} {}", s.text.len(), s.text);
        // The longest phrase (an imperial distance, exit 12) keeps 60 B of margin under the bound whatever the language.
        for (tag, w) in words() {
            let n = w.prepare(1300.0, Units::Imperial, Turn::Roundabout(12), Some(&street)).len();
            assert!(n <= MAX_TEXT - 60, "{tag}: {n} bytes");
        }
        let once = TELUGU.with_street(Turn::Left, Some("{a}"));
        let plain = TELUGU.with_street(Turn::Left, Some("x"));
        assert_eq!(once.len(), plain.len() + 2, "{once:?} vs {plain:?}");
    }
}
