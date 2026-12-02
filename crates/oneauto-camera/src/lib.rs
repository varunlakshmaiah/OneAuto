// SPDX-License-Identifier: GPL-3.0-or-later
//! OneAuto's reverse camera (load tier 3: nothing here exists until reverse is first selected, the Camera tile is
//! opened, or a camera is added on Settings › Vehicle › Devices).
//!
//! - [`Settings`] and [`Change`]: the `[camera]` table: the device, the guide lines, mirror and flip, how long the
//!   picture stays after reverse.
//! - [`Shown`]: when the camera is on screen: reverse (it pre-empts every screen), the manual Camera tile, and the
//!   "keep for N seconds" after reverse ends.
//! - [`guides`]: the static guide lines, as marks in screen fractions the UI plane draws.
//! - [`capture_devices`]: the V4L2 nodes that can capture, from sysfs alone (no device is opened to list them).
//! - [`pipeline`]: the GStreamer description; [`cam::Camera`] runs it and hands out the latest I420 frame.

pub mod cam;

use std::path::Path;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// The test pattern's device name: the simulator, chosen on Devices like a real camera.
pub const TEST: &str = "test";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// "" none; [`TEST`] the test pattern; else a `/dev/videoN` chosen on Devices.
    pub device: String,
    /// The guide lines on or off.
    pub guides: bool,
    /// The guides' width at the bottom of the screen, % of its width.
    pub guide_width: u32,
    /// How far up the screen the guides reach (their farthest mark), % of its height.
    pub guide_reach: u32,
    /// The distance marks across the guides (red, yellow, green).
    pub marks: bool,
    /// Left and right swapped (most reverse cameras mirror already; a plain USB camera does not), and upside down.
    pub mirror: bool,
    pub flip: bool,
    /// Seconds the picture stays after reverse ends (0: it goes at once).
    pub keep_s: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { device: String::new(), guides: true, guide_width: 70, guide_reach: 55, marks: true, mirror: false, flip: false, keep_s: 3 }
    }
}

pub const WIDTH: (u32, u32) = (30, 100);
pub const REACH: (u32, u32) = (20, 85);
pub const KEEP_MAX_S: u32 = 15;

/// A change from the Devices page's camera panel.
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    Device(String),
    Guides(bool),
    WidthStep(i32),
    ReachStep(i32),
    Marks(bool),
    Mirror(bool),
    Flip(bool),
    /// Steps through 0..=KEEP_MAX_S, wrapping.
    KeepStep(i32),
}

fn step(v: u32, by: i32, (lo, hi): (u32, u32)) -> u32 {
    (v as i64 + by as i64).clamp(lo as i64, hi as i64) as u32
}

impl Settings {
    pub fn apply(&mut self, c: Change) {
        match c {
            Change::Device(d) => self.device = d,
            Change::Guides(on) => self.guides = on,
            Change::WidthStep(by) => self.guide_width = step(self.guide_width, by, WIDTH),
            Change::ReachStep(by) => self.guide_reach = step(self.guide_reach, by, REACH),
            Change::Marks(on) => self.marks = on,
            Change::Mirror(on) => self.mirror = on,
            Change::Flip(on) => self.flip = on,
            Change::KeepStep(by) => self.keep_s = (self.keep_s as i64 + by as i64).rem_euclid(KEEP_MAX_S as i64 + 1) as u32,
        }
    }

    pub fn added(&self) -> bool {
        !self.device.is_empty()
    }

    /// As read from the settings file (the maintainer can edit it): every value in its range, and a device that could not
    /// reach the pipeline is none. True if anything changed.
    pub fn sanitize(&mut self) -> bool {
        let before = self.clone();
        self.guide_width = self.guide_width.clamp(WIDTH.0, WIDTH.1);
        self.guide_reach = self.guide_reach.clamp(REACH.0, REACH.1);
        self.keep_s = self.keep_s.min(KEEP_MAX_S);
        if !self.device.is_empty() && !valid_device(&self.device) {
            self.device.clear();
        }
        *self != before
    }
}

/// Why the camera is on screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// Reverse is selected, or was less than `keep_s` ago: it pre-empts every screen.
    Reverse,
    /// The Camera tile (or the Devices page's preview): until Back.
    Manual,
}

/// When the camera is on screen. Reverse on shows it at once; reverse off keeps it `keep` longer (a car rolling back
/// and forth while parking does not flicker between screens). The manual camera stays until it is closed.
#[derive(Clone, Copy, Debug, Default)]
pub struct Shown {
    reverse: bool,
    /// Reverse ended at this time and the picture is kept until `keep` after it.
    ended: Option<Instant>,
    manual: bool,
    /// M2 (security review 0.12.0): the driver put this reverse's picture away (Back or a tap): it stays away until
    /// reverse goes off and on again.
    dismissed: bool,
}

impl Shown {
    /// The reverse input as read now (`None`: no reading, as off: a lost sensor link must not hold the camera up).
    pub fn reverse(&mut self, on: Option<bool>, now: Instant) {
        let on = on == Some(true);
        if self.reverse && !on {
            self.ended = Some(now);
        }
        if on {
            if !self.reverse {
                self.dismissed = false; // a new reverse
            }
            self.ended = None;
        }
        self.reverse = on;
    }

    /// M2: Back or a tap on the picture: this reverse's picture goes, and the manual camera with it.
    pub fn dismiss(&mut self) {
        (self.dismissed, self.ended, self.manual) = (true, None, false);
    }

    pub fn manual(&mut self, on: bool) {
        self.manual = on;
    }

    /// Why it is on screen now, if it is.
    pub fn why(&self, now: Instant, keep: Duration) -> Option<Why> {
        if !self.dismissed && (self.reverse || self.ended.is_some_and(|t| now.saturating_duration_since(t) < keep)) {
            Some(Why::Reverse)
        } else if self.manual {
            Some(Why::Manual)
        } else {
            None
        }
    }
}

/// One guide mark: a rectangle in fractions of the screen (x, y from the top left), and its colour by distance:
/// 0 red (nearest), 1 yellow, 2 green.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mark {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub level: u8,
}

/// Dots along each side line, bottom to top.
const DOTS: usize = 16;
/// The distance marks, as a fraction of the way from the bottom of the guides to their far end, and their colour:
/// about 0.5 m, 1 m and 2 m on a camera on the boot lid at the usual angle (they are static: the maintainer sets the width
/// and the reach to match a tape measure behind the car).
const MARKS: [(f32, u8); 3] = [(0.18, 0), (0.45, 1), (1.0, 2)];
/// The far end's width, as a fraction of the near end's (the perspective).
const FAR: f32 = 0.5;

/// The guide lines for `s`: two dotted side lines narrowing up the screen, and the distance marks across them. Empty
/// when the guides are off. Everything is in screen fractions, so it fits any display size.
pub fn guides(s: &Settings) -> Vec<Mark> {
    if !s.guides {
        return Vec::new();
    }
    let (near_w, reach) = (s.guide_width.clamp(WIDTH.0, WIDTH.1) as f32 / 100.0, s.guide_reach.clamp(REACH.0, REACH.1) as f32 / 100.0);
    let (bottom, top) = (0.98_f32, 0.98 - reach);
    // The half width and the y at a fraction `t` of the way up.
    let at = |t: f32| (near_w / 2.0 * (1.0 - t * (1.0 - FAR)), bottom + (top - bottom) * t);
    let level = |t: f32| MARKS.iter().find(|m| t <= m.0 + 1e-3).map_or(2, |m| m.1);
    let (dot_w, dot_h) = (0.010_f32, 0.016_f32);
    let mut out = Vec::with_capacity(2 * DOTS + 2 * MARKS.len());
    // Kept on screen whole: the widest guides put the bottom dots at the screen's edges.
    let mut push = |x: f32, y: f32, w: f32, h: f32, level: u8| out.push(Mark { x: x.clamp(0.0, 1.0 - w), y: y.clamp(0.0, 1.0 - h), w, h, level });
    for i in 0..DOTS {
        let t = i as f32 / (DOTS - 1) as f32;
        let (hw, y) = at(t);
        for x in [0.5 - hw, 0.5 + hw] {
            push(x - dot_w / 2.0, y - dot_h / 2.0, dot_w, dot_h, level(t));
        }
    }
    if s.marks {
        for (t, l) in MARKS {
            let (hw, y) = at(t);
            let tick = hw * 0.35;
            push(0.5 - hw, y - 0.004, tick, 0.008, l);
            push(0.5 + hw - tick, y - 0.004, tick, 0.008, l);
        }
    }
    out
}

/// A V4L2 node that can capture, as Devices lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub path: String,
    pub name: String,
}

/// The Pi's memory-to-memory and ISP nodes: /dev/video* that never capture a camera.
const NOT_CAMERAS: [&str; 6] = ["bcm2835-codec", "bcm2835-isp", "rpi-hevc-dec", "rpivid", "pispbe", "unicam-embedded"];

/// Whether the node with this sysfs `name` and `index` captures pictures: index 0 (a UVC camera's second node, index 1,
/// is its metadata) and not one of the Pi's codec or ISP nodes. A USB composite-video stick (usbtv, em28xx, stk1160)
/// is index 0 too.
pub fn can_capture(name: &str, index: u32) -> bool {
    index == 0 && !NOT_CAMERAS.iter().any(|n| name.starts_with(n))
}

/// The capture devices under `sys` (`/sys` on the unit): each `class/video4linux/videoN` whose `name` and `index` say
/// it captures. Reads two small files each, bounded; opens no device.
pub fn capture_devices(sys: &Path) -> Vec<Device> {
    let Ok(dir) = std::fs::read_dir(sys.join("class/video4linux")) else { return Vec::new() };
    let read = |p: &Path| -> Option<String> {
        use std::io::Read;
        let mut s = String::new();
        std::fs::File::open(p).ok()?.take(128).read_to_string(&mut s).ok()?;
        Some(s.trim().chars().filter(|c| !c.is_control()).collect())
    };
    let mut out: Vec<(u32, Device)> = dir
        .flatten()
        .filter_map(|e| {
            let node = e.file_name().to_str()?.to_string();
            let n: u32 = node.strip_prefix("video")?.parse().ok()?;
            let name = read(&e.path().join("name")).unwrap_or_default();
            let index = read(&e.path().join("index")).and_then(|i| i.parse().ok()).unwrap_or(0);
            can_capture(&name, index).then(|| (n, Device { path: format!("/dev/{node}"), name: if name.is_empty() { node } else { name } }))
        })
        .collect();
    out.sort_by_key(|d| d.0);
    out.into_iter().map(|d| d.1).collect()
}

/// A device setting that may go into the pipeline: the test pattern, or exactly `/dev/video` and up to three digits
/// (the setting is a file the maintainer can edit: nothing else reaches GStreamer's parser).
pub fn valid_device(d: &str) -> bool {
    d == TEST || d.strip_prefix("/dev/video").is_some_and(|n| (1..=3).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_digit()))
}

/// The appsink's name in [`pipeline`].
pub const SINK: &str = "cam";

/// The GStreamer description for `s`: the device's raw frames (or the test pattern), mirrored or flipped, into I420 for
/// the display's software-frame path, the newest frame only.
pub fn pipeline(s: &Settings) -> Result<String, String> {
    pipeline_for(s, false)
}

/// `pipeline`, or with `mjpeg` a UVC camera's MJPEG through the Pi's hardware JPEG decoder (`v4l2jpegdec`). M5
/// (security review 0.12.0): explicit elements only, no `decodebin`, so whatever a USB device claims to send never
/// picks a software decoder inside OneAuto (FFmpeg's H.264, say): raw, or MJPEG decoded in the codec block.
pub fn pipeline_for(s: &Settings, mjpeg: bool) -> Result<String, String> {
    if !valid_device(&s.device) {
        return Err(if s.device.is_empty() { "no camera added".into() } else { format!("{:?} is not a camera device", s.device) });
    }
    let src = if s.device == TEST {
        // The simulator: a moving pattern at a camera's size and rate.
        "videotestsrc is-live=true pattern=ball ! video/x-raw,width=640,height=480,framerate=30/1".to_string()
    } else {
        format!("v4l2src device={} ! {}", s.device, if mjpeg { "image/jpeg ! v4l2jpegdec" } else { "video/x-raw" })
    };
    let dir = match (s.mirror, s.flip) {
        (false, false) => "identity",
        (true, false) => "horiz",
        (false, true) => "vert",
        (true, true) => "180",
    };
    Ok(format!("{src} ! videoconvert ! videoflip video-direction={dir} ! video/x-raw,format=I420 ! appsink name={SINK} max-buffers=2 drop=true sync=false"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reverse_shows_at_once_and_keeps_after() {
        let (t0, keep) = (Instant::now(), Duration::from_secs(3));
        let mut s = Shown::default();
        assert_eq!(s.why(t0, keep), None);
        s.reverse(Some(true), t0);
        assert_eq!(s.why(t0, keep), Some(Why::Reverse));
        s.reverse(Some(false), t0 + Duration::from_secs(10));
        assert_eq!(s.why(t0 + Duration::from_secs(12), keep), Some(Why::Reverse), "kept 3 s after reverse ends");
        assert_eq!(s.why(t0 + Duration::from_secs(13), keep), None);
        // Back into reverse within the keep: still shown, and the keep starts again from the next end.
        s.reverse(Some(true), t0 + Duration::from_secs(11));
        s.reverse(None, t0 + Duration::from_secs(20));
        assert_eq!(s.why(t0 + Duration::from_secs(22), keep), Some(Why::Reverse), "a lost reading counts as off, with the keep");
        assert_eq!(s.why(t0 + Duration::from_secs(23), keep), None);
    }

    /// M2 (security review 0.12.0): the driver can always put a reverse's picture away; it stays away until reverse
    /// goes off and on again.
    #[test]
    fn reverse_can_be_dismissed_until_the_next_reverse() {
        let (t0, keep) = (Instant::now(), Duration::from_secs(3));
        let mut s = Shown::default();
        s.reverse(Some(true), t0);
        s.dismiss();
        assert_eq!(s.why(t0, keep), None, "away at once");
        s.reverse(Some(true), t0 + Duration::from_secs(5));
        assert_eq!(s.why(t0 + Duration::from_secs(5), keep), None, "still the same reverse: stays away");
        s.reverse(Some(false), t0 + Duration::from_secs(6));
        assert_eq!(s.why(t0 + Duration::from_secs(7), keep), None, "no keep after a dismissed reverse");
        s.reverse(Some(true), t0 + Duration::from_secs(8));
        assert_eq!(s.why(t0 + Duration::from_secs(8), keep), Some(Why::Reverse), "a new reverse shows again");
    }

    #[test]
    fn manual_stays_until_closed_and_reverse_wins() {
        let (t0, keep) = (Instant::now(), Duration::ZERO);
        let mut s = Shown::default();
        s.manual(true);
        assert_eq!(s.why(t0, keep), Some(Why::Manual));
        s.reverse(Some(true), t0);
        assert_eq!(s.why(t0, keep), Some(Why::Reverse));
        s.reverse(Some(false), t0);
        assert_eq!(s.why(t0, keep), Some(Why::Manual), "reverse ended: the manual camera is still open");
        s.manual(false);
        assert_eq!(s.why(t0, keep), None);
    }

    #[test]
    fn settings_steps_are_bounded() {
        let mut s = Settings::default();
        for _ in 0..50 {
            s.apply(Change::WidthStep(5));
            s.apply(Change::ReachStep(-5));
        }
        assert_eq!((s.guide_width, s.guide_reach), (WIDTH.1, REACH.0));
        s.keep_s = KEEP_MAX_S;
        s.apply(Change::KeepStep(1));
        assert_eq!(s.keep_s, 0, "the keep wraps to 0");
        s.apply(Change::KeepStep(-1));
        assert_eq!(s.keep_s, KEEP_MAX_S);
    }

    #[test]
    fn a_file_value_out_of_range_is_held_in_it() {
        let mut s = Settings { device: "/dev/sda".into(), guide_width: 900, guide_reach: 0, keep_s: 99, ..Default::default() };
        assert!(s.sanitize());
        assert_eq!((s.device.as_str(), s.guide_width, s.guide_reach, s.keep_s), ("", WIDTH.1, REACH.0, KEEP_MAX_S));
        assert!(!s.sanitize(), "already in range");
    }

    #[test]
    fn guides_fit_the_screen_and_narrow_upwards() {
        let mut s = Settings::default();
        for (w, r) in [(WIDTH.0, REACH.0), (70, 55), (WIDTH.1, REACH.1), (500, 500)] {
            (s.guide_width, s.guide_reach) = (w, r);
            let g = guides(&s);
            assert_eq!(g.len(), 2 * DOTS + 6);
            assert!(g.iter().all(|m| m.x >= 0.0 && m.y >= 0.0 && m.x + m.w <= 1.0 && m.y + m.h <= 1.0), "{w} {r}: {g:?}");
        }
        s = Settings::default();
        let g = guides(&s);
        let (first, last) = (g[0], g[2 * DOTS - 2]);
        assert!(last.y < first.y && last.x > first.x, "the far end is higher and narrower");
        assert_eq!((first.level, last.level), (0, 2), "red near, green far");
        s.marks = false;
        assert_eq!(guides(&s).len(), 2 * DOTS);
        s.guides = false;
        assert!(guides(&s).is_empty());
    }

    #[test]
    fn only_capture_nodes_are_listed() {
        let dir = std::env::temp_dir().join(format!("oneauto-camera-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for (node, name, index) in [("video0", "USB2.0 PC CAMERA: USB2.0 PC CAM", "0"), ("video1", "USB2.0 PC CAMERA: USB2.0 PC CAM", "1"), ("video10", "bcm2835-codec-decode", "0"), ("video19", "rpi-hevc-dec", "0"), ("video2", "usbtv", "0")] {
            let d = dir.join("class/video4linux").join(node);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("name"), format!("{name}\n")).unwrap();
            std::fs::write(d.join("index"), format!("{index}\n")).unwrap();
        }
        let found = capture_devices(&dir);
        assert_eq!(found, vec![Device { path: "/dev/video0".into(), name: "USB2.0 PC CAMERA: USB2.0 PC CAM".into() }, Device { path: "/dev/video2".into(), name: "usbtv".into() }]);
        assert!(capture_devices(&dir.join("none")).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_a_video_node_or_the_test_pattern_reaches_the_pipeline() {
        let mut s = Settings { device: "/dev/video0".into(), ..Default::default() };
        assert!(pipeline(&s).unwrap().starts_with("v4l2src device=/dev/video0 ! video/x-raw ! videoconvert"));
        assert!(pipeline_for(&s, true).unwrap().starts_with("v4l2src device=/dev/video0 ! image/jpeg ! v4l2jpegdec ! videoconvert"));
        assert!(!pipeline_for(&s, true).unwrap().contains("decodebin") && !pipeline(&s).unwrap().contains("decodebin"), "M5: no auto-plugging");
        s.mirror = true;
        assert!(pipeline(&s).unwrap().contains("video-direction=horiz"));
        s.flip = true;
        assert!(pipeline(&s).unwrap().contains("video-direction=180"));
        for bad in ["", "/dev/video", "/dev/video1 ! filesink location=/x", "/dev/video0000", "/dev/sda", "test2"] {
            s.device = bad.into();
            assert!(pipeline(&s).is_err(), "{bad:?}");
        }
        s.device = TEST.into();
        assert!(pipeline(&s).unwrap().starts_with("videotestsrc"));
    }

    #[test]
    fn random_device_settings_never_panic_or_pass() {
        let mut x = 0x2545_f491_4f6c_dd1d_u64;
        for _ in 0..2000 {
            let len = (x % 24) as usize;
            let s: String = (0..len)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    (x % 128) as u8 as char
                })
                .collect();
            let ok = valid_device(&s);
            assert!(!ok || s == TEST || (s.starts_with("/dev/video") && !s.contains(' ')), "{s:?}");
        }
    }
}
