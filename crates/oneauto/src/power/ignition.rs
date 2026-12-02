// SPDX-License-Identifier: GPL-3.0-or-later
//! The ignition input, behind a trait (tier 2). Today only the simulated file: nothing in the car is wired yet.
//! seam(car-integration): the real input implements `Ignition` too. Two designs, neither built (docs/design/power-clock.md):
//! a `gpio-key` device-tree overlay that turns one pin into an input event device (read-only events for exactly that
//! pin; oneauto already opens input devices), or the car's CAN bus. oneauto never gets a GPIO chip: a line request
//! there takes a pin from I2C, the UARTs or Wi-Fi (review P-I1). A car's 12 V never goes to a pin directly.

use std::path::PathBuf;

/// The simulated ignition: "0" or "off" in this file is off; anything else, or no file, is on. On the dev image,
/// `echo 0 >/run/oneauto/ignition` over SSH turns the ignition off; on the car nothing writes it, so it is always on.
pub const SIM_PATH: &str = "/run/oneauto/ignition";

pub trait Ignition: Send {
    /// Is the ignition on? `None` when the source can't tell: OneAuto then keeps running.
    fn on(&mut self) -> Option<bool>;
}

pub struct Sim(pub PathBuf);

impl Ignition for Sim {
    fn on(&mut self) -> Option<bool> {
        let off = crate::data::read(&self.0, 16).is_ok_and(|b| matches!(String::from_utf8_lossy(&b).trim(), "0" | "off"));
        Some(!off)
    }
}

/// devices: the ignition wired to a GPIO input (Settings › Vehicle › Devices › Ignition and power latch), read by the
/// sensor process and set here by the sensor link with the maintainer's polarity: 1 off, 2 on. 0 (the device not added: no
/// ignition wire) is the simulated file, as before. M1 (security review 0.12.0): 3, the device added but no reading (the
/// sensor process not there yet, or gone), is unknown, which the power machine holds as on only for a bounded time.
pub struct Wired {
    pub sim: Sim,
    pub wired: std::sync::Arc<std::sync::atomic::AtomicU8>,
}

impl Ignition for Wired {
    fn on(&mut self) -> Option<bool> {
        match self.wired.load(std::sync::atomic::Ordering::Relaxed) {
            1 => Some(false),
            2 => Some(true),
            3 => None,
            _ => self.sim.on(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wired_wins_and_none_is_the_file() {
        let p = std::env::temp_dir().join(format!("oneauto-ignition-w-{}", std::process::id()));
        let _ = std::fs::remove_file(&p);
        let w = std::sync::Arc::new(std::sync::atomic::AtomicU8::new(0));
        let mut i = Wired { sim: Sim(p), wired: w.clone() };
        assert_eq!(i.on(), Some(true), "nothing wired, no file: on, as today");
        w.store(1, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(i.on(), Some(false));
        w.store(2, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(i.on(), Some(true));
        w.store(3, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(i.on(), None, "M1: the latch added but no reading: unknown, not the file's on");
    }

    #[test]
    fn sim_reads_the_file() {
        let p = std::env::temp_dir().join(format!("oneauto-ignition-{}", std::process::id()));
        let mut s = Sim(p.clone());
        let _ = std::fs::remove_file(&p);
        assert_eq!(s.on(), Some(true), "no file: on");
        for (body, on) in [("0", false), ("0\n", false), ("off\n", false), ("1\n", true), ("on", true), ("", true), ("garbage", true)] {
            std::fs::write(&p, body).unwrap();
            assert_eq!(s.on(), Some(on), "{body:?}");
        }
        std::fs::remove_file(&p).unwrap();
    }
}
