// SPDX-License-Identifier: GPL-3.0-or-later
//! What the context knob's turn means on each kind of page: the mapping table of Settings (a knob's turn is the
//! volume on a media page, the zoom on the map, a scroll through a list, the tuner on the radio, the temperature on the
//! Climate page). Push is Select and a long press is Back everywhere (the first knob's learnt keys are Controls').

/// The kinds of page a turn is read on, in the table's order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Context {
    Media,
    Map,
    List,
    Radio,
    Climate,
}

pub const CONTEXTS: [(Context, &str, &str); 5] = [
    (Context::Media, "media", "Media and Android Auto"),
    (Context::Map, "map", "Map and navigation"),
    (Context::List, "list", "Lists and settings"),
    (Context::Radio, "radio", "Radio"),
    (Context::Climate, "climate", "Climate"),
];

/// What a turn does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Turn {
    Volume,
    Zoom,
    Scroll,
    Tune,
    Temperature,
    /// Nothing: the knob is idle on this kind of page.
    None,
}

pub const TURNS: [(Turn, &str, &str); 6] = [
    (Turn::Volume, "volume", "Volume"),
    (Turn::Zoom, "zoom", "Map zoom"),
    (Turn::Scroll, "scroll", "Scroll"),
    (Turn::Tune, "tune", "Tune the radio"),
    (Turn::Temperature, "temp", "Climate temperature"),
    (Turn::None, "none", "Nothing"),
];

impl Turn {
    pub fn name(self) -> &'static str {
        TURNS.iter().find(|t| t.0 == self).map_or("none", |t| t.1)
    }
    pub fn words(self) -> &'static str {
        TURNS.iter().find(|t| t.0 == self).map_or("Nothing", |t| t.2)
    }
    pub fn by_name(s: &str) -> Option<Turn> {
        TURNS.iter().find(|t| t.1 == s).map(|t| t.0)
    }
    /// What each page kind may be given: the temperature only where there is a climate page, a zoom only where there is a map.
    fn fits(self, c: Context) -> bool {
        match self {
            Turn::Zoom => c == Context::Map,
            Turn::Tune => matches!(c, Context::Radio | Context::Media),
            Turn::Temperature => c == Context::Climate,
            _ => true,
        }
    }
}

/// The table: one turn per context.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Map(pub [Turn; 5]);

impl Default for Map {
    fn default() -> Self {
        Map([Turn::Volume, Turn::Zoom, Turn::Scroll, Turn::Tune, Turn::Temperature])
    }
}

impl Map {
    pub fn turn(&self, c: Context) -> Turn {
        self.0[CONTEXTS.iter().position(|x| x.0 == c).unwrap_or(0)]
    }

    /// `media=volume,map=zoom,...`; unknown, repeated or unfitting entries are skipped (the default stays).
    pub fn parse(s: &str) -> Map {
        let mut m = Map::default();
        for part in s.split(',').take(CONTEXTS.len() * 2) {
            let Some((k, v)) = part.split_once('=') else { continue };
            if let (Some(i), Some(t)) = (CONTEXTS.iter().position(|c| c.1 == k.trim()), Turn::by_name(v.trim()))
                && t.fits(CONTEXTS[i].0)
            {
                m.0[i] = t;
            }
        }
        m
    }

    pub fn format(&self) -> String {
        CONTEXTS.iter().zip(self.0).map(|(c, t)| format!("{}={}", c.1, t.name())).collect::<Vec<_>>().join(",")
    }

    /// The next turn that fits `c`, in `TURNS` order (`by` is 1 or -1): what one tap on the row does.
    pub fn cycle(&mut self, c: Context, by: i32) {
        let i = CONTEXTS.iter().position(|x| x.0 == c).unwrap_or(0);
        let mut at = TURNS.iter().position(|t| t.0 == self.0[i]).unwrap_or(0) as i32;
        for _ in 0..TURNS.len() {
            at = (at + by.signum()).rem_euclid(TURNS.len() as i32);
            if TURNS[at as usize].0.fits(c) {
                self.0[i] = TURNS[at as usize].0;
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_table_is_the_documented_one() {
        let m = Map::default();
        assert_eq!(m.format(), "media=volume,map=zoom,list=scroll,radio=tune,climate=temp");
        assert_eq!(Map::parse(&m.format()), m);
        assert_eq!(m.turn(Context::Climate), Turn::Temperature);
    }

    #[test]
    fn parse_skips_junk_and_what_does_not_fit() {
        let m = Map::parse("media=scroll, map=temp, list=zoom, radio=bogus, nonsense, climate=volume,x=y,media=tune");
        assert_eq!(m.turn(Context::Media), Turn::Tune, "the later entry of a repeated one wins");
        assert_eq!(m.turn(Context::Map), Turn::Zoom, "a temperature does not fit the map");
        assert_eq!(m.turn(Context::List), Turn::Scroll);
        assert_eq!(m.turn(Context::Radio), Turn::Tune);
        assert_eq!(m.turn(Context::Climate), Turn::Volume);
        assert_eq!(Map::parse(&"a=b,".repeat(10_000)), Map::default());
    }

    #[test]
    fn cycling_visits_only_what_fits_and_comes_back() {
        let mut m = Map::default();
        let mut seen = vec![m.turn(Context::Map)];
        for _ in 0..8 {
            m.cycle(Context::Map, 1);
            seen.push(m.turn(Context::Map));
        }
        assert!(seen.iter().all(|t| t.fits(Context::Map)));
        assert!(seen.contains(&Turn::Scroll) && seen.contains(&Turn::None));
        m.cycle(Context::Climate, -1);
        assert!(m.turn(Context::Climate).fits(Context::Climate));
    }
}
