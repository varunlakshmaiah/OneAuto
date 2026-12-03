// SPDX-License-Identifier: GPL-3.0-or-later
//! A fan that follows the CPU temperature: [`Curve`] (off below one temperature, a ramp to full speed at another),
//! [`Fan`] (the curve with a hysteresis, and full speed whenever the temperature cannot be read), and the two outputs
//! the owner can wire (docs/user/fan-wiring.md): a hardware PWM channel through the kernel's pwm sysfs (speed control,
//! needs a fan with a 25 kHz input or a MOSFET on a PWM pin) or a plain GPIO through a MOSFET (on and off only).
//!
//! The safe default is a fan at full speed: no reading (the thermal file gone or junk) or a temperature above the
//! plausible range means 100 %, never off. The fan being off is only ever the result of a good reading below the curve.

use std::io;
use std::path::{Path, PathBuf};

/// The kernel's CPU temperature, in thousandths of a degree.
pub const THERMAL: &str = "/sys/class/thermal/thermal_zone0/temp";
/// 25 kHz: the PWM frequency PC fans and 4-wire fans expect, above hearing.
pub const PWM_PERIOD_NS: u64 = 40_000;
/// The temperature falls this far below "off" before a running fan stops (no chattering at the edge).
pub const HYSTERESIS_C: f64 = 3.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Curve {
    /// Off below this, degrees C.
    pub off_c: u8,
    /// Full speed from this.
    pub full_c: u8,
    /// The speed just above `off_c`: a fan stalls below about a third.
    pub min_pct: u8,
}

pub const OFF_C: (u8, u8) = (30, 80);
pub const FULL_C: (u8, u8) = (45, 95);

impl Default for Curve {
    fn default() -> Self {
        Curve { off_c: 55, full_c: 75, min_pct: 35 }
    }
}

impl Curve {
    /// The curve with every number in its range and `full_c` at least 5 degrees over `off_c`.
    pub fn clamped(self) -> Curve {
        let off_c = self.off_c.clamp(OFF_C.0, OFF_C.1);
        Curve { off_c, full_c: self.full_c.clamp(FULL_C.0, FULL_C.1).max(off_c + 5), min_pct: self.min_pct.clamp(20, 100) }
    }

    /// The speed for a temperature, percent; `None` (no reading) is full.
    pub fn percent(&self, temp_c: Option<f64>) -> u8 {
        let c = self.clamped();
        let Some(t) = temp_c.filter(|t| t.is_finite() && (-30.0..=150.0).contains(t)) else { return 100 };
        let (off, full, min) = (f64::from(c.off_c), f64::from(c.full_c), f64::from(c.min_pct));
        if t < off {
            0
        } else if t >= full {
            100
        } else {
            (min + (100.0 - min) * (t - off) / (full - off)).round() as u8
        }
    }
}

/// A thermal file's text to degrees: thousandths, as the kernel writes them; `None` if it is not a number or is not a
/// plausible CPU temperature (a stuck sensor reads 0 or a huge number).
pub fn parse_temp(text: &str) -> Option<f64> {
    let t = text.trim().parse::<i64>().ok()? as f64 / 1000.0;
    (-30.0..=150.0).contains(&t).then_some(t)
}

pub fn read_temp(path: &Path) -> Option<f64> {
    use std::io::Read;
    let mut s = String::new();
    std::fs::File::open(path).ok()?.take(32).read_to_string(&mut s).ok()?;
    parse_temp(&s)
}

/// Where the speed goes.
pub trait Output: Send {
    fn set(&mut self, percent: u8) -> io::Result<()>;
}

/// The kernel's PWM channel (`/sys/class/pwm/pwmchipN/pwmM`, exported and given to oneauto by oneauto-power).
pub struct Pwm {
    dir: PathBuf,
    ready: bool,
}

impl Pwm {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Pwm { dir: dir.into(), ready: false }
    }
}

impl Output for Pwm {
    fn set(&mut self, percent: u8) -> io::Result<()> {
        if !self.ready {
            std::fs::write(self.dir.join("period"), PWM_PERIOD_NS.to_string())?;
            std::fs::write(self.dir.join("enable"), "1")?;
            self.ready = true;
        }
        std::fs::write(self.dir.join("duty_cycle"), (PWM_PERIOD_NS * u64::from(percent.min(100)) / 100).to_string())
    }
}

/// A GPIO's sysfs `value` file: on for any speed over zero.
pub struct Gpio(pub PathBuf);

impl Output for Gpio {
    fn set(&mut self, percent: u8) -> io::Result<()> {
        std::fs::write(&self.0, if percent > 0 { "1" } else { "0" })
    }
}

/// What the Devices page says.
#[derive(Clone, Debug, PartialEq)]
pub struct Status {
    pub percent: u8,
    pub temp_c: Option<f64>,
    /// The output failed: the fan's state is unknown.
    pub error: Option<String>,
}

impl Status {
    pub fn words(&self) -> String {
        if let Some(e) = &self.error {
            return format!("Fan: cannot be driven ({e}); check the wiring and the pin set-up");
        }
        match self.temp_c {
            None => "Fan: full speed, the CPU temperature cannot be read".into(),
            Some(t) if self.percent == 0 => format!("Fan: off, CPU {t:.0} C"),
            Some(t) => format!("Fan: {} %, CPU {t:.0} C", self.percent),
        }
    }
}

pub struct Fan<O: Output> {
    pub curve: Curve,
    out: O,
    running: bool,
}

impl<O: Output> Fan<O> {
    pub fn new(curve: Curve, out: O) -> Self {
        Fan { curve, out, running: false }
    }

    /// One look at the temperature: sets the output and says what it did. The output is written on every call (a PWM
    /// file a driver reset is set again); a failure is the status's error, and the next call tries again.
    pub fn step(&mut self, temp_c: Option<f64>) -> Status {
        let mut pct = self.curve.percent(temp_c);
        // Hysteresis: once on, it stays on (at the curve's lowest speed) until the temperature is a few degrees under "off".
        if pct == 0 && self.running && temp_c.is_some_and(|t| t >= f64::from(self.curve.clamped().off_c) - HYSTERESIS_C) {
            pct = self.curve.clamped().min_pct;
        }
        self.running = pct > 0;
        let error = self.out.set(pct).err().map(|e| e.kind().to_string());
        Status { percent: pct, temp_c, error }
    }

    /// The CPU's file read, then `step`.
    pub fn poll(&mut self, thermal: &Path) -> Status {
        self.step(read_temp(thermal))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct Rec(Arc<Mutex<Vec<u8>>>, bool);
    impl Output for Rec {
        fn set(&mut self, p: u8) -> io::Result<()> {
            if self.1 {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            self.0.lock().unwrap().push(p);
            Ok(())
        }
    }

    #[test]
    fn curve_is_off_then_a_ramp_then_full() {
        let c = Curve { off_c: 55, full_c: 75, min_pct: 40 };
        assert_eq!(c.percent(Some(30.0)), 0);
        assert_eq!(c.percent(Some(54.9)), 0);
        assert_eq!(c.percent(Some(55.0)), 40);
        assert_eq!(c.percent(Some(65.0)), 70);
        assert_eq!(c.percent(Some(75.0)), 100);
        assert_eq!(c.percent(Some(110.0)), 100);
    }

    #[test]
    fn a_missing_or_silly_reading_is_full_speed_never_off() {
        let c = Curve::default();
        for t in [None, Some(f64::NAN), Some(f64::INFINITY), Some(-500.0), Some(900.0)] {
            assert_eq!(c.percent(t), 100, "{t:?}");
        }
        assert_eq!(parse_temp("48312\n"), Some(48.312));
        assert_eq!(parse_temp(""), None);
        assert_eq!(parse_temp("hot"), None);
        assert_eq!(parse_temp("-9999999"), None);
        assert_eq!(parse_temp("9999999999999999999999"), None);
        assert_eq!(read_temp(Path::new("/nonexistent/thermal")), None);
    }

    #[test]
    fn settings_are_clamped_to_a_workable_curve() {
        let c = Curve { off_c: 90, full_c: 40, min_pct: 0 }.clamped();
        assert_eq!((c.off_c, c.full_c, c.min_pct), (80, 85, 20));
        let c = Curve { off_c: 0, full_c: 255, min_pct: 255 }.clamped();
        assert_eq!((c.off_c, c.full_c, c.min_pct), (30, 95, 100));
        assert_eq!(Curve::default().clamped(), Curve::default());
    }

    #[test]
    fn hysteresis_keeps_a_running_fan_on_just_under_the_threshold() {
        let rec = Rec::default();
        let mut f = Fan::new(Curve { off_c: 55, full_c: 75, min_pct: 40 }, rec.clone());
        assert_eq!(f.step(Some(50.0)).percent, 0);
        assert_eq!(f.step(Some(56.0)).percent, 43);
        assert_eq!(f.step(Some(54.0)).percent, 40, "still on at 54");
        assert_eq!(f.step(Some(51.9)).percent, 40, "within the hysteresis band");
        assert_eq!(f.step(Some(51.0)).percent, 0, "below off - 3");
        assert_eq!(f.step(Some(54.0)).percent, 0, "and it does not restart until 55");
        assert_eq!(*rec.0.lock().unwrap(), [0, 43, 40, 40, 0, 0]);
    }

    #[test]
    fn sensor_failure_runs_full_and_says_so_and_output_failure_is_reported() {
        let rec = Rec::default();
        let mut f = Fan::new(Curve::default(), rec.clone());
        let s = f.step(None);
        assert_eq!(s.percent, 100);
        assert!(s.words().contains("full speed") && s.words().contains("cannot be read"), "{}", s.words());
        let mut broken = Fan::new(Curve::default(), Rec(Arc::default(), true));
        let s = broken.step(Some(80.0));
        assert!(s.error.is_some() && s.words().contains("cannot be driven"), "{}", s.words());
        assert_eq!(f.step(Some(40.0)).words(), "Fan: off, CPU 40 C");
        assert_eq!(f.step(Some(65.0)).words(), "Fan: 68 %, CPU 65 C");
    }

    #[test]
    fn pwm_and_gpio_write_the_sysfs_files() {
        let d = std::env::temp_dir().join(format!("oneauto-ctl-fan-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let mut p = Pwm::new(&d);
        p.set(50).unwrap();
        assert_eq!(std::fs::read_to_string(d.join("period")).unwrap(), "40000");
        assert_eq!(std::fs::read_to_string(d.join("duty_cycle")).unwrap(), "20000");
        assert_eq!(std::fs::read_to_string(d.join("enable")).unwrap(), "1");
        p.set(255).unwrap();
        assert_eq!(std::fs::read_to_string(d.join("duty_cycle")).unwrap(), "40000", "never over the period");
        let mut g = Gpio(d.join("value"));
        g.set(35).unwrap();
        assert_eq!(std::fs::read_to_string(d.join("value")).unwrap(), "1");
        g.set(0).unwrap();
        assert_eq!(std::fs::read_to_string(d.join("value")).unwrap(), "0");
        assert!(Pwm::new(d.join("missing")).set(10).is_err());
        let t = d.join("temp");
        std::fs::write(&t, "61000\n").unwrap();
        assert_eq!(read_temp(&t), Some(61.0));
        std::fs::remove_dir_all(&d).unwrap();
    }
}
