// SPDX-License-Identifier: GPL-3.0-or-later
//! The second screen on the Pi 4's other HDMI port (docs/design/storage.md): what it shows, its own night, brightness and
//! rotation, and which connector it is. Off by default; touch comes from the main screen only. Pure: the connectors are read
//! from a sysfs directory (a fake one in the tests), the settings are plain data in the `[screen]` table.

use std::path::Path;

use serde::{Deserialize, Serialize};

/// What the second screen shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SecondMode {
    /// No second screen: nothing is opened (the default).
    #[default]
    Off,
    /// The main screen's UI, scaled (not the video plane).
    Mirror,
    /// An instrument cluster: the Drive gauges, large.
    Cluster,
    /// The next turn, the road, the distance and the arrival.
    Navigation,
    /// What is playing.
    Media,
    /// The reverse camera's state (its picture is the main screen's video plane's: see the design note).
    Camera,
}

impl SecondMode {
    pub const ALL: [SecondMode; 6] = [SecondMode::Off, SecondMode::Mirror, SecondMode::Cluster, SecondMode::Navigation, SecondMode::Media, SecondMode::Camera];

    pub fn words(self) -> &'static str {
        match self {
            SecondMode::Off => "Off",
            SecondMode::Mirror => "Mirror of the main screen",
            SecondMode::Cluster => "Instrument cluster (Drive gauges)",
            SecondMode::Navigation => "Navigation only",
            SecondMode::Media => "Media",
            SecondMode::Camera => "Camera",
        }
    }
}

/// Its own day or night: automatic follows the main screen's.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SecondNight {
    #[default]
    Auto,
    Day,
    Night,
}

impl SecondNight {
    pub fn next(self) -> Self {
        match self {
            SecondNight::Auto => SecondNight::Day,
            SecondNight::Day => SecondNight::Night,
            SecondNight::Night => SecondNight::Auto,
        }
    }

    pub fn words(self) -> &'static str {
        match self {
            SecondNight::Auto => "follows the main screen",
            SecondNight::Day => "always day",
            SecondNight::Night => "always night",
        }
    }

    /// Whether the second screen is in night, given the main screen's.
    pub fn is_night(self, main: bool) -> bool {
        match self {
            SecondNight::Auto => main,
            SecondNight::Day => false,
            SecondNight::Night => true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Second {
    pub mode: SecondMode,
    pub night: SecondNight,
    /// The picture's brightness in percent (a software dim: the monitor's own backlight is its own), 10 to 100.
    pub brightness: u8,
    /// Degrees clockwise: 0, 90, 180 or 270 (the picture is turned before it goes out; the main screen is never turned).
    pub rotation: u16,
}

impl Default for Second {
    fn default() -> Self {
        Second { mode: SecondMode::Off, night: SecondNight::Auto, brightness: 100, rotation: 0 }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum SecondChange {
    Mode(SecondMode),
    NightNext,
    /// Steps of 10 %, wrapping from 10 % up to 100 %.
    BrightnessStep(i32),
    RotationNext,
}

impl Second {
    pub fn apply(&mut self, c: SecondChange) {
        match c {
            SecondChange::Mode(m) => self.mode = m,
            SecondChange::NightNext => self.night = self.night.next(),
            SecondChange::BrightnessStep(by) => {
                let v = i32::from(self.brightness) + by * 10;
                self.brightness = if v < 10 { 100 } else if v > 100 { 10 } else { v as u8 };
            }
            SecondChange::RotationNext => self.rotation = (self.rotation + 90) % 360,
        }
    }

    /// As read from the file: brightness in 10..=100, rotation one of the four.
    pub fn sanitize(&mut self) -> bool {
        let before = self.clone();
        self.brightness = self.brightness.clamp(10, 100);
        if !self.rotation.is_multiple_of(90) || self.rotation >= 360 {
            self.rotation = 0;
        }
        *self != before
    }

    /// The picture's size on the second screen's panel for a `w` x `h` panel: the UI is drawn upright in the rotated shape.
    pub fn draw_size(&self, w: u32, h: u32) -> (u32, u32) {
        if self.rotation == 90 || self.rotation == 270 { (h, w) } else { (w, h) }
    }
}

/// A DRM connector as sysfs lists it: its name ("HDMI-A-2") and whether a display is on it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Output {
    pub name: String,
    pub connected: bool,
}

/// Every connector under `drm` (/sys/class/drm: `card1-HDMI-A-2/status`), by name, each once.
pub fn outputs(drm: &Path) -> Vec<Output> {
    let mut v: Vec<Output> = std::fs::read_dir(drm)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            let name = n.strip_prefix("card")?.split_once('-')?.1.to_string();
            let status = std::fs::read_to_string(e.path().join("status")).ok()?;
            Some(Output { name, connected: status.trim() == "connected" })
        })
        .collect();
    v.sort_by(|a, b| a.name.cmp(&b.name));
    v.dedup_by(|a, b| a.name == b.name);
    v
}

/// The connector for the second screen: the first connected one that is not the main screen's. `None`: no second display.
pub fn second_of<'a>(all: &'a [Output], primary: &str) -> Option<&'a Output> {
    all.iter().find(|o| o.connected && o.name != primary)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake(list: &[(&str, &str)]) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("oneauto-drm-{}-{}", std::process::id(), list.len()));
        let _ = std::fs::remove_dir_all(&d);
        for (name, status) in list {
            std::fs::create_dir_all(d.join(name)).unwrap();
            std::fs::write(d.join(name).join("status"), format!("{status}\n")).unwrap();
        }
        std::fs::create_dir_all(d.join("card1")).unwrap(); // the card itself: no connector name
        d
    }

    #[test]
    fn the_second_connector_is_the_other_connected_one() {
        let d = fake(&[("card1-HDMI-A-1", "connected"), ("card1-HDMI-A-2", "connected"), ("card1-Composite-1", "disconnected")]);
        let all = outputs(&d);
        assert_eq!(all.iter().map(|o| o.name.as_str()).collect::<Vec<_>>(), ["Composite-1", "HDMI-A-1", "HDMI-A-2"]);
        assert_eq!(second_of(&all, "HDMI-A-1").map(|o| o.name.as_str()), Some("HDMI-A-2"));
        assert_eq!(second_of(&all, "HDMI-A-2").map(|o| o.name.as_str()), Some("HDMI-A-1"));
        // One screen only, or the other unplugged: no second output.
        let one = outputs(&fake(&[("card1-HDMI-A-1", "connected"), ("card1-HDMI-A-2", "disconnected"), ("card1-DSI-1", "disconnected")]));
        assert_eq!(second_of(&one, "HDMI-A-1"), None);
        assert!(outputs(Path::new("/nonexistent")).is_empty());
    }

    #[test]
    fn defaults_are_off_and_changes_stay_in_range() {
        let mut s = Second::default();
        assert_eq!((s.mode, s.brightness, s.rotation), (SecondMode::Off, 100, 0));
        s.apply(SecondChange::BrightnessStep(1));
        assert_eq!(s.brightness, 10, "wraps past 100 to 10");
        s.apply(SecondChange::BrightnessStep(-1));
        assert_eq!(s.brightness, 100);
        for _ in 0..4 {
            s.apply(SecondChange::RotationNext);
        }
        assert_eq!(s.rotation, 0);
        s.apply(SecondChange::RotationNext);
        assert_eq!(s.draw_size(1920, 1080), (1080, 1920));
        let mut bad = Second { brightness: 3, rotation: 45, ..Second::default() };
        assert!(bad.sanitize());
        assert_eq!((bad.brightness, bad.rotation), (10, 0));
        // Night: automatic follows the main screen's, the others don't.
        assert!(SecondNight::Auto.is_night(true) && !SecondNight::Auto.is_night(false));
        assert!(SecondNight::Night.is_night(false) && !SecondNight::Day.is_night(true));
    }

    #[test]
    fn the_table_round_trips_and_an_old_file_has_it_off() {
        let s = toml::to_string(&Second { mode: SecondMode::Cluster, night: SecondNight::Night, brightness: 60, rotation: 90 }).unwrap();
        assert!(s.contains("mode = \"cluster\""), "{s}");
        assert_eq!(toml::from_str::<Second>(&s).unwrap().rotation, 90);
        assert_eq!(toml::from_str::<Second>("").unwrap(), Second::default());
    }
}
