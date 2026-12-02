// SPDX-License-Identifier: GPL-3.0-or-later
//! Channel handlers for the video, sensor, input, audio, microphone, navigation status, media
//! status and Bluetooth services, and the control messages the head unit sends unasked.

mod audio;
mod bluetooth;
mod control;
mod input;
mod media_status;
mod mic;
mod nav;
mod sensor;
mod video;

use std::collections::HashMap;

use aa_session::session::{ChannelHandler, Event};

pub use aa_session::session::{ArtBytes, CurrentPosition, MAX_ART, Lane, MediaUpdate, NavUpdate, NextTurn, Playback, RouteState, Track, TurnDistance};
pub use audio::AudioChannel;
pub use bluetooth::BluetoothChannel;
pub use control::audio_focus_loss_message;
pub use input::{InputChannel, KEYCODE_ROTARY, PointerAction, key_message, rotary_message, touch_message};
pub use media_status::MediaStatusChannel;
pub use mic::{MicChannel, mic_message};
pub use nav::NavChannel;
pub use sensor::{SensorChannel, SensorLive, sensor_batch};
pub use video::{VideoChannel, focus_native_message, focus_projected_message};

pub const CH_SENSOR: u8 = 1;
pub const CH_VIDEO: u8 = 3;
pub const CH_MEDIA_AUDIO: u8 = 4;
pub const CH_SPEECH_AUDIO: u8 = 5;
pub const CH_SYSTEM_AUDIO: u8 = 6;
pub const CH_INPUT: u8 = 8;
pub const CH_MIC: u8 = 9;
pub const CH_BLUETOOTH: u8 = 10;
pub const CH_NAV: u8 = 12;
pub const CH_MEDIA_STATUS: u8 = 13;

#[derive(Debug, Clone)]
pub struct HeadUnitConfig {
    pub display_width: u32,
    pub display_height: u32,
    pub fps: u32,
    pub dpi: u32,
    pub night: bool,
    pub bench_mode: bool,
    /// Phone's negotiated major protocol version. Below 6, video is acked; below 5, audio too.
    pub phone_major: u16,
    /// What the sensor channel reports now; `SensorChannel::new` seeds it from `night` and `bench_mode`.
    pub live: SensorLive,
    /// The phone's requests for native video focus are answered native (R40); false answers every
    /// request projected, as M1 did (`ONEAUTO_NATIVE_FOCUS=0`).
    pub native_focus: bool,
    /// The video tier to ask for (R39), one of `TIERS`, even one larger than the display; `None` (or
    /// any other size) is `video_tier`'s.
    pub tier: Option<(u32, u32)>,
    /// b2-split: offer `display_width` x `display_height` as they are, margins on both axes, so the phone draws a
    /// region of the screen pixel for pixel; off (the default): one margin keeps the aspect and fills the tier (M1 5.7).
    pub exact: bool,
    /// The Bluetooth adapter's address; channel 10 is offered only when it is known (R124).
    pub bt_address: Option<String>,
    /// Whether BlueZ holds a bond for this phone address: the pairing request's `already_paired`.
    pub bt_bonded: fn(&str) -> bool,
}

impl Default for HeadUnitConfig {
    fn default() -> Self {
        Self {
            display_width: 1920,
            display_height: 1080,
            fps: 60,
            dpi: 160,
            night: false,
            bench_mode: false,
            phone_major: 6,
            live: SensorLive::default(),
            native_focus: true,
            tier: None,
            exact: false,
            bt_address: None,
            bt_bonded: |_| false,
        }
    }
}

impl HeadUnitConfig {
    /// The session's projection: the single source of the video config offered, the touchscreen,
    /// the crop and the touch mapping (R31).
    pub fn projection(&self) -> Projection {
        let (w, h) = (self.display_width, self.display_height);
        let tier = self.tier.filter(|t| TIERS.contains(t)).unwrap_or_else(|| video_tier(w, h));
        if self.exact && w <= tier.0 && h <= tier.1 {
            let (mw, mh) = (tier.0 - w, tier.1 - h);
            return Projection { tier, margins: (mw, mh), content: Area { x: mw / 2, y: mh / 2, w, h } };
        }
        projection_in(tier, w, h)
    }
}

/// The video tiers Android Auto offers here; never above 1080p.
const TIERS: [(u32, u32); 3] = [(800, 480), (1280, 720), (1920, 1080)];

/// Smallest tier covering the display (no upscaling), capped at 1920x1080.
pub fn video_tier(display_width: u32, display_height: u32) -> (u32, u32) {
    TIERS.into_iter().find(|&(w, h)| w >= display_width && h >= display_height).unwrap_or(TIERS[2])
}

/// A rectangle in tier pixels; not `display::geometry::Rect`, which is on screen.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Area {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// How the phone's video maps onto the display (M1 notes 5.7, M2 notes 5.4).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Projection {
    pub tier: (u32, u32),
    /// Total unused tier pixels along each axis; one of the two is 0.
    pub margins: (u32, u32),
    /// Where the phone draws its UI in the tier frame: the touchscreen's size and origin.
    pub content: Area,
}

pub fn projection(display_width: u32, display_height: u32) -> Projection {
    projection_in(video_tier(display_width, display_height), display_width, display_height)
}

/// `projection` with a given `tier`: the margins keep the display's aspect ratio in the tier frame.
fn projection_in(tier: (u32, u32), display_width: u32, display_height: u32) -> Projection {
    let (dw, dh, tw, th) = (u64::from(display_width), u64::from(display_height), u64::from(tier.0), u64::from(tier.1));
    // Nearest even integer of n/d: 2 * round(n / 2d).
    let even = |n: u64, d: u64| 2 * ((n + d) / (2 * d));
    let (mw, mh) = if dw * th > tw * dh {
        (0, th.saturating_sub(even(tw * dh, dw)) as u32)
    } else {
        (tw.saturating_sub(even(th * dw, dh)) as u32, 0)
    };
    Projection { tier, margins: (mw, mh), content: Area { x: mw / 2, y: mh / 2, w: tier.0 - mw, h: tier.1 - mh } }
}

pub fn handlers(cfg: &HeadUnitConfig) -> Vec<Box<dyn ChannelHandler>> {
    let mut hs: Vec<Box<dyn ChannelHandler>> = vec![
        Box::new(SensorChannel::new(cfg)),
        Box::new(VideoChannel::new(cfg)),
        Box::new(InputChannel::new(cfg)),
        Box::new(AudioChannel::new(CH_MEDIA_AUDIO, cfg)),
        Box::new(AudioChannel::new(CH_SPEECH_AUDIO, cfg)),
        Box::new(AudioChannel::new(CH_SYSTEM_AUDIO, cfg)),
        Box::new(MicChannel::new(cfg)),
        Box::new(NavChannel::default()),
        Box::new(MediaStatusChannel::default()),
    ];
    if cfg.bt_address.is_some() {
        hs.push(Box::new(BluetoothChannel::new(cfg)));
    }
    hs
}

/// A string from the phone cut to 256 bytes at a char boundary, keeping no more memory than that:
/// prost reuses a repeated field's buffer, so even a short string may hold a big one's (m3-protocol 4.4).
pub(crate) fn capped(mut s: String) -> String {
    s.truncate(s.floor_char_boundary(256));
    s.shrink_to_fit();
    s
}

/// Log lines counted per (kind, message id): the 1st, 2nd, 4th, 8th ... of each are logged, with the
/// count, so a flood can't flood the log nor hide the first of another id (m3-protocol 7, 9.4 to 9.7).
#[derive(Default)]
pub(crate) struct Thin(HashMap<(&'static str, u16), u32>);

impl Thin {
    /// Past 64 keys, new ones share a single count, so a phone cycling ids can't grow the map.
    pub(crate) fn line(&mut self, kind: &'static str, id: u16, text: impl FnOnce() -> String) -> Vec<Event> {
        let key = if self.0.len() < 64 || self.0.contains_key(&(kind, id)) { (kind, id) } else { ("other", 0) };
        let n = self.0.entry(key).or_default();
        *n = n.saturating_add(1);
        if n.is_power_of_two() { vec![Event::Info(format!("{} (#{n})", text()))] } else { vec![] }
    }
}

pub(crate) fn info_out(text: String) -> (Vec<aa_session::message::Message>, Vec<Event>) {
    (vec![], vec![Event::Info(text)])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projection_examples() {
        let p = |tier, margins, (x, y, w, h)| Projection { tier, margins, content: Area { x, y, w, h } };
        assert_eq!(projection(1920, 1080), p((1920, 1080), (0, 0), (0, 0, 1920, 1080)));
        assert_eq!(projection(1920, 720), p((1920, 1080), (0, 360), (0, 180, 1920, 720)));
        assert_eq!(projection(1024, 600), p((1280, 720), (52, 0), (26, 0, 1228, 720)));
    }

    /// b2-split: `exact` offers a region of the screen as it is (both margins), so the phone draws it pixel for pixel;
    /// a region past the tier, or `exact` off, keeps the aspect rule (one margin).
    #[test]
    fn exact_margins_draw_the_region_one_to_one() {
        let p = |tier, margins, (x, y, w, h)| Projection { tier, margins, content: Area { x, y, w, h } };
        let cfg = |w, h, exact| HeadUnitConfig { display_width: w, display_height: h, tier: Some((800, 480)), exact, ..Default::default() };
        assert_eq!(cfg(696, 412, true).projection(), p((800, 480), (104, 68), (52, 34, 696, 412)));
        assert_eq!(cfg(800, 400, true).projection(), p((800, 480), (0, 80), (0, 40, 800, 400)), "one axis: the aspect rule's too");
        assert_eq!(cfg(696, 412, false).projection(), p((800, 480), (0, 6), (0, 3, 800, 474)));
        assert_eq!(cfg(1686, 926, true).projection(), cfg(1686, 926, false).projection(), "past the tier: the aspect rule");
        assert_eq!(HeadUnitConfig { display_width: 1686, display_height: 926, exact: true, ..Default::default() }.projection(), p((1920, 1080), (234, 154), (117, 77, 1686, 926)));
    }

    #[test]
    fn log_counts_stay_bounded() {
        let mut log = Thin::default();
        for id in 0..1000u16 {
            log.line("ignored", id, String::new);
        }
        assert_eq!(log.0.len(), 65, "64 keys and the shared one");
        // a key already there keeps its own count
        assert_eq!(log.line("ignored", 0, String::new).len(), 1, "the 2nd of id 0");
    }

    #[test]
    fn touchscreen_is_content_sized() {
        let cfg = HeadUnitConfig { display_width: 1024, display_height: 600, ..Default::default() };
        let t = &InputChannel::new(&cfg).descriptor().input.unwrap().touchscreens;
        assert_eq!((t[0].width, t[0].height), (1228, 720));
    }
}
