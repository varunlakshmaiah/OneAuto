// SPDX-License-Identifier: GPL-3.0-or-later
//! The IMU (tier 3): an MPU-6050 on the Pi's I2C bus 1, read by the sensor process at 100 Hz, low-pass filtered and
//! sent raw (its own axes); OneAuto applies the mounting the maintainer calibrated (`Mount`) to get G lateral and
//! longitudinal, pitch, roll and the yaw rate. Another chip (an ICM-20948, a BNO055) is a new `Chip` arm: its WHO_AM_I,
//! its set-up writes and its sample's decoding; the rest stays.

/// The addresses an MPU-6050 answers at: 0x69 first (AD0 high), as a DS3231 RTC on the same bus takes 0x68.
pub const ADDRESSES: [u16; 2] = [0x69, 0x68];
pub const HZ: u32 = 100;
const G: f64 = 9.80665;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chip {
    Mpu6050,
}

impl Chip {
    /// The register WHO_AM_I is in, and what it says.
    pub const WHO_AM_I: u8 = 0x75;

    pub fn from_who_am_i(v: u8) -> Option<Chip> {
        // 0x68: the MPU-6050 (and the 6000); 0x72 and 0x98 are clones sold as 6050s with the same registers.
        matches!(v, 0x68 | 0x72 | 0x98).then_some(Chip::Mpu6050)
    }

    pub fn name(self) -> &'static str {
        "MPU-6050"
    }

    /// Register writes that start it: wake with the gyro's clock, 100 Hz with the 44 Hz filter, ±500 °/s, ±4 g.
    pub fn setup(self) -> &'static [(u8, u8)] {
        &[(0x6B, 0x01), (0x19, 9), (0x1A, 3), (0x1B, 0x08), (0x1C, 0x08)]
    }

    /// Where a sample starts and how long it is.
    pub fn sample(self) -> (u8, usize) {
        (0x3B, 14)
    }

    /// A sample's bytes to m/s² and °/s, in the chip's axes.
    pub fn decode(self, b: &[u8]) -> Option<[f64; 6]> {
        let w = |i: usize| Some(i16::from_be_bytes([*b.get(i)?, *b.get(i + 1)?]) as f64);
        let (a, g) = (G / 8192.0, 1.0 / 65.5);
        Some([w(0)? * a, w(2)? * a, w(4)? * a, w(8)? * g, w(10)? * g, w(12)? * g])
    }
}

/// A first-order low-pass at about 5 Hz for 100 Hz samples: vibration out, braking and cornering kept.
#[derive(Clone, Debug, Default)]
pub struct LowPass {
    y: Option<[f64; 6]>,
}

impl LowPass {
    pub const ALPHA: f64 = 0.24;
    pub fn feed(&mut self, x: [f64; 6]) -> [f64; 6] {
        let y = match self.y {
            None => x,
            Some(y) => std::array::from_fn(|i| y[i] + Self::ALPHA * (x[i] - y[i])),
        };
        self.y = Some(y);
        y
    }
}

type V3 = [f64; 3];

fn dot(a: V3, b: V3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn cross(a: V3, b: V3) -> V3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}
fn unit(a: V3) -> Option<V3> {
    let n = dot(a, a).sqrt();
    (n > 1e-6).then(|| [a[0] / n, a[1] / n, a[2] / n])
}

/// How the IMU sits in the car: the car's up and forward in the chip's axes (unit vectors, at right angles).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mount {
    pub up: V3,
    pub fwd: V3,
}

impl Mount {
    /// From the mean accelerometer while parked level (it reads +1 g up) and a forward hint: the mean during a short
    /// straight acceleration less the parked mean, or a chip axis the maintainer chose. `None` if the hint is (nearly) up.
    pub fn calibrate(rest: V3, hint: V3) -> Option<Mount> {
        let up = unit(rest)?;
        let along = dot(hint, up);
        let fwd = unit([hint[0] - along * up[0], hint[1] - along * up[1], hint[2] - along * up[2]])?;
        (dot(hint, hint).sqrt() > 1e-3 && along.abs() < 0.9 * dot(hint, hint).sqrt()).then_some(Mount { up, fwd })
    }

    pub fn left(&self) -> V3 {
        cross(self.up, self.fwd)
    }

    pub fn to_vec(self) -> Vec<f64> {
        self.up.iter().chain(&self.fwd).copied().collect()
    }

    pub fn from_slice(v: &[f64]) -> Option<Mount> {
        let (up, fwd) = (unit([*v.first()?, *v.get(1)?, *v.get(2)?])?, unit([*v.get(3)?, *v.get(4)?, *v.get(5)?])?);
        (v.len() == 6 && dot(up, fwd).abs() < 0.1).then_some(Mount { up, fwd })
    }
}

/// The car's motion from filtered samples: G (positive forward, positive left, ISO 8855), pitch (nose up) and roll
/// (left side up) from a complementary filter, and the yaw rate (positive turning left).
#[derive(Clone, Debug)]
pub struct Motion {
    pub mount: Mount,
    pitch: f64,
    roll: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Car {
    pub g_lon: f64,
    pub g_lat: f64,
    pub pitch: f64,
    pub roll: f64,
    pub yaw_rate: f64,
}

impl Motion {
    pub fn new(mount: Mount) -> Self {
        Motion { mount, pitch: 0.0, roll: 0.0 }
    }

    pub fn feed(&mut self, s: [f64; 6], dt: f64) -> Car {
        let m = self.mount;
        let (a, w) = ([s[0], s[1], s[2]], [s[3], s[4], s[5]]);
        let left = m.left();
        let (fa, la, ua) = (dot(a, m.fwd), dot(a, left), dot(a, m.up));
        // The gyro carries the angle; the accelerometer's tilt pulls it back slowly (2 % a sample).
        let (p_acc, r_acc) = (fa.atan2(ua).to_degrees(), (-la).atan2(ua).to_degrees());
        self.pitch = 0.98 * (self.pitch - dot(w, left) * dt) + 0.02 * p_acc;
        self.roll = 0.98 * (self.roll + dot(w, m.fwd) * dt) + 0.02 * r_acc;
        Car { g_lon: fa / G, g_lat: la / G, pitch: self.pitch, roll: self.roll, yaw_rate: dot(w, m.up) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_a_sample_at_its_scale() {
        // +1 g on Z (8192), -0.5 g on X, 65.5 LSB = 1 °/s on the gyro's Z.
        let mut b = [0u8; 14];
        b[0..2].copy_from_slice(&(-4096i16).to_be_bytes());
        b[4..6].copy_from_slice(&8192i16.to_be_bytes());
        b[12..14].copy_from_slice(&655i16.to_be_bytes());
        let s = Chip::Mpu6050.decode(&b).unwrap();
        assert!((s[0] + G / 2.0).abs() < 1e-9 && (s[2] - G).abs() < 1e-9 && (s[5] - 10.0).abs() < 1e-9);
        assert_eq!(Chip::Mpu6050.decode(&b[..13]), None);
        assert_eq!(Chip::from_who_am_i(0x68), Some(Chip::Mpu6050));
        assert_eq!(Chip::from_who_am_i(0x00), None);
    }

    #[test]
    fn a_sideways_mounting_still_reads_the_car() {
        // Mounted on its side: the chip's -X is up, its +Z forward. Parked, it reads +1 g along -X.
        let mount = Mount::calibrate([-G, 0.0, 0.0], [0.3, 0.0, 2.0]).unwrap();
        assert!((mount.up[0] + 1.0).abs() < 1e-9 && (mount.fwd[2] - 1.0).abs() < 1e-9);
        let mut m = Motion::new(mount);
        // Braking at 0.5 g (the car slows: acceleration backwards, -Z) while turning left at 0.3 g (chip's ±Y).
        let left = mount.left();
        let a: V3 = std::array::from_fn(|i| G * mount.up[i] - 0.5 * G * mount.fwd[i] + 0.3 * G * left[i]);
        let car = m.feed([a[0], a[1], a[2], 0.0, 0.0, 0.0], 0.01);
        assert!((car.g_lon + 0.5).abs() < 1e-9 && (car.g_lat - 0.3).abs() < 1e-9, "{car:?}");
        let yaw = m.feed([a[0], a[1], a[2], 15.0 * mount.up[0], 0.0, 0.0], 0.01).yaw_rate;
        assert!((yaw - 15.0).abs() < 1e-9);
        assert_eq!(Mount::calibrate([0.0, 0.0, G], [0.0, 0.0, 3.0]), None, "a forward hint that is up");
        assert_eq!(Mount::from_slice(&mount.to_vec()), Some(mount));
    }

    #[test]
    fn low_pass_settles_and_level_reads_zero() {
        let mut lp = LowPass::default();
        let mut y = [0.0; 6];
        for _ in 0..40 {
            y = lp.feed([1.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
        }
        assert!((y[0] - 1.0).abs() < 1e-3);
        let mut m = Motion::new(Mount::calibrate([0.0, 0.0, G], [1.0, 0.0, 0.0]).unwrap());
        let car = (0..200).map(|_| m.feed([0.0, 0.0, G, 0.0, 0.0, 0.0], 0.01)).last().unwrap();
        assert!(car.g_lon.abs() < 1e-9 && car.g_lat.abs() < 1e-9 && car.pitch.abs() < 1e-6 && car.roll.abs() < 1e-6);
    }
}
