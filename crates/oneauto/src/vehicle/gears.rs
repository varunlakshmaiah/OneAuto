// SPDX-License-Identifier: GPL-3.0-or-later
//! vehnet 7: the gear ratios learnt while driving. The gear display divides road speed by engine speed and finds the
//! nearest of five ratios (`drive::gear`); the defaults are computed from the gearbox's published ratios and a tyre
//! size, so they are close, not exact. Here, while the car is driven: whenever the speed and the engine speed are
//! both steady for two seconds (the clutch engaged: a slipping or disengaged clutch never holds the ratio steady),
//! the ratio (km/h per 1000 rpm) is one sample. The samples cluster around the gears used; once five clusters have
//! enough samples, they are proposed as the table, and the maintainer confirms it (Settings › Vehicle › Devices ›
//! OBD-II adapter). Bounded: at most `MAX_SAMPLES`, one a second.

use std::time::{Duration, Instant};

pub const MAX_SAMPLES: usize = 2000;
/// Steady: the speed within 1 km/h and the ratio within 1.5 % for this long.
pub const STEADY_FOR: Duration = Duration::from_secs(2);
/// A cluster needs this many samples to count as a gear.
pub const MIN_SAMPLES: usize = 8;
/// Two samples further apart than this (relative) are in different gears (5th/4th of this car differ by 25 %).
const GAP: f64 = 0.06;

#[derive(Clone, Debug, Default)]
pub struct Learner {
    pub samples: Vec<f64>,
    run: Option<(Instant, f64, f64)>,
    last: Option<Instant>,
}

impl Learner {
    /// A reading of road speed (km/h) and engine speed (rpm) at `now`.
    pub fn feed(&mut self, kph: f64, rpm: f64, now: Instant) {
        if !(kph.is_finite() && rpm.is_finite()) || kph < 8.0 || rpm < 900.0 {
            self.run = None;
            return;
        }
        let ratio = kph / (rpm / 1000.0);
        match self.run {
            Some((since, k0, r0)) if (kph - k0).abs() <= 1.0 && ((ratio - r0) / r0).abs() <= 0.015 => {
                if now.saturating_duration_since(since) >= STEADY_FOR && self.last.is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_secs(1)) && self.samples.len() < MAX_SAMPLES {
                    self.samples.push(ratio);
                    self.last = Some(now);
                }
            }
            _ => self.run = Some((now, kph, ratio)),
        }
    }

    /// The clusters: (median ratio, samples), lowest first; only those with `MIN_SAMPLES`.
    pub fn clusters(&self) -> Vec<(f64, usize)> {
        let mut s = self.samples.clone();
        s.sort_by(f64::total_cmp);
        let mut out = Vec::new();
        let mut start = 0;
        for i in 1..=s.len() {
            if i == s.len() || (s[i] - s[i - 1]) / s[i - 1] > GAP {
                let c = &s[start..i];
                if c.len() >= MIN_SAMPLES {
                    out.push((c[c.len() / 2], c.len()));
                }
                start = i;
            }
        }
        out
    }

    /// The table to propose: five clusters, each rounded to a tenth, rising; `None` until there are exactly five.
    pub fn proposal(&self) -> Option<Vec<f64>> {
        let c = self.clusters();
        (c.len() == 5).then(|| c.iter().map(|x| (x.0 * 10.0).round() / 10.0).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steady_driving_in_each_gear_proposes_the_table() {
        let t0 = Instant::now();
        let mut l = Learner::default();
        let truth = [9.1, 16.9, 25.4, 34.0, 42.8];
        let mut t = 0u64;
        for (g, r) in truth.iter().enumerate() {
            // A minute in each gear at a steady 2000 rpm, with a little noise, then a gear change (the clutch down).
            for k in 0..60 {
                let rpm = 2000.0 + (k % 3) as f64 * 5.0;
                l.feed(rpm / 1000.0 * r, rpm, t0 + Duration::from_millis(t));
                t += 500;
            }
            l.feed(5.0, 800.0, t0 + Duration::from_millis(t));
            t += 1000;
            assert_eq!(l.clusters().len(), g + 1, "after gear {}", g + 1);
        }
        let p = l.proposal().expect("five gears");
        for (a, b) in p.iter().zip(truth) {
            assert!((a - b).abs() <= 0.15, "{p:?}");
        }
        // Accelerating (the speed never steady) gives nothing.
        let mut l = Learner::default();
        for k in 0..100 {
            l.feed(20.0 + f64::from(k), 1500.0 + f64::from(k) * 30.0, t0 + Duration::from_millis(100 * k as u64));
        }
        assert!(l.samples.is_empty());
        l.feed(f64::NAN, 2000.0, t0);
    }
}
