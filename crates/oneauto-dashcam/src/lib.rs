// SPDX-License-Identifier: GPL-3.0-or-later
//! OneAuto's dashcam (load tier 3: nothing here exists until the dashcam is enabled and the ignition is on, after the
//! first frame). See docs/design/cameras.md.
//!
//! - [`Settings`] and [`Change`]: the `[dashcam]` table.
//! - [`store`]: the drive (a USB drive labelled OneAutoCam, mounted read-write by the storage helper), the clips on it,
//!   protecting and deleting them, and the retention that keeps the newest N GB and never an incident clip.
//! - [`incident`]: the accelerometer trigger.
//! - [`recorder`]: the state machine over an [`recorder::Encoder`] and a [`store::Drive`]: segments, sidecars, incidents,
//!   a drive unplugged mid-recording, a clean stop.
//! - [`pipeline`]: the GStreamer description of the recording (hardware H.264 into MPEG-TS segments).

pub mod incident;
pub mod pipeline;
pub mod recorder;
pub mod store;

use serde::{Deserialize, Serialize};

/// Segment lengths, in seconds (the setting steps through them).
pub const SEGMENTS: [u32; 5] = [30, 60, 120, 180, 300];
/// Storage budgets, in GB.
pub const CAPS: [u32; 8] = [4, 8, 16, 32, 64, 128, 256, 512];
/// The incident threshold, in tenths of a G.
pub const INCIDENT: (u32, u32) = (10, 80);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Record whenever the ignition is on (off until the owner turns it on: no camera, no drive, no work).
    pub enabled: bool,
    /// The camera: "auto" (a CSI camera, else the first USB one), "csi", a `/dev/videoN` or "test".
    pub camera: String,
    pub segment_s: u32,
    /// The newest this many GB are kept; the oldest unprotected clips go first.
    pub cap_gb: u32,
    /// An impact of this many tenths of a G protects the current and the previous segment.
    pub incident_tenths: u32,
    /// The microphone's sound in the clips (off: a recording of voices is the owner's decision).
    pub audio: bool,
    /// 1080p instead of 720p.
    pub hd: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { enabled: false, camera: oneauto_camera::AUTO.into(), segment_s: 60, cap_gb: 32, incident_tenths: 25, audio: false, hd: false }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    Enabled(bool),
    Camera(String),
    /// Through [`SEGMENTS`] and [`CAPS`], bounded.
    SegmentStep(i32),
    CapStep(i32),
    /// In steps of half a G within [`INCIDENT`], bounded.
    IncidentStep(i32),
    Audio(bool),
    Hd(bool),
}

/// The value of `list` nearest `v`, `by` places along, kept in the list.
fn along(list: &[u32], v: u32, by: i32) -> u32 {
    let at = list.iter().position(|&x| x >= v).unwrap_or(list.len() - 1) as i64;
    list[(at + by as i64).clamp(0, list.len() as i64 - 1) as usize]
}

impl Settings {
    pub fn apply(&mut self, c: Change) {
        match c {
            Change::Enabled(on) => self.enabled = on,
            Change::Camera(d) => self.camera = d,
            Change::SegmentStep(by) => self.segment_s = along(&SEGMENTS, self.segment_s, by),
            Change::CapStep(by) => self.cap_gb = along(&CAPS, self.cap_gb, by),
            Change::IncidentStep(by) => self.incident_tenths = (self.incident_tenths as i64 + 5 * by as i64).clamp(INCIDENT.0 as i64, INCIDENT.1 as i64) as u32,
            Change::Audio(on) => self.audio = on,
            Change::Hd(on) => self.hd = on,
        }
    }

    /// As read from the settings file (the maintainer can edit it): every value in range, a camera that could not
    /// reach the pipeline is "auto". True if anything changed.
    pub fn sanitize(&mut self) -> bool {
        let before = self.clone();
        self.segment_s = SEGMENTS.iter().copied().min_by_key(|&s| s.abs_diff(self.segment_s)).unwrap_or(60);
        self.cap_gb = self.cap_gb.clamp(CAPS[0], CAPS[CAPS.len() - 1]);
        self.incident_tenths = self.incident_tenths.clamp(INCIDENT.0, INCIDENT.1);
        if !oneauto_camera::valid_device(&self.camera) {
            self.camera = oneauto_camera::AUTO.into();
        }
        *self != before
    }

    /// The incident threshold in G.
    pub fn incident_g(&self) -> f64 {
        f64::from(self.incident_tenths) / 10.0
    }

    /// Average bytes of one segment (the pipeline's bitrate and the segment's length): the room retention makes ahead.
    pub fn segment_bytes(&self) -> u64 {
        pipeline::bitrate(self) / 8 * u64::from(self.segment_s)
    }
}

/// Seconds since 1970 as (year, month, day, hour, minute, second), UTC (Hinnant's civil-from-days).
pub fn civil(unix: u64) -> (i64, u32, u32, u32, u32, u32) {
    let (days, rem) = ((unix / 86_400) as i64, (unix % 86_400) as u32);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d, rem / 3600, rem % 3600 / 60, rem % 60)
}

/// The inverse of [`civil`] for a valid date.
pub fn unix(y: i64, m: u32, d: u32, h: u32, mi: u32, s: u32) -> u64 {
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * i64::from(if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    ((era * 146_097 + doe - 719_468) * 86_400) as u64 + u64::from(h) * 3600 + u64::from(mi) * 60 + u64::from(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_round_trip_and_known_days_are_right() {
        assert_eq!(civil(0), (1970, 1, 1, 0, 0, 0));
        assert_eq!(civil(1_796_292_300), (2026, 12, 3, 10, 5, 0));
        assert_eq!(civil(951_782_400 + 86_399), (2000, 2, 29, 23, 59, 59), "a leap day");
        for t in (0..4_000_000_000u64).step_by(86_413 * 7 + 11) {
            let (y, m, d, h, mi, s) = civil(t);
            assert_eq!(unix(y, m, d, h, mi, s), t);
        }
    }

    #[test]
    fn settings_step_within_their_lists_and_are_held_in_range() {
        let mut s = Settings::default();
        s.apply(Change::SegmentStep(1));
        assert_eq!(s.segment_s, 120);
        s.apply(Change::SegmentStep(-9));
        assert_eq!(s.segment_s, 30);
        s.apply(Change::CapStep(99));
        assert_eq!(s.cap_gb, 512);
        s.apply(Change::IncidentStep(-99));
        assert_eq!(s.incident_tenths, 10);
        s.apply(Change::IncidentStep(1));
        assert!((s.incident_g() - 1.5).abs() < 1e-9);
        let mut f = Settings { segment_s: 77, cap_gb: 100_000, incident_tenths: 2, camera: "/dev/video1 ! x".into(), ..Default::default() };
        assert!(f.sanitize());
        assert_eq!((f.segment_s, f.cap_gb, f.incident_tenths, f.camera.as_str()), (60, 512, 10, "auto"));
        assert!(!f.sanitize());
        assert!(!Settings::default().enabled && !Settings::default().audio, "off by default: the owner decides");
    }
}
