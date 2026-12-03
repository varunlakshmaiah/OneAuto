// SPDX-License-Identifier: GPL-3.0-or-later
//! The shell's pieces that are plain Rust (w2-ui-shell): its measures, the clock's text, the phone's links, the
//! next-turn card from Android Auto's navigation status, and the tier-2 assets: the icons and the Race fonts.

use std::collections::HashMap;

use aa_channels::{MediaUpdate, NavUpdate};
use aa_wireless::WirelessState;

use super::app;
use crate::units::Units;

/// The shell's measures for a screen `h` lines high, in pixels: everything scales with the height (`u`, 1 at 480
/// lines), and the bottom bar is never below a touch target's 64 px (R40). The width does not enter: the four
/// screens it is made for are 5:3 to 16:9.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Metrics {
    pub u: f32,
    pub pad: f32,
    pub rail_w: f32,
    pub status_h: f32,
    pub bar_h: f32,
    pub gap: f32,
}

pub fn metrics(h: u32) -> Metrics {
    let u = h as f32 / 480.0;
    Metrics { u, pad: 8.0 * u, rail_w: 80.0 * u, status_h: 44.0 * u, bar_h: (56.0 * u).max(64.0), gap: 8.0 * u }
}

/// A normal page's area, between the rail, the status bar and the bottom bar, as app.slint lays it out: x, y, width,
/// height.
pub fn content_rect(w: u32, h: u32) -> (i32, i32, i32, i32) {
    page_rect(app::PageKind::Normal, w, h)
}

/// R114: a page's area by its kind: a tall page goes down to the screen's foot (no bottom bar); a map-class one also
/// takes the status bar's height, beside the rail collapsed to its icons (64 px at 480 lines).
pub fn page_rect(kind: app::PageKind, w: u32, h: u32) -> (i32, i32, i32, i32) {
    page_rect_nav(Nav::Rail, kind, w, h)
}

/// The way around a page, by core (app.slint's `nav`): the rail on the left (Main, Race), Cockpit's dock along the foot,
/// Editorial's tabs under the status bar, Mosaic's tile column on the right.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Nav {
    #[default]
    Rail,
    Dock,
    Tabs,
    Column,
}

impl Nav {
    /// The way around of the `core` setting; an unknown core is Main's.
    pub fn of(core: &str) -> Self {
        match core {
            "cockpit" => Self::Dock,
            "editorial" => Self::Tabs,
            "mosaic" => Self::Column,
            _ => Self::Rail,
        }
    }
}

/// `page_rect` with the way around of a core, as app.slint's `left`, `right`, `cy` and `foot` lay it out (`Rail` is
/// `page_rect`'s own; the others keep the page's margin on the sides the rail does not take).
pub fn page_rect_nav(nav: Nav, kind: app::PageKind, w: u32, h: u32) -> (i32, i32, i32, i32) {
    let m = metrics(h);
    let map = kind == app::PageKind::Map;
    let rail = if map { (64.0 * m.u).max(64.0) } else { m.rail_w };
    let left = if nav == Nav::Rail { m.pad * 2.0 + rail } else { m.pad };
    let right = if nav == Nav::Column { m.pad * 2.0 + m.rail_w } else { m.pad };
    let tabs = if nav == Nav::Tabs { (44.0 * m.u).max(48.0) + m.gap } else { 0.0 };
    let dock = if nav == Nav::Dock { m.rail_w * 0.8 + m.gap } else { 0.0 };
    let y = m.pad + if map { 0.0 } else { m.status_h + m.gap } + tabs;
    let bar = if kind == app::PageKind::Normal { m.gap + m.bar_h } else { 0.0 };
    let (cw, ch) = (w as f32 - left - right, h as f32 - y - m.pad - dock - bar);
    (left.ceil() as i32, y.ceil() as i32, cw.floor() as i32, ch.floor() as i32)
}

/// The local time's fields at `offset_s` seconds east of UTC (the `time_zone` setting's, `clock::offset`); `None`
/// for a time no clock source could have given (`clock::PLAUSIBLE`): the Pi has no clock of its own, and a time it
/// was never given is not shown.
pub fn wall_clock(epoch_secs: i64, offset_s: i32) -> Option<WallClock> {
    if !crate::clock::PLAUSIBLE.contains(&epoch_secs) {
        return None;
    }
    let t = epoch_secs + i64::from(offset_s);
    let (days, secs) = (t.div_euclid(86_400), t.rem_euclid(86_400));
    // The proleptic Gregorian date of a day number (H. Hinnant's civil_from_days): eras of 400 years from March 0000.
    let z = days + 719_468;
    let (era, doe) = (z.div_euclid(146_097), z.rem_euclid(146_097));
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 2 } else { mp - 10 }; // 0 is January
    let year = yoe + era * 400 + i64::from(month <= 1);
    let day = doy - (153 * mp + 2) / 5 + 1;
    let weekday = (days + 4).rem_euclid(7); // 1970-01-01 was a Thursday
    Some(WallClock { year: year as i32, month: month as u32, day: day as u32, weekday: weekday as u32, hour: (secs / 3600) as u32, minute: (secs / 60 % 60) as u32 })
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WallClock {
    pub year: i32,
    /// 0 is January.
    pub month: u32,
    pub day: u32,
    /// 0 is Sunday.
    pub weekday: u32,
    pub hour: u32,
    pub minute: u32,
}

/// The status bar's time and date, and the boot's greeting: "19:24" and "Sat 28 Nov" in 24 hours, or "7:24" and
/// "PM · Sat 28 Nov" in 12 (the units' clock and date order); "--:--" without a time.
pub fn clock_text(c: Option<WallClock>, u: Units) -> (String, String, String) {
    let Some(c) = c else { return ("--:--".into(), String::new(), "Welcome".into()) };
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let date = u.fmt_date(DAYS[c.weekday as usize % 7], c.day, MONTHS[c.month as usize % 12]);
    let greeting = match c.hour {
        5..=11 => "Good morning",
        12..=16 => "Good afternoon",
        17..=21 => "Good evening",
        _ => "Good night",
    };
    if u.h24 {
        return (format!("{:02}:{:02}", c.hour, c.minute), date, greeting.into());
    }
    (format!("{}:{:02}", u.hour12(c.hour), c.minute), format!("{} · {date}", u.meridiem(c.hour)), greeting.into())
}

/// The status bar's links, each 0 off, 1 on, 2 in use, and how the phone is connected.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Links {
    pub usb: i32,
    pub wireless: i32,
    pub bluetooth: i32,
    pub wifi: i32,
    pub link: &'static str,
}

/// From whether a session runs (`phone`), whether its link is TCP (`over_air`: the session's own, not the wireless
/// side's state, which a phone that never sends WPP's ConnectStatus leaves at Connecting) and the wireless state.
pub fn links(phone: bool, over_air: bool, state: &WirelessState) -> Links {
    let over_air = phone && over_air;
    let (bluetooth, wifi) = match state {
        WirelessState::Off | WirelessState::NoAdapter | WirelessState::Unavailable | WirelessState::Failed(_) => (0, 0),
        WirelessState::Ready => (1, 1),
        WirelessState::Pairing { .. } => (2, 1),
        WirelessState::Connecting(_) => (2, 2),
        WirelessState::Projecting => (1, 2),
    };
    let wifi = if over_air { 2 } else { wifi };
    let wireless = match state {
        _ if over_air => 2,
        WirelessState::Connecting(_) => 1,
        _ => 0,
    };
    let usb = if phone && !over_air { 2 } else { 0 };
    let link = match (phone, over_air) {
        (false, _) => "",
        (true, true) => "Wireless",
        (true, false) => "USB",
    };
    Links { usb, wireless, bluetooth, wifi, link }
}

/// The connect flow's wireless step: 0 ready, 1 pairing, 2 a code to check, 3 connecting, 4 connected.
pub fn wireless_step(state: &WirelessState) -> i32 {
    match state {
        WirelessState::Pairing { request: None, .. } => 1,
        WirelessState::Pairing { request: Some(_), .. } => 2,
        WirelessState::Connecting(_) => 3,
        WirelessState::Projecting => 4,
        _ => 0,
    }
}

/// Where the audio goes, for the status bar: the open card's name from the audio thread's diagnostics line
/// ("audio: NAME (usb) 48000 Hz ..."), else the `audio_out` setting.
pub fn audio_out_label(diag_line: &str, setting: &str) -> String {
    if let Some(name) = diag_line.strip_prefix("audio: ").and_then(|r| r.split(" (").next()).filter(|n| !n.is_empty()) {
        return name.to_string();
    }
    if let Some(id) = setting.strip_prefix("card:") {
        return id.into(); // pre2: a chosen card, by its id while nothing plays
    }
    match setting {
        "usb" => "USB audio",
        "hdmi" => "HDMI",
        "headphones" => "Headphones",
        _ => "Auto",
    }
    .into()
}

/// Home's next-turn card, from the latest navigation status.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NavView {
    pub active: bool,
    pub icon: &'static str,
    pub distance: String,
    pub road: String,
    pub eta: String,
    pub destination: String,
    /// Round 2 (F): the step after it (a small icon's name, "" with none, and its road), the lanes (a small arrow each,
    /// lit where the route goes), and what remains to the destination ("12.4 km · 25 min").
    pub then_icon: &'static str,
    pub then_road: String,
    pub lanes: Vec<(&'static str, bool)>,
    pub remaining: String,
    /// The research (G): the phone recalculates (status 3), and the road you are on.
    pub rerouting: bool,
    pub current_road: String,
    /// OneAuto's own guidance: "Stop 2 of 3" with several stops, whether Skip stop is offered, the posted limit as a number
    /// in the user's speed unit ("" none) and whether the car is over it.
    pub stop: String,
    pub can_skip: bool,
    pub limit: String,
    pub speeding: bool,
}

/// The card while Android Auto guides: a turn, a step or a distance (the older 0x8004/0x8005 or the newer
/// 0x8006/0x8007, which current phones send alone), and no stop or "inactive" since.
pub fn nav_view(n: &NavUpdate) -> NavView {
    nav_view_in(n, crate::units::cur())
}

/// `nav_view` in the units given: the phone's distances in metres are shown in them; its own text (when it sent no
/// metres) as it wrote it.
pub fn nav_view_in(n: &NavUpdate, u: Units) -> NavView {
    let route = n.next_turn.is_some() || n.turn_distance.is_some() || n.state.is_some() || n.position.is_some();
    let guiding = n.guidance != Some(false) && !matches!(n.status, Some(0 | 2)) && route;
    if !guiding {
        return NavView::default();
    }
    let distance = n
        .turn_distance
        .as_ref()
        .map(|d| u.fmt_turn(d.distance_m))
        .or_else(|| n.position.as_ref().and_then(|p| p.distance_m).map(|m| u.fmt_turn(m)))
        .or_else(|| n.position.as_ref().and_then(|p| p.display_distance.as_deref().filter(|d| !d.trim().is_empty()).map(|d| with_unit(d, p.unit))))
        .unwrap_or_default();
    let road = n.next_turn.as_ref().map(|t| t.road.clone()).filter(|r| !r.is_empty()).or_else(|| n.state.as_ref().and_then(|s| s.road.clone())).unwrap_or_default();
    let icon = match &n.next_turn {
        Some(t) => turn_icon(t.turn_type, t.side),
        None => maneuver_icon(n.state.as_ref().and_then(|s| s.maneuver)),
    };
    let state = n.state.as_ref();
    let then = state.filter(|s| s.then_maneuver.is_some() || s.then_road.is_some());
    // A lane's first arrow: the shapes of `NavLaneDirection`.
    let lane = |shape: Option<&i32>| match shape {
        Some(2) => "lane-slight-left",
        Some(3) => "lane-slight-right",
        Some(4) => "lane-turn-left",
        Some(5) => "lane-turn-right",
        Some(6) => "lane-sharp-left",
        Some(7) => "lane-sharp-right",
        Some(8) => "lane-uturn-left",
        Some(9) => "lane-uturn-right",
        _ => "lane-straight",
    };
    let remaining = n.position.as_ref().map_or(String::new(), |p| {
        let far = p.remaining_m.map(|m| u.fmt_metres(f64::from(m))).or_else(|| p.remaining_display.as_deref().filter(|d| !d.trim().is_empty()).map(|d| with_unit(d, p.remaining_unit)));
        let time = p.remaining_s.filter(|&s| s >= 0).map(|s| duration_text(i64::from(s) / 60));
        [far, time].into_iter().flatten().collect::<Vec<_>>().join(" · ")
    });
    NavView {
        active: true,
        icon,
        distance,
        road,
        eta: n.position.as_ref().and_then(|p| p.eta.clone()).unwrap_or_default(),
        destination: state.and_then(|s| s.destination.clone()).unwrap_or_default(),
        then_icon: then.map_or("", |s| small(maneuver_icon(s.then_maneuver))),
        // O-4: a step with neither a road nor a cue still shows, as its maneuver in words (the card hides an empty one).
        then_road: then.and_then(|s| s.then_road.clone()).unwrap_or_else(|| then.map_or("", |s| maneuver_words(maneuver_icon(s.then_maneuver))).into()),
        lanes: state.map_or(Vec::new(), |s| s.lanes.iter().map(|l| (lane(l.shapes.first()), l.highlighted)).collect()),
        remaining,
        rerouting: n.status == Some(3),
        current_road: n.position.as_ref().and_then(|p| p.current_road.clone()).unwrap_or_default(),
        ..NavView::default()
    }
}

/// "25 min", or "1 h 5 min" from an hour.
pub(super) fn duration_text(minutes: i64) -> String {
    match minutes {
        m @ ..60 => format!("{m} min"),
        m => format!("{} h {} min", m / 60, m % 60),
    }
}

/// A next-turn icon's small copy (ui/icons: `lane-*`, 24 px at 480 lines), for the lanes and the step after.
pub(super) fn small(icon: &str) -> &'static str {
    match icon {
        "slight-left" => "lane-slight-left",
        "slight-right" => "lane-slight-right",
        "turn-left" => "lane-turn-left",
        "turn-right" => "lane-turn-right",
        "sharp-left" => "lane-sharp-left",
        "sharp-right" => "lane-sharp-right",
        "uturn-left" => "lane-uturn-left",
        "uturn-right" => "lane-uturn-right",
        "roundabout" => "lane-roundabout",
        "flag" => "lane-flag",
        _ => "lane-straight",
    }
}

/// A next-turn icon's maneuver in words, for a step that names no road.
pub(super) fn maneuver_words(icon: &str) -> &'static str {
    match icon {
        "slight-left" => "Slight left",
        "slight-right" => "Slight right",
        "turn-left" => "Turn left",
        "turn-right" => "Turn right",
        "sharp-left" => "Sharp left",
        "sharp-right" => "Sharp right",
        "uturn-left" | "uturn-right" => "U-turn",
        "roundabout" => "Roundabout",
        "flag" => "Destination",
        _ => "Straight on",
    }
}

/// The phone's distance text, with its unit (m3-protocol 3.3) when it sent a bare number ("1.2" and kilometres).
fn with_unit(text: &str, unit: Option<i32>) -> String {
    let unit = match unit {
        Some(1) => "m",
        Some(2 | 3) => "km",
        Some(4 | 5) => "mi",
        Some(6) => "ft",
        Some(7) => "yd",
        _ => "",
    };
    let bare = text.chars().all(|c| c.is_ascii_digit() || matches!(c, '.' | ',' | ' '));
    if bare && !unit.is_empty() { format!("{} {unit}", text.trim()) } else { text.to_string() }
}

/// "250 m" to the nearest 10 m under a kilometre, then "1.4 km" (in the units now shown).
pub fn distance_text(m: i32) -> String {
    crate::units::cur().fmt_turn(m)
}

/// The icon for a next-turn type and side (m3-protocol 3.3): side 1 is left, anything else right.
pub fn turn_icon(turn_type: Option<i32>, side: Option<i32>) -> &'static str {
    let left = side == Some(1);
    let pick = |l: &'static str, r: &'static str| if left { l } else { r };
    match turn_type {
        Some(3 | 7 | 8 | 9 | 10) => pick("slight-left", "slight-right"),
        Some(4) => pick("turn-left", "turn-right"),
        Some(5) => pick("sharp-left", "sharp-right"),
        Some(6) => pick("uturn-left", "uturn-right"),
        Some(11..=13) => "roundabout",
        Some(19) => "flag",
        _ => "straight",
    }
}

/// The icon for a route step's maneuver type (m3-protocol 3.3), when no next turn came.
pub fn maneuver_icon(maneuver: Option<i32>) -> &'static str {
    match maneuver {
        Some(3 | 5 | 13 | 21 | 25 | 27) => "slight-left",
        Some(4 | 6 | 14 | 22 | 26 | 28) => "slight-right",
        Some(7 | 15 | 23) => "turn-left",
        Some(8 | 16 | 24) => "turn-right",
        Some(9 | 17) => "sharp-left",
        Some(10 | 18) => "sharp-right",
        Some(11 | 19) => "uturn-left",
        Some(12 | 20) => "uturn-right",
        Some(30..=35) => "roundabout",
        Some(39..=42) => "flag",
        _ => "straight",
    }
}

/// Home's Now Playing card from Android Auto: the app and track while the phone plays.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AaMedia {
    pub playing: bool,
    /// Paused (state 3): still the phone's music to drive.
    pub paused: bool,
    /// Round 2 (E): seconds into the track (the status's) and its length (the metadata's).
    pub position_s: Option<u32>,
    pub duration_s: Option<u32>,
    pub app: String,
    pub title: String,
    pub artist: String,
    pub album: String,
}

pub fn aa_media(m: &MediaUpdate) -> AaMedia {
    let state = m.playback.as_ref().and_then(|p| p.state);
    let track = m.track.clone().unwrap_or_default();
    AaMedia {
        playing: state == Some(2),
        paused: state == Some(3),
        position_s: m.playback.as_ref().and_then(|p| p.position_s),
        duration_s: track.duration_s,
        app: m.playback.as_ref().and_then(|p| p.source.clone()).unwrap_or_else(|| "Android Auto".into()),
        title: track.song.unwrap_or_default(),
        artist: track.artist.unwrap_or_default(),
        album: track.album.unwrap_or_default(),
    }
}

/// Unpacks build.rs's code: a 0 or 255 and a count is that many of it; any other byte is itself.
pub fn unpack(packed: &[u8], len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len);
    let mut i = 0;
    while i < packed.len() && out.len() < len {
        let v = packed[i];
        if (v == 0 || v == 255) && i + 1 < packed.len() {
            out.extend(std::iter::repeat_n(v, packed[i + 1] as usize));
            i += 2;
        } else {
            out.push(v);
            i += 1;
        }
    }
    out.resize(len, 0); // a short table entry is blank, not a panic
    out
}

/// Every icon, at the drawn scale nearest above `u` (the largest past it; Slint scales the rest), as white
/// with the mask in alpha, for `colorize`.
pub fn icon_images(u: f32) -> HashMap<&'static str, slint::Image> {
    let scale = app::ICON_SCALES.iter().position(|&s| s >= u - 0.01).unwrap_or(app::ICON_SCALES.len() - 1);
    app::ICON_TABLE
        .iter()
        .map(|(name, sizes)| {
            let (w, h, at, len) = sizes[scale];
            let alpha = unpack(app::ICON_BLOB.get(at..at + len).unwrap_or(&[]), (w * h) as usize);
            let mut px = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(w, h);
            for (p, a) in px.make_mut_slice().iter_mut().zip(alpha) {
                *p = slint::Rgba8Pixel { r: 255, g: 255, b: 255, a };
            }
            (*name, slint::Image::from_rgba8(px))
        })
        .collect()
}

/// The Race theme's fonts, unmodified (ui/fonts/race, SIL OFL 1.1): registered at tier 2, once a thread.
static RACE_FONTS: [&[u8]; 2] = [
    include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/ui/fonts/race/BarlowCondensed-Bold.ttf")),
    include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/ui/fonts/race/ShareTechMono-Regular.ttf")),
];

/// Noto Sans per Indian script (ui/fonts/indic, SIL OFL 1.1; Regular, hinted, unmodified; 880 KB together): the script
/// tag for fontique's fallback map and the font. Slint's software renderer shapes with parley (harfrust), so conjuncts
/// and vowel signs come out right; what it lacks on a device with no system fonts is a face per script, so each is
/// registered and made the fallback of its script: a place, track or Wi-Fi name in Devanagari, Kannada, Tamil, Telugu
/// or Bengali is drawn in that face while Latin stays in the theme's font.
pub const INDIC_FONTS: [(&[u8; 4], &[u8]); 5] = [
    (b"Deva", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/ui/fonts/indic/NotoSansDevanagari.ttf"))),
    (b"Knda", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/ui/fonts/indic/NotoSansKannada.ttf"))),
    (b"Taml", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/ui/fonts/indic/NotoSansTamil.ttf"))),
    (b"Telu", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/ui/fonts/indic/NotoSansTelugu.ttf"))),
    (b"Beng", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/ui/fonts/indic/NotoSansBengali.ttf"))),
];

std::thread_local! {
    static FONTS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Registers the Race fonts with this thread's Slint: true if they were not yet.
pub fn register_fonts() -> bool {
    if FONTS.replace(true) {
        return false;
    }
    use slint::fontique_012::fontique::Blob;
    let mut collection = slint::fontique_012::shared_collection();
    for data in RACE_FONTS {
        collection.register_fonts(Blob::new(std::sync::Arc::new(data)), None);
    }
    use slint::fontique_012::fontique::{FallbackKey, Script};
    for (script, data) in INDIC_FONTS {
        let families = collection.register_fonts(Blob::new(std::sync::Arc::new(data)), None);
        collection.set_fallbacks(FallbackKey::new(Script::from_bytes(*script), None), families.into_iter().map(|f| f.0));
    }
    true
}

/// Whether this thread has the Race fonts yet.
pub fn fonts_registered() -> bool {
    FONTS.get()
}

#[cfg(test)]
mod tests {
    use super::*;
    use aa_channels::{CurrentPosition, Lane, NextTurn, Playback, RouteState, Track, TurnDistance};

    #[test]
    fn clock_text_in_12_and_24_hours() {
        let c = WallClock { year: 2026, month: 10, day: 28, weekday: 6, hour: 19, minute: 4 };
        let (h24, h12) = (Units { h24: true, ..Default::default() }, Units::default());
        assert_eq!(clock_text(Some(c), h24), ("19:04".into(), "Sat 28 Nov".into(), "Good evening".into()));
        assert_eq!(clock_text(Some(c), h12), ("7:04".into(), "PM · Sat 28 Nov".into(), "Good evening".into()));
        let midnight = WallClock { hour: 0, minute: 30, ..c };
        assert_eq!(clock_text(Some(midnight), h12).0, "12:30");
        assert_eq!(clock_text(Some(midnight), h12).1, "AM · Sat 28 Nov");
        assert_eq!(clock_text(Some(WallClock { hour: 12, minute: 0, ..c }), h12).1, "PM · Sat 28 Nov", "noon is PM");
        let us = Units { date: crate::units::DateOrder::Mdy, ..h12 };
        assert_eq!(clock_text(Some(c), us).1, "PM · Sat Nov 28", "month first");
        assert_eq!(clock_text(None, h24).0, "--:--", "no time: no wrong time");
        assert_eq!(wall_clock(0, 0), None, "1970 is a clock that was never set");
        // 2026-11-28 19:24 UTC, a Saturday: in UTC, in India (+5:30, past midnight) and in New York (-5).
        let at = |off| wall_clock(1_795_893_840, off).map(|c| (c.year, c.month, c.day, c.weekday, c.hour, c.minute));
        assert_eq!(at(0), Some((2026, 10, 28, 6, 19, 24)));
        assert_eq!(at(19_800), Some((2026, 10, 29, 0, 0, 54)));
        assert_eq!(at(-18_000), Some((2026, 10, 28, 6, 14, 24)));
        assert_eq!(wall_clock(1_772_323_200, 0).map(|c| (c.month, c.day, c.weekday)), Some((2, 1, 0)), "2026-03-01, a Sunday");
        assert_eq!(wall_clock(1_835_395_200, 0).map(|c| (c.month, c.day)), Some((1, 29)), "2028-02-29, a leap day");
    }

    #[test]
    fn links_from_the_session_and_the_wireless_state() {
        let l = links(true, false, &WirelessState::Ready);
        assert_eq!((l.usb, l.wireless, l.bluetooth, l.wifi, l.link), (2, 0, 1, 1, "USB"));
        let l = links(true, true, &WirelessState::Projecting);
        assert_eq!((l.usb, l.wireless, l.wifi, l.link), (0, 2, 2, "Wireless"));
        let l = links(true, true, &WirelessState::Connecting("RFCOMM"));
        assert_eq!((l.usb, l.wireless, l.wifi, l.link), (0, 2, 2, "Wireless"), "no ConnectStatus: the session's link decides");
        assert_eq!(links(true, false, &WirelessState::Projecting).link, "USB", "a cable session is on the cable");
        assert_eq!(links(false, true, &WirelessState::Off), Links::default());
        assert_eq!(links(false, false, &WirelessState::Pairing { secs_left: 9, request: None }).bluetooth, 2);
        assert_eq!(wireless_step(&WirelessState::Connecting("RFCOMM")), 3);
    }

    #[test]
    fn audio_out_label_takes_the_open_card() {
        assert_eq!(audio_out_label("audio: USB Audio DAC (usb) 48000 Hz S32_LE bit-perfect", "auto"), "USB Audio DAC");
        assert_eq!(audio_out_label("", "hdmi"), "HDMI");
        assert_eq!(audio_out_label("garbage", "auto"), "Auto");
        assert_eq!(audio_out_label("", "card:PO100"), "PO100");
    }

    #[test]
    fn nav_card_from_the_status() {
        let n = NavUpdate {
            guidance: Some(true),
            status: Some(1),
            next_turn: Some(NextTurn { road: "Elm Street".into(), side: Some(1), turn_type: Some(4), ..Default::default() }),
            turn_distance: Some(TurnDistance { distance_m: 1234, time_s: 60, display_e3: None, unit: None }),
            state: Some(RouteState { destination: Some("Home".into()), ..Default::default() }),
            position: Some(CurrentPosition { eta: Some("09:42".into()), ..Default::default() }),
        };
        let v = nav_view(&n);
        assert_eq!((v.active, v.icon, v.distance.as_str(), v.road.as_str(), v.eta.as_str(), v.destination.as_str()), (true, "turn-left", "1.2 km", "Elm Street", "09:42", "Home"));
        let shown = NavUpdate { turn_distance: None, position: Some(CurrentPosition { display_distance: Some("300 m".into()), ..Default::default() }), ..n.clone() };
        assert_eq!(nav_view(&shown).distance, "300 m", "the phone's own text when it sends no metres");
        let miles = Units { dist: crate::units::Dist::Mi, ..Default::default() };
        assert_eq!(nav_view_in(&n, miles).distance, "0.8 mi", "the metres, in the units shown");
        assert!(!nav_view(&NavUpdate { guidance: Some(false), ..Default::default() }).active);
        assert!(!nav_view(&NavUpdate { status: Some(2), ..n.clone() }).active, "inactive");
        assert!(!nav_view(&NavUpdate::default()).active);
        assert_eq!((distance_text(247), distance_text(5), distance_text(-3)), ("250 m".into(), "10 m".into(), "0 m".into()));
        assert_eq!((turn_icon(Some(6), Some(2)), turn_icon(Some(12), None), turn_icon(None, None), turn_icon(Some(99), Some(1))), ("uturn-right", "roundabout", "straight", "straight"));
        assert_eq!((maneuver_icon(Some(8)), maneuver_icon(Some(25)), maneuver_icon(Some(40))), ("turn-right", "slight-left", "flag"));
    }

    /// The maintainer's Pi: the realme (Android Auto 6.2) guides with 0x8003, 0x8006 and 0x8007 only, no 0x8004/0x8005,
    /// and the card stayed at "No route". The step's maneuver, road and destination and the position's distance and
    /// ETA now fill it; a bare number takes its unit (m3-protocol 3.3).
    #[test]
    fn nav_card_from_the_newer_messages() {
        let state = RouteState { maneuver: Some(7), road: Some("MG Road".into()), destination: Some("Home".into()), ..Default::default() };
        let position = CurrentPosition { distance_m: Some(320), display_distance: Some("300".into()), unit: Some(1), eta: Some("10:42".into()), ..Default::default() };
        let n = NavUpdate { status: Some(1), state: Some(state), position: Some(position.clone()), ..Default::default() };
        let v = nav_view(&n);
        assert_eq!((v.active, v.icon, v.distance.as_str(), v.road.as_str(), v.eta.as_str(), v.destination.as_str()), (true, "turn-left", "320 m", "MG Road", "10:42", "Home"));
        let only = NavUpdate { position: Some(position), ..Default::default() };
        assert!(nav_view(&only).active && nav_view(&only).icon == "straight", "the position alone: a distance to show");
        assert!(!nav_view(&NavUpdate { status: Some(2), ..n.clone() }).active, "inactive");
        assert!(!nav_view(&NavUpdate { status: Some(1), ..Default::default() }).active, "a status alone is no route");
        let shown = |value: Option<&str>, unit, m| nav_view(&NavUpdate { position: Some(CurrentPosition { display_distance: value.map(str::to_string), unit, distance_m: m, ..Default::default() }), ..Default::default() }).distance;
        assert_eq!(shown(Some("1.2"), Some(3), None), "1.2 km");
        assert_eq!(shown(Some("0.5"), Some(5), None), "0.5 mi");
        assert_eq!(shown(Some("800"), Some(6), None), "800 ft");
        assert_eq!(shown(Some("300 m"), Some(1), None), "300 m", "already with its unit");
        assert_eq!(shown(Some("12"), Some(99), None), "12", "an unknown unit: the phone's text");
        assert_eq!(shown(None, None, Some(1234)), "1.2 km", "the metres when there is no text");
        assert_eq!((maneuver_icon(Some(30)), maneuver_icon(Some(31)), maneuver_icon(Some(36))), ("roundabout", "roundabout", "straight"));
    }

    /// Round 2 (F): the step after the next one ("then" + its icon and road), the lanes (each lane's first shape as a small
    /// arrow, lit where the route goes), and what remains to the destination (its distance and time).
    #[test]
    fn nav_card_then_lanes_and_remaining() {
        let state = RouteState {
            maneuver: Some(8),
            road: Some("MG Road".into()),
            then_maneuver: Some(7),
            then_road: Some("Brigade Road".into()),
            lanes: vec![Lane { shapes: vec![4], highlighted: false }, Lane { shapes: vec![1, 5], highlighted: true }, Lane { shapes: vec![], highlighted: false }],
            ..Default::default()
        };
        let position = CurrentPosition { distance_m: Some(300), remaining_display: Some("12.4".into()), remaining_unit: Some(3), remaining_s: Some(1500), ..Default::default() };
        let v = nav_view(&NavUpdate { state: Some(state), position: Some(position), ..Default::default() });
        assert_eq!((v.then_icon, v.then_road.as_str()), ("lane-turn-left", "Brigade Road"));
        assert_eq!(v.lanes, [("lane-turn-left", false), ("lane-straight", true), ("lane-straight", false)]);
        assert_eq!(v.remaining, "12.4 km · 25 min");
        // O-4: a step after it with a maneuver but no road nor cue still shows: its maneuver in words.
        let unnamed = |m| nav_view(&NavUpdate { state: Some(RouteState { maneuver: Some(8), then_maneuver: Some(m), ..Default::default() }), ..Default::default() });
        assert_eq!((unnamed(7).then_icon, unnamed(7).then_road.as_str()), ("lane-turn-left", "Turn left"));
        assert_eq!((unnamed(39).then_road.as_str(), unnamed(32).then_road.as_str(), unnamed(36).then_road.as_str()), ("Destination", "Roundabout", "Straight on"));
        let bare = nav_view(&NavUpdate { position: Some(CurrentPosition { distance_m: Some(300), remaining_m: Some(5000), remaining_s: Some(3 * 3600 + 120), ..Default::default() }), ..Default::default() });
        assert_eq!((bare.then_icon, bare.remaining.as_str()), ("", "5.0 km · 3 h 2 min"));
        assert!(bare.lanes.is_empty());
        // The research (G): the road you are on, and "rerouting" (status 3) while the phone recalculates.
        let on = NavUpdate { status: Some(3), position: Some(CurrentPosition { distance_m: Some(300), current_road: Some("Hosur Road".into()), ..Default::default() }), ..Default::default() };
        let v = nav_view(&on);
        assert_eq!((v.active, v.rerouting, v.current_road.as_str()), (true, true, "Hosur Road"));
        assert!(!nav_view(&NavUpdate { status: Some(1), ..on }).rerouting);
    }

    #[test]
    fn aa_media_while_the_phone_plays() {
        let m = MediaUpdate { playback: Some(Playback { state: Some(2), source: Some("Spotify".into()), ..Default::default() }), track: Some(Track { song: Some("Blue Monday".into()), ..Default::default() }) };
        let a = aa_media(&m);
        assert!(a.playing && a.app == "Spotify" && a.title == "Blue Monday");
        let paused = aa_media(&MediaUpdate { playback: Some(Playback { state: Some(3), ..Default::default() }), ..m });
        assert!(!paused.playing && paused.paused, "paused");
    }

    /// Every icon at every scale unpacks to exactly its pixels, with ink and with clear space; junk never panics.
    #[test]
    fn icons_unpack_whole() {
        for (name, sizes) in app::ICON_TABLE {
            for (w, h, at, len) in sizes {
                let alpha = unpack(&app::ICON_BLOB[*at..at + len], (w * h) as usize);
                assert_eq!(alpha.len(), (w * h) as usize, "{name}");
                assert!(alpha.iter().any(|&a| a > 200) && alpha.contains(&0), "{name} {w}x{h} is blank or solid");
            }
        }
        assert_eq!(unpack(&[0, 3, 7, 255], 6), [0, 0, 0, 7, 255, 0], "a cut-off run");
        let junk: Vec<u8> = (0..4096u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
        assert_eq!(unpack(&junk, 100).len(), 100);
        assert_eq!(icon_images(2.25).len(), app::ICON_TABLE.len());
        assert_eq!(content_rect(800, 480), (96, 60, 696, 340));
        assert_eq!(page_rect(app::PageKind::Tall, 800, 480), (96, 60, 696, 412), "no bottom bar");
        assert_eq!(page_rect(app::PageKind::Map, 800, 480), (80, 8, 712, 464), "the collapsed rail, the whole height");
    }
}
