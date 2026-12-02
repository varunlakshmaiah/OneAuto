// SPDX-License-Identifier: GPL-3.0-or-later
//! The synthetic drive (tier 3): laps of a small oval, through every channel, tyres, G-forces and a GNSS lap included.
//! It is OneAuto's demo mode (Settings › Vehicle › Drive displays) and the sensors' simulator: the same numbers a
//! real car, IMU, GNSS receiver, probe and TPMS would publish, so every Drive view can be seen with no sensor.

use crate::chan::{Chan, Line};

/// The oval: two straights and two half circles; about 1.18 km a lap.
const STRAIGHT: f64 = 400.0;
const RADIUS: f64 = 60.0;
/// A fixed point well away from anyone's address: the track's centre, for the GNSS positions.
pub const ORIGIN: (f64, f64) = (13.0, 80.0);
const G: f64 = 9.81;
/// The maintainer's gearbox's defaults (km/h per 1000 rpm), as the gear derivation uses them.
const GEARS: [f64; 5] = [8.9, 16.6, 25.0, 33.7, 42.2];

fn lap_len() -> f64 {
    2.0 * STRAIGHT + 2.0 * std::f64::consts::PI * RADIUS
}

/// Where `s` metres along the lap is: x east and y north of the centre in metres, the heading (degrees from north),
/// and the bend's signed curvature (1/m, positive to the left).
pub fn track(s: f64) -> (f64, f64, f64, f64) {
    use std::f64::consts::PI;
    let s = s.rem_euclid(lap_len());
    let half = STRAIGHT / 2.0;
    let arc = PI * RADIUS;
    if s < STRAIGHT {
        (-half + s, -RADIUS, 90.0, 0.0) // east along the bottom
    } else if s < STRAIGHT + arc {
        let a = (s - STRAIGHT) / RADIUS; // round the east end, anticlockwise
        (half + RADIUS * a.sin(), -RADIUS * a.cos(), (90.0 - a.to_degrees()).rem_euclid(360.0), 1.0 / RADIUS)
    } else if s < 2.0 * STRAIGHT + arc {
        (half - (s - STRAIGHT - arc), RADIUS, 270.0, 0.0) // west along the top
    } else {
        let a = (s - 2.0 * STRAIGHT - arc) / RADIUS;
        (-half - RADIUS * a.sin(), RADIUS * a.cos(), (270.0 - a.to_degrees()).rem_euclid(360.0), 1.0 / RADIUS)
    }
}

/// Metres to degrees at the origin's latitude.
pub fn to_lat_lon(x: f64, y: f64) -> (f64, f64) {
    let m_per_deg = 111_320.0;
    (ORIGIN.0 + y / m_per_deg, ORIGIN.1 + x / (m_per_deg * ORIGIN.0.to_radians().cos()))
}

#[derive(Clone, Debug, Default)]
pub struct Drive {
    pub t: f64,
    /// Metres along the track since the start, and m/s.
    pub s: f64,
    pub v: f64,
    pub accel: f64,
    gear: usize,
}

impl Drive {
    pub fn new() -> Self {
        Drive { v: 0.0, gear: 1, ..Default::default() }
    }

    /// The drive `t` seconds in, from a standing start (deterministic: renders and tests see the same frame).
    pub fn at(t: f64) -> Self {
        let mut d = Drive::new();
        while d.t + 0.05 <= t {
            d.step(0.05);
        }
        d
    }

    /// The target speed ahead: fast on the straights, braking for the bends, 60 km/h through them.
    fn target(&self) -> f64 {
        let s = self.s.rem_euclid(lap_len());
        let arc = std::f64::consts::PI * RADIUS;
        let bend = 60.0 / 3.6;
        let to_bend = if s < STRAIGHT { STRAIGHT - s } else if (STRAIGHT + arc..2.0 * STRAIGHT + arc).contains(&s) { 2.0 * STRAIGHT + arc - s } else { 0.0 };
        if to_bend == 0.0 { bend } else { (bend * bend + 2.0 * 6.0 * to_bend).sqrt().min(110.0 / 3.6) }
    }

    pub fn step(&mut self, dt: f64) {
        let want = self.target();
        // The first 3 s idle, standing still, so the demo also shows a parked car.
        let a = if self.t < 3.0 { 0.0 } else if want > self.v + 0.3 { 2.6 } else if want < self.v - 0.3 { -6.0 } else { 0.0 };
        self.accel = a;
        self.v = (self.v + a * dt).max(0.0);
        self.s += self.v * dt;
        self.t += dt;
        let kmh = self.v * 3.6;
        // Up at 2,600 rpm, down below 1,300.
        while self.gear < 5 && kmh / GEARS[self.gear - 1] > 2.6 {
            self.gear += 1;
        }
        while self.gear > 1 && kmh / GEARS[self.gear - 1] < 1.3 {
            self.gear -= 1;
        }
    }

    pub fn lap(&self) -> u32 {
        (self.s / lap_len()) as u32
    }

    /// Every channel's value now (the gear is left to the derivation, as with a real car).
    pub fn values(&self) -> Vec<(Chan, f64)> {
        let kmh = self.v * 3.6;
        let rpm = if kmh < 3.0 { 820.0 } else { (kmh / GEARS[self.gear - 1] * 1000.0).max(900.0) };
        let pedal = if self.t < 3.0 { 0.0 } else if self.accel > 0.0 { 62.0 } else if self.accel < 0.0 { 0.0 } else { 24.0 };
        let load = if pedal == 0.0 { 12.0 } else { 18.0 + pedal * 0.8 };
        let (x, y, heading, k) = track(self.s);
        let (lat, lon) = to_lat_lon(x, y);
        let g_lat = self.v * self.v * k / G;
        let g_lon = self.accel / G;
        let warm = (self.t / 120.0).min(1.0);
        let mut v = vec![
            (Chan::Rpm, rpm),
            (Chan::SpeedKph, kmh),
            (Chan::CoolantC, 82.0 + 8.0 * warm),
            (Chan::BoostKpa, (pedal * 1.8 * rpm / 3000.0).min(120.0)),
            (Chan::IatC, 38.0 + 3.0 * warm),
            (Chan::PedalPct, pedal),
            (Chan::LoadPct, load),
            (Chan::BattV, 14.2),
            (Chan::FuelLph, (0.5 + load / 100.0 * rpm / 4000.0 * 14.0).min(20.0)),
            (Chan::GLat, g_lat),
            (Chan::GLon, g_lon),
            (Chan::PitchDeg, 0.8 - 2.0 * g_lon),
            (Chan::RollDeg, 3.0 * g_lat),
            (Chan::YawRate, (self.v * k).to_degrees()),
            (Chan::Lat, lat),
            (Chan::Lon, lon),
            (Chan::Alt, 912.0),
            (Chan::Heading, heading),
            (Chan::PosSpeed, kmh),
            (Chan::Fix, 3.0),
            (Chan::Sats, 14.0),
            (Chan::TimeUtc, 1_796_000_000.0 + self.t),
            (Chan::AmbientC, 29.0),
            (Chan::DtcActive, 0.0),
        ];
        // Cold tyres at 2.2 bar warming to 2.4; the rear right a little soft, so the tile has a state to show.
        for c in 0..4 {
            let soft = if c == 3 { 14.0 } else { 0.0 };
            v.push((Chan::tyre_kpa(c), 220.0 + 18.0 * warm - soft));
            v.push((Chan::tyre_c(c), 26.0 + 16.0 * warm));
        }
        // g-batch: the chassis channels as a car's CAN bus gives them (vehnet): the steering wheel for the bend (a
        // 2.5 m wheelbase, a 15:1 rack), each wheel's speed (front left, front right, rear left, rear right: the
        // outside ones faster on a 1.5 m track), the doors (the driver's, front right, open while parked), and the
        // parking sensors' nearest obstacle (0 touching, 100 clear) while slow, as a car's work only then.
        v.push((Chan::SteeringDeg, (k * 2.5).atan().to_degrees() * 15.0));
        for (c, side) in [(Chan::WheelSpd0, -1.0), (Chan::WheelSpd1, 1.0), (Chan::WheelSpd2, -1.0), (Chan::WheelSpd3, 1.0)] {
            v.push((c, (kmh * (1.0 + side * k * 0.75)).max(0.0)));
        }
        let parked = self.t < 3.0;
        for (c, open) in [(Chan::Door0, false), (Chan::Door1, parked), (Chan::Door2, false), (Chan::Door3, false), (Chan::Boot, false)] {
            v.push((c, if open { 1.0 } else { 0.0 }));
        }
        if kmh < 10.0 {
            v.extend([(Chan::ParkFront, 100.0), (Chan::ParkRear, 45.0)]);
        }
        v
    }

    /// The same drive as the sensor process's lines: what a real IMU, receiver and probe would send.
    pub fn lines(&self) -> Vec<Line> {
        let keep = [Chan::GLat, Chan::GLon, Chan::PitchDeg, Chan::RollDeg, Chan::YawRate, Chan::Lat, Chan::Lon, Chan::Alt, Chan::Heading, Chan::PosSpeed, Chan::Fix, Chan::Sats, Chan::TimeUtc, Chan::AmbientC];
        self.values().into_iter().filter(|(c, _)| keep.contains(c)).map(|(c, v)| Line::Value(c, v)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_track_is_closed_and_continuous() {
        let (a, b) = (track(0.0), track(lap_len()));
        assert!((a.0 - b.0).abs() < 1e-6 && (a.1 - b.1).abs() < 1e-6);
        let mut last = track(0.0);
        for i in 1..2400 {
            let p = track(i as f64 * 0.5);
            assert!(((p.0 - last.0).powi(2) + (p.1 - last.1).powi(2)).sqrt() < 0.51, "a jump at {}", i as f64 * 0.5);
            last = p;
        }
    }

    #[test]
    fn a_drive_laps_brakes_corners_and_changes_gear() {
        let d = Drive::at(240.0);
        assert!(d.lap() >= 2, "lap {}", d.lap());
        let (mut max_lat, mut min_lon, mut max_kmh, mut gears) = (0.0f64, 0.0f64, 0.0f64, std::collections::BTreeSet::new());
        let mut d = Drive::new();
        while d.t < 200.0 {
            d.step(0.05);
            let v = d.values();
            let get = |c| v.iter().find(|x| x.0 == c).unwrap().1;
            max_lat = max_lat.max(get(Chan::GLat).abs());
            min_lon = min_lon.min(get(Chan::GLon));
            max_kmh = max_kmh.max(get(Chan::SpeedKph));
            gears.insert(d.gear);
        }
        assert!(max_lat > 0.4 && max_lat < 0.6, "{max_lat}");
        assert!(min_lon < -0.5, "{min_lon}");
        assert!(max_kmh > 95.0 && max_kmh < 112.0, "{max_kmh}");
        assert!(gears.len() >= 4, "{gears:?}");
        assert_eq!(Drive::at(1.0).values().iter().find(|x| x.0 == Chan::SpeedKph).unwrap().1, 0.0, "parked first");
    }

    /// g-batch: the demo has the chassis channels the Drive tiles show: parked, a door open and the sensors on;
    /// driving, every door shut, no parking sensor, and the wheels and the steering following the bends.
    #[test]
    fn the_demo_has_steering_wheels_doors_and_parking() {
        let get = |d: &Drive, c| d.values().iter().find(|x| x.0 == c).map(|x| x.1);
        let parked = Drive::at(1.0);
        assert_eq!((get(&parked, Chan::Door1), get(&parked, Chan::ParkRear)), (Some(1.0), Some(45.0)));
        let mut d = Drive::new();
        let (mut steer, mut spread) = (0.0f64, 0.0f64);
        while d.t < 120.0 {
            d.step(0.05);
            let (a, b) = (get(&d, Chan::WheelSpd0).unwrap(), get(&d, Chan::WheelSpd1).unwrap());
            (steer, spread) = (steer.max(get(&d, Chan::SteeringDeg).unwrap().abs()), spread.max((a - b).abs()));
        }
        assert!(steer > 20.0 && steer < 360.0, "{steer}");
        assert!(spread > 1.0 && spread < 10.0, "{spread}");
        assert_eq!((get(&d, Chan::Door1), get(&d, Chan::ParkFront)), (Some(0.0), None));
    }
}
