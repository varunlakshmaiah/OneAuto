// SPDX-License-Identifier: GPL-3.0-or-later
//! The broadcast bands, India's rasters: FM 87.5 to 108 MHz in 100 kHz steps; medium wave 531 to 1602 kHz in 9 kHz
//! steps; the shortwave broadcast bands in 5 kHz steps. A scan or a seek sweeps a band in spectrum windows.

use crate::arbiter::{Mode, SPECTRUM_RATE};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Plan {
    pub name: &'static str,
    pub first: u32,
    pub step: u32,
    pub last: u32,
    /// Amplitude modulation (medium and short wave); else FM.
    pub am: bool,
}

const fn sw(name: &'static str, first: u32, last: u32) -> Plan {
    Plan { name, first, step: 5_000, last, am: true }
}

pub const FM: Plan = Plan { name: "FM", first: 87_500_000, step: 100_000, last: 108_000_000, am: false };
pub const MW: Plan = Plan { name: "MW", first: 531_000, step: 9_000, last: 1_602_000, am: true };
/// FM, medium wave, then the shortwave broadcast bands (the band key's order).
pub const PLANS: [Plan; 10] = [
    FM,
    MW,
    sw("SW 49 m", 5_900_000, 6_200_000),
    sw("SW 41 m", 7_200_000, 7_450_000),
    sw("SW 31 m", 9_400_000, 9_900_000),
    sw("SW 25 m", 11_600_000, 12_100_000),
    sw("SW 22 m", 13_570_000, 13_870_000),
    sw("SW 19 m", 15_100_000, 15_800_000),
    sw("SW 16 m", 17_480_000, 17_900_000),
    sw("SW 13 m", 21_450_000, 21_850_000),
];

impl Plan {
    /// The band a mode's frequency is in (FM for FM; for AM the one holding it, else medium wave).
    pub fn of(m: Mode) -> Plan {
        match m {
            Mode::Fm { .. } => FM,
            m => m.hz().and_then(|hz| PLANS.iter().copied().find(|p| p.am && (p.first..=p.last).contains(&hz))).unwrap_or(MW),
        }
    }

    pub fn mode(&self, hz: u32) -> Mode {
        if self.am { Mode::Am { hz } } else { Mode::Fm { hz } }
    }

    /// `hz` on the raster, inside the band.
    pub fn snap(&self, hz: u32) -> u32 {
        let k = (hz.clamp(self.first, self.last) - self.first + self.step / 2) / self.step;
        (self.first + k * self.step).min(self.last)
    }

    /// One step up or down, wrapping at the ends.
    pub fn step_from(&self, hz: u32, up: bool) -> u32 {
        let hz = self.snap(hz);
        match (up, hz) {
            (true, h) if h + self.step > self.last => self.first,
            (true, h) => h + self.step,
            (false, h) if h < self.first + self.step => self.last - (self.last - self.first) % self.step,
            (false, h) => h - self.step,
        }
    }

    /// The spectrum windows' centres that cover the band, each 80 % of the rate wide, the centre halfway between two
    /// channels (away from the dongle's DC spike).
    pub fn windows(&self) -> Vec<u32> {
        let span = SPECTRUM_RATE * 3 / 4;
        let mut c = self.first + span / 2;
        c = c - (c - self.first) % self.step + self.step / 2;
        let mut v = vec![c];
        while c + span / 2 < self.last {
            c += span;
            v.push(c);
        }
        v
    }

    /// The window holding `hz`, for a seek starting there.
    pub fn window_of(&self, hz: u32) -> usize {
        let w = self.windows();
        (0..w.len()).min_by_key(|&i| w[i].abs_diff(hz)).unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rasters_steps_and_windows() {
        assert_eq!(FM.snap(98_349_000), 98_300_000);
        assert_eq!(FM.step_from(108_000_000, true), 87_500_000, "wraps up");
        assert_eq!(FM.step_from(87_500_000, false), 108_000_000, "and down");
        assert_eq!(MW.snap(1_035_500), 1_035_000);
        assert_eq!(MW.step_from(1_602_000, true), 531_000);
        assert_eq!(Plan::of(Mode::Am { hz: 9_870_000 }).name, "SW 31 m");
        assert_eq!(Plan::of(Mode::Am { hz: 648_000 }), MW);
        let w = FM.windows();
        assert_eq!(w[0], 88_450_000);
        assert!(w.len() == 12 && *w.last().unwrap() + 900_000 >= FM.last, "{w:?}");
        assert!(w.iter().all(|c| (c - FM.first) % FM.step == FM.step / 2), "between channels");
        assert_eq!(MW.windows().len(), 1, "medium wave in one window");
    }
}
