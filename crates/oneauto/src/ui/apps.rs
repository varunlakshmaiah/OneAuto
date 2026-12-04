// SPDX-License-Identifier: GPL-3.0-or-later
//! The app registry (R114): each feature registers here once, with an id, a name, an icon, the button that opens its
//! page, and optionally a Home card. The Apps page, Home's cards, the rail's pinned slot and the "Pinned app" setting
//! all read this one list. An app is listed only when its feature is in this build and usable now: never a dead tile.
//! Plain data (tier 0 costs nothing): nothing here runs until the shell (tier 2) draws a page.

use aa_wireless::WirelessState;

use super::app::{ButtonId, Screen};

/// Where an app shows on Home: one of the two large cards, or the bottom row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Card {
    Nav,
    NowPlaying,
    Small,
}

/// Home's bottom row holds at most this many cards.
pub const SMALL_CARDS: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AppInfo {
    pub id: &'static str,
    pub name: &'static str,
    /// An icon in `ui/icons/icons.txt`.
    pub icon: &'static str,
    /// The button that opens its page; `ui::action` turns it into the page's `UiAction`.
    pub open: ButtonId,
    /// Its page (the rail's pinned key lights on it).
    pub page: Screen,
    pub card: Option<Card>,
    /// It may take the rail's pinned slot: the rail has keys of its own for the others.
    pub pinnable: bool,
}

const fn app(id: &'static str, name: &'static str, icon: &'static str, open: ButtonId, page: Screen, card: Option<Card>, pinnable: bool) -> AppInfo {
    AppInfo { id, name, icon, open, page, card, pinnable }
}

/// What `int` has today, in the Apps page's order. A later feature adds its line here (and its card's text in
/// `ui::home_cards`), and Home, Apps and the pinned slot take it without a redesign.
pub const APPS: [AppInfo; 12] = [
    app("auto", "Android Auto", "auto", ButtonId::Connect, Screen::Connect, Some(Card::Nav), false),
    app("music", "Music", "media", ButtonId::Music, Screen::Media, Some(Card::NowPlaying), false),
    app("phone", "Phone", "phone", ButtonId::Phone, Screen::Phone, Some(Card::Small), false),
    app("vehicle", "Vehicle", "vehicle", ButtonId::Vehicle, Screen::Vehicle, Some(Card::Small), true),
    // drive: the Drive displays (also from Vehicle's Drive key).
    app("drive", "Drive", "gauge", ButtonId::Drive, Screen::Drive, None, true),
    // f-maps: the offline map.
    app("map", "Map", "map", ButtonId::Map, Screen::Map, None, true),
    // f-install: the reverse camera's picture by hand (reverse shows it by itself); it says how to add a camera.
    app("camera", "Camera", "camera", ButtonId::Camera, Screen::Camera, None, true),
    // The dashcam: clips, free space, Save incident now.
    app("dashcam", "Dashcam", "camera", ButtonId::DashcamPage, Screen::Dashcam, None, false),
    // f-mesh: the off-grid mesh messenger.
    app("messages", "Messages", "wireless", ButtonId::Messages, Screen::Messages, None, false),
    // f-radio: the emergency and off-grid receiver.
    app("emergency", "Emergency", "tile-radio", ButtonId::OpenEmergency, Screen::Emergency, None, true),
    app("settings", "Settings", "settings", ButtonId::Settings, Screen::Settings, None, true),
    app("diagnostics", "Diagnostics", "warn", ButtonId::Diagnostics, Screen::Diagnostics, None, true),
];

/// The pinned slot's app when the setting names none that can take it.
pub const DEFAULT_PIN: &str = "vehicle";

/// Whether the `pinned` setting may name `id`.
pub fn pinnable(id: &str) -> bool {
    APPS.iter().any(|a| a.pinnable && a.id == id)
}

/// Whether `a` has something to show now. The Phone page only while a phone is connected or one can pair: with no
/// phone and no wireless side it would show nothing the Android Auto card doesn't.
pub fn usable(a: &AppInfo, phone: bool, wireless: &WirelessState) -> bool {
    match a.id {
        "phone" => phone || matches!(wireless, WirelessState::Ready | WirelessState::Pairing { .. } | WirelessState::Connecting(_) | WirelessState::Projecting),
        _ => true,
    }
}

/// The apps listed now, in order.
pub fn listed(phone: bool, wireless: &WirelessState) -> Vec<&'static AppInfo> {
    APPS.iter().filter(|a| usable(a, phone, wireless)).collect()
}

/// The rail's pinned slot: the setting's app if it can be pinned and is usable, else the default.
pub fn pinned(setting: &str, phone: bool, wireless: &WirelessState) -> &'static AppInfo {
    let ok = |a: &&AppInfo| a.pinnable && usable(a, phone, wireless);
    APPS.iter().filter(ok).find(|a| a.id == setting).or_else(|| APPS.iter().filter(ok).find(|a| a.id == DEFAULT_PIN)).unwrap_or(&APPS[3])
}

/// The bottom row of Home: the listed apps with a small card, at most `SMALL_CARDS`.
pub fn small_cards(phone: bool, wireless: &WirelessState) -> Vec<&'static AppInfo> {
    listed(phone, wireless).into_iter().filter(|a| a.card == Some(Card::Small)).take(SMALL_CARDS).collect()
}

/// The Apps page's columns: five from 1280 px wide, four below (800×480, 1024×600).
pub fn columns(width: u32) -> i32 {
    if width >= 1280 { 5 } else { 4 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_app_registers_once() {
        for (i, a) in APPS.iter().enumerate() {
            assert!(APPS[..i].iter().all(|b| b.id != a.id && b.open != a.open && b.name != a.name), "{} twice", a.id);
            assert!(!a.name.is_empty() && !a.icon.is_empty());
        }
        let ids: Vec<&str> = APPS.iter().map(|a| a.id).collect();
        assert_eq!(ids, ["auto", "music", "phone", "vehicle", "drive", "map", "camera", "dashcam", "messages", "emergency", "settings", "diagnostics"], "what int has today");
        assert_eq!(APPS.iter().filter(|a| a.card == Some(Card::Nav)).count(), 1);
        assert_eq!(APPS.iter().filter(|a| a.card == Some(Card::NowPlaying)).count(), 1);
    }

    #[test]
    fn every_icon_is_drawn() {
        let table: Vec<&str> = super::super::app::ICON_TABLE.iter().map(|(name, _)| *name).collect();
        for a in APPS {
            assert!(table.contains(&a.icon), "{} has no icon {:?}", a.id, a.icon);
        }
    }

    /// No dead tile: Phone only with a phone or a wireless side to pair with; the rest always.
    #[test]
    fn listed_only_when_usable() {
        let names = |phone, w: &WirelessState| listed(phone, w).iter().map(|a| a.id).collect::<Vec<_>>();
        let all = ["auto", "music", "phone", "vehicle", "drive", "map", "camera", "dashcam", "messages", "emergency", "settings", "diagnostics"];
        assert_eq!(names(true, &WirelessState::Off), all, "a phone on the cable");
        assert_eq!(names(false, &WirelessState::Ready), all, "one can pair");
        for w in [WirelessState::Off, WirelessState::NoAdapter, WirelessState::Unavailable, WirelessState::Failed("x".into())] {
            assert!(!names(false, &w).contains(&"phone"), "{w:?}: nothing to show");
        }
        assert_eq!(small_cards(true, &WirelessState::Off).iter().map(|a| a.id).collect::<Vec<_>>(), ["phone", "vehicle"]);
        assert_eq!(small_cards(false, &WirelessState::Off).iter().map(|a| a.id).collect::<Vec<_>>(), ["vehicle"]);
    }

    /// The pinned slot holds Vehicle by default; the setting picks another pinnable app; anything else falls back.
    #[test]
    fn pin_setting() {
        let w = WirelessState::Ready;
        assert_eq!(pinned(DEFAULT_PIN, false, &w).id, "vehicle");
        assert_eq!(pinned("settings", false, &w).id, "settings");
        assert_eq!(pinned("diagnostics", false, &w).open, ButtonId::Diagnostics);
        for not in ["phone", "auto", "music", "radio", "", "Vehicle"] {
            assert_eq!(pinned(not, true, &w).id, "vehicle", "{not:?}");
            assert!(!pinnable(not), "{not:?}");
        }
        assert!(pinnable("vehicle") && pinnable("settings") && pinnable("diagnostics"));
    }

    #[test]
    fn apps_columns_by_width() {
        assert_eq!((columns(800), columns(1024), columns(1280), columns(1920)), (4, 4, 5, 5));
    }
}
