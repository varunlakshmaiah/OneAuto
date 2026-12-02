// SPDX-License-Identifier: GPL-3.0-or-later
//! Screen brightness (tier 2): the day and night levels, dimmed in the grace period, to one output behind a trait.
//! The software dim always works: a black overlay with alpha over everything on the UI plane, which the HVS blends
//! over the video plane, so it dims Android Auto's video too. PWM on GPIO 18 drives a backlight input through the
//! kernel's PWM block. DDC/CI (the monitor's own brightness) is not an output: R108 gives oneauto no DDC bus, and a
//! root-sent fixed MCCS frame is the maintainer's opt-in design (docs/design/power-clock.md).

use std::path::{Path, PathBuf};

use crate::settings::Settings;

/// The `backlight` setting's values.
pub const OUTPUTS: [&str; 2] = ["software", "pwm"];
/// The lowest level: a screen at 0 could not be found again in the dark.
pub const MIN_LEVEL: u32 = 5;
/// The PWM line config.txt's `dtoverlay=pwm,pin=18,func=2` makes; oneauto-power hands its files to oneauto.
pub const PWM_DIR: &str = "/sys/class/pwm/pwmchip0/pwm0";
/// 20 kHz: above hearing, and within what LED backlight drivers take. Polarity is normal (high is bright).
pub const PWM_PERIOD_NS: u64 = 50_000;

pub trait Backlight: Send {
    /// Sets the level, `MIN_LEVEL` to 100 percent.
    fn set(&mut self, percent: u8) -> std::io::Result<()>;
    /// The black overlay's alpha, percent, that the UI draws over everything: only the software dim has one.
    fn overlay(&self) -> u8 {
        0
    }
}

/// The level now: the day or night setting (by the `night` setting), and a quarter of it while dimmed.
pub fn level(s: &Settings, dimmed: bool) -> u8 {
    let base = if s.night { s.brightness_night } else { s.brightness_day }.clamp(MIN_LEVEL, 100);
    (if dimmed { base / 4 } else { base }).max(MIN_LEVEL) as u8
}

/// The setting's output; a name not in `OUTPUTS` is the software dim.
pub fn open(setting: &str, pwm: &Path) -> Box<dyn Backlight> {
    match setting {
        "pwm" => Box::new(Pwm { dir: pwm.to_path_buf(), period: false }),
        _ => Box::new(Software(0)),
    }
}

/// The software dim: the overlay is what the level leaves out.
pub struct Software(u8);

impl Backlight for Software {
    fn set(&mut self, percent: u8) -> std::io::Result<()> {
        self.0 = 100 - percent.min(100);
        Ok(())
    }
    fn overlay(&self) -> u8 {
        self.0
    }
}

/// The kernel's PWM line through sysfs: period once, then the duty cycle, then enabled.
pub struct Pwm {
    dir: PathBuf,
    period: bool,
}

impl Backlight for Pwm {
    fn set(&mut self, percent: u8) -> std::io::Result<()> {
        if !self.period {
            std::fs::write(self.dir.join("period"), PWM_PERIOD_NS.to_string())?;
            self.period = true;
        }
        std::fs::write(self.dir.join("duty_cycle"), (PWM_PERIOD_NS * u64::from(percent.min(100)) / 100).to_string())?;
        std::fs::write(self.dir.join("enable"), "1")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn day_night_and_dimmed_levels() {
        let s = Settings { brightness_day: 100, brightness_night: 40, ..Default::default() };
        assert_eq!((level(&s, false), level(&s, true)), (100, 25));
        let night = Settings { night: true, ..s.clone() };
        assert_eq!((level(&night, false), level(&night, true)), (40, 10));
        let low = Settings { brightness_day: 8, ..s };
        assert_eq!(level(&low, true), MIN_LEVEL as u8, "never below the floor");
        let odd = Settings { brightness_day: 250, ..Default::default() };
        assert_eq!(level(&odd, false), 100, "a value past 100 (not from load) is 100");
    }

    #[test]
    fn software_overlay_is_what_the_level_leaves() {
        let mut b = open("software", Path::new("/x"));
        assert_eq!(b.overlay(), 0);
        b.set(40).unwrap();
        assert_eq!(b.overlay(), 60);
        b.set(100).unwrap();
        assert_eq!(b.overlay(), 0);
        assert_eq!(open("pwm", Path::new("/x")).overlay(), 0, "hardware outputs draw no overlay");
        let mut ddc = open("ddc", Path::new("/x"));
        ddc.set(40).unwrap();
        assert_eq!(ddc.overlay(), 60, "R108: no DDC output; anything else is the software dim");
    }

    #[test]
    fn pwm_writes_period_then_duty_then_enable() {
        let d = std::env::temp_dir().join(format!("oneauto-pwm-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let mut b = open("pwm", &d);
        b.set(40).unwrap();
        let read = |f: &str| std::fs::read_to_string(d.join(f)).unwrap();
        assert_eq!((read("period"), read("duty_cycle"), read("enable")), ("50000".into(), "20000".into(), "1".into()));
        std::fs::remove_file(d.join("period")).unwrap();
        b.set(100).unwrap();
        assert!(!d.join("period").exists(), "the period is written once");
        assert_eq!(read("duty_cycle"), "50000");
        std::fs::remove_dir_all(&d).unwrap();
        assert!(open("pwm", &d).set(50).is_err(), "no PWM line: an error, for the fallback");
    }
}
