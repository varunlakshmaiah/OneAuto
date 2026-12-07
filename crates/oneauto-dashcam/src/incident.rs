// SPDX-License-Identifier: GPL-3.0-or-later
//! The incident trigger: a hard impact or a violent stop in the accelerometer's raw samples (the IMU's 100 Hz, in the
//! chip's axes, m/s²). Gravity is a slowly followed estimate taken away from each sample, so the chip's mounting does
//! not matter and a tilted car is not an impact; what is left must be over the threshold for two samples in a row (one
//! stray sample is a glitch, not an impact) and a trigger holds off the next for [`HOLD_S`].

const G: f64 = 9.80665;
/// The gravity estimate follows at about one second (100 Hz samples).
const ALPHA: f64 = 0.01;
/// Samples in a row over the threshold.
const SAMPLES: u32 = 2;
/// Seconds before another trigger counts (one incident is one lock).
pub const HOLD_S: f64 = 20.0;

/// Seconds of samples all louder than half the threshold after which the estimate is taken to be wrong (a bad first
/// sample, the chip turned after its calibration), not the car: gravity is seeded again from the sample in hand. No
/// impact lasts this long, and a drive that fires every [`HOLD_S`] forever would fill the drive with protected clips.
const RESEED_S: f64 = 3.0;

pub struct Detector {
    threshold_g: f64,
    gravity: Option<[f64; 3]>,
    over: u32,
    quiet_until: f64,
    /// When the present run of loud samples began.
    loud_since: Option<f64>,
}

impl Detector {
    pub fn new(threshold_g: f64) -> Detector {
        Detector { threshold_g, gravity: None, over: 0, quiet_until: f64::MIN, loud_since: None }
    }

    pub fn set_threshold(&mut self, g: f64) {
        self.threshold_g = g;
    }

    /// One sample at time `t` (seconds, any steady clock); true when it is an incident. A sample that is not a number
    /// (a sensor glitch) is ignored: it must not become the gravity estimate.
    pub fn feed(&mut self, a: [f64; 3], t: f64) -> bool {
        if !a.iter().all(|x| x.is_finite()) || !t.is_finite() {
            return false;
        }
        let g = self.gravity.get_or_insert(a);
        let dyn_g = ((a[0] - g[0]).powi(2) + (a[1] - g[1]).powi(2) + (a[2] - g[2]).powi(2)).sqrt() / G;
        // A hit does not move the estimate (it would take the hit's own acceleration for gravity); quiet samples do.
        if dyn_g < self.threshold_g * 0.5 {
            (0..3).for_each(|i| g[i] += (a[i] - g[i]) * ALPHA);
            self.loud_since = None;
        } else if t - *self.loud_since.get_or_insert(t) > RESEED_S {
            (*g, self.loud_since, self.over) = (a, None, 0);
            return false;
        }
        self.over = if dyn_g >= self.threshold_g { self.over + 1 } else { 0 };
        if self.over >= SAMPLES && t >= self.quiet_until {
            self.quiet_until = t + HOLD_S;
            self.over = 0;
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A synthetic drive at 100 Hz: gravity on `up`, a little noise, and the events given as (start s, length samples, vector in G).
    fn trace(up: usize, secs: f64, events: &[(f64, usize, [f64; 3])]) -> Vec<(f64, [f64; 3])> {
        let mut x = 12345u64;
        let mut noise = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            ((x % 2000) as f64 / 1000.0 - 1.0) * 0.05 * G
        };
        (0..(secs * 100.0) as usize)
            .map(|i| {
                let t = i as f64 / 100.0;
                let mut a = [noise(), noise(), noise()];
                a[up] += G;
                for (s, n, v) in events {
                    if i >= (s * 100.0) as usize && i < (s * 100.0) as usize + n {
                        (0..3).for_each(|k| a[k] += v[k] * G);
                    }
                }
                (t, a)
            })
            .collect()
    }

    fn triggers(d: &mut Detector, tr: &[(f64, [f64; 3])]) -> Vec<f64> {
        tr.iter().filter(|(t, a)| d.feed(*a, *t)).map(|(t, _)| *t).collect()
    }

    #[test]
    fn a_quiet_drive_hard_braking_and_a_pothole_glitch_are_not_incidents() {
        // 1 g braking for a second, a 6 g single sample (a glitch), cornering at 0.8 g: none is a 2.5 g impact.
        let tr = trace(2, 30.0, &[(5.0, 100, [-1.0, 0.0, 0.0]), (12.0, 1, [0.0, 0.0, 6.0]), (20.0, 200, [0.0, 0.8, 0.0])]);
        assert!(triggers(&mut Detector::new(2.5), &tr).is_empty());
    }

    #[test]
    fn an_impact_triggers_once_whatever_way_the_chip_is_mounted() {
        for up in 0..3 {
            let mut axis = [0.0; 3];
            axis[(up + 1) % 3] = -4.0;
            // A 30 ms impact at 8 s, a second one 5 s later (the same crash), and another after the hold.
            let tr = trace(up, 60.0, &[(8.0, 3, axis), (13.0, 3, axis), (40.0, 3, axis)]);
            let hits = triggers(&mut Detector::new(2.5), &tr);
            assert_eq!(hits.len(), 2, "up {up}: {hits:?}");
            assert!((hits[0] - 8.01).abs() < 0.03 && (hits[1] - 40.01).abs() < 0.03, "{hits:?}");
        }
    }

    /// M8: a first sample far from gravity (or a chip turned after its calibration) used to fire every 20 s for good and
    /// fill the drive with protected clips; a NaN first sample used to end detection. Now one false alarm at most, then it
    /// follows the car again (and a real impact after it is still found).
    #[test]
    fn a_bad_first_sample_or_nan_does_not_break_detection() {
        let mut tr = trace(2, 90.0, &[(70.0, 3, [-4.0, 0.0, 0.0])]);
        tr[0].1 = [40.0, -30.0, 25.0];
        let hits = triggers(&mut Detector::new(2.5), &tr);
        assert!(hits.iter().filter(|&&t| t < 60.0).count() <= 1 && hits.last().is_some_and(|&t| (t - 70.01).abs() < 0.05), "{hits:?}");
        assert!(!hits.iter().any(|&t| (5.0..60.0).contains(&t)), "no trigger every 20 s: {hits:?}");
        let mut tr = trace(2, 30.0, &[(10.0, 3, [-4.0, 0.0, 0.0])]);
        tr[0].1 = [f64::NAN, 0.0, 0.0];
        tr[5].1 = [0.0, f64::INFINITY, 0.0];
        assert_eq!(triggers(&mut Detector::new(2.5), &tr).len(), 1, "NaN is skipped, the impact is found");
    }

    #[test]
    fn the_threshold_is_the_setting() {
        let tr = trace(2, 20.0, &[(5.0, 3, [1.8, 0.0, 0.0])]);
        assert_eq!(triggers(&mut Detector::new(1.5), &tr).len(), 1);
        assert!(triggers(&mut Detector::new(2.5), &tr).is_empty());
    }

    #[test]
    fn a_car_parked_on_a_hill_or_tilted_later_is_not_an_incident() {
        // Gravity swings from z to x over 10 s (a steep ramp): slow, so the estimate follows it.
        let tr: Vec<(f64, [f64; 3])> = (0..3000)
            .map(|i| {
                let ang = (i as f64 / 1000.0).min(1.0) * 0.5;
                (i as f64 / 100.0, [G * ang.sin(), 0.0, G * ang.cos()])
            })
            .collect();
        assert!(triggers(&mut Detector::new(1.0), &tr).is_empty());
    }
}
