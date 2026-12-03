// SPDX-License-Identifier: GPL-3.0-or-later
//! OneAuto's in-dash display setup (load tier 3: nothing here runs until its settings are used).
//!
//! - [`Settings`] and [`Change`]: the `[screen]` table: the touch calibration, night by the clock.
//! - [`Cal`]: the touch calibration, an affine map fitted to four taps on known targets (a resistive panel, or one
//!   whose controller maps its axes wrongly: swapped, mirrored, offset or scaled); OneAuto's input layer applies it to
//!   every touch.
//! - [`Calibrating`]: the four-target page's progress.
//! - [`ModeTrial`]: a new display mode on trial: kept by a tap within `KEEP_FOR`, else the old one back.
//! - [`night_by_clock`], [`night_by_sun`]: night by the local time or by the sun, for the day and night brightness when
//!   there is no lights input.
//!
//! The shell's scale needs nothing here: it is the screen's height over 480 lines (`ui::shell::metrics`), so 800×480,
//! 1024×600, 1280×720 and 1920×1080 each get their own (1, 1.25, 1.5, 2.25) with every touch target at least 64 px.

use std::time::{Duration, Instant};

pub mod hdmi;
pub mod second;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// The touch calibration's six numbers (`Cal`), empty for none.
    pub touch_cal: Vec<f64>,
    /// Night (the night brightness) by the fixed hours or by the sun; the lights input, when added and set, also
    /// switches it (settings' `drive.lights_night`).
    pub night_by: NightBy,
    /// Before 0.15.0 the choice was this switch: read from an old file, moved into `night_by` by `sanitize`, never written.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub night_by_clock: Option<bool>,
    pub night_from_h: u32,
    pub night_to_h: u32,
    /// An HDMI monitor with DDC/CI or CEC (hdmi.rs): turn the screen off when the ignition has been off for the grace
    /// period, and back on with it. Off by default; the brightness over DDC/CI needs only the device added (Devices).
    pub hdmi_off_with_ignition: bool,
    /// The second screen on the other HDMI port (second.rs): off by default.
    pub second: second::Second,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { touch_cal: Vec::new(), night_by: NightBy::Off, night_by_clock: None, night_from_h: 19, night_to_h: 6, hdmi_off_with_ignition: false, second: second::Second::default() }
    }
}

/// What switches night by itself.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NightBy {
    #[default]
    Off,
    /// Between `night_from_h` and `night_to_h`.
    Hours,
    /// From sunset to sunrise at the last known position; the hours where there is none (no fix yet, or a polar day or night).
    Sun,
}

impl NightBy {
    pub fn words(self) -> &'static str {
        match self {
            NightBy::Off => "off",
            NightBy::Hours => "by hours",
            NightBy::Sun => "by sun",
        }
    }

    pub fn next(self) -> NightBy {
        match self {
            NightBy::Off => NightBy::Hours,
            NightBy::Hours => NightBy::Sun,
            NightBy::Sun => NightBy::Off,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    /// A fitted calibration's numbers, or none (`Vec::new()`: the panel as its controller reports it).
    TouchCal(Vec<f64>),
    /// The next choice: Off, By hours, By sun.
    NightByNext,
    /// A chosen mode (Devices lists the three).
    NightBy(NightBy),
    /// An hour step, wrapping (0 to 23).
    NightFromStep(i32),
    NightToStep(i32),
    HdmiOffWithIgnition(bool),
    Second(second::SecondChange),
}

impl Settings {
    pub fn apply(&mut self, c: Change) {
        let hour = |h: u32, by: i32| (h as i32 + by).rem_euclid(24) as u32;
        match c {
            Change::TouchCal(v) => self.touch_cal = if Cal::from_vec(&v).is_some() { v } else { Vec::new() },
            Change::NightByNext => self.night_by = self.night_by.next(),
            Change::NightBy(by) => self.night_by = by,
            Change::NightFromStep(by) => self.night_from_h = hour(self.night_from_h, by),
            Change::NightToStep(by) => self.night_to_h = hour(self.night_to_h, by),
            Change::HdmiOffWithIgnition(on) => self.hdmi_off_with_ignition = on,
            Change::Second(c) => self.second.apply(c),
        }
    }

    /// As read from the file: a calibration that is not a sane one is none, the hours in 0..24. True if changed.
    pub fn sanitize(&mut self) -> bool {
        let before = self.clone();
        if !self.touch_cal.is_empty() && Cal::from_vec(&self.touch_cal).is_none() {
            self.touch_cal.clear();
        }
        (self.night_from_h, self.night_to_h) = (self.night_from_h % 24, self.night_to_h % 24);
        self.second.sanitize();
        if self.night_by_clock.take() == Some(true) && self.night_by == NightBy::Off {
            self.night_by = NightBy::Hours;
        }
        *self != before
    }
}

/// Night by the clock: from `from` o'clock to `to` o'clock local time (across midnight when `from` > `to`).
pub fn night_by_clock(local_minute_of_day: u32, from: u32, to: u32) -> bool {
    let h = (local_minute_of_day / 60) % 24;
    match from.cmp(&to) {
        std::cmp::Ordering::Less => (from..to).contains(&h),
        std::cmp::Ordering::Greater => h >= from || h < to,
        std::cmp::Ordering::Equal => false,
    }
}

/// Sunrise and sunset at (`lat`, `lon`) in degrees (east positive) on the calendar day `day` (days since 1970-01-01), as
/// minutes after that day's 00:00 UTC (they may fall outside 0..1440: a zone far from Greenwich). The NOAA / Meeus
/// "sunrise equation" (solar mean anomaly, equation of the centre, the sun's declination), the sun's upper limb at the
/// horizon with refraction (-0.833°): within a minute or two between 60°S and 60°N. `None` when the sun does not rise or
/// set that day (polar day or night), or the position is not on Earth.
pub fn sun_minutes(lat: f64, lon: f64, day: i64) -> Option<(f64, f64)> {
    if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
        return None;
    }
    let (r, sin) = (std::f64::consts::PI / 180.0, |d: f64| (d * std::f64::consts::PI / 180.0).sin());
    let n = day as f64 - 10_957.0 + 0.0008; // days since J2000, at noon of `day`
    let jstar = n - lon / 360.0;
    let m = (357.5291 + 0.985_600_28 * jstar).rem_euclid(360.0);
    let c = 1.9148 * sin(m) + 0.02 * sin(2.0 * m) + 0.0003 * sin(3.0 * m);
    let lambda = (m + c + 180.0 + 102.9372).rem_euclid(360.0);
    let transit = jstar + 0.0053 * sin(m) - 0.0069 * sin(2.0 * lambda); // days since J2000 (noon)
    let sin_dec = sin(lambda) * sin(23.4397);
    let cos_dec = (1.0 - sin_dec * sin_dec).sqrt();
    let cos_h = (sin(-0.833) - sin(lat) * sin_dec) / ((lat * r).cos() * cos_dec);
    if !(-1.0..=1.0).contains(&cos_h) {
        return None;
    }
    let half = cos_h.acos() / r / 360.0; // days
    // `transit` counts from J2000 noon of `day`: its minute after 00:00 UTC of `day` is 720 + (transit - n) * 1440.
    let at = |d: f64| 720.0 + (d - n) * 1440.0;
    Some((at(transit - half), at(transit + half)))
}

/// Sunrise and sunset as minutes of the local day `local_day` (days since 1970-01-01, in the zone), `offset_s` seconds
/// east of UTC; `None` as `sun_minutes`.
pub fn sun_local(lat: f64, lon: f64, local_day: i64, offset_s: i32) -> Option<(u32, u32)> {
    let (rise, set) = sun_minutes(lat, lon, local_day)?;
    let local = |m: f64| (m + f64::from(offset_s) / 60.0).round().rem_euclid(1440.0) as u32;
    Some((local(rise), local(set)))
}

/// Night by the sun: from sunset to sunrise at the position, at `t` (Unix seconds) in a zone `offset_s` east of UTC.
/// `None` where the sun does not set or rise: the caller falls back to the fixed hours.
pub fn night_by_sun(t: i64, offset_s: i32, lat: f64, lon: f64) -> Option<bool> {
    let local = t + i64::from(offset_s);
    let (rise, set) = sun_local(lat, lon, local.div_euclid(86_400), offset_s)?;
    let m = (local.rem_euclid(86_400) / 60) as u32;
    Some(if rise <= set { !(rise..set).contains(&m) } else { m >= set && m < rise })
}

/// The last known position as saved: "12.9716 77.5946\n". `None` for anything else (a planted or damaged file).
pub fn parse_fix(text: &str) -> Option<(f64, f64)> {
    let mut w = text.split_whitespace();
    let (lat, lon) = (w.next()?.parse::<f64>().ok()?, w.next()?.parse::<f64>().ok()?);
    (w.next().is_none() && (-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lon)).then_some((lat, lon))
}

/// The touch calibration: screen = (a·x + b·y + c, d·x + e·y + f), from the position as the controller's range
/// scales it to the screen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cal(pub [f64; 6]);

impl Cal {
    pub const IDENTITY: Cal = Cal([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);

    /// From the settings' numbers: six finite ones, a map that keeps a screen a screen (each axis scaled between a
    /// quarter and four times, mirrored or swapped allowed, not degenerate), else none.
    pub fn from_vec(v: &[f64]) -> Option<Cal> {
        let a: [f64; 6] = v.try_into().ok()?;
        if !a.iter().all(|x| x.is_finite() && x.abs() < 1e6) {
            return None;
        }
        let det = a[0] * a[4] - a[1] * a[3];
        (0.0625..=16.0).contains(&det.abs()).then_some(Cal(a))
    }

    pub fn apply(&self, x: f64, y: f64) -> (f64, f64) {
        let a = &self.0;
        (a[0] * x + a[1] * y + a[2], a[3] * x + a[4] * y + a[5])
    }

    /// The least-squares affine map from the `taps` (where the panel said each target was) to the `targets`; none for
    /// taps that can't give one (fewer than three, all on a line) or one that isn't sane.
    pub fn fit(taps: &[(f64, f64)], targets: &[(f64, f64)]) -> Option<Cal> {
        if taps.len() < 3 || taps.len() != targets.len() {
            return None;
        }
        // Normal equations for [x y 1]·[a b c]ᵀ = X, and the same for Y.
        let mut m = [[0.0f64; 3]; 3];
        let (mut bx, mut by) = ([0.0f64; 3], [0.0f64; 3]);
        for (&(x, y), &(tx, ty)) in taps.iter().zip(targets) {
            let r = [x, y, 1.0];
            for i in 0..3 {
                for j in 0..3 {
                    m[i][j] += r[i] * r[j];
                }
                bx[i] += r[i] * tx;
                by[i] += r[i] * ty;
            }
        }
        let (p, q) = (solve3(m, bx)?, solve3(m, by)?);
        Cal::from_vec(&[p[0], p[1], p[2], q[0], q[1], q[2]])
    }

    /// The largest distance, in pixels, between a target and where the map puts its tap.
    pub fn worst(&self, taps: &[(f64, f64)], targets: &[(f64, f64)]) -> f64 {
        taps.iter().zip(targets).map(|(&(x, y), &(tx, ty))| {
            let (mx, my) = self.apply(x, y);
            ((mx - tx).powi(2) + (my - ty).powi(2)).sqrt()
        }).fold(0.0, f64::max)
    }
}

/// Cramer's rule; none for a singular system.
fn solve3(m: [[f64; 3]; 3], b: [f64; 3]) -> Option<[f64; 3]> {
    let det = |m: &[[f64; 3]; 3]| m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1]) - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0]) + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0]);
    let d = det(&m);
    if d.abs() < 1e-9 {
        return None;
    }
    let mut out = [0.0; 3];
    for (k, o) in out.iter_mut().enumerate() {
        let mut mk = m;
        for (row, &v) in mk.iter_mut().zip(&b) {
            row[k] = v;
        }
        *o = det(&mk) / d;
    }
    Some(out)
}

/// The four targets, in fractions of the screen: near each corner, inside the bezel's shadow.
pub const TARGETS: [(f64, f64); 4] = [(0.1, 0.1), (0.9, 0.1), (0.9, 0.9), (0.1, 0.9)];
/// A fit whose worst target is further than this (a fraction of the screen's shorter side) is refused: a mis-tap.
pub const WORST: f64 = 0.04;

/// The calibration page: the targets tapped so far.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Calibrating {
    pub taps: Vec<(f64, f64)>,
}

/// What a tap on the calibration page led to.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    /// The next target (its index).
    Next(usize),
    Done(Cal),
    /// The four taps don't fit one map (a mis-tap): start again.
    Again,
}

impl Calibrating {
    /// A tap at `at` (screen pixels, uncalibrated) on a `w`×`h` screen.
    pub fn tap(&mut self, at: (f64, f64), w: u32, h: u32) -> Step {
        self.taps.push(at);
        if self.taps.len() < TARGETS.len() {
            return Step::Next(self.taps.len());
        }
        let targets: Vec<(f64, f64)> = TARGETS.iter().map(|&(x, y)| (x * f64::from(w), y * f64::from(h))).collect();
        let taps = std::mem::take(&mut self.taps);
        match Cal::fit(&taps, &targets) {
            Some(c) if c.worst(&taps, &targets) <= WORST * f64::from(w.min(h)) => Step::Done(c),
            _ => Step::Again,
        }
    }

    /// The target to show: its index.
    pub fn target(&self) -> usize {
        self.taps.len().min(TARGETS.len() - 1)
    }
}

/// How long a new display mode waits for "Keep".
pub const KEEP_FOR: Duration = Duration::from_secs(10);

/// A display mode on trial: the one before it, and since when the new one shows.
#[derive(Clone, Debug, PartialEq)]
pub struct ModeTrial {
    pub previous: String,
    pub since: Instant,
}

impl ModeTrial {
    /// Seconds left before the old mode comes back; none once it is due.
    pub fn left(&self, now: Instant) -> Option<u64> {
        let gone = now.saturating_duration_since(self.since);
        (gone < KEEP_FOR).then(|| (KEEP_FOR - gone).as_millis().div_ceil(1000) as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fit_undoes_a_mis_mapped_panel() {
        let (w, h) = (800.0, 480.0);
        let targets: Vec<(f64, f64)> = TARGETS.iter().map(|&(x, y)| (x * w, y * h)).collect();
        // A panel that reports x mirrored, y offset and squashed: what a resistive panel's controller often does.
        let panel = |(x, y): (f64, f64)| (w - x, y * 0.8 + 30.0);
        let taps: Vec<(f64, f64)> = targets.iter().map(|&t| panel(t)).collect();
        let c = Cal::fit(&taps, &targets).unwrap();
        assert!(c.worst(&taps, &targets) < 1e-6);
        let (x, y) = c.apply(panel((400.0, 240.0)).0, panel((400.0, 240.0)).1);
        assert!((x - 400.0).abs() < 1e-6 && (y - 240.0).abs() < 1e-6);
        // Swapped axes (a panel mounted turned) fit too.
        let swapped: Vec<(f64, f64)> = targets.iter().map(|&(x, y)| (y * w / h, x * h / w)).collect();
        assert!(Cal::fit(&swapped, &targets).is_some_and(|c| c.worst(&swapped, &targets) < 1e-6));
    }

    #[test]
    fn the_page_takes_four_taps_and_refuses_a_mis_tap() {
        let (w, h) = (1024, 600);
        let at = |i: usize| (TARGETS[i].0 * 1024.0 + 3.0, TARGETS[i].1 * 600.0 - 2.0);
        let mut p = Calibrating::default();
        assert_eq!(p.target(), 0);
        assert_eq!(p.tap(at(0), w, h), Step::Next(1));
        assert_eq!(p.tap(at(1), w, h), Step::Next(2));
        assert_eq!(p.tap(at(2), w, h), Step::Next(3));
        assert!(matches!(p.tap(at(3), w, h), Step::Done(_)));
        // The fourth tap far off: no single map fits: again, from the first target.
        for i in 0..3 {
            p.tap(at(i), w, h);
        }
        assert_eq!(p.tap((500.0, 300.0), w, h), Step::Again);
        assert_eq!(p.target(), 0);
        // All four on one spot: degenerate.
        for _ in 0..3 {
            p.tap((10.0, 10.0), w, h);
        }
        assert_eq!(p.tap((10.0, 10.0), w, h), Step::Again);
    }

    #[test]
    fn only_a_sane_calibration_is_kept() {
        assert!(Cal::from_vec(&Cal::IDENTITY.0).is_some());
        for bad in [vec![1.0, 0.0, 0.0, 0.0, 1.0], vec![f64::NAN, 0.0, 0.0, 0.0, 1.0, 0.0], vec![0.0; 6], vec![100.0, 0.0, 0.0, 0.0, 100.0, 0.0], vec![1e300, 0.0, 0.0, 0.0, 1.0, 0.0]] {
            assert!(Cal::from_vec(&bad).is_none(), "{bad:?}");
            let mut s = Settings { touch_cal: bad.clone(), ..Default::default() };
            assert!(s.sanitize() && s.touch_cal.is_empty(), "{bad:?}");
            s.apply(Change::TouchCal(bad));
            assert!(s.touch_cal.is_empty());
        }
    }

    #[test]
    fn night_by_the_clock_across_midnight() {
        let at = |h: u32, m: u32| h * 60 + m;
        assert!(night_by_clock(at(19, 0), 19, 6) && night_by_clock(at(23, 59), 19, 6) && night_by_clock(at(5, 59), 19, 6));
        assert!(!night_by_clock(at(6, 0), 19, 6) && !night_by_clock(at(12, 0), 19, 6) && !night_by_clock(at(18, 59), 19, 6));
        assert!(night_by_clock(at(2, 0), 1, 5) && !night_by_clock(at(5, 0), 1, 5));
        assert!(!night_by_clock(at(2, 0), 7, 7), "an empty span");
        let mut s = Settings::default();
        s.apply(Change::NightFromStep(5));
        s.apply(Change::NightToStep(-7));
        assert_eq!((s.night_from_h, s.night_to_h), (0, 23));
    }

    /// Minutes of the day as "h:mm" for a readable failure.
    fn hm(m: u32) -> String {
        format!("{}:{:02}", m / 60, m % 60)
    }

    /// Days since 1970-01-01 of a civil date.
    fn day(y: i64, m: i64, d: i64) -> i64 {
        let (y, mp) = if m <= 2 { (y - 1, m + 9) } else { (y, m - 3) };
        let era = y.div_euclid(400);
        let yoe = y - era * 400;
        let doy = (153 * mp + 2) / 5 + d - 1;
        era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
    }

    #[test]
    fn sunrise_and_sunset_in_known_cities() {
        assert_eq!(day(1970, 1, 1), 0);
        assert_eq!(day(2000, 1, 1), 10_957, "J2000 is the day number the formula starts from");
        let ist = 19_800;
        // Bengaluru 12.97 N 77.59 E. 21 Dec 2026, timeanddate.com: 06:36 / 17:58, day 11 h 22 min, and the June solstice's day
        // 1 h 32 min longer (12 h 54 min); by hand for 21 Jun (noon 12:21 IST: 19.6 min for 4.9° west of the zone's 82.5 E,
        // 1.8 min for the equation of time; half a day 6 h 26.6 min at declination 23.44°, refraction included): 05:55 / 18:48.
        for ((y, m, d), want) in [((2026, 6, 21), (5 * 60 + 55, 18 * 60 + 48)), ((2026, 12, 21), (6 * 60 + 36, 17 * 60 + 58))] {
            let (rise, set) = sun_local(12.97, 77.59, day(y, m, d), ist).unwrap();
            assert!(rise.abs_diff(want.0) <= 2 && set.abs_diff(want.1) <= 2, "{y}-{m}-{d}: {} {}", hm(rise), hm(set));
        }
        // London 51.5 N 0.13 W, 21 Jun (BST, +1 h): 04:43 / 21:21.
        let (r, s) = sun_local(51.5, -0.13, day(2025, 6, 21), 3600).unwrap();
        assert!(r.abs_diff(4 * 60 + 43) <= 2 && s.abs_diff(21 * 60 + 21) <= 2, "{} {}", hm(r), hm(s));
        // Sydney 33.87 S 151.21 E, 21 Dec (AEDT, +11 h): 05:41 / 20:05: the local day is the one asked for, far east too.
        let (r, s) = sun_local(-33.87, 151.21, day(2025, 12, 21), 39_600).unwrap();
        assert!(r.abs_diff(5 * 60 + 41) <= 2 && s.abs_diff(20 * 60 + 5) <= 2, "{} {}", hm(r), hm(s));
    }

    #[test]
    fn no_sunrise_in_the_polar_day_or_night() {
        // Tromsø 69.65 N 18.96 E: midnight sun on 21 Jun, polar night on 21 Dec; and the sun rises there in March.
        assert_eq!(sun_minutes(69.65, 18.96, day(2025, 6, 21)), None);
        assert_eq!(sun_minutes(69.65, 18.96, day(2025, 12, 21)), None);
        assert!(sun_minutes(69.65, 18.96, day(2025, 3, 20)).is_some());
        assert_eq!(night_by_sun(1_750_500_000, 7200, 69.65, 18.96), None, "the caller falls back to the hours");
        assert_eq!(sun_minutes(91.0, 0.0, 20_000), None);
        assert_eq!(sun_minutes(f64::NAN, 0.0, 20_000), None);
    }

    #[test]
    fn night_by_the_sun_in_bengaluru() {
        let ist = 19_800;
        let base = day(2025, 6, 21) * 86_400 - i64::from(ist); // 00:00 IST
        let at = |h: i64, m: i64| base + h * 3600 + m * 60;
        let n = |t| night_by_sun(t, ist, 12.97, 77.59).unwrap();
        assert!(n(at(3, 0)) && n(at(5, 40)) && !n(at(6, 5)) && !n(at(12, 0)) && !n(at(18, 40)) && n(at(19, 5)) && n(at(23, 59)));
    }

    #[test]
    fn fix_text() {
        assert_eq!(parse_fix("12.9716 77.5946\n"), Some((12.9716, 77.5946)));
        for bad in ["", "12.9", "12.9 77.5 1", "91 0", "0 181", "a b", "NaN 0"] {
            assert_eq!(parse_fix(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn an_old_file_moves_to_the_new_choice() {
        let load = |t: &str| {
            let mut s: Settings = toml::from_str(t).unwrap();
            s.sanitize();
            s
        };
        assert_eq!(load("night_by_clock = true\nnight_from_h = 20\n").night_by, NightBy::Hours);
        assert_eq!(load("night_by_clock = false\n").night_by, NightBy::Off);
        assert_eq!(load("").night_by, NightBy::Off);
        assert_eq!(load("night_by = \"sun\"\nnight_by_clock = true\n").night_by, NightBy::Sun, "the new key wins");
        let text = toml::to_string(&load("night_by_clock = true\n")).unwrap();
        assert!(text.contains("night_by = \"hours\"") && !text.contains("night_by_clock"), "{text}");
        let mut s = Settings::default();
        let seen: Vec<_> = (0..3).map(|_| { s.apply(Change::NightByNext); s.night_by }).collect();
        assert_eq!(seen, [NightBy::Hours, NightBy::Sun, NightBy::Off]);
        s.apply(Change::NightBy(NightBy::Sun));
        assert_eq!(s.night_by, NightBy::Sun);
    }

    #[test]
    fn a_new_mode_waits_ten_seconds_for_keep() {
        let t = Instant::now();
        let trial = ModeTrial { previous: "auto".into(), since: t };
        assert_eq!(trial.left(t), Some(10));
        assert_eq!(trial.left(t + Duration::from_millis(9_500)), Some(1));
        assert_eq!(trial.left(t + KEEP_FOR), None);
    }
}
