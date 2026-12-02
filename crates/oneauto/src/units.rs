// SPDX-License-Identifier: GPL-3.0-or-later
//! Display units: every value is stored and computed in metric/SI (km/h, km, °C, kPa, L/100 km, metres) and converted
//! here, once, when it is shown. Settings, alerts and logs stay metric whatever the user picks (Settings › Display &
//! Home › Units). This is the only module that spells a unit or a 12-hour clock's AM and PM: `ui::units_guard` (a test)
//! fails on a raw unit anywhere else in the user-facing source.

use serde::{Deserialize, Serialize};
use std::sync::Mutex;

pub const KM_PER_MI: f64 = 1.609_344;
pub const M_PER_FT: f64 = 0.3048;
pub const KPA_PER_PSI: f64 = 6.894_757;
pub const KPA_PER_BAR: f64 = 100.0;
/// MPG (US) and MPG (UK) from L/100 km: 100 × (litres per gallon) / (km per mile).
pub const MPG_US_K: f64 = 235.214_583;
pub const MPG_UK_K: f64 = 282.480_936;

/// An enum of choices, each with the key the settings file holds; the first is the default.
macro_rules! keyed {
    ($(#[$m:meta])* $name:ident { $($v:ident = $k:literal),+ $(,)? }) => {
        $(#[$m])*
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
        pub enum $name { #[default] $($v),+ }
        impl $name {
            pub const KEYS: &'static [&'static str] = &[$($k),+];
            const ALL: &'static [$name] = &[$($name::$v),+];
            pub fn key(self) -> &'static str { match self { $($name::$v => $k),+ } }
            pub fn parse(key: &str) -> Option<Self> { Self::ALL.iter().copied().find(|c| c.key() == key) }
        }
    };
}

keyed!(Speed { Kmh = "kmh", Mph = "mph" });
keyed!(Dist { Km = "km", Mi = "mi" });
keyed!(Temp { C = "c", F = "f" });
keyed!(Press { Bar = "bar", Psi = "psi", Kpa = "kPa" });
keyed!(Econ { L100 = "l100", KmL = "kml", MpgUs = "mpg_us", MpgUk = "mpg_uk" });
keyed!(Alt { M = "m", Ft = "ft" });
keyed!(Coords { Dd = "dd", Dms = "dms" });
keyed!(DateOrder { Dmy = "dmy", Mdy = "mdy" });

/// The units in force: what `Settings::units` resolves from the file (the clock's default from the theme, the pressure's
/// from the old tyre setting).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Units {
    pub speed: Speed,
    pub dist: Dist,
    pub temp: Temp,
    pub press: Press,
    pub econ: Econ,
    pub h24: bool,
    pub date: DateOrder,
    pub alt: Alt,
    pub coords: Coords,
}

static CUR: Mutex<Units> = Mutex::new(Units {
    speed: Speed::Kmh,
    dist: Dist::Km,
    temp: Temp::C,
    press: Press::Bar,
    econ: Econ::L100,
    h24: false,
    date: DateOrder::Dmy,
    alt: Alt::M,
    coords: Coords::Dd,
});

/// The units the screen shows now: set by the UI when the settings change, read by code with no settings in hand
/// (the alerts' texts).
pub fn cur() -> Units {
    *CUR.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn set(u: Units) {
    *CUR.lock().unwrap_or_else(|e| e.into_inner()) = u;
}

/// What a unit-bearing value is, for `Units::localise`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Qty {
    Speed,
    Dist,
    Temp,
    Press,
    Econ,
    Alt,
}

impl Units {
    pub fn speed_unit(self) -> &'static str {
        match self.speed {
            Speed::Kmh => "km/h",
            Speed::Mph => "mph",
        }
    }

    pub fn speed(self, kmh: f64) -> f64 {
        match self.speed {
            Speed::Kmh => kmh,
            Speed::Mph => kmh / KM_PER_MI,
        }
    }

    /// "62 km/h".
    pub fn fmt_speed(self, kmh: f64) -> String {
        format!("{:.0} {}", self.speed(kmh), self.speed_unit())
    }

    pub fn dist_unit(self) -> &'static str {
        match self.dist {
            Dist::Km => "km",
            Dist::Mi => "mi",
        }
    }

    pub fn dist(self, km: f64) -> f64 {
        match self.dist {
            Dist::Km => km,
            Dist::Mi => km / KM_PER_MI,
        }
    }

    /// "12.3 km" with `d` decimals.
    pub fn fmt_dist(self, km: f64, d: usize) -> String {
        format!("{:.*} {}", d, self.dist(km), self.dist_unit())
    }

    /// A distance in metres, short or long: "250 m" below a kilometre, "1.4 km", "100 km"; in miles "530 ft" below a tenth
    /// of a mile, "0.4 mi".
    pub fn fmt_metres(self, m: f64) -> String {
        match self.dist {
            Dist::Km if m < 1000.0 => format!("{m:.0} m"),
            Dist::Km if m < 100_000.0 => format!("{:.1} km", m / 1000.0),
            Dist::Km => format!("{:.0} km", m / 1000.0),
            Dist::Mi if m < 0.1 * KM_PER_MI * 1000.0 => format!("{:.0} ft", m / M_PER_FT),
            Dist::Mi if m < 100.0 * KM_PER_MI * 1000.0 => format!("{:.1} mi", m / (KM_PER_MI * 1000.0)),
            Dist::Mi => format!("{:.0} mi", m / (KM_PER_MI * 1000.0)),
        }
    }

    /// The phone's next-turn distance: the nearest ten metres (or feet) while short.
    pub fn fmt_turn(self, m: i32) -> String {
        match (self.dist, m) {
            (_, ..=0) => format!("0 {}", if self.dist == Dist::Km { "m" } else { "ft" }),
            (Dist::Km, 1..=999) => format!("{} m", (m + 5) / 10 * 10),
            (Dist::Mi, _) if f64::from(m) < 0.1 * KM_PER_MI * 1000.0 => format!("{} ft", (f64::from(m) / M_PER_FT / 10.0).round() as i64 * 10),
            _ => self.fmt_metres(f64::from(m)),
        }
    }

    /// The map's scale bar: the longest round distance at most `max_px` long (1, 2 or 5 times a power of ten of the
    /// unit), its length in pixels and its text.
    pub fn scale_bar(self, m_per_px: f64, max_px: f64) -> (f64, String) {
        let most = m_per_px * max_px;
        if !(most.is_finite() && most > 0.0) {
            return (0.0, String::new());
        }
        // The unit, its metres, and the bar's text.
        let (unit, per) = match (self.dist, most) {
            (Dist::Km, m) if m < 1000.0 => ("m", 1.0),
            (Dist::Km, _) => ("km", 1000.0),
            (Dist::Mi, m) if m < KM_PER_MI * 1000.0 => ("ft", M_PER_FT),
            (Dist::Mi, _) => ("mi", KM_PER_MI * 1000.0),
        };
        let top = most / per;
        let ten = 10f64.powf(top.log10().floor());
        let round = [5.0, 2.0, 1.0].into_iter().map(|k| k * ten).find(|&d| d <= top).unwrap_or(ten);
        (round * per / m_per_px, format!("{round:.0} {unit}"))
    }

    pub fn temp_unit(self) -> &'static str {
        match self.temp {
            Temp::C => "°C",
            Temp::F => "°F",
        }
    }

    pub fn temp(self, c: f64) -> f64 {
        match self.temp {
            Temp::C => c,
            Temp::F => c * 9.0 / 5.0 + 32.0,
        }
    }

    /// A temperature difference ("7 °C", "13 °F"): no offset.
    pub fn fmt_temp_delta(self, dc: f64) -> String {
        format!("{:.0} {}", if self.temp == Temp::F { dc * 9.0 / 5.0 } else { dc }, self.temp_unit())
    }

    /// "24 °C".
    pub fn fmt_temp(self, c: f64) -> String {
        format!("{:.0} {}", self.temp(c), self.temp_unit())
    }

    pub fn press_unit(self) -> &'static str {
        match self.press {
            Press::Bar => "bar",
            Press::Psi => "psi",
            Press::Kpa => "kPa",
        }
    }

    pub fn press(self, kpa: f64) -> f64 {
        match self.press {
            Press::Bar => kpa / KPA_PER_BAR,
            Press::Psi => kpa / KPA_PER_PSI,
            Press::Kpa => kpa,
        }
    }

    /// The decimals a pressure shows: 2.24 bar, 32.5 psi, 224 kPa.
    pub fn press_dec(self) -> usize {
        match self.press {
            Press::Bar => 2,
            Press::Psi => 1,
            Press::Kpa => 0,
        }
    }

    /// "2.2 bar" at `d` decimals for bar, one fewer for psi, none for kPa (an alert's text wants less than a tile).
    pub fn fmt_press_d(self, kpa: f64, bar_dec: usize) -> String {
        let d = match self.press {
            Press::Bar => bar_dec,
            Press::Psi => bar_dec.saturating_sub(1),
            Press::Kpa => 0,
        };
        format!("{:.*} {}", d, self.press(kpa), self.press_unit())
    }

    /// An absolute pressure (the manifold's): kPa for a bar user.
    pub fn fmt_abs(self, kpa: f64) -> String {
        let (v, unit, d) = self.localise("kPa", kpa, 0);
        format!("{v:.d$} {unit}")
    }

    pub fn fmt_press(self, kpa: f64) -> String {
        format!("{:.*} {}", self.press_dec(), self.press(kpa), self.press_unit())
    }

    pub fn econ_unit(self) -> &'static str {
        match self.econ {
            Econ::L100 => "L/100 km",
            Econ::KmL => "km/L",
            Econ::MpgUs => "MPG (US)",
            Econ::MpgUk => "MPG (UK)",
        }
    }

    /// Fuel economy from L/100 km; `None` where the figure is not a number a driver can use (standing still).
    pub fn econ(self, l100: f64) -> Option<f64> {
        if !(l100.is_finite() && l100 > 0.0) && self.econ != Econ::L100 {
            return None;
        }
        Some(match self.econ {
            Econ::L100 => l100,
            Econ::KmL => 100.0 / l100,
            Econ::MpgUs => MPG_US_K / l100,
            Econ::MpgUk => MPG_UK_K / l100,
        })
    }

    pub fn fmt_econ(self, l100: f64) -> String {
        self.econ(l100).map_or("–".into(), |e| format!("{e:.1} {}", self.econ_unit()))
    }

    /// Fuel left: litres, or gallons with the miles-per-gallon economies (US or imperial by which).
    pub fn fmt_fuel(self, l: f64) -> String {
        match self.econ {
            Econ::MpgUs => format!("{:.1} gal (US)", l / 3.785_411_784),
            Econ::MpgUk => format!("{:.1} gal (UK)", l / 4.546_09),
            _ => format!("{l:.0} L"),
        }
    }

    pub fn alt_unit(self) -> &'static str {
        match self.alt {
            Alt::M => "m",
            Alt::Ft => "ft",
        }
    }

    pub fn alt(self, m: f64) -> f64 {
        match self.alt {
            Alt::M => m,
            Alt::Ft => m / M_PER_FT,
        }
    }

    pub fn fmt_alt(self, m: f64) -> String {
        format!("{:.0} {}", self.alt(m), self.alt_unit())
    }

    /// A value in the unit a source gives (an OBD channel's, an analogue input's) as the display unit and its decimals
    /// (`d` for the source's; a pressure takes its own); a unit that is no quantity (V, %, rpm, L/h) passes through.
    pub fn localise(self, unit: &str, v: f64, d: usize) -> (f64, String, usize) {
        match unit {
            "km/h" => (self.speed(v), self.speed_unit().into(), d),
            "km" => (self.dist(v), self.dist_unit().into(), d),
            "°C" => (self.temp(v), self.temp_unit().into(), d),
            // shortcut: an absolute pressure (manifold, air) stays in kPa for a bar user, as it always was; bar is for gauge
            // pressures. Pick psi or kPa and it follows.
            "kPa" if self.press == Press::Bar => (v, "kPa".into(), d),
            "kPa" => (self.press(v), self.press_unit().into(), self.press_dec()),
            "bar" => (self.press(v * KPA_PER_BAR), self.press_unit().into(), self.press_dec()),
            "psi" => (self.press(v * KPA_PER_PSI), self.press_unit().into(), self.press_dec()),
            "L/100 km" => match self.econ(v) {
                Some(e) => (e, self.econ_unit().into(), d),
                None => (f64::NAN, self.econ_unit().into(), d),
            },
            _ => (v, unit.into(), d),
        }
    }

    /// The unit a value in `unit` is shown in.
    pub fn unit_of(self, unit: &str) -> String {
        self.localise(unit, 0.0, 0).1
    }

    /// The stored kPa change that moves a pressure threshold one step in the shown unit: 0.05 bar, 1 psi or 5 kPa,
    /// from the shown value's own grid so that stepping up and down meets.
    pub fn press_step(self, kpa: i32, by: i32) -> i32 {
        grid_step(kpa, if self.press == Press::Psi { KPA_PER_PSI } else { 5.0 }, by)
    }

    /// The stored °C change that moves a temperature threshold one step in the shown unit: 1 °C, or 2 °F.
    pub fn temp_step(self, c: i32, by: i32) -> i32 {
        grid_step(c, if self.temp == Temp::F { 10.0 / 9.0 } else { 1.0 }, by)
    }

    /// "7:04 PM" or "19:04".
    pub fn fmt_clock(self, hour: u32, minute: u32) -> String {
        if self.h24 { format!("{hour:02}:{minute:02}") } else { format!("{}:{minute:02} {}", self.hour12(hour), self.meridiem(hour)) }
    }

    pub fn hour12(self, hour: u32) -> u32 {
        if hour.is_multiple_of(12) { 12 } else { hour % 12 }
    }

    pub fn meridiem(self, hour: u32) -> &'static str {
        if hour < 12 { "AM" } else { "PM" }
    }

    /// "Sat 28 Nov" or "Sat Nov 28".
    pub fn fmt_date(self, weekday: &str, day: u32, month: &str) -> String {
        match self.date {
            DateOrder::Dmy => format!("{weekday} {day} {month}"),
            DateOrder::Mdy => format!("{weekday} {month} {day}"),
        }
    }

    /// A position as the user reads it: "13.08268° N, 80.27072° E" or "13° 04′ 57.7″ N, 80° 16′ 14.6″ E".
    pub fn fmt_coords(self, lat: f64, lon: f64) -> String {
        match self.coords {
            Coords::Dd => oneauto_maps::merc::dd(lat, lon),
            Coords::Dms => format!("{}, {}", dms(lat, 'N', 'S'), dms(lon, 'E', 'W')),
        }
    }

    /// The Units page's preview line: "62 km/h · 24 °C · 2.2 bar · 12:54 PM".
    pub fn preview(self) -> String {
        format!("{} · {} · {} · {}", self.fmt_speed(62.0), self.fmt_temp(24.0), self.fmt_press_d(220.0, 1), self.fmt_clock(12, 54))
    }
}

/// The whole-number change that moves `v` by `by` grid steps of size `g`, from the nearest grid point (or the next one in
/// the direction of the step when `v` is between two); never zero.
fn grid_step(v: i32, g: f64, by: i32) -> i32 {
    let idx = f64::from(v) / g;
    let r = idx.round();
    let base = if (idx - r).abs() < 0.15 { r } else if by > 0 { idx.floor() } else { idx.ceil() };
    match ((base + f64::from(by)) * g).round() as i32 - v {
        0 => by.signum(),
        d => d,
    }
}

fn dms(v: f64, pos: char, neg: char) -> String {
    let tenths = (v.abs() * 36_000.0).round() as u64;
    format!("{}° {:02}′ {:02}.{}″ {}", tenths / 36_000, tenths / 600 % 60, tenths % 600 / 10, tenths % 10, if v < 0.0 { neg } else { pos })
}

/// One row of the presets: speed, distance, temperature, pressure, economy, time ("" the theme's), date, altitude, coords.
pub const PRESETS: [(&str, [&str; 9]); 3] = [
    ("metric", ["kmh", "km", "c", "bar", "l100", "", "dmy", "m", "dd"]),
    ("uk", ["mph", "mi", "c", "psi", "mpg_uk", "12h", "dmy", "m", "dd"]),
    ("us", ["mph", "mi", "f", "psi", "mpg_us", "12h", "mdy", "ft", "dd"]),
];
/// The preset choices as the settings file and the page name them.
pub const PRESET_KEYS: [&str; 4] = ["metric", "uk", "us", "custom"];

/// The `[units]` table. Strings, each one of its list (see `FIELDS`); "" for the pressure follows the older tyre setting
/// and "" for the time follows the theme (the race layout is 24 h), so no existing display changes until a unit is chosen.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UnitSettings {
    pub preset: String,
    pub speed: String,
    pub distance: String,
    pub temperature: String,
    pub pressure: String,
    pub economy: String,
    pub time: String,
    pub date: String,
    pub altitude: String,
    pub coordinates: String,
}

impl Default for UnitSettings {
    fn default() -> Self {
        let m = &PRESETS[0].1;
        UnitSettings { preset: "metric".into(), speed: m[0].into(), distance: m[1].into(), temperature: m[2].into(), pressure: String::new(), economy: m[4].into(), time: String::new(), date: m[6].into(), altitude: m[7].into(), coordinates: m[8].into() }
    }
}

/// The unit fields, in `PRESETS`' order, with the keys each takes.
pub const FIELDS: [(&str, &[&str]); 9] = [
    ("speed", Speed::KEYS),
    ("distance", Dist::KEYS),
    ("temperature", Temp::KEYS),
    ("pressure", Press::KEYS),
    ("economy", Econ::KEYS),
    ("time", &["12h", "24h"]),
    ("date", DateOrder::KEYS),
    ("altitude", Alt::KEYS),
    ("coordinates", Coords::KEYS),
];

/// How a choice is named on the Units page, and a line of what it looks like.
pub fn label(field: &str, key: &str) -> (&'static str, &'static str) {
    match (field, key) {
        ("speed", "kmh") => ("km/h", "kilometres per hour"),
        ("speed", _) => ("mph", "miles per hour"),
        ("distance", "km") => ("km", "kilometres and metres"),
        ("distance", _) => ("mi", "miles and feet"),
        ("temperature", "c") => ("°C", "Celsius"),
        ("temperature", _) => ("°F", "Fahrenheit"),
        ("pressure", "bar") => ("bar", "2.2 bar"),
        ("pressure", "psi") => ("psi", "32 psi"),
        ("pressure", _) => ("kPa", "220 kPa"),
        ("economy", "l100") => ("L/100 km", "litres per 100 km"),
        ("economy", "kml") => ("km/L", "kilometres per litre"),
        ("economy", "mpg_us") => ("MPG (US)", "miles per US gallon"),
        ("economy", _) => ("MPG (UK)", "miles per imperial gallon"),
        ("time", "12h") => ("12 hour", "7:04 PM"),
        ("time", _) => ("24 hour", "19:04"),
        ("date", "dmy") => ("Day, month", "Sat 28 Nov"),
        ("date", _) => ("Month, day", "Sat Nov 28"),
        ("altitude", "m") => ("m", "metres"),
        ("altitude", _) => ("ft", "feet"),
        ("coordinates", "dd") => ("Decimal degrees", "13.08268° N"),
        ("coordinates", _) => ("Degrees, minutes, seconds", "13° 04′ 57.6″ N"),
        ("preset", "metric") => ("Metric", ""),
        ("preset", "uk") => ("UK", ""),
        ("preset", "us") => ("US", ""),
        _ => ("Custom", ""),
    }
}

impl UnitSettings {
    fn slot(&mut self, i: usize) -> &mut String {
        match i {
            0 => &mut self.speed,
            1 => &mut self.distance,
            2 => &mut self.temperature,
            3 => &mut self.pressure,
            4 => &mut self.economy,
            5 => &mut self.time,
            6 => &mut self.date,
            7 => &mut self.altitude,
            _ => &mut self.coordinates,
        }
    }

    /// Every value one of its list (pressure and time may also be ""); true when any was not.
    pub fn sanitize(&mut self) -> bool {
        let old = self.clone();
        if !PRESET_KEYS.contains(&self.preset.as_str()) {
            self.preset = "custom".into();
        }
        for (i, (_, keys)) in FIELDS.iter().enumerate() {
            let blank_ok = i == 3 || i == 5;
            let v = self.slot(i);
            if !(keys.contains(&v.as_str()) || blank_ok && v.is_empty()) {
                *v = UnitSettings::default().slot(i).clone();
            }
        }
        *self != old
    }

    /// A preset sets every unit; "custom" keeps them.
    pub fn set_preset(&mut self, preset: &str) -> bool {
        if let Some((_, vals)) = PRESETS.iter().find(|p| p.0 == preset) {
            for (i, v) in vals.iter().enumerate() {
                *self.slot(i) = (*v).into();
            }
        } else if preset != "custom" {
            return false;
        }
        self.preset = preset.into();
        true
    }

    /// One unit by its field name; the preset becomes "custom". False for a name or value that is none.
    pub fn set(&mut self, field: &str, value: &str) -> bool {
        let Some(i) = FIELDS.iter().position(|f| f.0 == field && f.1.contains(&value)) else { return false };
        *self.slot(i) = value.into();
        self.preset = "custom".into();
        true
    }

    /// The units in force, with the two defaults the rest of the settings give: the tyre setting's pressure, and the
    /// layout's clock (24 h for the race layout).
    pub fn resolve(&self, tyre_unit: &str, core: &str) -> Units {
        Units {
            speed: Speed::parse(&self.speed).unwrap_or_default(),
            dist: Dist::parse(&self.distance).unwrap_or_default(),
            temp: Temp::parse(&self.temperature).unwrap_or_default(),
            press: Press::parse(if self.pressure.is_empty() { tyre_unit } else { &self.pressure }).unwrap_or_default(),
            econ: Econ::parse(&self.economy).unwrap_or_default(),
            h24: match self.time.as_str() {
                "24h" => true,
                "12h" => false,
                _ => core == "race",
            },
            date: DateOrder::parse(&self.date).unwrap_or_default(),
            alt: Alt::parse(&self.altitude).unwrap_or_default(),
            coords: Coords::parse(&self.coordinates).unwrap_or_default(),
        }
    }
}

impl Units {
    /// The key of each field as the settings file holds it, in `FIELDS`' order.
    pub fn keys(self) -> [&'static str; 9] {
        [self.speed.key(), self.dist.key(), self.temp.key(), self.press.key(), self.econ.key(), if self.h24 { "24h" } else { "12h" }, self.date.key(), self.alt.key(), self.coords.key()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn us() -> Units {
        let mut s = UnitSettings::default();
        s.set_preset("us");
        s.resolve("bar", "main")
    }

    #[test]
    fn constants_and_round_trips() {
        let u = us();
        assert!((u.speed(160.934_4) - 100.0).abs() < 1e-9);
        assert!((u.temp(100.0) - 212.0).abs() < 1e-9 && (u.temp(-40.0) + 40.0).abs() < 1e-9);
        assert!((u.press(KPA_PER_PSI * 32.0) - 32.0).abs() < 1e-9);
        assert!((u.dist(KM_PER_MI) - 1.0).abs() < 1e-12);
        assert!((u.alt(304.8) - 1000.0).abs() < 1e-9);
        // 8 L/100 km is 29.4 MPG (US), 35.3 MPG (UK), 12.5 km/L.
        assert!((MPG_US_K / 8.0 - 29.4).abs() < 0.05 && (MPG_UK_K / 8.0 - 35.31).abs() < 0.05);
        for p in [Press::Bar, Press::Psi, Press::Kpa] {
            let u = Units { press: p, ..Units::default() };
            let back = match p {
                Press::Bar => u.press(237.0) * KPA_PER_BAR,
                Press::Psi => u.press(237.0) * KPA_PER_PSI,
                Press::Kpa => u.press(237.0),
            };
            assert!((back - 237.0).abs() < 1e-9);
        }
        let e = Units { econ: Econ::MpgUs, ..Units::default() };
        assert!((MPG_US_K / e.econ(7.5).unwrap() - 7.5).abs() < 1e-9);
        assert_eq!(e.econ(0.0), None, "standing: no MPG");
    }

    #[test]
    fn rounding_never_shows_extra_zeros() {
        let m = Units::default();
        assert_eq!(m.fmt_speed(62.0), "62 km/h");
        assert_eq!(m.fmt_speed(61.6), "62 km/h");
        assert_eq!(m.fmt_dist(12.34, 1), "12.3 km");
        assert_eq!(m.fmt_press(224.0), "2.24 bar");
        assert_eq!(m.fmt_econ(5.66), "5.7 L/100 km");
        assert_eq!(us().fmt_speed(100.0), "62 mph");
        assert_eq!(us().fmt_temp(105.0), "221 °F");
        assert_eq!(us().fmt_press(220.0), "31.9 psi");
        assert_eq!(us().fmt_metres(80.0), "262 ft");
        assert_eq!(us().fmt_metres(1609.344), "1.0 mi");
        assert_eq!(m.fmt_metres(247.0), "247 m");
        assert_eq!(m.fmt_metres(1234.0), "1.2 km");
        assert_eq!((m.fmt_turn(247), m.fmt_turn(5), m.fmt_turn(-3), m.fmt_turn(1234)), ("250 m".into(), "10 m".into(), "0 m".into(), "1.2 km".into()));
        assert_eq!((us().fmt_turn(100), us().fmt_turn(800)), ("330 ft".into(), "0.5 mi".into()));
        assert_eq!(m.preview(), "62 km/h · 24 °C · 2.2 bar · 12:54 PM");
        assert_eq!(us().preview(), "39 mph · 75 °F · 32 psi · 12:54 PM");
    }

    #[test]
    fn presets_map_to_units() {
        let at = |p: &str| {
            let mut s = UnitSettings::default();
            assert!(s.set_preset(p));
            assert_eq!(s.preset, p);
            s.resolve("kPa", "race")
        };
        let m = at("metric");
        assert_eq!((m.speed, m.dist, m.temp, m.press, m.econ, m.h24, m.date), (Speed::Kmh, Dist::Km, Temp::C, Press::Bar, Econ::L100, true, DateOrder::Dmy), "metric keeps the theme's clock");
        let uk = at("uk");
        assert_eq!((uk.speed, uk.dist, uk.temp, uk.press, uk.econ, uk.h24, uk.date), (Speed::Mph, Dist::Mi, Temp::C, Press::Psi, Econ::MpgUk, false, DateOrder::Dmy));
        let us = at("us");
        assert_eq!((us.speed, us.dist, us.temp, us.press, us.econ, us.h24, us.date), (Speed::Mph, Dist::Mi, Temp::F, Press::Psi, Econ::MpgUs, false, DateOrder::Mdy));
        let mut s = UnitSettings::default();
        assert!(!s.set_preset("martian"));
        s.set_preset("us");
        assert!(s.set("speed", "kmh") && s.preset == "custom" && s.speed == "kmh" && s.temperature == "f", "one unit changed, the rest kept, preset custom");
        assert!(!s.set("speed", "knots") && !s.set("colour", "red"));
    }

    #[test]
    fn migration_keeps_what_the_user_saw() {
        let s = UnitSettings::default();
        assert_eq!(s.resolve("psi", "main").press, Press::Psi, "the old tyre unit is the pressure");
        assert_eq!(s.resolve("kPa", "main").press, Press::Kpa);
        assert!(!s.resolve("bar", "main").h24 && s.resolve("bar", "race").h24, "the theme's clock until chosen");
        let mut c = s.clone();
        c.set("time", "24h");
        assert!(c.resolve("bar", "main").h24, "a chosen clock wins");
        c.set("pressure", "kPa");
        assert_eq!(c.resolve("psi", "main").press, Press::Kpa, "a chosen pressure wins over the tyre unit");
        let mut bad = UnitSettings { speed: "warp".into(), time: "noon".into(), preset: "x".into(), ..Default::default() };
        assert!(bad.sanitize());
        assert_eq!((bad.speed.as_str(), bad.time.as_str(), bad.preset.as_str()), ("kmh", "", "custom"));
    }

    #[test]
    fn thresholds_step_in_the_shown_unit_and_stay_metric() {
        let (m, f, psi) = (Units::default(), Units { temp: Temp::F, ..Units::default() }, us());
        assert_eq!((m.temp_step(105, 1), m.temp_step(105, -1)), (1, -1));
        let (mut c, mut shown) = (105, vec![]);
        for _ in 0..4 {
            c += f.temp_step(c, 1);
            shown.push(f.temp(f64::from(c)).round() as i32);
        }
        assert!(shown.windows(2).all(|w| w[1] > w[0]), "every step moves the shown value: {shown:?}");
        assert_eq!((m.press_step(190, 1), m.press_step(190, -1)), (5, -5));
        let mut k = 190;
        for _ in 0..4 {
            k += psi.press_step(k, 1);
        }
        assert!((psi.press(f64::from(k)) - 31.0).abs() < 0.1, "four psi steps up from 27.6: {k} kPa");
        assert!(psi.press_step(k, -1) < 0, "and back down");
        let kpa = Units { press: Press::Kpa, ..Units::default() };
        assert_eq!(kpa.press_step(190, -1), -5);
    }

    #[test]
    fn dms_and_the_clock() {
        let m = Units { coords: Coords::Dms, ..Units::default() };
        assert_eq!(m.fmt_coords(13.082_68, 80.270_72), "13° 04′ 57.6″ N, 80° 16′ 14.6″ E");
        assert_eq!(m.fmt_coords(-33.8688, -151.2093), "33° 52′ 07.7″ S, 151° 12′ 33.5″ W");
        assert_eq!(m.fmt_coords(0.0, 0.0), "0° 00′ 00.0″ N, 0° 00′ 00.0″ E");
        let (t12, t24) = (Units::default(), Units { h24: true, ..Units::default() });
        assert_eq!((t12.fmt_clock(0, 30), t12.fmt_clock(12, 0), t12.fmt_clock(23, 59), t12.fmt_clock(9, 5)), ("12:30 AM".into(), "12:00 PM".into(), "11:59 PM".into(), "9:05 AM".into()));
        assert_eq!((t24.fmt_clock(0, 30), t24.fmt_clock(12, 0)), ("00:30".into(), "12:00".into()));
        assert_eq!((Units::default().fmt_date("Sat", 28, "Nov"), us().fmt_date("Sat", 28, "Nov")), ("Sat 28 Nov".into(), "Sat Nov 28".into()));
    }

    #[test]
    fn scale_bars_and_generic_units() {
        let m = Units::default();
        let (px, text) = m.scale_bar(10.0, 100.0);
        assert_eq!((px, text.as_str()), (100.0, "1 km"));
        assert_eq!(m.scale_bar(2.0, 100.0).1, "200 m");
        let (px, text) = us().scale_bar(1.0, 100.0);
        assert_eq!(text, "200 ft");
        assert!((px - 60.96).abs() < 1e-9);
        assert_eq!(us().scale_bar(10.0, 100.0).1, "2000 ft", "under a mile stays in feet");
        assert_eq!(us().scale_bar(100.0, 100.0).1, "5 mi");
        let (v, unit, d) = us().localise("km/h", 100.0, 0);
        assert!((v - 62.137).abs() < 0.001 && unit == "mph" && d == 0);
        assert_eq!(us().localise("bar", 2.2, 2).1, "psi");
        assert_eq!(us().localise("V", 12.5, 1), (12.5, "V".into(), 1));
        assert_eq!(us().unit_of("°C"), "°F");
    }
}
