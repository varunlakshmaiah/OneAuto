// SPDX-License-Identifier: GPL-3.0-or-later
//! OneAuto's in-dash display setup (load tier 3: nothing here runs until its settings are used).
//!
//! - [`Settings`] and [`Change`]: the `[screen]` table: the touch calibration, night by the clock.
//! - [`Cal`]: the touch calibration, an affine map fitted to four taps on known targets (a resistive panel, or one
//!   whose controller maps its axes wrongly: swapped, mirrored, offset or scaled); OneAuto's input layer applies it to
//!   every touch.
//! - [`Calibrating`]: the four-target page's progress.
//! - [`ModeTrial`]: a new display mode on trial: kept by a tap within `KEEP_FOR`, else the old one back.
//! - [`night_by_clock`]: night by the local time, for the day and night brightness when there is no lights input.
//!
//! The shell's scale needs nothing here: it is the screen's height over 480 lines (`ui::shell::metrics`), so 800×480,
//! 1024×600, 1280×720 and 1920×1080 each get their own (1, 1.25, 1.5, 2.25) with every touch target at least 64 px.

use std::time::{Duration, Instant};

pub mod hdmi;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// The touch calibration's six numbers (`Cal`), empty for none.
    pub touch_cal: Vec<f64>,
    /// Night (the night brightness) between these local hours, when on; the lights input, when added and set, also
    /// switches it (settings' `drive.lights_night`).
    pub night_by_clock: bool,
    pub night_from_h: u32,
    pub night_to_h: u32,
    /// An HDMI monitor with DDC/CI or CEC (hdmi.rs): turn the screen off when the ignition has been off for the grace
    /// period, and back on with it. Off by default; the brightness over DDC/CI needs only the device added (Devices).
    pub hdmi_off_with_ignition: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { touch_cal: Vec::new(), night_by_clock: false, night_from_h: 19, night_to_h: 6, hdmi_off_with_ignition: false }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    /// A fitted calibration's numbers, or none (`Vec::new()`: the panel as its controller reports it).
    TouchCal(Vec<f64>),
    NightByClock(bool),
    /// An hour step, wrapping (0 to 23).
    NightFromStep(i32),
    NightToStep(i32),
    HdmiOffWithIgnition(bool),
}

impl Settings {
    pub fn apply(&mut self, c: Change) {
        let hour = |h: u32, by: i32| (h as i32 + by).rem_euclid(24) as u32;
        match c {
            Change::TouchCal(v) => self.touch_cal = if Cal::from_vec(&v).is_some() { v } else { Vec::new() },
            Change::NightByClock(on) => self.night_by_clock = on,
            Change::NightFromStep(by) => self.night_from_h = hour(self.night_from_h, by),
            Change::NightToStep(by) => self.night_to_h = hour(self.night_to_h, by),
            Change::HdmiOffWithIgnition(on) => self.hdmi_off_with_ignition = on,
        }
    }

    /// As read from the file: a calibration that is not a sane one is none, the hours in 0..24. True if changed.
    pub fn sanitize(&mut self) -> bool {
        let before = self.clone();
        if !self.touch_cal.is_empty() && Cal::from_vec(&self.touch_cal).is_none() {
            self.touch_cal.clear();
        }
        (self.night_from_h, self.night_to_h) = (self.night_from_h % 24, self.night_to_h % 24);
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

    #[test]
    fn a_new_mode_waits_ten_seconds_for_keep() {
        let t = Instant::now();
        let trial = ModeTrial { previous: "auto".into(), since: t };
        assert_eq!(trial.left(t), Some(10));
        assert_eq!(trial.left(t + Duration::from_millis(9_500)), Some(1));
        assert_eq!(trial.left(t + KEEP_FOR), None);
    }
}
