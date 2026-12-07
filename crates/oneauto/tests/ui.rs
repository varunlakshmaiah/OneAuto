// SPDX-License-Identifier: GPL-3.0-or-later
//! The UI screens, drawn by Slint's software renderer into premultiplied ARGB8888 (no display needed).

use std::path::{Path, PathBuf};

use oneauto::display::geometry::{LayoutMode, ProjectionLayout, beside};
use oneauto::display::mode::{ModeChoice, modes_60};
use oneauto::media::browse::{Item, Kind};
use oneauto::media::player::Cmd;
use oneauto::media::queue::{QItem, Repeat};
use oneauto::media::sources::Source;
use oneauto::settings::{SettingChange, Settings, SettingsHub, load};
use aa_channels::{MediaUpdate, NavUpdate, Playback};
use aa_wireless::{Confirmation, WirelessState};
use oneauto::ui::*;

/// A UI with its shell loaded (tier 2), as the display thread has it once the first frame is up.
fn shell(w: u32, h: u32) -> Ui {
    let mut ui = Ui::new(w, h);
    ui.load_shell(false);
    ui
}

fn px(buf: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * w + x) * 4) as usize;
    buf[i..i + 4].try_into().unwrap()
}

#[test]
fn splash_is_opaque_black_at_the_corner() {
    let (w, h) = (1920, 1080);
    let mut ui = shell(w, h);
    let mut buf = vec![0u8; (w * h * 4) as usize];
    ui.set_screen(Screen::Splash);
    assert!(ui.render_into(&mut buf));
    assert_eq!(px(&buf, w, 10, 10), [0, 0, 0, 255]); // B, G, R, A
}

#[test]
fn projection_is_fully_transparent() {
    let (w, h) = (1920, 1080);
    let mut ui = shell(w, h);
    let mut buf = vec![0xAAu8; (w * h * 4) as usize];
    ui.set_screen(Screen::Projection);
    ui.render_into(&mut buf);
    assert_eq!(px(&buf, w, 960, 540)[3], 0);
    assert_eq!(px(&buf, w, 10, 10)[3], 0);
}

#[test]
fn unchanged_screen_does_not_redraw() {
    let mut ui = shell(320, 240);
    let mut buf = vec![0u8; 320 * 240 * 4];
    ui.set_screen(Screen::Home);
    assert!(ui.render_into(&mut buf));
    assert!(!ui.render_into(&mut buf));
}

/// The wordmark: "One" white, "Auto" amber (#FFB020, here B, G, R, A), its bounding box centred on the screen (within 2% each way).
#[test]
fn splash_wordmark_is_white_and_amber_and_centred() {
    let (w, h) = (1920, 1080);
    let mut ui = shell(w, h);
    let mut buf = vec![0u8; (w * h * 4) as usize];
    assert!(ui.render_into(&mut buf)); // starts on Splash
    let count = |c: [u8; 4]| (0..w * h).filter(|i| px(&buf, w, i % w, i / w) == c).count();
    assert!(count([255; 4]) > 1000, "only {} white pixels", count([255; 4]));
    assert!(count([0x20, 0xb0, 0xff, 255]) > 1000, "only {} amber pixels", count([0x20, 0xb0, 0xff, 255]));
    let lit: Vec<(u32, u32)> = (0..w * h).filter(|i| px(&buf, w, i % w, i / w) != [0, 0, 0, 255]).map(|i| (i % w, i / w)).collect();
    let centre = |v: Vec<u32>| (v.iter().min().unwrap() + v.iter().max().unwrap()) / 2;
    let (cx, cy) = (centre(lit.iter().map(|p| p.0).collect()), centre(lit.iter().map(|p| p.1).collect()));
    assert!(cx.abs_diff(w / 2) < w / 50 && cy.abs_diff(h / 2) < h / 50, "text centred at ({cx}, {cy})");
}

/// The display alternates two UI buffers, so a later render must cover the whole frame too.
#[test]
fn every_render_is_a_full_frame() {
    let (w, h) = (320, 240);
    let mut ui = shell(w, h);
    assert!(ui.render_into(&mut vec![0u8; (w * h * 4) as usize]));
    let mut buf = vec![0xAAu8; (w * h * 4) as usize];
    ui.set_screen(Screen::Home);
    assert!(ui.render_into(&mut buf));
    assert_eq!(px(&buf, w, 1, 1), [0, 0, 0, 255], "the corner, outside the rail");
}

/// Slint's platform is per thread: a second `Ui` on the same thread reuses it.
#[test]
fn two_uis_on_one_thread() {
    let (mut a, mut b) = (shell(64, 48), shell(32, 24));
    b.set_screen(Screen::Projection);
    let (mut buf_a, mut buf_b) = (vec![0u8; 64 * 48 * 4], vec![0xAAu8; 32 * 24 * 4]);
    assert!(a.render_into(&mut buf_a) && b.render_into(&mut buf_b));
    assert_eq!((px(&buf_a, 64, 1, 1), px(&buf_b, 32, 1, 1)), ([0, 0, 0, 255], [0; 4]));
}

/// `redraw` draws an unchanged screen again, for the display's other UI buffer.
#[test]
fn redraw_draws_an_unchanged_screen_again() {
    let mut ui = shell(320, 240);
    let mut front = vec![0u8; 320 * 240 * 4];
    ui.set_screen(Screen::Home);
    assert!(ui.render_into(&mut front));
    let mut back = vec![0xAAu8; 320 * 240 * 4];
    assert!(!ui.render_into(&mut back));
    ui.redraw();
    assert!(ui.render_into(&mut back));
    assert!(back == front, "the same frame in both buffers");
}

fn tap(ui: &mut Ui, x: i32, y: i32) -> Vec<UiAction> {
    ui.input(UiInput::Pointer { x, y, down: true });
    ui.input(UiInput::Pointer { x, y, down: false });
    // O-1: Restart and Power off ask first and act on a second press after 500 ms: a sweep of taps over Settings would
    // confirm them at random, so they never count (ui::tests::restart_and_power_off_ask_first covers them).
    ui.take_actions().into_iter().filter(|a| !matches!(a, UiAction::Power(_))).collect()
}

/// R40: a tap on each row down the middle of the Home screen; each button's action, once per row it covers.
fn column(ui: &mut Ui, w: u32, h: u32) -> Vec<UiAction> {
    column_at(ui, w as i32 / 2, h)
}

fn buttons(hits: &[UiAction]) -> Vec<UiAction> {
    let mut b = hits.to_vec();
    b.dedup();
    b
}

/// Settings' group `g` (0 Display & Home ... 6 System), its section `s` shown, by the knob from Settings' home: Back
/// up to the home first, then the focus shown on the first quick toggle, on past the five to the group's tile, into
/// it, on to the section and into it (the knob on its first row). Nothing is asked of the hub.
fn settings_at(ui: &mut Ui, g: usize, s: usize) {
    ui.set_screen(Screen::Settings);
    for _ in 0..3 {
        ui.input(UiInput::Key(UiKey::Back));
    }
    tap(ui, 2, 2); // a touch hides the focus; another page forgets where it was: the next key shows it on the first stop
    ui.set_screen(Screen::Home);
    ui.set_screen(Screen::Settings);

    for k in [vec![UiKey::Next; 6 + g], vec![UiKey::Enter], vec![UiKey::Next; s], vec![UiKey::Enter]].concat() {
        ui.input(UiInput::Key(k));
    }
    ui.take_actions();
}

/// The first point of the page area, scanned every 8 px, whose tap raises `a`.
fn find(ui: &mut Ui, w: u32, h: u32, a: &UiAction) -> Option<(i32, i32)> {
    let (cx, cy, cw, ch) = content_rect(w, h);
    (cy..cy + ch).step_by(8).flat_map(|y| (cx..cx + cw).step_by(8).map(move |x| (x, y))).find(|&(x, y)| tap(ui, x, y).contains(a))
}

/// `find` on a Settings section's controls: under its Back (a tap there would go up a level), to the screen's foot.
fn find_setting(ui: &mut Ui, w: u32, h: u32, a: &UiAction) -> Option<(i32, i32)> {
    let (cx, cy, cw, ch) = page_rect(PageKind::Tall, w, h);
    let top = cy + 72 * h as i32 / 480;
    (top..cy + ch).step_by(8).flat_map(|y| (cx..cx + cw).step_by(8).map(move |x| (x, y))).find(|&(x, y)| tap(ui, x, y).contains(a))
}

/// Taps down the column at `x`: each button's action, once per pixel row it covers.
fn column_at(ui: &mut Ui, x: i32, h: u32) -> Vec<UiAction> {
    (0..h as i32).flat_map(|y| tap(ui, x, y)).collect()
}

/// The media pages' header: a point on Back, and the row's middle.
fn header(w: u32, h: u32) -> (i32, i32) {
    let (cx, cy, _, _) = content_rect(w, h);
    (cx + 20, cy + metrics(h).bar_h as i32 / 2)
}

/// Taps across the page area at `y`: each action, once per pixel column it covers.
fn across(ui: &mut Ui, w: u32, h: u32, y: i32) -> Vec<UiAction> {
    let (cx, _, cw, _) = content_rect(w, h);
    (cx..cx + cw).flat_map(|x| tap(ui, x, y)).collect()
}

/// R40, R163, w2-ui-shell: Home's cards (the next turn or Android Auto, Media, the phone, the vehicle), the rail and
/// the bottom bar raise their actions, each at least 64 px tall; nothing is a target over the phone's video.
#[test]
fn home_buttons_raise_actions() {
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    ui.set_wireless(&WirelessState::Ready, None); // a phone can pair: the Phone card is listed
    ui.set_screen(Screen::Home);
    let (cx, cy, cw, ch) = content_rect(w, h);
    let m = metrics(h);
    let down = |ui: &mut Ui, x: i32| -> Vec<UiAction> { (cy..cy + ch).flat_map(|y| tap(ui, x, y)).collect() };
    let tall = |hits: &[UiAction], a: &UiAction| hits.iter().filter(|&b| b == a).count() >= 64;
    let hits = down(&mut ui, cx + cw / 4);
    assert_eq!(buttons(&hits), [UiAction::OpenConnect], "no phone: the card connects one");
    assert!(tall(&hits, &UiAction::OpenConnect));
    let hits = down(&mut ui, cx + cw * 64 / 100);
    assert_eq!(buttons(&hits), [UiAction::OpenMedia, UiAction::OpenPhone]);
    assert!(tall(&hits, &UiAction::OpenMedia) && tall(&hits, &UiAction::OpenPhone));
    let hits = down(&mut ui, cx + cw * 88 / 100);
    assert_eq!(buttons(&hits), [UiAction::OpenMedia, UiAction::OpenVehicle]);
    assert!(tall(&hits, &UiAction::OpenVehicle));
    // R114, the rail: Home, Android Auto, Media, Phone, the pinned slot (Vehicle by default), Apps, and the voice key.
    let rail = column_at(&mut ui, (m.pad + m.rail_w / 2.0) as i32, h);
    let set = UiAction::SetSetting;
    let want = [UiAction::Home, UiAction::OpenConnect, UiAction::OpenMedia, UiAction::OpenPhone, UiAction::OpenVehicle, UiAction::OpenApps, UiAction::PhoneKey(KEY_ASSISTANT)];
    assert_eq!(buttons(&rail), want);
    want.iter().for_each(|a| assert!(tall(&rail, a), "{a:?}"));
    // The bottom bar: volume down and up, day/night, mute.
    let y = h as i32 - (m.pad + m.bar_h / 2.0) as i32;
    let bar = across(&mut ui, w, h, y);
    assert_eq!(buttons(&bar), [set(SettingChange::VolumeStep(-5)), set(SettingChange::VolumeStep(5)), set(SettingChange::NightMode("night".into())), set(SettingChange::Mute(true))]);
    ui.set_phone(true);
    let hits = down(&mut ui, cx + cw / 4);
    assert_eq!(buttons(&hits), [UiAction::BackToAndroidAuto], "with a phone, the card is Android Auto");
    assert!(tall(&hits, &UiAction::BackToAndroidAuto));
    assert!(column_at(&mut ui, (m.pad + m.rail_w / 2.0) as i32, h).contains(&UiAction::BackToAndroidAuto), "and the rail's too");
    ui.set_screen(Screen::Projection);
    assert_eq!(column(&mut ui, w, h), [], "no buttons over the phone's video");
    assert_eq!(column_at(&mut ui, (m.pad + m.rail_w / 2.0) as i32, h), []);
}

/// R41, R114, O-14: a rotary encoder's turn moves the focus along the screen's line, Enter (its push) presses the
/// focused one; Back goes up and Menu (F2) toggles the home. Home's line: its cards, then the rail, then the bottom
/// bar; every page has the rail's and (if it has the bar) the bar's keys after its own.
#[test]
fn keys_press_the_focused_button() {
    let mut ui = shell(800, 480);
    ui.set_wireless(&WirelessState::Ready, None);
    ui.set_screen(Screen::Home);
    let keys = |ui: &mut Ui, keys: &[UiKey]| {
        keys.iter().for_each(|&k| ui.input(UiInput::Key(k)));
        ui.take_actions()
    };
    let (down, up) = (|n: usize| [vec![UiKey::Next; n], vec![UiKey::Enter]].concat(), |n: usize| [vec![UiKey::Prev; n], vec![UiKey::Enter]].concat());
    assert_eq!(keys(&mut ui, &[UiKey::Enter]), [], "nothing focused yet: the first key only shows the focus, on the first card");
    assert_eq!(keys(&mut ui, &[UiKey::Enter]), [UiAction::OpenConnect]);
    for want in [UiAction::OpenMedia, UiAction::OpenPhone, UiAction::OpenVehicle] {
        assert_eq!(keys(&mut ui, &down(1)), std::slice::from_ref(&want), "Home's cards");
    }
    let rail = [UiAction::Home, UiAction::OpenConnect, UiAction::OpenMedia, UiAction::OpenPhone, UiAction::OpenVehicle, UiAction::OpenApps, UiAction::PhoneKey(KEY_ASSISTANT)];
    for want in rail {
        assert_eq!(keys(&mut ui, &down(1)), std::slice::from_ref(&want), "the rail");
    }
    assert_eq!(keys(&mut ui, &down(9)), [UiAction::SetSetting(SettingChange::Mute(true))], "the bottom bar; stops at the last");
    assert_eq!(keys(&mut ui, &up(1)), [UiAction::SetSetting(SettingChange::NightMode("night".into()))]);
    assert_eq!(keys(&mut ui, &[UiKey::Menu]), [], "no phone: Menu stays home");
    ui.set_phone(true);
    assert_eq!(keys(&mut ui, &up(20)), [UiAction::BackToAndroidAuto]);
    assert_eq!(keys(&mut ui, &[UiKey::Menu]), [UiAction::BackToAndroidAuto]);
    // Back goes up a level, Menu home.
    for (page, back) in [
        (Screen::Apps, UiAction::Home),
        (Screen::Settings, UiAction::OpenApps),
        (Screen::Diagnostics, UiAction::OpenApps),
        (Screen::Vehicle, UiAction::Home),
        (Screen::Drive, UiAction::OpenVehicle),
        (Screen::Phone, UiAction::Home),
        (Screen::Connect, UiAction::Home),
        (Screen::ConnectWired, UiAction::OpenConnect),
        (Screen::ConnectWireless, UiAction::OpenConnect),
    ] {
        ui.set_screen(page);
        assert_eq!(keys(&mut ui, &[UiKey::Back, UiKey::Menu]), [back, UiAction::Home], "{page:?}");
    }
    ui.set_screen(Screen::Projection);
    assert_eq!(keys(&mut ui, &[UiKey::Menu]), [UiAction::Home]);
}

/// The UI draws only when something on it changed: a key that moves no focus, or a tap on no
/// button, draws nothing.
#[test]
fn ui_redraws_only_on_change() {
    let mut ui = shell(800, 480);
    let mut buf = vec![0u8; 800 * 480 * 4];
    ui.set_screen(Screen::Home);
    assert!(ui.render_into(&mut buf));
    ui.input(UiInput::Key(UiKey::Next));
    assert!(ui.render_into(&mut buf), "the focus moved");
    assert!(!ui.render_into(&mut buf));
    ui.input(UiInput::Key(UiKey::Next));
    ui.input(UiInput::Key(UiKey::Prev));
    ui.input(UiInput::Key(UiKey::Prev));
    assert!(ui.render_into(&mut buf), "the focus moved and moved back");
    ui.input(UiInput::Key(UiKey::Prev)); // already on the first
    assert!(!ui.render_into(&mut buf));
    assert_eq!(tap(&mut ui, 5, 5), []);
    assert!(ui.render_into(&mut buf), "a touch takes the focus outline away (R114)");
    assert_eq!(tap(&mut ui, 5, 5), []);
    assert!(!ui.render_into(&mut buf), "a tap on no button, with nothing focused, draws nothing");
}

/// R39, R46, R114: Settings (the redesign): a home of quick toggles and seven groups; a group's sections, each
/// section's controls. By touch: a segment, a slider's minus and plus, a switch, a quick toggle. The knob: Enter on a
/// number or a choice of more than two holds it, the arrows change it, Enter lets it go; an on/off or a choice of two
/// steps at each Enter; a longer list opens its sheet on the choice now, and a choice there picks it and closes it;
/// Back goes up a level each time, then out to Apps. The display thread applies each change to the hub (clamped there;
/// bench is never saved). The display modes are the connector's 60 Hz ones.
#[test]
fn settings_page_changes_hub() {
    let dir = std::env::temp_dir().join(format!("oneauto-ui-settings-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("settings.toml");
    let hub = SettingsHub::new(Settings::default(), path.clone());
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    let m = |width, height, refresh| ModeChoice { width, height, refresh, preferred: false };
    let connector = [m(2560, 1440, 144), m(1920, 1080, 60), m(1920, 1080, 59), m(1280, 720, 60), m(3840, 2160, 30), m(1280, 720, 75)];
    assert_eq!(modes_60(&connector), [(1920, 1080), (1280, 720)]);
    ui.set_modes(&modes_60(&connector));
    ui.set_settings(&hub.get(), hub.bench());
    ui.set_screen(Screen::Settings);
    let mut buf = vec![0u8; (w * h * 4) as usize];
    assert!(ui.render_into(&mut buf));
    ui.set_settings(&hub.get(), hub.bench());
    assert!(!ui.render_into(&mut buf), "the same values draw nothing");

    // By touch: home's quick toggles; Brightness & night's segments and sliders.
    let set = UiAction::SetSetting;
    for a in [set(SettingChange::NightMode("night".into())), set(SettingChange::Wireless(false)), set(SettingChange::Bench(true))] {
        assert!(find(&mut ui, w, h, &a).is_some(), "home: {a:?}");
    }
    settings_at(&mut ui, 0, 0);
    for a in [set(SettingChange::NightMode("auto".into())), set(SettingChange::NightMode("night".into())), set(SettingChange::BrightnessStep { night: false, by: -5 }), set(SettingChange::BrightnessStep { night: true, by: 5 })] {
        assert!(find_setting(&mut ui, w, h, &a).is_some(), "Brightness & night: {a:?}");
    }
    assert_eq!(hub.version(), 0, "the UI only asks; the display thread applies");

    let keys = |ui: &mut Ui, keys: &[UiKey]| -> Vec<UiAction> {
        let mut other = Vec::new();
        for &k in keys {
            ui.input(UiInput::Key(k));
            for a in ui.take_actions() {
                match a {
                    UiAction::SetSetting(c) => hub.apply(c),
                    a => other.push(a),
                }
            }
            ui.set_settings(&hub.get(), hub.bench());
        }
        other
    };
    use UiKey::{Back, Down, Enter, Left, Right};
    // Brightness & night: night mode held (one of three) and stepped on; the day's brightness down a step.
    settings_at(&mut ui, 0, 0);
    keys(&mut ui, &[Enter, Right, Enter, Down, Enter, Left, Enter]);
    assert_eq!((load(&path).night_mode.as_str(), load(&path).brightness_day), ("night", 95), "saved");
    // Held, a key's repeats step it too (rule 9's pace); let go, a repeat only moves the focus.
    ui.input(UiInput::Key(Enter));
    ui.input(UiInput::Key(Right));
    ui.input(UiInput::Repeat(Right));
    assert_eq!(ui.take_actions(), [set(SettingChange::BrightnessStep { night: false, by: 5 }), set(SettingChange::BrightnessStep { night: false, by: 5 })]);
    keys(&mut ui, &[Enter]);
    // The theme: the core and the colour scheme, each held and stepped.
    settings_at(&mut ui, 0, 1);
    keys(&mut ui, &[Enter, Right, Enter, Down, Enter, Right, Right, Enter]);
    assert_eq!((load(&path).core.as_str(), load(&path).scheme.as_str()), ("race", "glacier"));
    // Screen: the display modes' sheet (the second row), on "auto" and then the connector's 60 Hz sizes, each once.
    settings_at(&mut ui, 0, 2);
    keys(&mut ui, &[Down, Enter]);
    assert_eq!(ui.focus_map().iter().filter(|s| s.0.starts_with("Row(")).count(), 3, "auto, 1920x1080, 1280x720");
    keys(&mut ui, &[Down, Down, Enter]);
    assert_eq!(hub.get().display_mode, "1280x720", "picked, and the sheet closes");
    // Android Auto display: DPI's sheet picks a size; the clamp holds a value off the list.
    settings_at(&mut ui, 2, 2);
    keys(&mut ui, &[Down, Enter, Down, Enter]);
    assert_eq!((hub.get().dpi, load(&path).dpi), (170, 170));
    // Volume held and stepped down twice.
    settings_at(&mut ui, 1, 0);
    keys(&mut ui, &[Enter, Left, Left, Enter]);
    assert_eq!(hub.get().volume, 70);
    // R126: the wireless switch, saved.
    settings_at(&mut ui, 2, 1);
    keys(&mut ui, &[Enter]);
    assert!(!hub.get().wireless && !load(&path).wireless);
    // Power: the grace period held (thirty seconds a step), what its end does, then bench mode, never saved.
    settings_at(&mut ui, 5, 0);
    keys(&mut ui, &[Enter, Right, Enter, Down, Enter]);
    let s = load(&path);
    assert_eq!((s.grace_s, s.shutdown.as_str()), (330, "stay"));
    let (version, saved) = (hub.version(), std::fs::read(&path).unwrap());
    keys(&mut ui, &[Down, Enter]);
    assert!(hub.bench());
    assert_eq!((hub.version(), std::fs::read(&path).unwrap()), (version, saved), "bench is never saved");
    keys(&mut ui, &[Enter]);
    assert!(!hub.bench());
    // System: the time zone's sheet, then Diagnostics.
    settings_at(&mut ui, 6, 1);
    keys(&mut ui, &[Enter, Down, Enter]);
    assert_eq!(load(&path).time_zone, "Asia/Kathmandu");
    settings_at(&mut ui, 6, 3); // Software update, Date and time, Performance, then Diagnostics
    assert_eq!(keys(&mut ui, &[Enter]), [UiAction::OpenDiagnostics]);
    // Vehicle: Devices; Connections: Network.
    settings_at(&mut ui, 4, 0);
    assert_eq!(keys(&mut ui, &[Enter]), [UiAction::OpenDevices]);
    settings_at(&mut ui, 3, 0);
    assert_eq!(keys(&mut ui, &[Down, Enter]), [UiAction::OpenNetwork]);
    // Back: the section's list (800×480: one pane at a time), the home, then out of Settings to Apps.
    assert_eq!(keys(&mut ui, &[Back, Back]), []);
    assert_eq!(keys(&mut ui, &[Back]), [UiAction::OpenApps]);
}

#[test]
fn diagnostics_page_redraws_only_on_change() {
    let mut ui = shell(800, 480);
    let mut buf = vec![0u8; 800 * 480 * 4];
    ui.set_screen(Screen::Diagnostics);
    let d = oneauto::diagnostics::Diag { boot: "boot: started 2.0s".into(), log: "a line".into(), ..Default::default() };
    ui.set_diag(&d);
    assert!(ui.render_into(&mut buf));
    ui.set_diag(&d);
    assert!(!ui.render_into(&mut buf), "the same text draws nothing");
    ui.set_diag(&oneauto::diagnostics::Diag { log: "another".into(), ..d });
    assert!(ui.render_into(&mut buf));
}

/// R88: Home names a missing certificate, and goes back to the normal text once one loads.
#[test]
fn home_shows_the_missing_certificate() {
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    ui.set_screen(Screen::Home);
    let draw = |ui: &mut Ui| {
        let mut buf = vec![0u8; (w * h * 4) as usize];
        ui.redraw();
        ui.render_into(&mut buf);
        buf
    };
    let normal = draw(&mut ui);
    ui.set_cert_missing(true);
    let missing = draw(&mut ui);
    assert_ne!(missing, normal, "the status line did not change");
    ui.set_cert_missing(false);
    assert_eq!(draw(&mut ui), normal);
    // M10: a key that is not the certificate's has its own message.
    ui.set_cert_mismatch(true);
    let mismatch = draw(&mut ui);
    assert!(mismatch != normal && mismatch != missing, "no distinct mismatch message");
    ui.set_cert_mismatch(false);
    assert_eq!(draw(&mut ui), normal);
}

fn pairing(code: Option<u32>) -> WirelessState {
    WirelessState::Pairing { secs_left: 97, request: code.map(|code| Confirmation { device: "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF".into(), code }) }
}

/// The page area's pixels only, drawn now.
fn page_px(ui: &mut Ui, w: u32, h: u32) -> Vec<u8> {
    let buf = draw(ui, w, h);
    let (cx, cy, cw, ch) = content_rect(w, h);
    (cy..cy + ch).flat_map(|y| buf[((y as u32 * w + cx as u32) * 4) as usize..((y as u32 * w + (cx + cw) as u32) * 4) as usize].to_vec()).collect()
}

fn draw(ui: &mut Ui, w: u32, h: u32) -> Vec<u8> {
    let mut buf = vec![0u8; (w * h * 4) as usize];
    ui.redraw();
    ui.render_into(&mut buf);
    buf
}

/// R125: Settings has a Pair phone button, at least 64 px tall, which asks for the pairing window.
#[test]
fn pair_button_calls_pair_window() {
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    ui.set_settings(&Settings::default(), false);
    settings_at(&mut ui, 2, 0); // Phone & Android Auto › Phones
    let (cx, _, cw, _) = content_rect(w, h);
    let hits: Vec<UiAction> = (0..h as i32).flat_map(|y| tap(&mut ui, cx + cw * 2 / 3, y)).collect();
    let rows = hits.iter().filter(|&a| *a == UiAction::PairPhone).count();
    assert!(rows >= 64, "the Pair phone button is {rows} px tall");
}

/// R125: the code is six digits, leading zeros kept, and drawn on the page.
#[test]
fn code_shown_zero_padded_six_digits() {
    assert_eq!(pair_code(4821), "004821");
    assert_eq!(pair_code(999999), "999999");
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    ui.set_screen(Screen::Settings);
    let page = draw(&mut ui, w, h);
    ui.set_wireless(&pairing(None), None);
    let waiting = draw(&mut ui, w, h);
    ui.set_wireless(&pairing(Some(4821)), None);
    let code = draw(&mut ui, w, h);
    ui.set_wireless(&pairing(Some(4822)), None);
    let other = draw(&mut ui, w, h);
    assert!(waiting != page && code != waiting && other != code, "the panel or its code is not drawn");
}

/// R125: Confirm and Cancel hand back the request shown, with yes or no; without a request, only Cancel (the window's).
/// The settings under the panel take no taps.
#[test]
fn confirm_and_cancel_call_back() {
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    ui.set_screen(Screen::Settings);
    ui.set_wireless(&pairing(Some(4821)), None);
    draw(&mut ui, w, h);
    std::thread::sleep(CONFIRM_GUARD);
    let WirelessState::Pairing { request: Some(shown), .. } = pairing(Some(4821)) else { unreachable!() };
    let column = |ui: &mut Ui, x: i32| -> Vec<UiAction> { (0..h as i32).flat_map(|y| tap(ui, x, y)).collect() };
    for (x, yes) in [(w as i32 * 28 / 100, true), (w as i32 * 72 / 100, false)] {
        let hits = column(&mut ui, x);
        let want = UiAction::ConfirmPairing(shown.clone(), yes);
        assert_eq!(buttons(&hits), std::slice::from_ref(&want), "yes {yes}");
        assert!(hits.len() >= 64, "{want:?} is {} px tall", hits.len());
    }
    // The keys: Confirm, Cancel.
    for k in [UiKey::Next, UiKey::Enter, UiKey::Next, UiKey::Enter] {
        ui.input(UiInput::Key(k));
    }
    assert_eq!(ui.take_actions(), [UiAction::ConfirmPairing(shown.clone(), true), UiAction::ConfirmPairing(shown, false)]);
    ui.set_wireless(&pairing(None), None);
    draw(&mut ui, w, h);
    assert_eq!(buttons(&column(&mut ui, w as i32 / 2)), [UiAction::CancelPairing]);
    // Home shows the panel too, so a request that comes there is seen. (Leaving Settings closed the window.)
    ui.set_screen(Screen::Home);
    assert_eq!(ui.take_actions(), [UiAction::CancelPairing]);
    ui.set_wireless(&pairing(Some(1)), None);
    draw(&mut ui, w, h);
    std::thread::sleep(CONFIRM_GUARD);
    assert!(matches!(buttons(&column(&mut ui, w as i32 * 28 / 100))[..], [UiAction::ConfirmPairing(_, true)]));
}

/// Review I1: the display thread hands queued taps over after the new state; a tap meant for the
/// waiting panel's Back, landing where Confirm now is, must not confirm a code never drawn.
#[test]
fn confirm_only_for_a_code_on_screen() {
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    ui.set_screen(Screen::Settings);
    ui.set_wireless(&pairing(None), None);
    draw(&mut ui, w, h);
    std::thread::sleep(CONFIRM_GUARD);
    // The waiting panel's Cancel spans x 30-70 % of the page, Confirm 8-48 %: x 40 % of the screen is both.
    let (x, y) = (w as i32 * 40 / 100, h as i32 * 80 / 100);
    ui.set_wireless(&pairing(Some(4821)), None); // the request arrives in the same pass, before the tap
    let hits = tap(&mut ui, x, y);
    assert!(!hits.iter().any(|a| matches!(a, UiAction::ConfirmPairing(_, true))), "{hits:?}");
    // A request swapped for another before a frame shows it: still the drawn one, or nothing.
    draw(&mut ui, w, h);
    std::thread::sleep(CONFIRM_GUARD);
    ui.set_wireless(&pairing(Some(1111)), None);
    let hits = tap(&mut ui, x, y);
    assert!(!hits.iter().any(|a| matches!(a, UiAction::ConfirmPairing(c, true) if c.code == 1111)), "{hits:?}");
}

/// Review I1: Confirm counts only 500 ms after its code is first drawn (a tap meant for what was
/// there before); Cancel counts at once.
#[test]
fn confirm_ignored_for_500ms_after_the_code_appears() {
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    ui.set_screen(Screen::Settings);
    ui.set_wireless(&pairing(Some(4821)), None);
    draw(&mut ui, w, h);
    let (confirm, cancel) = ((w as i32 * 28 / 100, h as i32 * 80 / 100), (w as i32 * 72 / 100, h as i32 * 80 / 100));
    assert_eq!(tap(&mut ui, confirm.0, confirm.1), [], "too soon");
    ui.input(UiInput::Key(UiKey::Next));
    ui.input(UiInput::Key(UiKey::Enter));
    assert_eq!(ui.take_actions(), [], "Enter too soon");
    assert!(matches!(tap(&mut ui, cancel.0, cancel.1)[..], [UiAction::ConfirmPairing(_, false)]), "Cancel is never held back");
    std::thread::sleep(CONFIRM_GUARD);
    assert!(matches!(tap(&mut ui, confirm.0, confirm.1)[..], [UiAction::ConfirmPairing(_, true)]));
}

/// The maintainer's Pi: the pairing panel hid the rail and the status bar, and nothing closed it before its 120 s. It now
/// sits over the page alone: the rail and the status bar show and work; its Cancel, Back (Escape) and leaving the page
/// close the window at once; a code's Back is its no.
#[test]
fn pairing_panel_keeps_the_shell_and_cancels() {
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    ui.set_screen(Screen::Settings);
    let calm = draw(&mut ui, w, h);
    ui.set_wireless(&pairing(None), None);
    let open = draw(&mut ui, w, h);
    let (cx, cy, cw, ch) = page_rect(PageKind::Tall, w, h);
    let area = |b: &[u8], inside: bool| -> Vec<[u8; 4]> {
        let page = |x: u32, y: u32| (cx as u32..(cx + cw) as u32).contains(&x) && (cy as u32..(cy + ch) as u32).contains(&y);
        (0..w * h).filter(|i| if inside { page(i % w, i / w) } else { i % w < cx as u32 - 8 }).map(|i| px(b, w, i % w, i / w)).collect()
    };
    assert!(area(&open, false) == area(&calm, false), "the rail is covered");
    assert!(area(&open, true) != area(&calm, true), "no panel over the page");
    assert_eq!(tap(&mut ui, 40, 30), [UiAction::Home], "the rail works");
    let hits = column(&mut ui, w, h);
    assert_eq!(buttons(&hits), [UiAction::CancelPairing], "the panel's Cancel, and nothing under it");
    assert!(hits.len() >= 64, "Cancel is {} px tall", hits.len());
    assert_eq!(press(&mut ui, &[UiKey::Next, UiKey::Enter]), [UiAction::CancelPairing], "the knob's first stop");
    assert_eq!(press(&mut ui, &[UiKey::Back]), [UiAction::CancelPairing], "Back (Escape)");
    assert_eq!(press(&mut ui, &[UiKey::Next, UiKey::Enter]), [UiAction::Home], "the knob goes on to the rail");
    ui.set_screen(Screen::Home);
    assert_eq!(ui.take_actions(), [UiAction::CancelPairing], "leaving the page closes the window");
    ui.set_screen(Screen::Settings);
    assert_eq!(ui.take_actions(), [], "coming back opens nothing");
    // A code waiting: Back answers no; leaving the page doesn't close the window (the code shows on every page).
    ui.set_wireless(&pairing(Some(4821)), None);
    draw(&mut ui, w, h);
    assert!(matches!(press(&mut ui, &[UiKey::Back])[..], [UiAction::ConfirmPairing(_, false)]));
    ui.set_screen(Screen::Home);
    assert_eq!(ui.take_actions(), []);
}

/// R125: Home's wireless line, one per state.
#[test]
fn home_status_text_per_state() {
    let line = |s: WirelessState| wireless_line(&s, None);
    assert_eq!(line(WirelessState::Off), "Wireless: off");
    assert_eq!(line(WirelessState::NoAdapter), "Wireless: no Bluetooth adapter");
    assert_eq!(line(WirelessState::Unavailable), "Wireless: starting Bluetooth…");
    assert_eq!(line(WirelessState::Ready), "Wireless: ready");
    assert_eq!(line(pairing(None)), "Wireless: pairing (97 s)");
    assert_eq!(line(WirelessState::Connecting("RFCOMM")), "Wireless: connecting (RFCOMM)");
    assert_eq!(line(WirelessState::Projecting), "Wireless: connected");
    assert_eq!(line(WirelessState::Failed("no version".into())), "Wireless: failed (no version)");
    // R127, and the launcher's other reasons (its wireless-off file): wireless AA is off this boot, and why.
    assert_eq!(wireless_line(&WirelessState::Unavailable, Some("dev Wi-Fi client")), "Wireless AA: off (dev Wi-Fi client)");
    assert_eq!(wireless_line(&WirelessState::Ready, Some("no 5 GHz AP")), "Wireless AA: off (no 5 GHz AP)");
    assert_eq!(wireless_line(&pairing(None), Some("no 5 GHz AP")), "Wireless: pairing (97 s)", "pairing still shows");
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    ui.set_screen(Screen::Home);
    let off = draw(&mut ui, w, h);
    ui.set_wireless(&WirelessState::Ready, None);
    assert_ne!(draw(&mut ui, w, h), off, "the line is not drawn");
}

/// T7 M6: Pair phone says why it can't open the window, and Home's line gives the same reason.
#[test]
fn pair_note_and_home_line_give_the_same_reason() {
    assert_eq!(pair_note(&WirelessState::Unavailable, None, true), "Starting Bluetooth…");
    assert_eq!(wireless_line(&WirelessState::Unavailable, None), "Wireless: starting Bluetooth…");
    let why = "the Bluetooth service stopped";
    assert_eq!(pair_note(&WirelessState::Unavailable, Some(why), true), format!("Bluetooth isn't available: {why}"));
    assert_eq!(wireless_line(&WirelessState::Unavailable, Some(why)), format!("Wireless AA: off ({why})"));
    assert_eq!(pair_note(&WirelessState::NoAdapter, None, true), "Bluetooth isn't available: no Bluetooth adapter");
    assert_eq!(wireless_line(&WirelessState::NoAdapter, None), "Wireless: no Bluetooth adapter");
    assert_eq!(pair_note(&WirelessState::Off, None, false), "Bluetooth isn't available: wireless is off in Settings");
    assert_eq!(pair_note(&WirelessState::Off, None, true), "Bluetooth isn't available: wireless starts after a restart");
    // Ready, or a session: the window opens, nothing to say.
    for s in [WirelessState::Ready, WirelessState::Projecting, WirelessState::Connecting("RFCOMM"), pairing(None)] {
        assert_eq!(pair_note(&s, Some("no 5 GHz AP"), true), "", "{s:?}");
    }
}

/// T7 M6: a tap on Pair phone always answers. While Bluetooth isn't up, the panel says why (or that it is
/// starting) until Back or Bluetooth comes up; without a tap the page is unchanged.
#[test]
fn pair_phone_tap_without_bluetooth_says_why() {
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    ui.set_settings(&Settings::default(), false);
    ui.set_screen(Screen::Settings);
    ui.set_wireless(&WirelessState::Ready, None);
    settings_at(&mut ui, 2, 0); // Phone & Android Auto › Phones: Pair phone
    tap(&mut ui, 2, 2); // the knob's outline away, as the tap below takes it
    let page = page_px(&mut ui, w, h);
    ui.set_wireless(&WirelessState::Unavailable, None);
    assert_eq!(page_px(&mut ui, w, h), page, "a note before any tap");
    let (x, y) = find_setting(&mut ui, w, h, &UiAction::PairPhone).expect("a Pair phone button");
    ui.set_wireless(&WirelessState::Unavailable, None);
    let starting = page_px(&mut ui, w, h);
    assert_ne!(starting, page, "the tap drew nothing: silence");
    ui.set_wireless(&WirelessState::Unavailable, Some("the Bluetooth service stopped"));
    let stopped = page_px(&mut ui, w, h);
    assert_ne!(stopped, starting, "the reason is not drawn");
    ui.set_wireless(&WirelessState::NoAdapter, None);
    assert_ne!(page_px(&mut ui, w, h), stopped, "no adapter is not drawn");
    // The panel's only button is Back (up from Settings: Apps); the page under it takes no taps.
    assert_eq!(buttons(&column(&mut ui, w, h)), [UiAction::OpenApps]);
    // Bluetooth comes up: the note goes (the window the tap asked for opens instead).
    ui.set_wireless(&WirelessState::Ready, None);
    assert_eq!(page_px(&mut ui, w, h), page);
    // Review M8: once the window has opened, the tap is answered: a later drop of BlueZ shows no note.
    ui.set_wireless(&pairing(None), None);
    page_px(&mut ui, w, h);
    ui.set_wireless(&WirelessState::Ready, None);
    ui.set_wireless(&WirelessState::Unavailable, None);
    assert_eq!(page_px(&mut ui, w, h), page, "a note nobody asked for");
    // Leaving the page forgets the tap.
    tap(&mut ui, x, y);
    ui.set_screen(Screen::Home);
    ui.set_screen(Screen::Settings);
    ui.set_wireless(&WirelessState::Unavailable, None);
    assert_eq!(page_px(&mut ui, w, h), page, "the note came back without a tap");
    // The keys reach Back too.
    tap(&mut ui, x, y);
    ui.set_wireless(&WirelessState::Unavailable, None);
    ui.input(UiInput::Key(UiKey::Next));
    ui.input(UiInput::Key(UiKey::Enter));
    assert_eq!(ui.take_actions(), [UiAction::OpenApps], "Enter on the focused Back");
}

// R163: the media screens.

fn source(id: &str, name: &str, gb: u64) -> Source {
    Source { id: id.into(), root: format!("/run/media/{id}").into(), name: name.into(), bytes: gb * 1_000_000_000, removable: id != "internal" }
}

fn now(title: &str) -> NowPlaying {
    NowPlaying {
        title: title.into(),
        artist: "New Order".into(),
        album: "Power, Corruption & Lies".into(),
        format: format_line("FLAC", 24, 96_000, 96_000, false),
        position_ms: 83_000,
        duration_ms: 449_000,
        paused: false,
        shuffle: false,
        repeat: Repeat::Off,
        art: None,
    }
}

/// The card and a USB stick, and the storage helper's note on an APFS drive.
fn sources() -> MediaView {
    MediaView {
        sources: vec![source("internal", "Internal storage", 15), source("usb-9f00", "SanDisk Ultra Fit", 61)],
        notes: vec!["sdb1: APFS isn't supported. Format it as exFAT on your Mac.".into()],
        ..Default::default()
    }
}

fn playing() -> MediaView {
    MediaView { now: Some(now("Blue Monday")), ..sources() }
}

/// Two folders, three songs and a video (not listed before Phase 2).
fn album() -> Folder {
    let item = |name: &str, kind| Item { name: name.into(), rel: Path::new("Music/Album").join(name), kind };
    let items = vec![
        item("Disc 1", Kind::Folder),
        item("Disc 2", Kind::Folder),
        item("01 Age of Consent.flac", Kind::Audio),
        item("02 We All Stand.flac", Kind::Audio),
        item("clip.mkv", Kind::Video),
        item("03 The Village.flac", Kind::Audio),
    ];
    Folder { source: "usb-9f00".into(), rel: "Music/Album".into(), items, error: None }
}

/// Browse on `f`, as the display thread opens it: asked for, then read.
fn open(ui: &mut Ui, f: &Folder) {
    ui.set_screen(Screen::Browse);
    ui.browse(&f.source, &f.rel);
    ui.set_folder(f.clone());
}

fn play_from(start: Option<&str>) -> UiAction {
    UiAction::Media(Cmd::PlayFolder { source: "usb-9f00".into(), dir: "Music/Album".into(), start: start.map(|s| Path::new("Music/Album").join(s)) })
}

fn press(ui: &mut Ui, keys: &[UiKey]) -> Vec<UiAction> {
    keys.iter().for_each(|&k| ui.input(UiInput::Key(k)));
    ui.take_actions()
}

#[test]
fn home_has_media_tile() {
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    ui.set_screen(Screen::Home);
    let (cx, cy, cw, ch) = content_rect(w, h);
    let card = |ui: &mut Ui| -> Vec<UiAction> { (cy..cy + ch / 2).flat_map(|y| tap(ui, cx + cw * 3 / 4, y)).collect() };
    let hits = card(&mut ui);
    assert_eq!(buttons(&hits), [UiAction::OpenMedia]);
    assert!(hits.len() >= 64, "the Media tile is {} px tall", hits.len());
    ui.set_media(&playing());
    assert_eq!(buttons(&card(&mut ui))[0], UiAction::OpenNowPlaying, "with a track, the tile opens Now Playing");
    // O-10: with the phone playing and no local track, the tile opens Media (Android Auto's media is a source there),
    // never the projection by itself.
    ui.set_media(&sources());
    ui.set_phone(true);
    let aa = MediaUpdate { playback: Some(Playback { state: Some(2), source: Some("Spotify".into()), ..Default::default() }), track: None };
    ui.set_metadata(&NavUpdate::default(), &aa);
    assert_eq!(buttons(&card(&mut ui))[0], UiAction::OpenMedia);
}

/// O-10: the rail's Media key always opens Media, the sources: with the phone's music playing, and with a local track
/// (whose Now Playing is a tap away there); so does Apps › Music.
#[test]
fn rail_media_always_opens_the_sources() {
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    ui.set_screen(Screen::Home);
    let m = metrics(h);
    let rail_media = |ui: &mut Ui| buttons(&column_at(ui, (m.pad + m.rail_w / 2.0) as i32, h))[2].clone();
    ui.set_phone(true);
    let aa = MediaUpdate { playback: Some(Playback { state: Some(2), source: Some("Spotify".into()), ..Default::default() }), track: None };
    ui.set_metadata(&NavUpdate::default(), &aa);
    assert_eq!(rail_media(&mut ui), UiAction::OpenMedia, "the phone playing");
    ui.set_media(&playing());
    assert_eq!(rail_media(&mut ui), UiAction::OpenMedia, "a local track");
    ui.set_screen(Screen::Apps);
    let music = find(&mut ui, w, h, &UiAction::OpenMedia);
    assert!(music.is_some(), "Apps › Music opens Media too");
}

/// The maintainer's Pi: Home's Now Playing card and the bottom bar had no controls. Previous, play/pause and next (64 px at
/// 800×480, knob stops) drive the music the card shows: the local player's, else the phone's as its media keys (88, 85,
/// 87, the keys the head unit binds); none with nothing to drive. Play/pause shows the real state.
#[test]
fn now_playing_controls_on_home_and_the_bar() {
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    ui.set_screen(Screen::Home);
    let bar_y = h as i32 - metrics(h).pad as i32 - metrics(h).bar_h as i32 / 2;
    let media = |hits: Vec<UiAction>| -> Vec<UiAction> { distinct(hits.into_iter().filter(|a| matches!(a, UiAction::Media(_) | UiAction::PhoneKey(85 | 87 | 88)))) };
    assert_eq!(media(targets(&mut ui, w, h, 4)), [], "nothing to drive");
    assert_eq!(media((0..w as i32).flat_map(|x| tap(&mut ui, x, bar_y)).collect()), []);
    // The phone plays: its keys, on the card and in the bar.
    ui.set_phone(true);
    let aa = |state| MediaUpdate { playback: Some(Playback { state: Some(state), source: Some("Spotify".into()), ..Default::default() }), track: None };
    ui.set_metadata(&NavUpdate::default(), &aa(2));
    let keys = [UiAction::PhoneKey(88), UiAction::PhoneKey(85), UiAction::PhoneKey(87)];
    assert_eq!(media(targets(&mut ui, w, h, 4)), keys, "the card's");
    let bar: Vec<UiAction> = (0..w as i32).flat_map(|x| tap(&mut ui, x, bar_y)).collect();
    assert_eq!(media(bar.clone()), keys, "the bar's");
    for k in &keys {
        assert!(bar.iter().filter(|a| *a == k).count() >= 64, "{k:?} in the bar is under 64 px wide");
        let (x, _) = find(&mut ui, w, h, k).expect("on the card");
        let tall = (0..h as i32).filter(|&y| tap(&mut ui, x + 4, y).contains(k)).count();
        assert!(tall >= 64, "{k:?} on the card is {tall} px tall");
    }
    // The knob: the next-turn card, the Media card, then its three controls.
    assert_eq!(press(&mut ui, &[UiKey::Next, UiKey::Next, UiKey::Next, UiKey::Enter]), [UiAction::PhoneKey(88)]);
    assert_eq!(press(&mut ui, &[UiKey::Next, UiKey::Enter, UiKey::Next, UiKey::Enter]), [UiAction::PhoneKey(85), UiAction::PhoneKey(87)]);
    // Paused, the icon is play; the phone's keys stay.
    let playing_px = page_px(&mut ui, w, h);
    ui.set_metadata(&NavUpdate::default(), &aa(3));
    assert_ne!(page_px(&mut ui, w, h), playing_px, "the play/pause icon follows the phone's state");
    assert_eq!(media(targets(&mut ui, w, h, 4)), keys, "paused, still the phone's");
    ui.set_metadata(&NavUpdate::default(), &aa(1));
    assert_eq!(media(targets(&mut ui, w, h, 4)), [], "stopped: nothing to drive");
    // The local player's track: its commands, whatever the phone does.
    ui.set_metadata(&NavUpdate::default(), &aa(2));
    ui.set_media(&playing());
    let local = [UiAction::Media(Cmd::Prev), UiAction::Media(Cmd::Toggle), UiAction::Media(Cmd::Next)];
    assert_eq!(media(targets(&mut ui, w, h, 4)), local);
    assert_eq!(media((0..w as i32).flat_map(|x| tap(&mut ui, x, bar_y)).collect()), local);
    // A local video is the player's too: the same commands (next and previous within its folder's queue), and, as for
    // music, a paused one gives way to the phone's playing music.
    ui.set_media(&MediaView { video: Some(film()), now: Some(now("clip.mkv")), ..playing() });
    assert_eq!(media(targets(&mut ui, w, h, 4)), local, "a video's card");
    assert_eq!(media((0..w as i32).flat_map(|x| tap(&mut ui, x, bar_y)).collect()), local, "and the bar");
    ui.set_media(&MediaView { video: Some(film()), now: Some(NowPlaying { paused: true, ..now("clip.mkv") }), ..playing() });
    assert_eq!(media(targets(&mut ui, w, h, 4)), keys, "paused, while the phone plays: the phone's");
}

#[test]
fn home_media_tile_shows_title_while_playing() {
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    ui.set_screen(Screen::Home);
    ui.set_media(&sources());
    let idle = draw(&mut ui, w, h);
    ui.set_media(&playing());
    let shown = draw(&mut ui, w, h);
    assert_ne!(shown, idle, "no title on the tile");
    // Only the tile (and the bottom bar's source) changed: the status bar above and the next-turn card are the same.
    let (cx, cy, cw, ch) = content_rect(w, h);
    let same = |x: i32, y: i32| px(&shown, w, x as u32, y as u32) == px(&idle, w, x as u32, y as u32);
    assert!((0..cy).all(|y| (0..w as i32).all(|x| same(x, y))), "the status bar changed");
    assert!((cy..cy + ch).all(|y| (0..cx + cw / 2).all(|x| same(x, y))), "the next-turn card changed");
    // Paused, the card keeps the track and its controls (play to resume), as the maintainer asked on the Pi.
    ui.set_media(&MediaView { now: Some(NowPlaying { paused: true, ..now("Blue Monday") }), ..sources() });
    let paused = draw(&mut ui, w, h);
    assert!(paused != idle && paused != shown, "paused: the track, with play in place of pause");
    ui.set_media(&playing());
    let mut buf = draw(&mut ui, w, h);
    ui.set_media(&MediaView { now: Some(NowPlaying { position_ms: 95_000, ..now("Blue Monday") }), ..sources() });
    assert!(ui.render_into(&mut buf), "round 2 (E): the position is on Home's card, its time and bar move");
    ui.set_media(&MediaView { now: Some(NowPlaying { position_ms: 95_400, ..now("Blue Monday") }), ..sources() });
    assert!(!ui.render_into(&mut buf), "the same second: nothing to draw");
}

/// O-11: Media home's tiles: each source opens its page (the UI's own place, then the Library screen), the storage
/// helper's note is a tile but no target. The knob: Back, the chip while there is music, then the tiles.
#[test]
fn sources_tiles_and_notes() {
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    ui.set_screen(Screen::Media);
    assert_eq!(targets(&mut ui, w, h, 8), [UiAction::Home, UiAction::OpenRadio], "no sources: Back and the radio's strip");
    ui.set_media(&MediaView { notes: Vec::new(), ..sources() });
    let plain = draw(&mut ui, w, h);
    ui.set_media(&sources());
    assert_ne!(draw(&mut ui, w, h), plain, "the note is not shown");
    // Three tiles side by side: the card, the stick, the note.
    let (cx, cy, cw, ch) = content_rect(w, h);
    let mid_y = cy + ch * 3 / 5;
    let along: Vec<Vec<UiAction>> = (cx..cx + cw).map(|x| tap(&mut ui, x, mid_y)).collect();
    let open = along.iter().filter(|a| **a == [UiAction::OpenLibrary]).count();
    assert!(open >= 2 * 200, "two source tiles, {open} px across");
    assert!(along[(cw * 5 / 6) as usize].is_empty(), "the note is no target");
    let (back_x, header_y) = header(w, h);
    assert_eq!(tap(&mut ui, back_x, header_y), [UiAction::Home], "Back");
    // The arrows: Back, the radio's strip, then the tiles; the note does nothing.
    assert_eq!(press(&mut ui, &[UiKey::Next, UiKey::Next, UiKey::Next, UiKey::Next, UiKey::Enter]), [UiAction::OpenLibrary]);
    assert_eq!(press(&mut ui, &[UiKey::Next, UiKey::Enter]), []);
    assert_eq!(press(&mut ui, &[UiKey::Back]), [UiAction::Home]);
    // With a track loaded, the chip opens Now Playing.
    ui.set_media(&playing());
    assert_eq!(buttons(&across(&mut ui, w, h, header_y)), [UiAction::Home, UiAction::OpenNowPlaying]);
    // O-14: the first key shows the focus where the taps left it; turned back to Back, then on to the chip.
    assert_eq!(press(&mut ui, &[UiKey::Prev; 8].iter().chain(&[UiKey::Next, UiKey::Enter]).copied().collect::<Vec<_>>()), [UiAction::OpenNowPlaying], "Back, the chip");
}

#[test]
fn browse_tap_folder_enters_tap_file_plays_folder_from_it() {
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    ui.set_media(&sources());
    ui.set_screen(Screen::Browse);
    ui.browse("usb-9f00", Path::new("Music/Album"));
    assert_eq!(column(&mut ui, w, h), [], "loading: no rows yet");
    ui.set_folder(Folder { rel: "Elsewhere".into(), ..album() });
    assert_eq!(column(&mut ui, w, h), [], "a folder not asked for is dropped");
    ui.set_folder(album());
    let hits = column(&mut ui, w, h);
    let into = |name: &str| UiAction::Browse("usb-9f00".into(), Path::new("Music/Album").join(name));
    let songs = ["01 Age of Consent.flac", "02 We All Stand.flac", "03 The Village.flac"];
    // The rows in view (four at 480 lines), then the rest by the keys: Back, Play all, then the rows.
    let expected = [into("Disc 1"), into("Disc 2"), play_from(Some(songs[0])), play_from(Some(songs[1]))];
    assert_eq!(buttons(&hits), expected, "folders enter; a song plays the folder from it");
    let clip = UiAction::Media(Cmd::PlayItems(vec![QItem { source: "usb-9f00".into(), rel: "Music/Album/clip.mkv".into() }], 0));
    assert_eq!(press(&mut ui, &[UiKey::Next; 7].iter().chain(&[UiKey::Enter]).copied().collect::<Vec<_>>()), [clip], "a video plays the folder's videos");
    assert_eq!(press(&mut ui, &[UiKey::Next, UiKey::Enter]), [play_from(Some(songs[2]))]);
    // The header: Back goes up a folder, Play all plays it from the start.
    let (_, header_y) = header(w, h);
    assert_eq!(buttons(&across(&mut ui, w, h, header_y)), [UiAction::Browse("usb-9f00".into(), "Music".into()), play_from(None)]);
    // At a source's root, Back is the source's page (O-11).
    open(&mut ui, &Folder { rel: PathBuf::new(), items: Vec::new(), ..album() });
    assert_eq!(press(&mut ui, &[UiKey::Back]), [UiAction::OpenLibrary]);
    assert_eq!(column(&mut ui, w, h), [], "an empty folder");
}

#[test]
fn browse_keys_reach_rows_and_back_goes_up() {
    let mut ui = shell(800, 480);
    ui.set_media(&playing());
    open(&mut ui, &album());
    // Back, Play all, Now Playing, then the rows.
    assert_eq!(press(&mut ui, &[UiKey::Next, UiKey::Next, UiKey::Enter]), [play_from(None)]);
    assert_eq!(press(&mut ui, &[UiKey::Next, UiKey::Enter]), [UiAction::OpenNowPlaying]);
    assert_eq!(press(&mut ui, &[UiKey::Next, UiKey::Enter]), [UiAction::Browse("usb-9f00".into(), "Music/Album/Disc 1".into())]);
    assert_eq!(press(&mut ui, &[UiKey::Next, UiKey::Next, UiKey::Next, UiKey::Enter]), [play_from(Some("02 We All Stand.flac"))]);
    let clip = UiAction::Media(Cmd::PlayItems(vec![QItem { source: "usb-9f00".into(), rel: "Music/Album/clip.mkv".into() }], 0));
    assert_eq!(press(&mut ui, &[UiKey::Next, UiKey::Enter]), [clip], "a video row");
    assert_eq!(press(&mut ui, &[UiKey::Next, UiKey::Enter]), [play_from(Some("03 The Village.flac"))], "the last row");
    assert_eq!(press(&mut ui, &[UiKey::Next, UiKey::Enter]), [UiAction::Home], "R114: then the rail's keys");
    assert_eq!(press(&mut ui, &[UiKey::Back]), [UiAction::Browse("usb-9f00".into(), "Music".into())]);
    assert_eq!(press(&mut ui, &[UiKey::Menu]), [UiAction::Home]);
    // Now Playing's Back returns to the folder; the queue's to Now Playing.
    ui.set_screen(Screen::NowPlaying);
    assert_eq!(press(&mut ui, &[UiKey::Back]), [UiAction::Browse("usb-9f00".into(), "Music/Album".into())]);
    ui.set_screen(Screen::Queue);
    assert_eq!(press(&mut ui, &[UiKey::Back]), [UiAction::OpenNowPlaying]);
}

/// The distinct actions met tapping the page area row by row, every `step` pixels; seeks count as one.
fn targets(ui: &mut Ui, w: u32, h: u32, step: usize) -> Vec<UiAction> {
    targets_in(ui, content_rect(w, h), step)
}

/// Every action a tap gives in the rectangle `(x, y, w, h)`, in the order a scan down and across first meets them.
fn targets_in(ui: &mut Ui, (cx, cy, cw, ch): (i32, i32, i32, i32), step: usize) -> Vec<UiAction> {
    let mut seen: Vec<UiAction> = Vec::new();
    for y in (cy..cy + ch).step_by(step) {
        for x in (cx..cx + cw).step_by(step) {
            for a in tap(ui, x, y).into_iter().map(same_seek) {
                if !seen.contains(&a) {
                    seen.push(a);
                }
            }
        }
    }
    seen
}

fn same_seek(a: UiAction) -> UiAction {
    match a {
        UiAction::Media(Cmd::Seek(_)) => UiAction::Media(Cmd::Seek(0)),
        // w1-dsp: a DSP slider is one target too, whatever value a point on it gives.
        UiAction::SetSetting(SettingChange::Dsp(oneauto_dsp::Cmd::Set(f, _))) => UiAction::SetSetting(SettingChange::Dsp(oneauto_dsp::Cmd::Set(f, 0.0))),
        a => a,
    }
}

#[test]
fn now_playing_buttons_send_cmds() {
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    ui.set_media(&playing());
    ui.set_screen(Screen::NowPlaying);
    let m = UiAction::Media;
    assert_eq!(
        targets(&mut ui, w, h, 8),
        [UiAction::OpenMedia, UiAction::OpenQueue, m(Cmd::Seek(0)), m(Cmd::Shuffle(true)), m(Cmd::Prev), m(Cmd::Toggle), m(Cmd::Next), m(Cmd::Repeat(Repeat::All))]
    );
    // The toggles say what the next tap does.
    ui.set_media(&MediaView { now: Some(NowPlaying { shuffle: true, repeat: Repeat::All, ..now("Blue Monday") }), ..sources() });
    // Back, Queue, the seek bar (O-14: Enter holds it, Left and Right then seek ten seconds, Enter lets go), then the
    // controls.
    assert_eq!(press(&mut ui, &[UiKey::Next, UiKey::Next, UiKey::Next, UiKey::Enter, UiKey::Right, UiKey::Left, UiKey::Enter]), [m(Cmd::Seek(93_000)), m(Cmd::Seek(73_000))]);
    assert_eq!(press(&mut ui, &[UiKey::Next, UiKey::Enter]), [m(Cmd::Shuffle(false))]);
    assert_eq!(press(&mut ui, &[UiKey::Next, UiKey::Next, UiKey::Next, UiKey::Next, UiKey::Enter]), [m(Cmd::Repeat(Repeat::One))]);
    ui.set_media(&MediaView { now: Some(NowPlaying { repeat: Repeat::One, ..now("Blue Monday") }), ..sources() });
    assert_eq!(press(&mut ui, &[UiKey::Enter, UiKey::Prev, UiKey::Enter, UiKey::Prev, UiKey::Enter, UiKey::Prev, UiKey::Enter]), [m(Cmd::Repeat(Repeat::Off)), m(Cmd::Next), m(Cmd::Toggle), m(Cmd::Prev)]);
    assert_eq!(press(&mut ui, &[UiKey::Prev, UiKey::Prev, UiKey::Prev, UiKey::Enter]), [UiAction::OpenQueue]);
    // Nothing loaded: no seek bar.
    ui.set_media(&sources());
    assert!(!targets(&mut ui, w, h, 8).contains(&m(Cmd::Seek(0))));
}

#[test]
fn seek_bar_tap_maps_to_ms() {
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    ui.set_media(&playing());
    ui.set_screen(Screen::NowPlaying);
    let seek = |a: &UiAction| match a {
        UiAction::Media(Cmd::Seek(ms)) => Some(*ms),
        _ => None,
    };
    // O-11: the bar is in the right column, beside the art.
    let ys: Vec<i32> = (0..h as i32).filter(|&y| tap(&mut ui, w as i32 * 3 / 4, y).iter().any(|a| seek(a).is_some())).collect();
    assert!(ys.len() >= 64, "the bar's touch area is {} px tall", ys.len());
    let y = ys[ys.len() / 2];
    let along: Vec<(i32, u64)> = (0..w as i32).filter_map(|x| tap(&mut ui, x, y).iter().find_map(seek).map(|ms| (x, ms))).collect();
    let (first, last) = (along[0], along[along.len() - 1]);
    assert!(along.windows(2).all(|p| p[0].1 <= p[1].1), "later along the bar is later in the track");
    assert!(first.1 < 449_000 / 100 && last.1 > 449_000 * 99 / 100, "{first:?} {last:?}");
    let mid = along[along.len() / 2].1;
    assert!(mid.abs_diff(449_000 / 2) < 449_000 / 100, "the middle is {mid} ms");
    // A drag seeks once, where it is released.
    let (a, b) = (along[along.len() / 4].0, along[along.len() * 3 / 4].0);
    ui.input(UiInput::Pointer { x: a, y, down: true });
    for x in a..=b {
        ui.input(UiInput::Move { x, y });
    }
    ui.input(UiInput::Pointer { x: b, y, down: false });
    let drag = ui.take_actions();
    assert_eq!(drag.len(), 1, "{drag:?}");
    let at = seek(&drag[0]).unwrap();
    assert!(at.abs_diff(449_000 * 3 / 4) < 449_000 / 50, "released at 3/4, sought to {at} ms");
}

#[test]
fn queue_tap_jumps() {
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    let queue: Vec<QItem> = (1..=3).map(|i| QItem { source: "internal".into(), rel: format!("Album/{i:02} Song.flac").into() }).collect();
    ui.set_media(&MediaView { queue: queue.clone(), current: 1, bad: vec![queue[2].clone()], ..playing() });
    ui.set_screen(Screen::Queue);
    let hits = column(&mut ui, w, h);
    let jump = |i| UiAction::Media(Cmd::Jump(i));
    assert_eq!(buttons(&hits), [jump(0), jump(1), jump(2)], "a bad file can still be tapped");
    // Back, Save (R161), the chip (O-11), then the rows.
    assert_eq!(press(&mut ui, &[UiKey::Next, UiKey::Next, UiKey::Next, UiKey::Next, UiKey::Next, UiKey::Enter]), [jump(1)]);
    let (back_x, header_y) = header(w, h);
    assert_eq!(tap(&mut ui, back_x, header_y), [UiAction::OpenNowPlaying], "Back");
}

/// The Now Playing page redraws when the shown second changes, not for every position update.
#[test]
fn position_redraws_once_a_second() {
    let mut ui = shell(800, 480);
    let mut buf = vec![0u8; 800 * 480 * 4];
    ui.set_screen(Screen::NowPlaying);
    let at = |ms| MediaView { now: Some(NowPlaying { position_ms: ms, ..now("Blue Monday") }), ..sources() };
    ui.set_media(&at(83_000));
    assert!(ui.render_into(&mut buf));
    for ms in [83_100, 83_500, 83_999] {
        ui.set_media(&at(ms));
        assert!(!ui.render_into(&mut buf), "{ms} ms: the same second");
    }
    ui.set_media(&at(84_000));
    assert!(ui.render_into(&mut buf), "a new second");
}

/// R40: every button, card, key and row on every screen is at least 64 px each way, in both themes, at the four
/// screen sizes.
#[test]
fn touch_targets_at_least_64px() {
    let queue: Vec<QItem> = (1..=3).map(|i| QItem { source: "internal".into(), rel: format!("{i}.flac").into() }).collect();
    // The themes share the targets' geometry: Race at one size, OneAuto at all four.
    for (theme, w, h) in [("oneauto", 800u32, 480u32), ("oneauto", 1024, 600), ("oneauto", 1280, 720), ("oneauto", 1920, 1080), ("race", 800, 480)] {
        {
            let mut ui = shell(w, h);
            ui.set_settings(&Settings { core: if theme == "race" { "race" } else { "main" }.into(), scheme: if theme == "race" { "race" } else { "amber" }.into(), ..Default::default() }, false);
            ui.set_media(&MediaView { queue: queue.clone(), ..playing() });
            let screens = [
                (Screen::Home, false), (Screen::Home, true), (Screen::Media, false), (Screen::Browse, false), (Screen::NowPlaying, false), (Screen::Queue, false),
                (Screen::Diagnostics, false), (Screen::Phone, true), (Screen::Vehicle, false), (Screen::Connect, false),
                (Screen::ConnectWired, false), (Screen::ConnectWireless, false), (Screen::Apps, false), (Screen::Drive, true),
                (Screen::Video, true), (Screen::Equaliser, false), (Screen::Speakers, false),
            ];
            // Settings' taps change the page under a scan (a tile opens its group): its targets are measured where the
            // knob outlines them, in every section and on its home (a segment, a chip and a swatch by the sizes of
            // ui::tests::settings_groups_hold_every_row_once).
            for (g, sections) in [5, 6, 3, 3, 5, 2, 4].into_iter().enumerate() {
                for s in 0..sections {
                    settings_at(&mut ui, g, s);
                    // The rail's keys are outlined inside their slots (the touch-target scan measures them on other pages).
                    for (name, at, _) in ui.focus_map().into_iter().filter(|s| !s.0.starts_with("Rail") && s.0 != "Voice") {
                        let (_, _, aw, ah) = at.unwrap_or_else(|| panic!("{theme} {w}x{h} Settings {g} {s}: {name} not drawn"));
                        assert!(aw >= 63.5 && ah >= 63.5, "{theme} {w}x{h} Settings {g} {s}: {name} is {aw}x{ah}");
                    }
                }
            }
            // b2-split: the side beside the projection, in Split and Strip.
            let sides = [LayoutMode::Shell, LayoutMode::Split, LayoutMode::Strip].map(|l| (Screen::Projection, true, l));
            for (screen, phone, layout) in screens.into_iter().map(|(s, p)| (s, p, LayoutMode::Full)).chain(sides) {
                ui.set_layout((layout != LayoutMode::Full).then(|| ProjectionLayout::new(layout, (w, h))));
                ui.set_phone(phone);
                match screen {
                    Screen::Browse => open(&mut ui, &album()),
                    Screen::Video => {
                        ui.set_media(&MediaView { video: Some(film()), queue: queue.clone(), ..playing() });
                        ui.set_screen(Screen::Video);
                        tap(&mut ui, w as i32 / 2, h as i32 / 3); // the controls up
                    }
                    s => ui.set_screen(s),
                }
                // Lines across and down at every tenth of the screen, sampled every 2 px: each run of one action is a target.
                let lines = (0..10).map(|i| (i * 10 + 5) as f32 / 100.0);
                let down = lines.clone().map(|f| (0..h as i32).step_by(2).map(|y| ((w as f32 * f) as i32, y)).collect::<Vec<_>>());
                let across = lines.map(|f| (0..w as i32).step_by(2).map(|x| (x, (h as f32 * f) as i32)).collect::<Vec<_>>());
                for line in down.chain(across) {
                    let mut hit = |x, y| {
                        let a = tap(&mut ui, x, y).into_iter().next().map(same_seek);
                        if a == Some(UiAction::Vehicle(oneauto_obd::run::Command::ReadCodes)) {
                            ui.set_screen(Screen::Home); ui.set_screen(screen); // Codes opened its panel: close it
                        }
                        if ui.entry_text().is_some() {
                            ui.input(UiInput::Key(UiKey::Back)); // the queue's Save brought the keyboard up: put it away
                        }
                        // fx-dsp: the top row's Presets, Reset or Advanced opened a panel or a view (no action): Back
                        // closes it (else it is the page's Back, its action dropped). Not the page made again, which
                        // cost 30 ms each time.
                        if matches!(screen, Screen::Equaliser | Screen::Speakers) && a.is_none() && y < page_rect(PageKind::Tall, w, h).1 + top_h(h) + 1 {
                            ui.input(UiInput::Key(UiKey::Back));
                            ui.take_actions();
                        }
                        if screen == Screen::Video && !ui.controls_shown() {
                            tap(&mut ui, w as i32 / 2, h as i32 / 3); // O-13: a tap on the picture hid them: up again
                        }
                        a
                    };
                    let hits: Vec<Option<UiAction>> = line.iter().map(|&(x, y)| hit(x, y)).collect();
                    for run in hits.chunk_by(|a, b| a == b).filter(|r| r[0].is_some()) {
                        let at = line[(run.as_ptr() as usize - hits.as_ptr() as usize) / std::mem::size_of::<Option<UiAction>>()];
                        assert!(run.len() * 2 >= 64, "{theme} {screen:?} {w}x{h}: {:?} is {} px from {at:?}", run[0], run.len() * 2);
                    }
                }
            }
        }
    }
}

/// Tier 2 (w2-ui-shell): before `load_shell` the UI is the text splash and nothing more (no icons, no Race
/// fonts), whatever screen is asked for; the projection is transparent. The boot animation then plays over the
/// splash, about 30 frames a second and no more, and the shell shows once it ends.
#[test]
fn shell_is_tier_two_and_the_boot_animation_ends() {
    std::thread::spawn(|| {
        let (w, h) = (800, 480);
        let mut ui = Ui::new(w, h);
        let splash = draw(&mut ui, w, h);
        ui.set_screen(Screen::Home);
        assert_eq!(draw(&mut ui, w, h), splash, "Home before tier 2: still the splash");
        assert!(!ui.shell_loaded() && !fonts_registered(), "nothing of the shell before it is asked for");
        assert_eq!(column(&mut ui, w, h), [], "no targets on the splash");
        ui.input(UiInput::Key(UiKey::Next));
        ui.input(UiInput::Key(UiKey::Enter));
        assert_eq!(ui.take_actions(), [], "no keys to buttons not drawn");
        ui.load_shell(true);
        assert!(ui.shell_loaded() && fonts_registered() && !ui.shell_ready());
        let mut buf = vec![0u8; (w * h * 4) as usize];
        let (start, mut frames) = (std::time::Instant::now(), 0);
        while !ui.shell_ready() {
            frames += usize::from(ui.render_into(&mut buf));
            std::thread::sleep(std::time::Duration::from_millis(4));
            assert!(start.elapsed().as_millis() < BOOT_MS as u128 + 500, "the boot never ended");
        }
        assert!((10..=36).contains(&frames), "{frames} frames in {BOOT_MS} ms");
        assert!(!ui.render_into(&mut buf), "the last drew the shell; then nothing: no animation left running");
        assert_ne!(draw(&mut ui, w, h), splash, "the shell is up");
        assert!(!column(&mut ui, w, h).is_empty());
    })
    .join()
    .unwrap();
}

/// Nothing repaints during the projection: the clock, the phone, the wireless side, Android Auto's status and the
/// player all change the shell, which isn't there.
#[test]
fn projection_draws_nothing_when_the_shell_changes() {
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    let mut buf = vec![0u8; (w * h * 4) as usize];
    ui.set_screen(Screen::Projection);
    ui.render_into(&mut buf);
    assert!(!ui.render_into(&mut buf));
    ui.tick(1_795_893_840);
    ui.tick(1_795_893_840 + 3600);
    ui.set_phone(true);
    ui.set_wireless(&WirelessState::Projecting, None);
    ui.set_audio_line("audio: USB Audio DAC (usb) 48000 Hz S32_LE bit-perfect");
    let aa = MediaUpdate { playback: Some(Playback { state: Some(2), source: Some("Spotify".into()), ..Default::default() }), track: None };
    ui.set_metadata(&NavUpdate { guidance: Some(true), next_turn: Some(Default::default()), ..Default::default() }, &aa);
    ui.set_media(&playing());
    ui.set_settings(&Settings { volume: 30, night: true, ..Default::default() }, false);
    ui.set_muted(false);
    assert!(!ui.render_into(&mut buf), "a frame drawn over the phone's video");
    // O-21: but the volume, which Android Auto doesn't show, draws over it for a moment.
    ui.set_muted(true);
    assert!(ui.render_into(&mut buf), "the volume overlay");
    ui.controls_tick(std::time::Instant::now() + VOLUME_FOR);
    assert!(ui.render_into(&mut buf), "and its going");
    assert!(!ui.render_into(&mut buf));
    // b2-split: the side shows those beside the video in Split; back in Full, nothing again.
    ui.set_layout(Some(ProjectionLayout::new(LayoutMode::Split, (w, h))));
    assert!(ui.render_into(&mut buf), "the side");
    ui.tick(1_795_893_840 + 7200);
    assert!(ui.render_into(&mut buf), "the side's clock");
    ui.set_layout(None);
    ui.render_into(&mut buf);
    assert!(buf.as_chunks::<4>().0.iter().all(|p| p[3] == 0), "Full: all of it transparent again");
    ui.tick(1_795_893_840 + 10_800);
    assert!(!ui.render_into(&mut buf), "Full: nothing over the video");
    ui.set_screen(Screen::Home);
    assert!(ui.render_into(&mut buf), "Home shows it all");
}

/// b2-split: in Split and Strip the projection's region stays clear for the video (transparent, no target), and the
/// shell's side beside it (opaque) holds every target: play/pause and next (the phone's music, as nothing local
/// plays), Home and Full. In both themes at 800×480 and 1920×1080.
#[test]
fn split_and_strip_put_the_side_beside_the_video() {
    let want = [UiAction::PhoneKey(85), UiAction::PhoneKey(87), UiAction::Home, UiAction::FullScreen];
    for theme in ["oneauto", "race"] {
        for (w, h) in [(800u32, 480u32), (1920, 1080)] {
            for mode in [LayoutMode::Split, LayoutMode::Strip] {
                let mut ui = shell(w, h);
                ui.set_settings(&Settings { core: if theme == "race" { "race" } else { "main" }.into(), scheme: if theme == "race" { "race" } else { "amber" }.into(), aa_layout: mode, ..Default::default() }, false);
                ui.set_phone(true);
                ui.set_screen(Screen::Projection);
                let region = ProjectionLayout::new(mode, (w, h)).region;
                ui.set_layout(Some(ProjectionLayout::new(mode, (w, h))));
                let side = beside(region, (w, h)).expect("a side");
                let buf = draw(&mut ui, w, h);
                for (x, y) in (0..h).step_by(7).flat_map(|y| (0..w).step_by(7).map(move |x| (x, y))) {
                    let alpha = px(&buf, w, x, y)[3];
                    assert_eq!(alpha, if region.contains(x as i32, y as i32) { 0 } else { 255 }, "{theme} {mode:?} {w}x{h}: ({x}, {y})");
                }
                let mut raised = Vec::new();
                for (x, y) in (0..h as i32).step_by(8).flat_map(|y| (0..w as i32).step_by(8).map(move |x| (x, y))) {
                    for a in tap(&mut ui, x, y) {
                        assert!(side.contains(x, y), "{theme} {mode:?} {w}x{h}: {a:?} at ({x}, {y}), over the video");
                        if !raised.contains(&a) {
                            raised.push(a);
                        }
                    }
                }
                assert_eq!(raised, want, "{theme} {mode:?} {w}x{h}");
            }
        }
    }
}

/// b2-split, the maintainer's default: Android Auto inside the shell. The projection's region is the page area (beside the
/// rail, under the status bar, to the screen's foot: no bottom bar, the 800x480 height is short) and stays clear for
/// the video; the rail and the status bar stay, opaque around it, and the rail's keys work: Auto is Full now (the
/// projection on the whole screen for now). Both themes, both sizes; the knob walks the rail after Menu.
#[test]
fn inside_the_shell_the_video_takes_the_page_area() {
    let want = [UiAction::Home, UiAction::FullScreen, UiAction::OpenMedia, UiAction::OpenPhone, UiAction::OpenVehicle, UiAction::OpenApps, UiAction::PhoneKey(84)];
    assert_eq!(Settings::default().aa_layout, LayoutMode::Shell);
    for theme in ["oneauto", "race"] {
        for (w, h) in [(800u32, 480u32), (1920, 1080)] {
            let mut ui = shell(w, h);
            ui.set_settings(&Settings { core: if theme == "race" { "race" } else { "main" }.into(), scheme: if theme == "race" { "race" } else { "amber" }.into(), ..Default::default() }, false);
            ui.set_phone(true);
            ui.set_screen(Screen::Projection);
            let layout = ProjectionLayout::new(LayoutMode::Shell, (w, h));
            let (x, y, pw, ph) = page_rect(PageKind::Tall, w, h);
            assert_eq!((layout.region.x, layout.region.y, layout.region.w, layout.region.h), (x, y, pw as u32 & !1, ph as u32 & !1));
            ui.set_layout(Some(layout));
            let buf = draw(&mut ui, w, h);
            let region = layout.region;
            for (x, y) in (0..h).step_by(5).flat_map(|y| (0..w).step_by(5).map(move |x| (x, y))) {
                if region.contains(x as i32, y as i32) {
                    assert_eq!(px(&buf, w, x, y)[3], 0, "{theme} {w}x{h}: ({x}, {y}) over the video");
                }
            }
            let m = metrics(h);
            let rail_x = (m.pad + m.rail_w / 2.0) as u32;
            assert!((m.pad as u32 + 4..h - m.pad as u32 - 4).all(|y| px(&buf, w, rail_x, y)[3] == 255), "{theme} {w}x{h}: the rail");
            let mut raised = Vec::new();
            for (x, y) in (0..h as i32).step_by(8).flat_map(|y| (0..w as i32).step_by(8).map(move |x| (x, y))) {
                for a in tap(&mut ui, x, y) {
                    assert!(!region.contains(x, y), "{theme} {w}x{h}: {a:?} at ({x}, {y}), over the video");
                    if !raised.contains(&a) {
                        raised.push(a);
                    }
                }
            }
            assert_eq!(raised, want, "{theme} {w}x{h}");
            assert_eq!(press(&mut ui, &[UiKey::Menu]), [], "Menu: the knob to the rail");
            assert!(ui.holds_knob());
            assert_eq!(press(&mut ui, &[UiKey::Next, UiKey::Enter]), [UiAction::FullScreen], "Home, then Auto: Full");
        }
    }
}

/// Inside the shell the core's own way around stays around the projection: the region is the page area app.slint leaves
/// (Cockpit's dock, Editorial's tabs, Mosaic's column), clear for the video, and the way around's keys work outside it.
#[test]
fn inside_the_shell_each_core_keeps_its_way_around() {
    use oneauto::ui::Nav;
    for core in ["cockpit", "editorial", "mosaic"] {
        for (w, h) in [(800u32, 480u32), (1920, 1080)] {
            let mut ui = shell(w, h);
            ui.set_settings(&Settings { core: core.into(), ..Default::default() }, false);
            ui.set_phone(true);
            ui.set_screen(Screen::Projection);
            let layout = ProjectionLayout::with_nav(Nav::of(core), LayoutMode::Shell, (w, h));
            ui.set_layout(Some(layout));
            let (buf, region) = (draw(&mut ui, w, h), layout.region);
            // The page area's edges are the region's (it is the page area, its size made even).
            let (x, y, pw, ph) = oneauto::ui::page_rect_nav(Nav::of(core), PageKind::Tall, w, h);
            assert_eq!((region.x, region.y), (x, y), "{core} {w}x{h}");
            for (x, y) in (0..h).step_by(5).flat_map(|y| (0..w).step_by(5).map(move |x| (x, y))) {
                if region.contains(x as i32, y as i32) {
                    assert_eq!(px(&buf, w, x, y)[3], 0, "{core} {w}x{h}: ({x}, {y}) over the video");
                }
            }
            let mut raised = Vec::new();
            for (x, y) in (0..h as i32).step_by(8).flat_map(|y| (0..w as i32).step_by(8).map(move |x| (x, y))) {
                for a in tap(&mut ui, x, y) {
                    assert!(!region.contains(x, y), "{core} {w}x{h}: {a:?} at ({x}, {y}), over the video");
                    if !raised.contains(&a) {
                        raised.push(a);
                    }
                }
            }
            for a in [UiAction::Home, UiAction::FullScreen, UiAction::OpenMedia, UiAction::OpenPhone, UiAction::OpenApps] {
                assert!(raised.contains(&a), "{core} {w}x{h}: {a:?} not reachable on the way around; got {raised:?}");
            }
            assert!(pw as u32 >= region.w && ph as u32 >= region.h);
        }
    }
}

/// b2-split: the knob and the side. In the projection the knob is the phone's (input::keys); Menu gives it to the side
/// (its first control outlined), whose controls it then walks; Enter presses, Back gives it back to the phone, and
/// Menu from the side goes Home. A touch beside the video, a change of layout, or the projection starting again gives
/// it back too. In Full, Menu goes Home at once, as before.
#[test]
fn menu_gives_the_side_the_knob_and_back_returns_it() {
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    ui.set_phone(true);
    ui.set_screen(Screen::Projection);
    assert_eq!(press(&mut ui, &[UiKey::Menu]), [UiAction::Home], "Full: Home at once");
    assert!(!ui.holds_knob());
    let split = Some(ProjectionLayout::new(LayoutMode::Split, (w, h)));
    ui.set_layout(split);
    let plain = draw(&mut ui, w, h);
    assert!(!ui.holds_knob(), "the phone's until Menu");
    assert_eq!(press(&mut ui, &[UiKey::Menu]), []);
    assert!(ui.holds_knob());
    assert_ne!(draw(&mut ui, w, h), plain, "the outline");
    assert_eq!(press(&mut ui, &[UiKey::Enter]), [UiAction::PhoneKey(85)], "play/pause first");
    assert_eq!(press(&mut ui, &[UiKey::Next, UiKey::Next, UiKey::Enter]), [UiAction::Home]);
    assert_eq!(press(&mut ui, &[UiKey::Next, UiKey::Enter]), [UiAction::FullScreen]);
    assert_eq!(press(&mut ui, &[UiKey::Back]), [], "Back: to the phone");
    assert!(!ui.holds_knob());
    assert_eq!(draw(&mut ui, w, h), plain, "no outline left");
    assert_eq!(press(&mut ui, &[UiKey::Menu, UiKey::Menu]), [UiAction::Home], "Menu from the side: Home");
    let back: [&dyn Fn(&mut Ui); 3] = [
        &|ui: &mut Ui| assert_eq!(tap(ui, 610, 20), [], "a touch beside the video, on no target"),
        &|ui: &mut Ui| ui.set_layout(Some(ProjectionLayout::new(LayoutMode::Strip, (w, h)))),
        &|ui: &mut Ui| {
            ui.set_screen(Screen::Home);
            ui.set_screen(Screen::Projection);
        },
    ];
    for give_back in back {
        ui.set_layout(split);
        let _ = draw(&mut ui, w, h);
        press(&mut ui, &[UiKey::Menu]);
        assert!(ui.holds_knob());
        give_back(&mut ui);
        assert!(!ui.holds_knob());
    }
}

/// The clock redraws once a minute, not each second; the theme switches the whole look and back.
#[test]
fn clock_once_a_minute_and_the_theme_switches() {
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    ui.set_settings(&Settings::default(), false);
    ui.set_screen(Screen::Home);
    let t = 1_795_893_840; // a whole minute
    ui.tick(t);
    let mut buf = draw(&mut ui, w, h);
    for s in 1..60 {
        ui.tick(t + s);
        assert!(!ui.render_into(&mut buf), "{s} s: the same minute");
    }
    ui.tick(t + 60);
    assert!(ui.render_into(&mut buf), "a new minute");
    let calm = draw(&mut ui, w, h);
    ui.set_settings(&Settings { core: "race".into(), scheme: "race".into(), ..Default::default() }, false);
    let race = draw(&mut ui, w, h);
    assert_ne!(race, calm);
    ui.set_settings(&Settings::default(), false);
    let back = draw(&mut ui, w, h);
    let diff: Vec<(u32, u32)> = (0..w * h).filter(|i| px(&back, w, i % w, i / w) != px(&calm, w, i % w, i / w)).map(|i| (i % w, i / w)).collect();
    assert!(diff.is_empty(), "and back: {} px differ, from {:?} to {:?}", diff.len(), diff.iter().min(), diff.iter().max());
}

/// Android Auto's connect flow: the choice between wireless and a cable; each way's Back returns to it; the
/// wireless way's Pair phone opens the pairing window, and the pairing panel shows over it.
#[test]
fn connect_flow_targets() {
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    ui.set_screen(Screen::Connect);
    assert_eq!(targets(&mut ui, w, h, 8), [UiAction::OpenConnectWireless, UiAction::OpenConnectWired]);
    assert_eq!(press(&mut ui, &[UiKey::Next, UiKey::Enter, UiKey::Next, UiKey::Enter]), [UiAction::OpenConnectWireless, UiAction::OpenConnectWired]);
    ui.set_screen(Screen::ConnectWired);
    assert_eq!(targets(&mut ui, w, h, 8), [UiAction::OpenConnect]);
    ui.set_screen(Screen::ConnectWireless);
    assert_eq!(targets(&mut ui, w, h, 8), [UiAction::PairPhone, UiAction::OpenConnect]);
    let page = draw(&mut ui, w, h);
    ui.set_wireless(&pairing(None), None);
    assert_ne!(draw(&mut ui, w, h), page, "the pairing panel");
    assert_eq!(buttons(&column(&mut ui, w, h)), [UiAction::CancelPairing], "the panel's Cancel, and nothing under it");
    ui.set_wireless(&pairing(Some(4821)), None);
    ui.set_screen(Screen::Vehicle);
    draw(&mut ui, w, h);
    std::thread::sleep(CONFIRM_GUARD);
    let (cx, cy, cw, ch) = content_rect(w, h);
    assert!(matches!(tap(&mut ui, cx + cw * 28 / 100, cy + ch * 80 / 100)[..], [UiAction::ConfirmPairing(_, true)]), "a code is answered on any page");
}

/// seam(session): the phone's own name (its service discovery's make and model) replaces "Android phone" on Home's
/// card and in the status bar; the same name again draws nothing.
#[test]
fn the_phone_is_named() {
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    ui.set_screen(Screen::Home);
    ui.set_phone(true);
    let unnamed = draw(&mut ui, w, h);
    ui.set_phone_name("Pixel 9");
    let mut buf = vec![0u8; (w * h * 4) as usize];
    assert!(ui.render_into(&mut buf), "the name is drawn");
    assert_ne!(buf, unnamed);
    ui.set_phone_name("Pixel 9");
    assert!(!ui.render_into(&mut buf), "the same name draws nothing");
}

fn phone(name: &str, address: &str, connected: bool) -> aa_wireless::Phone {
    aa_wireless::Phone { name: name.into(), address: address.into(), connected, ..Default::default() }
}

/// The maintainer: several phones, and a choice among the paired ones (round 2: each row has its own Connect and Forget,
/// and says whether the phone is on Bluetooth only or runs Android Auto, and how). Rows: Connect (or Open, for the phone
/// running Android Auto), Music (O-3: "Use for music"), then Forget, which asks first (Forget, or Keep). Settings ›
/// Phone and wireless reaches the page.
#[test]
fn paired_phones_on_the_phone_page() {
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    ui.set_screen(Screen::Phone);
    let empty = page_px(&mut ui, w, h);
    let (a, b) = ("AA:AA:AA:AA:AA:01", "BB:BB:BB:BB:BB:02");
    ui.set_paired(&[phone("Pixel 9", a, true), phone("realme RMX3851", b, false)]);
    let listed = page_px(&mut ui, w, h);
    assert_ne!(listed, empty, "the list is drawn");
    // Each row's Connect is a tap target of its own, at least 64 px each way (the touch-target scan leaves this page's
    // rows out: Forget changes what the row's buttons mean).
    let (cx, cy, cw, _) = content_rect(w, h);
    let (connect, row0) = (cx + cw - 20 - 39 - 84 * 2, cy + 20 + 30 + 32);
    let tall = (0..h as i32).filter(|&y| tap(&mut ui, connect, y) == [UiAction::ConnectPhone(a.into())]).count();
    let wide = (0..w as i32).filter(|&x| tap(&mut ui, x, row0) == [UiAction::ConnectPhone(a.into())]).count();
    assert!(tall >= 64 && wide >= 64, "Connect is {wide}x{tall}");
    assert_eq!(tap(&mut ui, connect, row0 + 70), [UiAction::ConnectPhone(b.into())], "the second row's");
    assert_eq!(tap(&mut ui, connect + 84, row0), [UiAction::UseForMusic(a.into(), false)], "Music on: off");
    // The knob: Connect (the left card), Pair phone, then each row's Connect, Music and Forget (then the tabs, w1-calls).
    assert_eq!(press(&mut ui, &[UiKey::Next, UiKey::Next, UiKey::Next, UiKey::Enter]), [UiAction::ConnectPhone(a.into())]);
    assert_eq!(press(&mut ui, &[UiKey::Next, UiKey::Enter]), [UiAction::UseForMusic(a.into(), false)]);
    assert_eq!(press(&mut ui, &[UiKey::Next, UiKey::Next, UiKey::Enter]), [UiAction::ConnectPhone(b.into())]);
    assert_eq!(press(&mut ui, &[UiKey::Next, UiKey::Next, UiKey::Enter]), [], "Forget only asks");
    assert_ne!(page_px(&mut ui, w, h), listed, "the question is drawn");
    assert_eq!(press(&mut ui, &[UiKey::Enter]), [], "Keep: nothing forgotten");
    assert_eq!(press(&mut ui, &[UiKey::Enter]), [], "asked again");
    assert_eq!(press(&mut ui, &[UiKey::Prev, UiKey::Prev, UiKey::Enter]), [UiAction::ForgetPhone(b.into())], "Forget");
    // By touch: Forget, then Forget again, on the first row.
    let forget = connect + 84 * 2;
    assert_eq!(tap(&mut ui, forget, row0), [], "Forget asks");
    assert_eq!(tap(&mut ui, connect, row0), [UiAction::ForgetPhone(a.into())], "Forget, where Connect was");
    // The phone running Android Auto over Wi-Fi: Open, back to the projection.
    ui.set_phone(true);
    ui.set_phone_link(true);
    ui.set_paired(&[aa_wireless::Phone { aa: true, ..phone("Pixel 9", a, true) }]);
    assert_eq!(tap(&mut ui, connect, row0), [UiAction::BackToAndroidAuto], "Open");
    // From Settings › Phone & Android Auto › Phones: the same cards, the same buttons (Open, Music, Forget).
    ui.set_settings(&Settings::default(), false);
    settings_at(&mut ui, 2, 0);
    for a in [UiAction::BackToAndroidAuto, UiAction::UseForMusic(a.into(), false)] {
        assert!(find_setting(&mut ui, w, h, &a).is_some(), "Settings › Phones: {a:?}");
    }
    // The knob (shown again where the taps left it, on Pair phone): Pair phone, then the cards.
    assert_eq!(press(&mut ui, &[UiKey::Next, UiKey::Next, UiKey::Enter]), [UiAction::BackToAndroidAuto]);
}

/// Round 2: a paired phone on Bluetooth but not projecting: Home's Android Auto card offers "Connect <name>
/// wirelessly" as its main button, and shows the Connect's progress or why it failed.
#[test]
fn home_connects_a_nearby_phone() {
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    ui.set_screen(Screen::Home);
    let (cx, cy, cw, ch) = content_rect(w, h);
    let card = |ui: &mut Ui| tap(ui, cx + cw / 4, cy + ch / 2);
    assert_eq!(card(&mut ui), [UiAction::OpenConnect], "no phone nearby: the way to connect one");
    let plain = page_px(&mut ui, w, h);
    ui.set_paired(&[phone("Pixel 9", "AA:AA:AA:AA:AA:01", false), phone("realme RMX3851", "BB:BB:BB:BB:BB:02", true)]);
    assert_eq!(card(&mut ui), [UiAction::ConnectPhone("BB:BB:BB:BB:BB:02".into())], "the phone on Bluetooth");
    let offered = page_px(&mut ui, w, h);
    assert_ne!(offered, plain, "the offer is drawn");
    assert_eq!(press(&mut ui, &[UiKey::Next, UiKey::Enter]), [UiAction::ConnectPhone("BB:BB:BB:BB:BB:02".into())], "the knob's first stop");
    ui.set_paired(&[aa_wireless::Phone { progress: "Couldn't connect: out of range, or its Bluetooth is off".into(), ..phone("realme RMX3851", "BB:BB:BB:BB:BB:02", true) }]);
    assert_ne!(page_px(&mut ui, w, h), offered, "the reason is drawn");
    ui.set_phone(true);
    assert_eq!(card(&mut ui), [UiAction::BackToAndroidAuto], "projecting: no offer");
}

/// Round 2: each paired phone says plainly where it is: on Bluetooth only, running Android Auto (and how), connecting,
/// or why it couldn't connect; the reason in full under the list.
#[test]
fn paired_phone_states() {
    let p = |connected, aa, progress: &str| aa_wireless::Phone { name: "realme RMX3851".into(), address: "AA".into(), connected, aa, progress: progress.into(), ..Default::default() };
    // (phone, session, over the air) -> (status, action)
    assert_eq!(paired_state(&p(true, false, ""), false, false), ("Bluetooth connected".into(), "Connect"));
    assert_eq!(paired_state(&p(false, false, ""), false, false), ("Not connected".into(), "Connect"));
    assert_eq!(paired_state(&p(true, true, ""), true, true), ("Android Auto · wireless".into(), "Open"));
    assert_eq!(paired_state(&p(true, false, "Connecting: Bluetooth"), false, false), ("Connecting: Bluetooth".into(), "Connect"));
    assert_eq!(paired_state(&p(true, false, "Couldn't connect: out of range"), false, false), ("Couldn't connect: out of range".into(), "Connect"));
    // O-3: what it is connected for: calls and music; the tablet without Android Auto plays music.
    let music = aa_wireless::Phone { music: true, ..p(true, false, "") };
    assert_eq!(paired_state(&music, false, false).0, "Bluetooth connected · calls and music");
    let tablet = aa_wireless::Phone { no_aa: true, ..music };
    assert!(paired_state(&tablet, false, false).0.starts_with("Connected for calls and music."), "{:?}", paired_state(&tablet, false, false));
}

/// The Phone page: Android Auto (or the way to connect) and Pair phone.
#[test]
fn phone_page_targets() {
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    ui.set_screen(Screen::Phone);
    assert_eq!(targets(&mut ui, w, h, 8), [UiAction::OpenConnect, UiAction::PairPhone]);
    ui.set_phone(true);
    assert_eq!(targets(&mut ui, w, h, 8), [UiAction::BackToAndroidAuto, UiAction::PairPhone]);
}

#[test]
fn format_line_text() {
    assert_eq!(format_line("FLAC", 24, 96_000, 96_000, false), "FLAC · 24-bit · 96 kHz · bit-perfect");
    assert_eq!(format_line("AAC", 0, 44_100, 48_000, true), "AAC · 48 kHz (phone connected)");
    assert_eq!(format_line("MP3", 0, 44_100, 48_000, false), "MP3 · 44.1 kHz → 48 kHz resampled");
    assert_eq!(format_line("ALAC", 16, 176_400, 176_400, false), "ALAC · 16-bit · 176.4 kHz · bit-perfect");
}

#[test]
fn media_status_bumps_its_version() {
    let status = MediaStatus::default();
    let v0 = status.version();
    status.update(|v| v.notes.push("a note".into()));
    assert!(status.version() > v0);
    assert_eq!(status.get().notes, ["a note"]);
}

/// R41: the arrows walk the rows of a long list, and the focused row is scrolled into view, by as little as needed.
#[test]
fn keyboard_focus_scrolls_the_list() {
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    ui.set_media(&sources());
    let item = |i: usize| Item { name: format!("{i:02}.flac"), rel: Path::new("Music/Album").join(format!("{i:02}.flac")), kind: Kind::Audio };
    open(&mut ui, &Folder { items: (0..10).map(item).collect(), ..album() });
    let song = |i: usize| play_from(Some(&format!("{i:02}.flac")));
    // The rows on screen, top to bottom, by tapping down the middle (a tap ends any scrolling): four at 480 lines.
    let shown = |ui: &mut Ui| buttons(&column(ui, w, h)).into_iter().filter(|a| matches!(a, UiAction::Media(_))).collect::<Vec<_>>();
    assert_eq!(shown(&mut ui), (0..4).map(song).collect::<Vec<_>>());
    // Back and Play all, then rows 0 to 7: four rows scrolled.
    press(&mut ui, &[UiKey::Next; 10]);
    let mut buf = vec![0u8; (w * h * 4) as usize];
    ui.render_into(&mut buf);
    assert_eq!(press(&mut ui, &[UiKey::Enter]), [song(7)]);
    assert_eq!(shown(&mut ui), (4..8).map(song).collect::<Vec<_>>());
    // R114, O-14: the taps that read the list hid the focus; the next key shows it where it was (row 7), two more: row 9.
    press(&mut ui, &[UiKey::Next; 3]);
    ui.render_into(&mut buf);
    assert_eq!(shown(&mut ui), (6..10).map(song).collect::<Vec<_>>());
    press(&mut ui, &[UiKey::Prev; 10]); // shown on row 9 again, then up to row 0
    ui.render_into(&mut buf);
    assert_eq!(press(&mut ui, &[UiKey::Enter]), [song(0)]);
    assert_eq!(shown(&mut ui), (0..4).map(song).collect::<Vec<_>>());
    // Another folder starts at its top, not where this one was scrolled.
    press(&mut ui, &[UiKey::Next; 9]);
    ui.render_into(&mut buf);
    open(&mut ui, &Folder { rel: "Music/Album/Disc 1".into(), items: (0..10).map(item).collect(), ..album() });
    ui.render_into(&mut buf);
    assert_eq!(shown(&mut ui).len(), 4);
    let (_, header_y) = header(w, h);
    let first_row = header_y + metrics(h).bar_h as i32; // the header's middle, plus a row and its gap
    assert_eq!(tap(&mut ui, w as i32 / 2, first_row), [UiAction::Media(Cmd::PlayFolder { source: "usb-9f00".into(), dir: "Music/Album/Disc 1".into(), start: Some("Music/Album/00.flac".into()) })]);
}

/// The software dim (docs/design/power-clock.md): black at the dim's alpha over every screen, so over the video in the
/// projection too, where the UI plane is otherwise clear. Redrawn only when the dim changes.
#[test]
fn dim_overlay_covers_the_projection() {
    let (w, h) = (320, 240);
    let mut ui = Ui::new(w, h);
    let mut buf = vec![0u8; (w * h * 4) as usize];
    ui.set_screen(Screen::Projection);
    assert!(ui.render_into(&mut buf));
    assert_eq!(px(&buf, w, 160, 120), [0, 0, 0, 0]);
    ui.set_power(60, "");
    assert!(ui.render_into(&mut buf));
    let [b, g, r, a] = px(&buf, w, 160, 120);
    assert_eq!((b, g, r), (0, 0, 0));
    assert!((150..=155).contains(&a), "alpha {a}, not 60% of 255");
    ui.set_power(60, "");
    assert!(!ui.render_into(&mut buf), "the same dim draws nothing");
    ui.set_power(0, "");
    assert!(ui.render_into(&mut buf));
    assert_eq!(px(&buf, w, 160, 120), [0, 0, 0, 0]);
}

/// w1-sys: the status bar's clock with no reliable source (the card's saved time, or none yet: the power thread's
/// `clock_verified`) gets a small "?" after it; the digits themselves are drawn the same. Redrawn only on a change.
#[test]
fn unverified_clock_gets_a_mark() {
    let (w, h) = (800, 480);
    let mut ui = Ui::new(w, h);
    ui.load_shell(false);
    ui.tick(1_795_893_840);
    ui.set_screen(Screen::Home);
    let mut sure = vec![0u8; (w * h * 4) as usize];
    let mut guess = sure.clone();
    assert!(ui.render_into(&mut sure));
    ui.set_clock_verified(false);
    assert!(ui.render_into(&mut guess));
    ui.set_clock_verified(false);
    assert!(!ui.render_into(&mut guess), "the same mark draws nothing");
    // Where they differ: only in the status bar, and only to the right of the clock's digits.
    let m = metrics(h);
    let differ: Vec<(u32, u32)> = (0..h).flat_map(|y| (0..w).map(move |x| (x, y))).filter(|&(x, y)| px(&sure, w, x, y) != px(&guess, w, x, y)).collect();
    assert!(differ.len() > 20, "only {} pixels differ", differ.len());
    let (top, bottom) = (m.pad, m.pad + m.status_h);
    assert!(differ.iter().all(|&(_, y)| (top as u32..bottom.ceil() as u32).contains(&y)), "a pixel outside the status bar changed");
    // The clock's digits: the first run of text-bright columns in the bar, gaps of a few pixels between digits.
    let bright = |buf: &[u8], x: u32| (top as u32..bottom as u32).any(|y| px(buf, w, x, y)[2] > 200);
    let start = (content_rect(w, h).0 as u32..w).find(|&x| bright(&sure, x)).expect("no clock in the bar");
    let (mut end, mut gap) = (start, 0);
    for x in start..w {
        if bright(&sure, x) {
            (end, gap) = (x, 0);
        } else if (gap + 1) > 8 {
            break;
        } else {
            gap += 1;
        }
    }
    let left = differ.iter().map(|p| p.0).min().unwrap();
    assert!(left > end, "the mark at x {left} is not after the clock's digits ({start} to {end})");
    assert!((start..=end).all(|x| (top as u32..bottom as u32).all(|y| px(&sure, w, x, y) == px(&guess, w, x, y))), "the digits changed");
    ui.set_clock_verified(true);
    let mut back = sure.clone();
    assert!(ui.render_into(&mut back));
    assert!(back == sure, "a verified clock is drawn as before");
}

/// The power banner (ignition off, low voltage, shutting down): amber text on a dark band at the top of every screen,
/// above the dim, so it can be read in the grace period.
#[test]
fn power_banner_shows_over_the_dim() {
    let (w, h) = (800, 480);
    let mut ui = Ui::new(w, h);
    let mut buf = vec![0u8; (w * h * 4) as usize];
    ui.set_screen(Screen::Projection);
    ui.set_power(75, "Ignition off: power off in 4:59");
    assert!(ui.render_into(&mut buf));
    let band = (0..w).flat_map(|x| (0..h / 10).map(move |y| (x, y)));
    let amber = band.clone().filter(|&(x, y)| { let [b, g, r, a] = px(&buf, w, x, y); a == 255 && r > 200 && g > 120 && b < 80 }).count();
    assert!(amber > 200, "only {amber} amber pixels in the banner");
    assert!((189..=193).contains(&px(&buf, w, 400, 300)[3]), "below the banner: the dim alone");
}

mod vehicle_screen {
    use super::*;
    use oneauto_obd::pid::Ch;
    use oneauto_obd::run::Command;
    use oneauto_obd::telemetry::{Source, Status, Telemetry};
    use std::time::{Duration, Instant};

    fn simulated() -> Telemetry {
        let mut t = Telemetry::new();
        t.set_supported(|ch| ch.info().pid.is_some());
        (t.source, t.status) = (Source::Simulated, Status::Live);
        t.sample(Ch::Speed, 60.0, Instant::now());
        t
    }

    fn keys(ui: &mut Ui, keys: &[UiKey]) -> Vec<UiAction> {
        keys.iter().for_each(|&k| ui.input(UiInput::Key(k)));
        ui.take_actions()
    }

    /// Simulated data carries the amber SIMULATED badge in the title row; an adapter's data does not.
    #[test]
    fn simulated_badge() {
        let (w, h) = (800, 480);
        let mut ui = shell(w, h);
        ui.set_screen(Screen::Vehicle);
        let mut t = simulated();
        ui.set_vehicle(&t, Instant::now());
        let mut buf = vec![0u8; (w * h * 4) as usize];
        assert!(ui.render_into(&mut buf));
        // The page's first row, right of the rail and under the status bar.
        let (cx, cy, cw, _) = content_rect(w, h);
        let row = move || (cy as u32..cy as u32 + 64).flat_map(move |y| (cx as u32..(cx + cw) as u32).map(move |x| (x, y)));
        let amber = |buf: &[u8]| row().filter(|&(x, y)| px(buf, w, x, y) == [0x20, 0xb0, 0xff, 255]).count();
        assert!(amber(&buf) > 1000, "{} amber pixels in the title row", amber(&buf));
        t.source = Source::Usb("ttyUSB0".into());
        ui.set_vehicle(&t, Instant::now());
        assert!(ui.render_into(&mut buf));
        assert_eq!(amber(&buf), 0, "no badge for a real adapter");
        assert!(!ui.render_into(&mut buf), "nothing changed, nothing drawn");
        ui.set_vehicle(&t, Instant::now());
        assert!(!ui.render_into(&mut buf), "the same values draw nothing");
        ui.set_vehicle(&t, Instant::now() + Duration::from_secs(5));
        assert!(ui.render_into(&mut buf), "a value going stale is drawn");
    }

    /// The buttons: Back home, Codes opens the panel and reads them, Log and Reset trip, Connect at start (a setting);
    /// Clear codes only on a second press, half a second to five seconds after the first.
    #[test]
    fn buttons_and_the_two_press_clear() {
        let (w, h) = (800, 480);
        let mut ui = shell(w, h);
        ui.set_screen(Screen::Vehicle);
        ui.set_vehicle(&simulated(), Instant::now());
        // The keys' order: Drive (R114), Codes, Log, Reset trip; then the rail and the bottom bar.
        assert_eq!(keys(&mut ui, &[UiKey::Next, UiKey::Enter]), [UiAction::OpenDrive]);
        assert_eq!(keys(&mut ui, &[UiKey::Next, UiKey::Next, UiKey::Enter]), [UiAction::Vehicle(Command::Log(true))]);
        assert_eq!(keys(&mut ui, &[UiKey::Next, UiKey::Enter]), [UiAction::Vehicle(Command::ResetTrip)]);
        assert_eq!(keys(&mut ui, &[UiKey::Prev, UiKey::Prev, UiKey::Enter]), [UiAction::Vehicle(Command::ReadCodes)], "Codes reads them");
        // The panel: Read again, Clear codes, Back.
        assert_eq!(keys(&mut ui, &[UiKey::Prev, UiKey::Prev, UiKey::Enter]), [UiAction::Vehicle(Command::ReadCodes)]);
        assert_eq!(keys(&mut ui, &[UiKey::Next, UiKey::Enter]), [], "the first press only asks");
        assert_eq!(keys(&mut ui, &[UiKey::Enter]), [], "a second press at once is a bounce");
        std::thread::sleep(Duration::from_millis(600));
        assert_eq!(keys(&mut ui, &[UiKey::Enter]), [UiAction::Vehicle(Command::ClearCodes)]);
        assert_eq!(keys(&mut ui, &[UiKey::Enter]), [], "asks again after a clear");
        assert_eq!(keys(&mut ui, &[UiKey::Back]), [], "Back closes the panel");
        assert_eq!(keys(&mut ui, &[UiKey::Back]), [UiAction::Home]);
        // Taps: Drive is the bottom row's first button, Reset trip its last.
        let (cx, cy, cw, ch) = content_rect(w, h);
        assert_eq!(tap(&mut ui, cx + 40, cy + ch - 30), [UiAction::OpenDrive]);
        assert_eq!(tap(&mut ui, cx + cw - 40, cy + ch - 30), [UiAction::Vehicle(Command::ResetTrip)]);
    }
}

// R114: the approved design.

/// Every point of the screen, every 8 px, and what a tap there raises (the first action, if any).
fn tap_map(ui: &mut Ui, w: u32, h: u32) -> Vec<Option<UiAction>> {
    (0..h as i32).step_by(8).flat_map(|y| (0..w as i32).step_by(8).map(move |x| (x, y))).map(|(x, y)| tap(ui, x, y).into_iter().next().map(same_seek)).collect()
}

/// The distinct actions in `hits`, in first-seen order.
fn distinct(hits: impl IntoIterator<Item = UiAction>) -> Vec<UiAction> {
    let mut seen = Vec::new();
    for a in hits {
        if !seen.contains(&a) {
            seen.push(a);
        }
    }
    seen
}

/// R114 items 1-3: one registry feeds the Apps page (only what is usable: Phone only with a phone or one to pair),
/// its columns (four at 800×480, five from 1280 px), Home's bottom row and the rail's pinned slot.
#[test]
fn the_registry_feeds_apps_home_and_the_pinned_slot() {
    let all = [UiAction::OpenConnect, UiAction::OpenMedia, UiAction::OpenPhone, UiAction::OpenVehicle, UiAction::OpenDrive, UiAction::OpenMap, UiAction::OpenCamera, UiAction::OpenDashcam, UiAction::OpenMessages, UiAction::OpenEmergency, UiAction::OpenSettings, UiAction::OpenDiagnostics];
    for (w, h, cols) in [(800u32, 480u32, 4), (1280, 720, 5), (1920, 1080, 5)] {
        let mut ui = shell(w, h);
        ui.set_screen(Screen::Apps);
        let none: Vec<UiAction> = all.iter().filter(|a| **a != UiAction::OpenPhone).cloned().collect();
        assert_eq!(targets(&mut ui, w, h, 8), none, "{w}x{h}: no phone and no wireless: no Phone tile");
        ui.set_wireless(&WirelessState::Ready, None);
        assert_eq!(targets(&mut ui, w, h, 8), all, "{w}x{h}");
        // The first row's last tile: the cols-th app.
        let (cx, cy, cw, _) = page_rect(PageKind::Tall, w, h);
        assert_eq!(tap(&mut ui, cx + cw * 95 / 100, cy + 20), [all[cols - 1].clone()], "{w}x{h}: {cols} columns");
    }
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    ui.set_screen(Screen::Home);
    let (cx, cy, cw, ch) = content_rect(w, h);
    let down = |ui: &mut Ui, x: i32| buttons(&(cy..cy + ch).flat_map(|y| tap(ui, x, y)).collect::<Vec<_>>());
    assert_eq!(down(&mut ui, cx + cw * 64 / 100), [UiAction::OpenMedia, UiAction::OpenVehicle], "no Phone card: Vehicle takes the row");
    ui.set_phone(true);
    assert_eq!(down(&mut ui, cx + cw * 64 / 100), [UiAction::OpenMedia, UiAction::OpenPhone]);
    // The pinned slot: Vehicle by default, the setting's app otherwise.
    let m = metrics(h);
    let pinned = |ui: &mut Ui| tap(ui, (m.pad + m.rail_w / 2.0) as i32, (m.pad + (h as f32 - 2.0 * m.pad) * 4.5 / 7.0) as i32);
    assert_eq!(pinned(&mut ui), [UiAction::OpenVehicle]);
    ui.set_settings(&Settings { pinned: "diagnostics".into(), ..Default::default() }, false);
    assert_eq!(pinned(&mut ui), [UiAction::OpenDiagnostics]);
}

/// R114 item 5: the knob reaches every target on screen, each with a visible outline: Down from nothing focused
/// walks the screen's line, each step draws, and Enter on each stop raises what a tap on it raises.
#[test]
fn the_knob_reaches_every_target() {
    let (w, h) = (800, 480);
    let pages = [(Screen::Home, true), (Screen::Home, false), (Screen::Apps, false), (Screen::Phone, true), (Screen::Connect, false), (Screen::ConnectWireless, false), (Screen::Diagnostics, false), (Screen::NowPlaying, false)];
    // b2-split: the shell around the projection; the test's keys stand for the knob once Menu gave it the shell.
    let sides = [LayoutMode::Shell, LayoutMode::Split, LayoutMode::Strip].map(|l| (Screen::Projection, true, l));
    for (screen, phone, layout) in pages.into_iter().map(|(s, p)| (s, p, LayoutMode::Full)).chain(sides) {
        let mut ui = shell(w, h);
        ui.set_wireless(&WirelessState::Ready, None);
        ui.set_phone(phone);
        ui.set_media(&playing());
        ui.set_screen(screen);
        ui.set_layout((layout != LayoutMode::Full).then(|| ProjectionLayout::new(layout, (w, h))));
        let tapped = distinct(tap_map(&mut ui, w, h).into_iter().flatten());
        let (mut shown, mut pressed) = (draw(&mut ui, w, h), Vec::new());
        for stop in 0.. {
            ui.input(UiInput::Key(UiKey::Next));
            let now = draw(&mut ui, w, h);
            if now == shown {
                break; // the line's end: nothing more to focus
            }
            shown = now;
            ui.input(UiInput::Key(UiKey::Enter));
            let mut got = ui.take_actions();
            if got.is_empty() && screen == Screen::NowPlaying {
                ui.input(UiInput::Key(UiKey::Right)); // the seek bar: Enter holds it, Right seeks, Enter lets go
                got = ui.take_actions();
                ui.input(UiInput::Key(UiKey::Enter));
            }
            pressed.extend(got.into_iter().map(same_seek));
            assert!(stop < 40, "{screen:?}: the line never ends");
        }
        let pressed = distinct(pressed);
        for a in &tapped {
            assert!(pressed.contains(a), "{screen:?}: {a:?} has no focus stop");
        }
        for a in &pressed {
            assert!(tapped.contains(a), "{screen:?}: {a:?} is focused but not on screen");
        }
    }
}

/// R114 item 5: a touch leaves no focus outline behind.
#[test]
fn touch_leaves_no_focus_outline() {
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    ui.set_screen(Screen::Home);
    let plain = draw(&mut ui, w, h);
    ui.input(UiInput::Key(UiKey::Next));
    assert_ne!(draw(&mut ui, w, h), plain, "the outline");
    assert_eq!(tap(&mut ui, w as i32 / 2, 30), [], "a tap on the status bar: no target");
    assert_eq!(draw(&mut ui, w, h), plain, "the outline went with the touch");
}

/// R114 item 1: a long press on the status bar's clock opens Settings; a tap does nothing.
#[test]
fn long_press_on_the_clock_opens_settings() {
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    ui.set_screen(Screen::Vehicle);
    let (cx, _, _, _) = content_rect(w, h);
    let (x, y) = (cx + 20, 30);
    assert_eq!(tap(&mut ui, x, y), [], "a tap");
    ui.input(UiInput::Pointer { x, y, down: true });
    std::thread::sleep(LONG_PRESS + std::time::Duration::from_millis(50));
    ui.input(UiInput::Pointer { x, y, down: false });
    assert_eq!(ui.take_actions(), [UiAction::OpenSettings]);
}

/// R114 item 8: the boot animation lasts at most 0.8 s, and any input (a key, a touch) ends it at once; that input
/// does nothing else.
#[test]
fn the_boot_animation_is_short_and_any_input_skips_it() {
    const { assert!(BOOT_MS <= 800) };
    for ev in [UiInput::Key(UiKey::Next), UiInput::Pointer { x: 400, y: 240, down: true }, UiInput::Key(UiKey::Menu)] {
        let mut ui = Ui::new(800, 480);
        ui.set_screen(Screen::Home);
        ui.load_shell(true);
        assert!(!ui.shell_ready());
        ui.input(ev);
        assert!(ui.shell_ready(), "{ev:?} skips it");
        assert_eq!(ui.take_actions(), [], "{ev:?} does nothing else");
    }
}

/// R114 item 7, reserved for a reverse camera: the overlay layer covers any page at once (transparent, so the video
/// plane under it shows), takes every tap and key, and gives the page back as it was.
#[test]
fn the_overlay_covers_any_page_and_gives_it_back() {
    let (w, h) = (800, 480);
    for screen in [Screen::Home, Screen::Settings, Screen::NowPlaying] {
        let mut ui = shell(w, h);
        ui.set_media(&playing());
        ui.set_screen(screen);
        let taps = tap_map(&mut ui, w, h); // first: on Settings its taps choose a category
        let page = draw(&mut ui, w, h);
        ui.set_overlay(true);
        assert!(draw(&mut ui, w, h).as_chunks::<4>().0.iter().all(|p| p[3] == 0), "{screen:?}: transparent");
        assert!(tap_map(&mut ui, w, h).iter().all(Option::is_none), "{screen:?}: no taps through it");
        for k in [UiKey::Next, UiKey::Enter, UiKey::Back, UiKey::Menu] {
            ui.input(UiInput::Key(k));
        }
        assert_eq!(ui.take_actions(), [], "{screen:?}: no keys through it");
        ui.set_overlay(false);
        assert_eq!(draw(&mut ui, w, h), page, "{screen:?}: the page as it was");
        assert_eq!(tap_map(&mut ui, w, h), taps);
    }
}

/// R114 item 7: the status bar's slots (GPS, radio, vehicle data, a call) show only while their feature is there:
/// the vehicle's once the OBD-II polling runs, none before.
#[test]
fn status_slots_only_for_features_there() {
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    ui.set_screen(Screen::Home);
    let (cx, _, cw, _) = content_rect(w, h);
    let band = |ui: &mut Ui| -> Vec<u8> {
        let buf = draw(ui, w, h);
        (8..52u32).flat_map(|y| buf[((y * w + cx as u32 + cw as u32 / 2) * 4) as usize..((y * w + (cx + cw) as u32) * 4) as usize].to_vec()).collect()
    };
    let bare = band(&mut ui);
    let now = std::time::Instant::now();
    ui.set_vehicle(&oneauto_obd::telemetry::Telemetry::new(), now);
    assert_eq!(band(&mut ui), bare, "the polling has not started: no slot");
    let mut t = oneauto_obd::telemetry::Telemetry::new();
    t.source = oneauto_obd::telemetry::Source::Simulated;
    ui.set_vehicle(&t, now);
    assert_ne!(band(&mut ui), bare, "the vehicle's slot");
}

/// R114 item 6: a theme changes the look, never the layout. Every target is where it is, the same size, in both
/// themes, on every page; and the knob's line is the same.
#[test]
fn a_theme_changes_the_look_not_the_layout() {
    let (w, h) = (800, 480);
    let now = std::time::Instant::now();
    let mut t = oneauto_obd::telemetry::Telemetry::new();
    t.source = oneauto_obd::telemetry::Source::Simulated;
    let screens = [Screen::Home, Screen::Apps, Screen::Settings, Screen::Vehicle, Screen::Drive, Screen::Phone, Screen::Connect, Screen::ConnectWireless, Screen::Diagnostics, Screen::Media, Screen::NowPlaying, Screen::Queue, Screen::Equaliser, Screen::Speakers];
    // The theme row's own step names the other theme: the same row, the same place.
    let same = |a: UiAction| match a {
        UiAction::SetSetting(SettingChange::Core(_)) => UiAction::SetSetting(SettingChange::Core(String::new())),
        a => a,
    };
    let layout = |theme: &str| -> Vec<(Vec<Option<UiAction>>, Vec<UiAction>)> {
        let mut ui = shell(w, h);
        ui.set_settings(&Settings { core: if theme == "race" { "race" } else { "main" }.into(), scheme: if theme == "race" { "race" } else { "amber" }.into(), ..Default::default() }, false);
        ui.set_wireless(&WirelessState::Ready, None);
        ui.set_media(&MediaView { queue: (1..=3).map(|i| QItem { source: "internal".into(), rel: format!("{i}.flac").into() }).collect(), ..playing() });
        ui.set_vehicle(&t, now);
        screens
            .iter()
            .map(|&s| {
                ui.set_screen(s);
                let taps = tap_map(&mut ui, w, h).into_iter().map(|a| a.map(same)).collect();
                ui.set_screen(Screen::Home);
                ui.set_screen(s); // the Vehicle page's codes panel, opened by a tap, closed
                let keys = (0..30).flat_map(|_| {
                    ui.input(UiInput::Key(UiKey::Next));
                    ui.input(UiInput::Key(UiKey::Enter));
                    ui.take_actions()
                });
                (taps, keys.map(same_seek).map(same).collect())
            })
            .collect()
    };
    let (oneauto, race) = (layout("oneauto"), layout("race"));
    for ((s, a), b) in screens.iter().zip(&oneauto).zip(&race) {
        let moved = a.0.iter().zip(&b.0).filter(|(x, y)| x != y).count();
        assert_eq!(moved, 0, "{s:?}: {moved} points tap differently in Race");
        assert_eq!(a.1, b.1, "{s:?}: the knob's line");
    }
}

// M6 Task 20: the Video screen.

fn film() -> VideoView {
    VideoView { tracks: vec!["ENG · AC-3 5.1".into(), "FRA · AAC stereo".into()], track: 0, subs: vec!["ENG · SRT".into(), "film.fr.srt".into()], sub: None, start_over: true }
}

fn on_video(phone: bool) -> Ui {
    let mut ui = shell(800, 480);
    ui.set_phone(phone);
    ui.set_media(&MediaView { video: Some(film()), ..playing() });
    ui.set_screen(Screen::Video);
    ui
}

#[test]
fn video_screen_is_transparent() {
    let (w, h) = (800, 480);
    let mut ui = on_video(false);
    let mut buf = vec![0xAAu8; (w * h * 4) as usize];
    ui.set_media(&MediaView { video: Some(VideoView { start_over: false, ..film() }), ..playing() });
    assert!(ui.render_into(&mut buf));
    assert_eq!(px(&buf, w, 400, 240)[3], 0, "the video shows through");
}

/// O-13: a touch on the bare picture shows the controls and presses nothing, even where a control then is; the next
/// touch on the picture hides them at once; playing, they hide 4 s after the last touch; paused, they stay.
#[test]
fn tap_shows_controls_next_tap_hides_them() {
    let mut ui = on_video(false);
    assert!(!ui.controls_shown(), "a video starts bare");
    let t0 = std::time::Instant::now();
    assert_eq!(tap(&mut ui, 400, 200), [], "the first tap only shows the controls");
    assert!(ui.controls_shown());
    ui.controls_tick(t0 + std::time::Duration::from_millis(3_000));
    assert!(ui.controls_shown());
    assert_eq!(tap(&mut ui, 400, 200), [], "a tap on the picture");
    assert!(!ui.controls_shown(), "hides them at once");
    // Play/pause, third of the foot's seven: the touch that shows the controls does not press it.
    assert_eq!(tap(&mut ui, 289, 432), [], "only shown");
    assert!(ui.controls_shown());
    assert_eq!(tap(&mut ui, 289, 432), [UiAction::Media(Cmd::Toggle)], "then pressed");
    let t1 = std::time::Instant::now();
    ui.controls_tick(t1 + std::time::Duration::from_millis(3_900));
    assert!(ui.controls_shown());
    ui.controls_tick(t1 + std::time::Duration::from_millis(4_100));
    assert!(!ui.controls_shown(), "playing: hidden 4 s after the last touch");
    ui.set_media(&MediaView { video: Some(film()), now: Some(NowPlaying { paused: true, ..now("Film") }), ..playing() });
    tap(&mut ui, 400, 200);
    ui.controls_tick(std::time::Instant::now() + std::time::Duration::from_secs(60));
    assert!(ui.controls_shown(), "paused: they stay");
    tap(&mut ui, 400, 200);
    assert!(!ui.controls_shown(), "until a tap on the picture");
    // A key shows them too, and the first arrow only shows them.
    assert_eq!(press(&mut ui, &[UiKey::Enter]), []);
    assert!(ui.controls_shown());
    ui.set_screen(Screen::NowPlaying);
    ui.set_screen(Screen::Video);
    assert!(!ui.controls_shown(), "bare again on the way back");
}

/// O-13: on the Video screen the touch that shows the controls never seeks, even on the bar's place; a drag on the bar
/// seeks once, where it is let go (as a tap there does), and the controls stay up through it.
#[test]
fn video_seek_bar_drags_and_the_first_touch_never_seeks() {
    let mut ui = on_video(false);
    let y = 360; // the seek bar, above the foot's row (pages.slint's VideoPage)
    assert_eq!(tap(&mut ui, 600, y), [], "bare: the touch only shows the controls");
    assert!(ui.controls_shown());
    ui.input(UiInput::Pointer { x: 200, y, down: true });
    (200..=600).for_each(|x| ui.input(UiInput::Move { x, y }));
    ui.input(UiInput::Pointer { x: 600, y, down: false });
    let drag = ui.take_actions();
    assert_eq!(drag.len(), 1, "{drag:?}");
    assert!(ui.controls_shown());
    let tapped = tap(&mut ui, 600, y);
    let ms = |a: &[UiAction]| match a {
        [UiAction::Media(Cmd::Seek(ms))] => *ms,
        other => panic!("{other:?}"),
    };
    assert!(ms(&drag).abs_diff(ms(&tapped)) < 449_000 / 200, "released at the tap's place: {drag:?} {tapped:?}");
    assert!(ms(&drag) > 449_000 * 3 / 4, "not the start: {drag:?}");
}

#[test]
fn controls_send_cmds() {
    let (w, h) = (800, 480);
    let mut ui = on_video(true);
    tap(&mut ui, 400, 200);
    let m = UiAction::Media;
    assert_eq!(
        targets_in(&mut ui, (0, 0, w, h), 8),
        [
            UiAction::OpenMedia,
            m(Cmd::Seek(0)),
            UiAction::BackToAndroidAuto,
            m(Cmd::Prev),
            m(Cmd::SeekBy(-10_000)),
            m(Cmd::Toggle),
            m(Cmd::SeekBy(10_000)),
            m(Cmd::Next),
            m(Cmd::AudioTrack(1)),
            m(Cmd::Subtitle(Some(0))),
        ],
        "Back, Start over, Android Auto; the seek bar; previous, −10 s, play/pause, +10 s, next, Audio, Subtitles"
    );
    // The keys: Back, Start over and Android Auto first, the seek bar (held, Left and Right seek), then along the foot.
    if !ui.controls_shown() {
        tap(&mut ui, 400, 200); // the scan's last tap on the picture hid them: up again
    }
    assert_eq!(press(&mut ui, &[UiKey::Next, UiKey::Next, UiKey::Next, UiKey::Enter]), [UiAction::BackToAndroidAuto]);
    assert_eq!(press(&mut ui, &[UiKey::Next, UiKey::Enter, UiKey::Right]), [m(Cmd::Seek(93_000))], "the seek bar, held (O-14)");
    assert_eq!(press(&mut ui, &[UiKey::Enter, UiKey::Next, UiKey::Next, UiKey::Next, UiKey::Enter]), [m(Cmd::Toggle)], "let go; then along the foot");
    assert_eq!(press(&mut ui, &[UiKey::Back]), [UiAction::OpenMedia], "Back: to where the video came from");
    // No phone: no Android Auto button.
    let mut ui = on_video(false);
    tap(&mut ui, 400, 200);
    assert!(!targets_in(&mut ui, (0, 0, w, h), 8).contains(&UiAction::BackToAndroidAuto));
}

#[test]
fn audio_button_cycles_tracks() {
    let mut ui = on_video(false);
    tap(&mut ui, 400, 200);
    // Back, Start over, the seek bar, previous, −10 s, play/pause, +10 s, next, then Audio.
    let audio = |ui: &mut Ui| press(ui, &[UiKey::Next; 9].iter().chain(&[UiKey::Enter]).copied().collect::<Vec<_>>());
    assert_eq!(audio(&mut ui), [UiAction::Media(Cmd::AudioTrack(1))]);
    ui.set_media(&MediaView { video: Some(VideoView { track: 1, ..film() }), ..playing() });
    assert_eq!(press(&mut ui, &[UiKey::Enter]), [UiAction::Media(Cmd::AudioTrack(0))], "wraps");
    ui.set_media(&MediaView { video: Some(VideoView { tracks: vec!["AAC stereo".into()], track: 0, ..film() }), ..playing() });
    assert_eq!(press(&mut ui, &[UiKey::Enter]), [], "one track: nothing to change");
}

#[test]
fn subtitle_button_cycles() {
    assert_eq!(next_subtitle(None, 2), Some(0));
    assert_eq!(next_subtitle(Some(0), 2), Some(1));
    assert_eq!(next_subtitle(Some(1), 2), None, "after the last: off");
    assert_eq!(next_subtitle(Some(7), 2), None, "a choice gone: off");
    assert_eq!(next_subtitle(None, 0), None);
    let mut ui = on_video(false);
    tap(&mut ui, 400, 200);
    let subs = [UiKey::Next; 10].iter().chain(&[UiKey::Enter]).copied().collect::<Vec<_>>();
    assert_eq!(press(&mut ui, &subs), [UiAction::Media(Cmd::Subtitle(Some(0)))]);
    ui.set_media(&MediaView { video: Some(VideoView { sub: Some(1), ..film() }), ..playing() });
    assert_eq!(press(&mut ui, &[UiKey::Enter]), [UiAction::Media(Cmd::Subtitle(None))]);
}

/// Spec 7.2: a playing video's UI redraws only when what it shows changes: not while the controls are hidden and the
/// cue is the same, nor for a position change it does not show.
#[test]
fn no_redraw_while_controls_hidden_and_cue_unchanged() {
    let mut ui = on_video(false);
    let mut buf = vec![0u8; 800 * 480 * 4];
    ui.set_subtitle(Some("Hello"));
    assert!(ui.render_into(&mut buf));
    let at = |ms| MediaView { video: Some(film()), now: Some(NowPlaying { position_ms: ms, ..now("Film") }), ..sources() };
    for ms in [1_000, 1_500, 2_000, 30_000] {
        ui.set_media(&at(ms));
        ui.set_subtitle(Some("Hello"));
        ui.controls_tick(std::time::Instant::now());
        assert!(!ui.render_into(&mut buf), "{ms} ms: nothing shown changed");
    }
    ui.set_subtitle(Some("World"));
    assert!(ui.render_into(&mut buf), "a new cue");
    ui.set_subtitle(None);
    assert!(ui.render_into(&mut buf), "the cue gone");
    ui.set_too_heavy(true);
    assert!(ui.render_into(&mut buf), "the banner");
}

/// R115: why a file could not be played, over the media screens while the media thread says so.
#[test]
fn a_file_that_cannot_play_says_why() {
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    ui.set_media(&sources());
    open(&mut ui, &album());
    let before = draw(&mut ui, w, h);
    ui.set_media(&MediaView { error: Some("old.wmv: format not supported: WMV video".into()), ..sources() });
    assert_ne!(draw(&mut ui, w, h), before, "the reason is on screen");
    ui.set_media(&sources());
    assert_eq!(draw(&mut ui, w, h), before, "and goes with it");
}

/// b2-split's side beside the projection drives a local video as Home's card does (`media_key`): the player's
/// play/pause and next, in Split and Strip.
#[test]
fn the_side_drives_a_local_video() {
    let (w, h) = (800, 480);
    for mode in [LayoutMode::Split, LayoutMode::Strip] {
        let mut ui = shell(w, h);
        ui.set_phone(true);
        ui.set_media(&MediaView { video: Some(film()), now: Some(now("clip.mkv")), ..playing() });
        ui.set_screen(Screen::Projection);
        ui.set_layout(Some(ProjectionLayout::new(mode, (w, h))));
        let mut raised = Vec::new();
        for (x, y) in (0..h as i32).step_by(8).flat_map(|y| (0..w as i32).step_by(8).map(move |x| (x, y))) {
            for a in tap(&mut ui, x, y) {
                if !raised.contains(&a) {
                    raised.push(a);
                }
            }
        }
        assert_eq!(raised, [UiAction::Media(Cmd::Toggle), UiAction::Media(Cmd::Next), UiAction::Home, UiAction::FullScreen], "{mode:?}");
    }
}

// w1-dsp: Settings › Sound's DSP rows and pages (ui::sound), by touch and by the knob, through to the settings file.

use oneauto_dsp::{Cmd as Dsp, Field};

fn dsp(c: Dsp) -> UiAction {
    UiAction::SetSetting(SettingChange::Dsp(c))
}

/// A hub saving to its own file, and a UI showing it.
fn dsp_hub(name: &str) -> (SettingsHub, PathBuf) {
    let dir = std::env::temp_dir().join(format!("oneauto-ui-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("settings.toml");
    (SettingsHub::new(Settings::default(), path.clone()), path)
}

/// As the display thread does: each setting asked for applied to the hub, and the hub's values shown again; the rest
/// returned.
fn applied(ui: &mut Ui, hub: &SettingsHub, actions: Vec<UiAction>) -> Vec<UiAction> {
    let mut other = Vec::new();
    for a in actions {
        match a {
            UiAction::SetSetting(c) => hub.apply(c),
            a => other.push(a),
        }
    }
    ui.set_settings(&hub.get(), hub.bench());
    other
}

/// Sound › Sound processing: the DSP's switch (saying what off keeps), its two pages and loudness; each at least 64 px
/// tall at 800×480. O-9: with the DSP off, Loudness takes no tap; on, its minus and plus step it.
#[test]
fn sound_rows_switch_the_dsp_and_open_its_pages() {
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    settings_at(&mut ui, 1, 2);
    let (cx, cy, cw, ch) = page_rect(PageKind::Tall, w, h);
    let hits: Vec<UiAction> = (cy..cy + ch).flat_map(|y| tap(&mut ui, cx + cw * 40 / 100, y)).collect();
    let want = [dsp(Dsp::On(true)), UiAction::OpenEqualiser, UiAction::OpenSpeakers];
    assert_eq!(buttons(&hits), want, "Loudness takes no tap with the DSP off");
    for b in want {
        let rows = hits.iter().filter(|&a| *a == b).count();
        assert!(rows >= 64, "{b:?} is {rows} px tall");
    }
    let mut on = Settings::default();
    on.dsp.apply(Dsp::On(true));
    ui.set_settings(&on, false);
    assert!(find_setting(&mut ui, w, h, &dsp(Dsp::Loudness(true))).is_some(), "Loudness's plus");
}

/// The Equaliser by touch: ten band sliders side by side under the response curve, each its whole column and at least
/// 64 px wide; a press sets the value under the finger, the top +15 dB and the foot -15 dB, on 0.5 dB steps; a double
/// tap puts the band back to 0 dB (fx-dsp). The preset row steps through the presets; Back goes to Settings.
#[test]
fn equaliser_by_touch() {
    let (w, h) = (800, 480);
    let (hub, path) = dsp_hub("eq-touch");
    let mut ui = shell(w, h);
    ui.set_settings(&hub.get(), false);
    ui.set_screen(Screen::Equaliser);
    let (cx, cy, cw, ch) = page_rect(PageKind::Tall, w, h);
    let gain = |a: Option<&UiAction>| match a {
        Some(UiAction::SetSetting(SettingChange::Dsp(Dsp::Set(Field::Gain(i), g)))) => Some((*i, *g)),
        _ => None,
    };
    let bands: Vec<usize> = (cx..cx + cw).filter_map(|x| gain(tap(&mut ui, x, cy + ch * 80 / 100).first()).map(|b| b.0)).collect();
    let mut order = bands.clone();
    order.dedup();
    assert_eq!(order, (0..10).collect::<Vec<_>>(), "the bands left to right");
    for i in 0..10 {
        assert!(bands.iter().filter(|&&b| b == i).count() >= 64, "band {i} is under 64 px wide");
    }
    let x = cx + cw * 55 / 100; // the sixth band, 1 kHz
    std::thread::sleep(std::time::Duration::from_millis(600));
    let column: Vec<(i32, f64)> = (cy + top_h(h) + 8..cy + ch).step_by(11).filter_map(|y| gain(tap(&mut ui, x, y).first()).filter(|b| b.0 == 5).map(|b| (y, b.1))).collect();
    assert_eq!((column[0].1, column.last().unwrap().1), (15.0, -15.0), "the top and the foot: {column:?}");
    assert!(column.windows(2).all(|p| p[1].1 <= p[0].1) && column.iter().all(|c| (c.1 * 2.0).fract() == 0.0), "{column:?}");
    assert!(column[0].0 > cy + top_h(h) + 64, "the response curve is over the sliders");
    // A double tap: the band back to 0 dB.
    let y = column[column.len() / 4].0;
    std::thread::sleep(std::time::Duration::from_millis(600));
    let first = tap(&mut ui, x, y);
    applied(&mut ui, &hub, first.clone());
    assert!(hub.get().dsp.bands[5].gain_db > 3.0, "{first:?}");
    let second = tap(&mut ui, x, y);
    assert_eq!(second.last(), Some(&dsp(Dsp::Set(Field::Gain(5), 0.0))), "{second:?}");
    applied(&mut ui, &hub, second);
    assert_eq!(hub.get().dsp.bands[5].gain_db, 0.0);
    hub.apply(SettingChange::Dsp(Dsp::Set(Field::Gain(5), 2.0)));
    ui.set_settings(&hub.get(), false);
    assert_eq!(hub.get().dsp.preset_label(), "Custom");
    // The preset row: a step right from Custom is Flat.
    let right = find(&mut ui, w, h, &dsp(Dsp::Preset("Flat".into()))).expect("the preset row");
    assert_eq!({ let a = tap(&mut ui, right.0, right.1); applied(&mut ui, &hub, a) }, []);
    assert!(hub.get().dsp.bands.iter().all(|b| b.gain_db == 0.0));
    assert_eq!(find(&mut ui, w, h, &UiAction::OpenSettings).map(|_| ()), Some(()), "Back goes to Settings");
    assert_eq!(load(&path), hub.get(), "saved as shown");
}

/// fx-dsp: the middle of the Equaliser's top-row item `i` (0 Back, 1 the preset or band row, 2 to 4 its buttons) as
/// sound.slint lays them out; and of choice `i` of `n` in a DSP page's panel.
fn eq_top(w: u32, h: u32, i: usize, detail: bool) -> (i32, i32) {
    let ((cx, cy, cw, _), m) = (page_rect(PageKind::Tall, w, h), metrics(h));
    let tap = (64.0 * m.u).max(64.0);
    let back = (tap * 1.5).max(cw as f32 * 0.15);
    let rest = cw as f32 - back - m.gap * 4.0;
    let w1 = rest * if detail { 0.40 } else { 0.46 };
    let wb = (rest - w1) / 3.0;
    let x = match i {
        0 => back / 2.0,
        1 => back + m.gap + w1 / 2.0,
        i => back + m.gap * 2.0 + w1 + (i - 2) as f32 * (wb + m.gap) + wb / 2.0,
    };
    (cx + x as i32, cy + (tap / 2.0) as i32)
}

fn choice(w: u32, h: u32, i: usize, n: usize) -> (i32, i32) {
    let ((cx, cy, cw, ch), u) = (page_rect(PageKind::Tall, w, h), metrics(h).u);
    let (tap, g) = ((64.0 * u).max(64.0), 6.0 * u);
    let title = tap * 0.7;
    let bh = (tap * 1.2).min((ch as f32 - title - g * n as f32) / n as f32);
    (cx + cw / 2, cy + (title + g + i as f32 * (bh + g) + bh / 2.0) as i32)
}

/// The middle of `key` on the keyboard at a tall page's foot: four rows of the tap height, keys in twentieths.
fn key_at(w: u32, h: u32, key: oneauto::ui::keyboard::Key) -> (i32, i32) {
    use oneauto::ui::keyboard::{Keyboard, Layout};
    let c = Keyboard::new(Layout::Qwerty, "", 1).caps().into_iter().find(|c| c.key == key).unwrap();
    let (cx, cy, cw, ch) = page_rect(PageKind::Tall, w, h);
    let tap = (64.0 * metrics(h).u).max(64.0);
    let top = (cy + ch) as f32 - tap * 4.0;
    let unit = cw as f32 / 20.0;
    ((cx as f32 + (f32::from(c.x) + f32::from(c.w) / 2.0) * unit) as i32, (top + (f32::from(c.row) + 0.5) * tap) as i32)
}

/// Taps `text` on the keyboard, then Done: the actions Done raised.
fn type_done(ui: &mut Ui, w: u32, h: u32, text: &str) -> Vec<UiAction> {
    use oneauto::ui::keyboard::Key;
    for c in text.chars() {
        let (x, y) = key_at(w, h, if c == '<' { Key::Backspace } else { Key::Char(c) });
        assert_eq!(tap(ui, x, y), [], "{c}");
    }
    let (x, y) = key_at(w, h, Key::Done);
    tap(ui, x, y)
}

/// fx-dsp: the user presets get names. Presets opens a panel: Save as new… brings the keyboard up, and Done saves the
/// bands under the name typed, or "User 1" with none; for a user preset, Rename… types over its name and Delete
/// removes it. Back closes the panel and the keyboard. At both sizes.
#[test]
fn equaliser_presets_are_named_on_the_keyboard() {
    for (w, h) in [(800, 480), (1920, 1080)] {
        let (hub, path) = dsp_hub(&format!("eq-names-{w}"));
        let mut ui = shell(w, h);
        ui.set_settings(&hub.get(), false);
        ui.set_screen(Screen::Equaliser);
        let presets = eq_top(w, h, 2, false);
        let open = |ui: &mut Ui| assert_eq!(tap(ui, presets.0, presets.1), [], "Presets is the page's own");
        open(&mut ui);
        let (x, y) = choice(w, h, 0, 2);
        assert_eq!(tap(&mut ui, x, y), []);
        assert_eq!(ui.entry_text().as_deref(), Some(""), "Save as new…: the keyboard");
        assert_eq!(type_done(&mut ui, w, h, ""), [dsp(Dsp::SavePreset("User 1".into()))], "Done with nothing typed");
        assert_eq!(ui.entry_text(), None);
        applied(&mut ui, &hub, vec![dsp(Dsp::SavePreset("User 1".into()))]);
        open(&mut ui);
        let (x, y) = choice(w, h, 1, 4);
        assert_eq!(tap(&mut ui, x, y), []);
        assert_eq!(ui.entry_text().as_deref(), Some("User 1"), "Rename…: its name to type over");
        let a = type_done(&mut ui, w, h, "<<<<<<road");
        assert_eq!(a, [dsp(Dsp::RenamePreset("User 1".into(), "road".into()))]);
        applied(&mut ui, &hub, a);
        assert_eq!(hub.get().dsp.preset_label(), "road");
        open(&mut ui);
        let (x, y) = choice(w, h, 0, 4);
        assert_eq!(tap(&mut ui, x, y), []);
        let a = type_done(&mut ui, w, h, "sea");
        assert_eq!(a, [dsp(Dsp::SavePreset("sea".into()))]);
        applied(&mut ui, &hub, a);
        open(&mut ui);
        let (x, y) = choice(w, h, 2, 4);
        let a = tap(&mut ui, x, y);
        assert_eq!(a, [dsp(Dsp::DeletePreset("sea".into()))]);
        applied(&mut ui, &hub, a);
        assert_eq!(hub.get().dsp.user_presets.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["road"]);
        // Back closes the panel, then the keyboard, before it leaves the page.
        open(&mut ui);
        ui.input(UiInput::Key(UiKey::Back));
        assert_eq!(ui.take_actions(), [], "Back closed the panel");
        open(&mut ui);
        let (x, y) = choice(w, h, 0, 2);
        tap(&mut ui, x, y);
        ui.input(UiInput::Key(UiKey::Back));
        assert_eq!((ui.take_actions(), ui.entry_text()), (vec![], None), "Back put the keyboard away");
        ui.input(UiInput::Key(UiKey::Back));
        assert_eq!(ui.take_actions(), [UiAction::OpenSettings]);
        assert_eq!(load(&path), hub.get());
    }
}

/// fx-dsp: Reset opens a panel: Flat zeroes the gains and the preamp, Default is the shipped equaliser, Cancel closes
/// it with nothing changed. On Speakers: the levels, the distances, the crossovers, or all of them.
#[test]
fn reset_panels() {
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    ui.set_screen(Screen::Equaliser);
    let reset = eq_top(w, h, 3, false);
    for (i, want) in [(0, Some(Dsp::Reset(oneauto_dsp::Reset::Flat))), (1, Some(Dsp::Reset(oneauto_dsp::Reset::Default))), (2, None)] {
        assert_eq!(tap(&mut ui, reset.0, reset.1), []);
        let (x, y) = choice(w, h, i, 3);
        assert_eq!(tap(&mut ui, x, y), want.into_iter().map(dsp).collect::<Vec<_>>());
        assert!(find(&mut ui, w, h, &dsp(Dsp::Preset("Bass".into()))).is_some(), "closed: the page again");
    }
    ui.set_screen(Screen::Speakers);
    let (cx, cy, cw, _) = page_rect(PageKind::Tall, w, h);
    let (rx, ry) = (cx + cw - 30, cy + top_h(h) / 2);
    use oneauto_dsp::Reset::*;
    for (i, want) in [Levels, Distances, Crossovers, Speakers].into_iter().enumerate() {
        assert_eq!(tap(&mut ui, rx, ry), [], "Reset opens the panel");
        let (x, y) = choice(w, h, i, 5);
        assert_eq!(tap(&mut ui, x, y), [dsp(Dsp::Reset(want))]);
    }
    assert_eq!(tap(&mut ui, rx, ry), []);
    let (x, y) = choice(w, h, 4, 5);
    assert_eq!(tap(&mut ui, x, y), [], "Cancel");
}

/// fx-dsp: Advanced, one step away: the band last touched, its frequency, gain and Q, and the preamp, each a slider;
/// the band row steps to the next band; the outer bands' type steps shelf and peak; 0 dB; Back to the ten bands.
#[test]
fn equaliser_advanced_view() {
    let (w, h) = (800, 480);
    let (hub, _) = dsp_hub("eq-advanced");
    let mut ui = shell(w, h);
    ui.set_settings(&hub.get(), false);
    ui.set_screen(Screen::Equaliser);
    let (cx, cy, cw, ch) = page_rect(PageKind::Tall, w, h);
    let a = tap(&mut ui, cx + cw / 20, cy + ch * 70 / 100); // the first band touched
    applied(&mut ui, &hub, a);
    let adv = eq_top(w, h, 4, false);
    assert_eq!(tap(&mut ui, adv.0, adv.1), [], "Advanced is the page's own");
    let field = |a: &[UiAction]| match a.first() {
        Some(UiAction::SetSetting(SettingChange::Dsp(Dsp::Set(f, _)))) => Some(*f),
        _ => None,
    };
    // Off the values they hold, so each tap changes one.
    let (body_x, body_y) = (|i: usize| cx + if i.is_multiple_of(2) { cw / 8 } else { cw * 9 / 10 }, |i: usize| cy + ch * if i < 2 { 50 } else { 85 } / 100);
    let got: Vec<Option<Field>> = (0..4).map(|i| field(&tap(&mut ui, body_x(i), body_y(i)))).collect();
    assert_eq!(got, [Some(Field::Freq(0)), Some(Field::Gain(0)), Some(Field::Q(0)), Some(Field::Preamp)]);
    // The type: band 1 a peak or a low shelf.
    let kind = eq_top(w, h, 2, true);
    let a = tap(&mut ui, kind.0 + 20, kind.1);
    assert_eq!(a, [dsp(Dsp::Kind(0, oneauto_dsp::Kind::LowShelf))]);
    applied(&mut ui, &hub, a);
    let zero = eq_top(w, h, 3, true);
    assert_eq!(tap(&mut ui, zero.0, zero.1), [dsp(Dsp::Set(Field::Gain(0), 0.0))], "0 dB");
    // The band row's right half: the next band; its type has no choice.
    let band = eq_top(w, h, 1, true);
    assert_eq!(tap(&mut ui, band.0 + 40, band.1), []);
    assert_eq!(field(&tap(&mut ui, body_x(1), body_y(1))), Some(Field::Gain(1)));
    assert_eq!(tap(&mut ui, kind.0 + 20, kind.1), [], "band 2 is a peak only");
    assert_eq!(tap(&mut ui, band.0 - 40, band.1), []);
    assert_eq!(tap(&mut ui, band.0 - 40, band.1), [], "round: band 10");
    let a = tap(&mut ui, kind.0 + 20, kind.1);
    assert_eq!(a, [dsp(Dsp::Kind(9, oneauto_dsp::Kind::HighShelf))]);
    // Back: the ten bands again.
    let back = eq_top(w, h, 0, true);
    assert_eq!(tap(&mut ui, back.0, back.1), [], "Back leaves the advanced view first");
    assert_eq!(field(&tap(&mut ui, cx + cw * 55 / 100, cy + ch * 85 / 100)), Some(Field::Gain(5)));
}

/// fx-dsp: the panels' and the advanced view's targets are 64 px each way at 800×480 (the themes share the geometry).
#[test]
fn dsp_panels_and_advanced_targets_at_least_64px() {
    use UiKey::{Back, Enter, Next};
    let (w, h) = (800u32, 480u32);
    for theme in ["oneauto"] {
        for (screen, keys) in [(Screen::Equaliser, &[Next, Next, Next, Enter][..]), (Screen::Equaliser, &[Next, Next, Next, Next, Enter]), (Screen::Equaliser, &[Next, Next, Next, Next, Next, Enter]), (Screen::Speakers, &[Next, Next, Enter])] {
            let mut ui = shell(w, h);
            ui.set_settings(&Settings { core: if theme == "race" { "race" } else { "main" }.into(), scheme: if theme == "race" { "race" } else { "amber" }.into(), ..Default::default() }, false);
            ui.set_screen(screen);
            let reopen = |ui: &mut Ui, first: bool| {
                for _ in 0..2 {
                    ui.input(UiInput::Key(Back)); // the keyboard, then the panel or the view
                }
                ui.take_actions();
                // O-14: after a probe's touch the first key shows the focus where it was, on the button that opened
                // the panel or the view: Enter then presses it again.
                let keys = if first { keys } else { &[Enter, Enter][..] };
                keys.iter().for_each(|&k| ui.input(UiInput::Key(k)));
                assert_eq!(ui.take_actions(), []);
            };
            reopen(&mut ui, true);
            // Down every tenth, across every fifth: each run of one action is a target.
            let down = (0..10).map(|i| (0..h as i32).step_by(2).map(|y| ((w as f32 * (i * 10 + 5) as f32 / 100.0) as i32, y)).collect::<Vec<_>>());
            let across = (1..5).map(|i| (0..w as i32).step_by(2).map(|x| (x, (h as f32 * (i * 20) as f32 / 100.0) as i32)).collect::<Vec<_>>());
            for line in down.chain(across) {
                let hits: Vec<Option<UiAction>> = line
                    .iter()
                    .map(|&(x, y)| {
                        let a = tap(&mut ui, x, y).into_iter().next().map(same_seek);
                        reopen(&mut ui, false);
                        a
                    })
                    .collect();
                for run in hits.chunk_by(|a, b| a == b).filter(|r| r[0].is_some()) {
                    assert!(run.len() * 2 >= 64, "{theme} {screen:?} {keys:?}: {:?} is {} px", run[0], run.len() * 2);
                }
            }
        }
    }
}

/// O-7: a drag on a slider follows the finger while each value it sets is applied and shown again at once, as the
/// display thread does, by touch or mouse (both come as pointer moves); on the Equaliser and on Speakers. The values
/// shown went into a new model each time, and Slint's repeater dropped the slider holding the press with the old one.
#[test]
fn a_drag_follows_the_finger_as_its_values_apply() {
    let (w, h) = (800, 480);
    for (screen, field) in [(Screen::Equaliser, Field::Gain(5)), (Screen::Speakers, Field::ChannelGain(0))] {
        let (hub, _) = dsp_hub(&format!("drag-{screen:?}"));
        let mut ui = shell(w, h);
        ui.set_settings(&hub.get(), false);
        ui.set_screen(screen);
        let (cx, cy, cw, ch) = page_rect(PageKind::Tall, w, h);
        // A point on the slider: the first, scanning the page, whose press sets `field`.
        let on = |a: &UiAction| matches!(a, UiAction::SetSetting(SettingChange::Dsp(Dsp::Set(f, _))) if *f == field);
        let below = cy + top_h(h) + 8; // under the top row: its Presets and Reset open panels
        let (x, y) = (below..cy + ch).step_by(4).flat_map(|y| (cx..cx + cw).step_by(4).map(move |x| (x, y))).find(|&(x, y)| tap(&mut ui, x, y).iter().any(on)).expect("the slider");
        let vertical = screen == Screen::Equaliser;
        let (x, y) = if vertical { (x + 4, y) } else { (x, y + 4) };
        // Its extent along the drag, from a tap every 4 px: from 15 % in to 85 %, low to high.
        let along: Vec<i32> = if vertical { (y..cy + ch).step_by(4).collect() } else { (x..cx + cw).step_by(4).collect() };
        let hit: Vec<i32> = along.into_iter().filter(|&p| tap(&mut ui, if vertical { x } else { p }, if vertical { p } else { y }).iter().any(on)).collect();
        let (lo, hi) = (hit[0], *hit.last().unwrap());
        let (from, to) = if vertical { (hi - (hi - lo) * 15 / 100, lo + (hi - lo) * 15 / 100) } else { (lo + (hi - lo) * 15 / 100, hi - (hi - lo) * 15 / 100) };
        let at = |p: i32| if vertical { (x, p) } else { (p, y) };
        hub.apply(SettingChange::Dsp(Dsp::Set(field, 0.0)));
        ui.set_settings(&hub.get(), false);
        let mut set = Vec::new();
        let mut step = |ui: &mut Ui, ev: UiInput| {
            ui.input(ev);
            let a = ui.take_actions();
            set.extend(a.iter().filter(|a| on(a)).cloned());
            applied(ui, &hub, a);
        };
        std::thread::sleep(std::time::Duration::from_millis(600)); // no double tap with the scan's last
        let (x0, y0) = at(from);
        step(&mut ui, UiInput::Pointer { x: x0, y: y0, down: true });
        for d in 1..=30 {
            let (x, y) = at(from + (to - from) * d / 30);
            step(&mut ui, UiInput::Move { x, y });
        }
        let (x1, y1) = at(to);
        step(&mut ui, UiInput::Pointer { x: x1, y: y1, down: false });
        assert!(set.len() > 10, "{screen:?}: the drag set {} values: {set:?}", set.len());
        let (got, r) = (hub.get().dsp.get(field), field.range());
        assert!(got > r.min + (r.max - r.min) * 0.75, "{screen:?}: the drag took it to {got}");
    }
}

/// The tall page's top row: one touch target's height.
fn top_h(h: u32) -> i32 {
    (64.0 * (h as f32 / 480.0)).max(64.0) as i32
}

/// The knob on the DSP pages: a turn walks the line (Back, the preset row, Presets, Reset, Advanced, then the bands; on
/// Speakers Back, Reset, then each channel's four); a push holds a slider or a choice, a turn or an arrow then changes
/// it (clockwise more), a push lets it go, and Back while held puts a slider back (O-14). A touch lets it go. fx-dsp: a
/// panel's choices, and the advanced view (its band row held and stepped, the type, 0 dB, the four sliders) by the
/// knob too. Everything set round-trips through the settings file.
#[test]
fn dsp_pages_by_the_knob() {
    use UiKey::{Back, Down, Enter, Left, Next, Prev, Right};
    let (w, h) = (800, 480);
    let (hub, path) = dsp_hub("dsp-knob");
    let mut ui = shell(w, h);
    ui.set_settings(&hub.get(), false);
    ui.set_screen(Screen::Equaliser);
    let keys = |ui: &mut Ui, keys: &[UiKey]| -> Vec<UiAction> {
        let mut other = Vec::new();
        for &k in keys {
            ui.input(UiInput::Key(k));
            let a = ui.take_actions();
            other.extend(applied(ui, &hub, a));
        }
        other
    };
    // After a touch or a page change: the focus shown, then turned back to the line's first stop, Back.
    let start = [Prev; 12];
    let gain = |hub: &SettingsHub, i: usize| hub.get().dsp.bands[i].gain_db;
    assert_eq!(keys(&mut ui, &[Next, Next, Enter, Right]), [], "Back, the preset row held, a step");
    assert_eq!(hub.get().dsp.preset, "Bass");
    keys(&mut ui, &[Left, Enter, Next, Next, Next, Next]); // Flat again; let go; Presets, Reset, Advanced; the first band
    keys(&mut ui, &[Enter, Left]);
    assert_eq!(gain(&hub, 0), -0.5, "held, Left lowers the band");
    keys(&mut ui, &[Next, Next, Next]);
    assert_eq!(gain(&hub, 0), 1.0, "held: a turn on raises it");
    keys(&mut ui, &[Prev, Enter]);
    assert_eq!(gain(&hub, 0), 0.5);
    keys(&mut ui, &[Next, Enter, Next, Next, Back]);
    assert_eq!((gain(&hub, 0), gain(&hub, 1)), (0.5, 0.0), "let go, the turn moved on to the next band; Back put it back");
    ui.input(UiInput::Repeat(Next));
    assert_eq!(ui.take_actions(), [], "let go, a repeat only moves the focus");
    keys(&mut ui, &[Enter]); // the third band held
    tap(&mut ui, 1, 1); // a touch: the knob lets go
    keys(&mut ui, &[Next]);
    assert_eq!(gain(&hub, 2), 0.0, "the first key after a touch only shows the focus");
    // Reset's panel: the knob on its choices (Flat, Default, Cancel), Enter on one.
    tap(&mut ui, 1, 1);
    hub.apply(SettingChange::Dsp(Dsp::Set(Field::Gain(4), 3.0)));
    ui.set_settings(&hub.get(), false);
    keys(&mut ui, &start);
    keys(&mut ui, &[Next, Next, Next, Enter]);
    keys(&mut ui, &[Next, Enter]);
    assert_eq!(gain(&hub, 4), 0.0, "Reset, Flat");
    // Advanced, on band 1 (the last touched); the band row held, Right: band 2; its gain slider held, Left; 0 dB.
    tap(&mut ui, 1, 1);
    keys(&mut ui, &start);
    keys(&mut ui, &[Next, Next, Next, Next, Enter]);
    keys(&mut ui, &start);
    keys(&mut ui, &[Next, Enter, Right, Enter]);
    keys(&mut ui, &[Next, Next, Next, Next, Enter, Left, Left, Enter]); // band 2 has no type: 0 dB, Reset, the frequency, the gain
    assert_eq!(gain(&hub, 1), -1.0, "the advanced view's gain slider");
    keys(&mut ui, &[Prev, Prev, Prev, Enter]);
    assert_eq!(gain(&hub, 1), 0.0, "0 dB");
    assert_eq!(keys(&mut ui, &[Back, Back]), [UiAction::OpenSettings], "Back: the ten bands, then Settings");
    // Speakers: Back, Reset, then Left's level, distance, high-pass and low-pass.
    ui.set_screen(Screen::Speakers);
    tap(&mut ui, 1, 1);
    keys(&mut ui, &start);
    keys(&mut ui, &[Next, Next, Next, Enter]);
    keys(&mut ui, &[Next; 10]);
    // Let go; the high-pass from off to 20 Hz and a sixth of an octave on; the low-pass from off down to 20 kHz.
    keys(&mut ui, &[Enter, Next, Enter, Right, Right, Enter, Next, Enter, Left, Enter]);
    let c = hub.get().dsp.channels;
    assert!((c[0].delay_ms - 0.5).abs() < 1e-9, "{}", c[0].delay_ms);
    assert!((c[0].highpass_hz - 20.0 * 2f64.powf(1.0 / 6.0)).abs() < 1e-9 && c[0].lowpass_hz == 20_000.0, "{:?}", c[0]);
    keys(&mut ui, &[Next, Enter, Left, Enter]);
    assert_eq!(hub.get().dsp.channels[1].gain_db, -0.5, "Right's level");
    // The arrows go by place: from Right's level, Left is Left's level.
    keys(&mut ui, &[Left, Enter, Down, Enter]);
    assert_eq!(hub.get().dsp.channels[0].gain_db, -0.5, "Left's level, by the arrows");
    assert_eq!(load(&path), hub.get(), "the file holds what the screens set");
    assert!(oneauto::settings::check_strict(&path).is_ok(), "{:?}", oneauto::settings::check_strict(&path));
}

/// The status bar says how the audio goes out: "Bit-perfect", "DSP" while the DSP stage runs, nothing when resampled.
#[test]
fn the_status_bar_says_bit_perfect_or_dsp() {
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    ui.set_screen(Screen::Home);
    let mut seen = Vec::new();
    for line in ["audio: USB Audio DAC (usb) 96000 Hz S32_LE bit-perfect", "audio: USB Audio DAC (usb) 96000 Hz S32_LE DSP", "audio: USB Audio DAC (usb) 96000 Hz S32_LE resampled"] {
        ui.set_audio_line(line);
        seen.push(draw(&mut ui, w, h));
        ui.set_audio_line(line);
        let mut buf = vec![0u8; (w * h * 4) as usize];
        assert!(!ui.render_into(&mut buf), "the same line draws nothing");
    }
    assert!(seen[0] != seen[1] && seen[1] != seen[2] && seen[0] != seen[2]);
}

// ---- w1-calls: the call screens ---------------------------------------------------------------------------------

fn call(active: bool, setup: aa_wireless::hfp::Setup, number: &str, name: Option<&str>) -> aa_wireless::PhoneState {
    let call = aa_wireless::hfp::Call { active, setup, number: Some(number.into()), name: name.map(str::to_string), ..Default::default() };
    aa_wireless::PhoneState { connected: true, call, audio: active, ..Default::default() }
}

fn ringing_call() -> aa_wireless::PhoneState {
    call(false, aa_wireless::hfp::Setup::Incoming, "5551234", Some("Alice"))
}

/// The pixels of `r` on the drawn screen.
fn rect_px(ui: &mut Ui, w: u32, h: u32, r: oneauto::display::geometry::Rect) -> Vec<u8> {
    let buf = draw(ui, w, h);
    let (x, y0) = (r.x as u32, r.y as u32);
    (y0..y0 + r.h).flat_map(|y| buf[((y * w + x) * 4) as usize..((y * w + x + r.w) * 4) as usize].to_vec()).collect()
}

/// A call ringing shows its panel over every screen, the projection and a video too: Answer and Reject, each at least
/// 64 px, the knob on Answer at once (and holding it over the projection), taps on it the UI's; gone with the ring.
#[test]
fn incoming_call_over_every_screen() {
    for (w, h) in [(800, 480), (1920, 1080)] {
        let r = incoming_rect(w, h);
        for screen in [Screen::Home, Screen::Settings, Screen::Phone, Screen::Projection, Screen::Video] {
            let mut ui = shell(w, h);
            ui.set_screen(screen);
            let quiet = rect_px(&mut ui, w, h, r);
            assert_eq!(ui.touch_panel(), None);
            ui.set_call(&ringing_call());
            assert_ne!(rect_px(&mut ui, w, h, r), quiet, "{screen:?} {w}x{h}: the panel is drawn");
            assert_eq!(ui.touch_panel(), Some(r), "{screen:?}: its taps are the UI's");
            let answer = UiAction::PhoneCall(aa_wireless::Command::Answer);
            let reject = UiAction::PhoneCall(aa_wireless::Command::HangUp);
            if screen == Screen::Projection {
                assert!(ui.holds_knob(), "over the projection the knob is the panel's");
            }
            assert_eq!(press(&mut ui, &[UiKey::Enter]), std::slice::from_ref(&answer), "{screen:?}: the knob is on Answer");
            assert_eq!(press(&mut ui, &[UiKey::Next, UiKey::Enter]), std::slice::from_ref(&reject), "{screen:?}: then Reject");
            // Taps, every `step` px (1 at 480 lines): each button at least 64 px each way.
            let (y, half, step) = (r.y + r.h as i32 - 40, r.w as i32 / 2, (h / 480) as i32);
            let hits = |ui: &mut Ui, x0: i32, x1: i32, want: &UiAction| (x0..x1).step_by(step as usize).filter(|&x| tap(ui, x, y).contains(want)).count() as i32 * step;
            assert!(hits(&mut ui, r.x + half, r.x + r.w as i32, &answer) >= 64, "{screen:?}: Answer, right");
            assert!(hits(&mut ui, r.x, r.x + half, &reject) >= 64, "{screen:?}: Reject, left");
            let tall = (r.y..r.y + r.h as i32).step_by(step as usize).filter(|&y| tap(&mut ui, r.x + half + 40, y).contains(&answer)).count() as i32 * step;
            assert!(tall >= 64, "{screen:?}: Answer is {tall} px tall");
            ui.set_call(&aa_wireless::PhoneState { connected: true, ..Default::default() });
            assert_eq!(ui.touch_panel(), None, "{screen:?}: gone with the ring");
            assert!(!ui.holds_knob(), "{screen:?}: the knob goes back");
        }
    }
}

/// O-15: a remote's or steering-wheel adapter's phone keys, on every screen: Answer answers a ringing call and nothing
/// else; Hang up rejects one ringing and ends one running; with no call neither does anything.
#[test]
fn call_keys_answer_and_hang_up() {
    use aa_wireless::Command::*;
    use aa_wireless::hfp::Setup;
    let mut ui = shell(800, 480);
    for screen in [Screen::Home, Screen::Projection, Screen::Settings] {
        ui.set_screen(screen);
        ui.set_call(&aa_wireless::PhoneState { connected: true, ..Default::default() });
        ui.take_actions();
        assert_eq!(press(&mut ui, &[UiKey::Answer, UiKey::HangUp]), [], "{screen:?}: no call");
        ui.set_call(&ringing_call());
        ui.take_actions();
        assert_eq!(press(&mut ui, &[UiKey::Answer]), [UiAction::PhoneCall(Answer)], "{screen:?}");
        assert_eq!(press(&mut ui, &[UiKey::HangUp]), [UiAction::PhoneCall(HangUp)], "{screen:?}");
        ui.set_call(&call(true, Setup::None, "5551234", None));
        ui.take_actions();
        assert_eq!(press(&mut ui, &[UiKey::Answer]), [], "{screen:?}: already answered");
        assert_eq!(press(&mut ui, &[UiKey::HangUp]), [UiAction::PhoneCall(HangUp)], "{screen:?}");
    }
}

/// The call card on the Phone page: Mute, Keypad (tones), To phone and End; Answer on a page of the shell opens it.
#[test]
fn call_card_on_the_phone_page() {
    use aa_wireless::Command::*;
    use aa_wireless::hfp::Setup;
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    ui.set_screen(Screen::Home);
    ui.set_call(&ringing_call());
    ui.take_actions();
    ui.set_call(&call(true, Setup::None, "5551234", Some("Alice")));
    assert_eq!(ui.take_actions(), [UiAction::OpenPhone], "answered on Home: the call card");
    ui.set_screen(Screen::Phone);
    let empty = page_px(&mut ui, w, h);
    let line = press(&mut ui, &[UiKey::Next, UiKey::Next, UiKey::Next, UiKey::Enter]);
    assert_eq!(line, [UiAction::CallMute(true)], "Android Auto, Pair phone, then Mute");
    assert_eq!(press(&mut ui, &[UiKey::Next, UiKey::Next, UiKey::Enter]), [UiAction::CallToPhone]);
    assert_eq!(press(&mut ui, &[UiKey::Next, UiKey::Enter]), [UiAction::PhoneCall(HangUp)]);
    assert_eq!(press(&mut ui, &[UiKey::Prev, UiKey::Prev, UiKey::Enter]), [], "Keypad: tones");
    assert_ne!(page_px(&mut ui, w, h), empty, "the keypad replaces the card");
    let (cx, cy, cw, ch) = content_rect(w, h);
    let tones: Vec<UiAction> = (cy..cy + ch).flat_map(|y| tap(&mut ui, cx + cw / 2 + 140, y)).collect();
    assert!(tones.contains(&UiAction::PhoneCall(Dtmf('2'))), "{tones:?}");
    // The audio on the phone: no To phone; the time says so.
    ui.set_call(&aa_wireless::PhoneState { audio: false, ..call(true, Setup::None, "5551234", Some("Alice")) });
    ui.set_call(&aa_wireless::PhoneState { connected: true, ..Default::default() });
    assert_eq!(ui.take_actions(), [], "the call ended: nothing to resume");
}

/// The keypad dials a valid number; Recents fetches the phone's lists and a tap dials one.
#[test]
fn keypad_and_recents() {
    use aa_wireless::Command::*;
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    ui.set_screen(Screen::Phone);
    let mut idle = aa_wireless::PhoneState { connected: true, ..Default::default() };
    ui.set_call(&idle);
    let enter = |ui: &mut Ui, key: UiKey, n: usize| press(ui, &std::iter::repeat_n(key, n).chain([UiKey::Enter]).collect::<Vec<_>>());
    // Connect, Pair phone (no paired rows), then the tabs.
    assert_eq!(enter(&mut ui, UiKey::Next, 4), [], "the Keypad tab");
    // Now Connect, Pair phone, 1 2 3 Delete 4 5 6 Call 7 8 9 * 0 #, then the tabs: from Keypad's tab up to 5.
    assert_eq!(enter(&mut ui, UiKey::Prev, 10), [], "Key 5");
    assert_eq!(press(&mut ui, &[UiKey::Enter, UiKey::Enter]), []);
    assert_eq!(press(&mut ui, &[UiKey::Next, UiKey::Next, UiKey::Enter]), [UiAction::PhoneCall(Dial("555".into()))], "5, 5, 5, Call");
    assert_eq!(press(&mut ui, &[UiKey::Enter]), [], "nothing left to dial");
    // Recents: by touch on its tab.
    let (cx, cy, _, _) = content_rect(w, h);
    let tab = (cx..cx + 340).find(|&x| tap(&mut ui, x, cy + 20 + 92 + 30) == [UiAction::PhoneCall(FetchRecents)]);
    assert!(tab.is_some(), "the Recents tab fetches the lists");
    idle.recents[aa_wireless::hfp::MISSED] = vec![aa_wireless::hfp::Recent { number: "5559876".into(), name: Some("Bob".into()) }];
    ui.set_call(&idle);
    let row: Vec<UiAction> = (cy..cy + 340).flat_map(|y| tap(&mut ui, cx + 412, y)).collect(); // under Missed
    assert!(row.iter().filter(|a| **a == UiAction::PhoneCall(Dial("5559876".into()))).count() >= 64, "{row:?}");
}

/// Media during a call: local music (or a video) is paused when a call rings or is dialled, and played again after;
/// music the user had paused stays paused.
#[test]
fn local_media_paused_for_a_call() {
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    ui.set_screen(Screen::Home);
    let song = NowPlaying { title: "Song".into(), artist: String::new(), album: String::new(), format: String::new(), position_ms: 0, duration_ms: 0, paused: false, shuffle: false, repeat: Repeat::Off, art: None };
    let playing = MediaView { now: Some(song), ..Default::default() };
    ui.set_media(&playing);
    ui.set_call(&ringing_call());
    assert_eq!(ui.take_actions(), [UiAction::Media(Cmd::Pause)]);
    ui.set_media(&MediaView { now: Some(NowPlaying { paused: true, ..playing.now.clone().unwrap() }), ..Default::default() });
    ui.set_call(&call(true, aa_wireless::hfp::Setup::None, "5551234", None));
    assert_eq!(ui.take_actions(), [UiAction::OpenPhone], "answered: no second pause");
    ui.set_call(&aa_wireless::PhoneState { connected: true, ..Default::default() });
    assert_eq!(ui.take_actions(), [UiAction::Media(Cmd::Play)], "the call is over: it plays again");
    ui.set_call(&ringing_call());
    assert_eq!(ui.take_actions(), [], "paused by the user: left paused");
}

/// Home's Phone card says the call: who and its time.
#[test]
fn home_phone_card_shows_the_call() {
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    ui.set_screen(Screen::Home);
    ui.set_phone(true);
    ui.set_call(&aa_wireless::PhoneState { connected: true, ..Default::default() });
    let quiet = page_px(&mut ui, w, h);
    ui.set_call(&call(true, aa_wireless::hfp::Setup::None, "5551234", Some("Alice")));
    assert_ne!(page_px(&mut ui, w, h), quiet, "In a call · Alice · 0:00");
}

// ---- O-14: four-way focus ----------------------------------------------------------------------------------------

/// Every control the knob's line has on a screen is drawn, and the arrows connect them all: from the first control
/// every other is reached, and from every control the first is reached again (no trap). Each arrow either moves to
/// another control or is an edge (stays). `what` names the screen for the messages.
fn assert_focus_graph(ui: &mut Ui, what: &str) -> usize {
    let map = ui.focus_map();
    assert!(!map.is_empty(), "{what}: no line");
    let shown: Vec<String> = map.iter().enumerate().map(|(i, (n, p, go))| format!("{i} {n} {p:?} U/D/L/R {go:?}")).collect();
    let what = &format!("{what}\n{}\n", shown.join("\n"));
    for (name, place, _) in &map {
        assert!(place.is_some() || name.starts_with("Row("), "{what}: {name} is in the line but not drawn");
    }
    let drawn: Vec<usize> = (0..map.len()).filter(|&i| map[i].1.is_some()).collect();
    for &i in &drawn {
        for (d, to) in ["Up", "Down", "Left", "Right"].iter().zip(map[i].2) {
            assert!(to != Some(i), "{what}: {d} from {} stays put as a move", map[i].0);
        }
    }
    // Rows the spatial search reached though not drawn (a list's next row) count as reached.
    let reach = |from: usize| {
        let mut seen = vec![false; map.len()];
        let mut todo = vec![from];
        while let Some(i) = todo.pop() {
            if std::mem::replace(&mut seen[i], true) {
                continue;
            }
            todo.extend(map[i].2.iter().flatten().copied().filter(|&j| map[j].1.is_some()));
        }
        seen
    };
    let first = drawn[0];
    let from_first = reach(first);
    for &i in &drawn {
        assert!(from_first[i], "{what}: {} is not reached from {} by the arrows", map[i].0, map[first].0);
        assert!(reach(i)[first], "{what}: from {} the arrows never come back to {} (a trap)", map[i].0, map[first].0);
    }
    drawn.len()
}

/// N-1: a Network page's sample (invented names): a saved network joined, a new WPA2 one, an open 2.4 GHz one.
fn net_view() -> oneauto::net::NetView {
    use oneauto_net::Security;
    use oneauto_net::policy::{Verdict, Why};
    use oneauto_net::proto::{Net, Phase, Radio, Status};
    let net = |name: &str, freq: u32, sec: Security, saved: bool, verdict: Verdict| Net { ssid: name.as_bytes().to_vec(), freq, bands: if freq < 3000 { 1 } else { 2 }, signal: Some(-60), sec: Some(sec), saved, verdict };
    let st = Status {
        radio: Radio::BesideAp,
        phase: Phase::Online,
        ssid: Some(b"Test Home".to_vec()),
        ip: Some((std::net::Ipv4Addr::new(192, 168, 1, 23), 24)),
        nets: vec![net("Test Home", 5180, Security::Psk, true, Verdict::Join), net("Test New", 5745, Security::Psk, false, Verdict::MoveHotspot(5745)), net("Test Cafe", 2437, Security::Open, false, Verdict::Not(Why::Band24))],
        ..Default::default()
    };
    oneauto::net::NetView { on: true, up: true, loaded: true, status: Some(st), ..Default::default() }
}

/// N-1: Settings › Network by touch: a new network's passphrase typed on the keyboard joins it (never logged), an open
/// one joins at a tap, a saved one connects or is forgotten from its panel, a hidden one asks its name and security.
#[test]
fn network_page_joins_connects_and_forgets() {
    use oneauto_net::Security;
    use oneauto_net::proto::Cmd;
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    ui.set_settings(&Settings { wifi_internet: true, ..Default::default() }, false);
    ui.set_net(&net_view());
    ui.set_screen(Screen::Network);
    let next = |ui: &mut Ui, n: usize| (0..n).for_each(|_| ui.input(UiInput::Key(UiKey::Next)));
    let type_text = |ui: &mut Ui, text: &str| {
        for c in text.chars() {
            let keys = ui.key_labels();
            let i = keys.iter().position(|k| k == &c.to_string()).unwrap_or_else(|| panic!("no key {c} in {keys:?}"));
            ui.press_key_index(i);
        }
    };
    // Test New (row 1): its passphrase, then Done.
    tap(&mut ui, 1, 1);
    next(&mut ui, 5);
    ui.input(UiInput::Key(UiKey::Enter));
    assert!(ui.entry_text().is_some(), "the keyboard is up for the passphrase");
    type_text(&mut ui, "secretpw");
    assert_eq!(ui.field_text(), "\u{2022}".repeat(8), "dots until Show");
    assert_eq!(ui.net_note(), "", "8 characters: nothing more to say");
    let done = ui.key_labels().iter().position(|k| k == "Done").unwrap();
    ui.press_key_index(done);
    let acts = ui.take_actions();
    assert_eq!(acts.len(), 1);
    match &acts[0] {
        UiAction::Net(Cmd::Join { ssid, sec, hidden, secret }) => {
            assert_eq!((ssid.as_slice(), *sec, *hidden, secret.as_ref().map(|s| s.expose())), (&b"Test New"[..], Security::Psk, false, Some("secretpw")));
        }
        a => panic!("{a:?}"),
    }
    assert!(!format!("{acts:?}").contains("secretpw"), "the passphrase never in a debug line");
    // Test Cafe (row 2), open: joins at once. (Each step from a fresh visit: the knob starts at Back.)
    let fresh = |ui: &mut Ui| {
        ui.set_screen(Screen::Home);
        ui.set_screen(Screen::Network);
        tap(ui, 1, 1);
    };
    fresh(&mut ui);
    next(&mut ui, 6);
    ui.input(UiInput::Key(UiKey::Enter));
    assert_eq!(ui.take_actions(), [UiAction::Net(Cmd::Join { ssid: b"Test Cafe".to_vec(), sec: Security::Open, hidden: false, secret: None })]);
    // Test Home (row 0), saved and joined: its panel's first button is Forget (no Connect: it is the one joined).
    fresh(&mut ui);
    next(&mut ui, 4);
    ui.input(UiInput::Key(UiKey::Enter));
    ui.input(UiInput::Key(UiKey::Enter));
    assert_eq!(ui.take_actions(), [UiAction::Net(Cmd::Forget(b"Test Home".to_vec()))]);
    // The Wi-Fi internet switch: Enter turns it, as Settings' on/off rows.
    fresh(&mut ui);
    next(&mut ui, 2);
    ui.input(UiInput::Key(UiKey::Enter));
    assert_eq!(ui.take_actions(), [UiAction::SetSetting(oneauto::settings::SettingChange::WifiInternet(false))]);
}

/// O-14: on every screen, in both themes, at 800×480 and 1920×1080: every control reachable with the arrows, none a trap.
#[test]
fn focus_moves_on_every_page() {
    let queue: Vec<QItem> = (1..=3).map(|i| QItem { source: "internal".into(), rel: format!("{i}.flac").into() }).collect();
    // Every core: Cockpit, Editorial and Mosaic move the rail to a dock, tabs and a tile column, and draw Home their way.
    for (theme, w, h) in [("main", 800u32, 480u32), ("race", 800, 480), ("main", 1920, 1080), ("cockpit", 800, 480), ("editorial", 800, 480), ("mosaic", 800, 480), ("cockpit", 1920, 1080)] {
        let mut ui = shell(w, h);
        ui.set_settings(&Settings { core: theme.into(), scheme: if theme == "race" { "race" } else { "amber" }.into(), ..Default::default() }, false);
        ui.set_media(&MediaView { queue: queue.clone(), ..playing() });
        let screens = [
            (Screen::Home, false), (Screen::Home, true), (Screen::Media, false), (Screen::Browse, false), (Screen::NowPlaying, false), (Screen::Queue, false),
            (Screen::Settings, false), (Screen::Diagnostics, false), (Screen::Phone, true), (Screen::Vehicle, false), (Screen::Connect, false),
            (Screen::ConnectWired, false), (Screen::ConnectWireless, false), (Screen::Apps, false), (Screen::Apps, true), (Screen::Drive, true),
            (Screen::Video, true), (Screen::Equaliser, false), (Screen::Speakers, false), (Screen::Library, false),
            (Screen::SoftwareUpdate, false), (Screen::MicCal, false),
            // f-install: the reverse camera's screen (Back alone).
            (Screen::Camera, false),
            // f-install: the touch calibration's page (Back alone).
            (Screen::TouchCal, false),
            // f-mesh: the Messages page.
            (Screen::Messages, false),
            // f-maps: the Map page; offline navigation's Search page.
            (Screen::Map, false), (Screen::NavSearch, false),
            // f-radio: the Radio page, its tools, the Emergency page.
            (Screen::Radio, false), (Screen::RadioTools, false), (Screen::Emergency, false), (Screen::Hobby, false),
        ];
        let sides = [LayoutMode::Shell, LayoutMode::Split, LayoutMode::Strip].map(|l| (Screen::Projection, true, l));
        for (screen, phone, layout) in screens.into_iter().map(|(s, p)| (s, p, LayoutMode::Full)).chain(sides) {
            ui.set_layout((layout != LayoutMode::Full).then(|| ProjectionLayout::new(layout, (w, h))));
            ui.set_phone(phone);
            match screen {
                Screen::Browse => open(&mut ui, &album()),
                Screen::Messages => {
                    ui.set_messages_demo(10); // f-mesh: the simulated mesh, so the list has rows
                    ui.set_screen(Screen::Messages);
                }
                Screen::Video => {
                    ui.set_media(&MediaView { video: Some(film()), queue: queue.clone(), ..playing() });
                    ui.set_screen(Screen::Video);
                    tap(&mut ui, w as i32 / 2, h as i32 / 3); // the controls up
                }
                s => ui.set_screen(s),
            }
            // shortcut: beside a dock, tabs or a right-hand column, a list longer than the page leaves the way around
            // only past its last row (Down scrolls on), which this graph of drawn places can't follow; those pages are
            // checked in Main and Race.
            let rail = theme == "main" || theme == "race";
            if rail || ui.focus_map().iter().all(|(_, p, _)| p.is_some()) {
                assert_focus_graph(&mut ui, &format!("{theme} {w}x{h} {screen:?} phone {phone} {layout:?}"));
            }
            ui.set_media(&MediaView { queue: queue.clone(), ..playing() });
        }
        // The merge's own states: fx-dsp's panels (Presets, Reset) and the Equaliser's advanced view, opened by the knob
        // (Back, the preset row, Presets, Reset, Advanced; Speakers: Back, Reset); fx-phone's paired list with a phone
        // connected and one not.
        ui.set_layout(None);
        ui.set_phone(false);
        for (screen, turns, what) in [(Screen::Equaliser, 3, "Presets"), (Screen::Equaliser, 4, "Reset"), (Screen::Equaliser, 5, "Advanced"), (Screen::Speakers, 2, "Reset")] {
            ui.set_screen(Screen::Home);
            tap(&mut ui, 1, 1); // no focus, none remembered: the first turn shows it on Back
            ui.set_screen(screen);
            (0..turns).for_each(|_| ui.input(UiInput::Key(UiKey::Next)));
            ui.input(UiInput::Key(UiKey::Enter));
            assert_eq!(ui.take_actions(), [], "{what}");
            assert_focus_graph(&mut ui, &format!("{theme} {w}x{h} {screen:?} {what}"));
        }
        // f-radio: the Radio page with presets, and in its edit mode with one selected.
        ui.set_screen(Screen::Radio);
        let presets = oneauto::radio::RadioSettings { presets: radio_presets(), ..Default::default() };
        ui.set_radio(&oneauto::radio::RadioView::default(), &presets, Some(oneauto_radio::arbiter::Mode::Fm { hz: 98_300_000 }), true);
        assert_focus_graph(&mut ui, &format!("{theme} {w}x{h} Radio with presets"));
        ui.set_radio(&oneauto::radio::RadioView::default(), &Default::default(), None, false);
        // f-radio hobby modes: the Hobby page's four tabs, with stations, sondes and a DRM status in the lists.
        let now = std::time::Instant::now();
        let heard = oneauto::radio::RadioView {
            position: Some((13.0, 80.0)),
            aprs: vec![oneauto::radio::AprsHeard { st: oneauto_radio::aprs::Station { call: "VU2ABC-9".into(), lat: 13.1, lon: 80.0, symbol: ('/', '>'), course: None, speed_kt: None, comment: "Test".into() }, at: now, count: 2 }; 5],
            sondes: vec![oneauto::radio::SondeHeard { fix: oneauto_radio::sonde::Fix { serial: "T1234567".into(), frame: 7, lat: 13.2, lon: 80.1, alt_m: 12_345.0, climb: -4.5, sats: 9 }, hz: 403_000_000, snr: 14.0, at: now }; 5],
            ..Default::default()
        };
        ui.set_radio(&heard, &Default::default(), None, false);
        for tab in 0..4 {
            ui.set_screen(Screen::Home);
            ui.set_screen(Screen::Hobby);
            tap(&mut ui, 1, 1);
            press(&mut ui, &[vec![UiKey::Next; tab + 2], vec![UiKey::Enter]].concat());
            assert_focus_graph(&mut ui, &format!("{theme} {w}x{h} Hobby tab {tab}"));
        }
        ui.set_radio(&oneauto::radio::RadioView::default(), &Default::default(), None, false);
        // drive: each Drive view (its keys change the page, so each is its own line); and the takeover's Acknowledge.
        ui.set_screen(Screen::Drive);
        for view in 0..oneauto::ui::drive::VIEWS.len() {
            ui.set_drive_view(view);
            assert_focus_graph(&mut ui, &format!("{theme} {w}x{h} Drive view {view}"));
        }
        let d = oneauto::vehicle::drive::Drive::new(std::time::Instant::now());
        let take = oneauto::vehicle::drive::Shown { alert: oneauto::vehicle::drive::Alert::Test, tier: 3, critical: true, title: "Test".into(), text: "x".into(), note: String::new() };
        ui.set_drive(&d, &(Some(take), None, None), std::time::Instant::now());
        assert_eq!(assert_focus_graph(&mut ui, &format!("{theme} {w}x{h} takeover")), 1);
        ui.set_drive(&d, &(None, None, None), std::time::Instant::now());
        ui.set_drive_view(0);
        ui.set_screen(Screen::Home);
        ui.set_phone(true);
        ui.set_paired(&[phone("Pixel 9", "AA:AA:AA:AA:AA:01", true), phone("realme RMX3851", "BB:BB:BB:BB:BB:02", false)]);
        ui.set_screen(Screen::Phone);
        assert_focus_graph(&mut ui, &format!("{theme} {w}x{h} Phone, two paired"));
        ui.set_paired(&[]);
        // devices: the Devices list (its rows scroll), a panel opened by the knob, and Detect hardware's wizard.
        ui.set_screen(Screen::Devices);
        ui.set_devices(oneauto::ui::devices::Info { outputs: vec!["Headphones".into()], ..Default::default() });
        assert_focus_graph(&mut ui, &format!("{theme} {w}x{h} Devices"));
        ui.set_screen(Screen::Home);
        tap(&mut ui, 1, 1);
        ui.set_screen(Screen::Devices);
        (0..9).for_each(|_| ui.input(UiInput::Key(UiKey::Next)));
        ui.input(UiInput::Key(UiKey::Enter));
        assert_eq!(ui.take_actions(), [], "a row opens its panel");
        assert_focus_graph(&mut ui, &format!("{theme} {w}x{h} Devices, a panel"));
        ui.input(UiInput::Key(UiKey::Back));
        ui.take_actions();
        ui.set_screen(Screen::Home);
        tap(&mut ui, 1, 1);
        ui.set_screen(Screen::Devices);
        (0..2).for_each(|_| ui.input(UiInput::Key(UiKey::Next)));
        ui.input(UiInput::Key(UiKey::Enter));
        assert_eq!(ui.take_actions(), [UiAction::Detect]);
        assert_focus_graph(&mut ui, &format!("{theme} {w}x{h} Devices, Detect hardware"));
        // N-1: the Network page: off; with its networks; a saved network's panel; a hidden network's security.
        ui.set_screen(Screen::Network);
        assert_focus_graph(&mut ui, &format!("{theme} {w}x{h} Network, off"));
        ui.set_settings(&Settings { core: if theme == "race" { "race" } else { "main" }.into(), scheme: if theme == "race" { "race" } else { "amber" }.into(), wifi_internet: true, ..Default::default() }, false);
        ui.set_net(&net_view());
        ui.set_screen(Screen::Home);
        ui.set_screen(Screen::Network);
        assert_focus_graph(&mut ui, &format!("{theme} {w}x{h} Network, networks"));
        for (row, what) in [(0, "saved panel"), (3, "hidden network's name")] {
            ui.set_screen(Screen::Home);
            tap(&mut ui, 1, 1);
            ui.set_screen(Screen::Network);
            (0..4 + row).for_each(|_| ui.input(UiInput::Key(UiKey::Next)));
            ui.input(UiInput::Key(UiKey::Enter));
            if row == 3 {
                // The name typed (q), then Done: the security choice.
                ui.input(UiInput::Key(UiKey::Enter));
                (0..3).for_each(|_| ui.input(UiInput::Key(UiKey::Down)));
                (0..2).for_each(|_| ui.input(UiInput::Key(UiKey::Right)));
                ui.input(UiInput::Key(UiKey::Enter));
            }
            assert_eq!(ui.take_actions(), [], "{what}");
            assert_focus_graph(&mut ui, &format!("{theme} {w}x{h} Network, {what}"));
        }
        // Apps › Dashcam: no drive; recording with clips (Save incident now, Back, the rows); a clip chosen (Play, Protect,
        // Delete); the delete question.
        ui.set_screen(Screen::Dashcam);
        ui.set_dashcam(dash_view(false, oneauto_dashcam::recorder::State::NoDrive));
        assert_focus_graph(&mut ui, &format!("{theme} {w}x{h} Dashcam, no drive"));
        ui.set_dashcam(dash_view(true, oneauto_dashcam::recorder::State::Recording));
        assert_focus_graph(&mut ui, &format!("{theme} {w}x{h} Dashcam, recording"));
        for _ in 0..4 {
            ui.input(UiInput::Key(UiKey::Next)); // Back, Save incident, Forget drive, the first row
        }
        ui.input(UiInput::Key(UiKey::Enter)); // the first row
        assert_eq!(ui.take_actions(), []);
        assert_focus_graph(&mut ui, &format!("{theme} {w}x{h} Dashcam, a clip chosen"));
        ui.set_screen(Screen::Home);
        ui.set_settings(&Settings { core: if theme == "race" { "race" } else { "main" }.into(), scheme: if theme == "race" { "race" } else { "amber" }.into(), ..Default::default() }, false);
        ui.set_net(&Default::default());
        // Each Settings category, the Phone page's tabs, a call, the pairing panel, a ringing call.
        ui.set_screen(Screen::Settings);
        for c in 0..6 {
            ui.input(UiInput::Key(UiKey::Home));
            ui.take_actions();
            ui.set_screen(Screen::Settings);
            // The categories are the first stops: the c-th by turning, then pushed.
            ui.input(UiInput::Key(UiKey::Next));
            (0..c).for_each(|_| ui.input(UiInput::Key(UiKey::Next)));
            ui.input(UiInput::Key(UiKey::Enter));
            assert_focus_graph(&mut ui, &format!("{theme} {w}x{h} Settings category {c}"));
        }
        ui.set_phone(true);
        ui.set_screen(Screen::Phone);
        ui.set_call(&call(true, aa_wireless::hfp::Setup::None, "5551234", Some("Alice")));
        ui.take_actions();
        assert_focus_graph(&mut ui, &format!("{theme} {w}x{h} Phone on a call"));
        ui.set_call(&aa_wireless::PhoneState { connected: true, ..Default::default() });
        ui.set_screen(Screen::Home);
        ui.set_call(&ringing_call());
        assert_eq!(assert_focus_graph(&mut ui, &format!("{theme} {w}x{h} ringing")), 2, "Answer and Reject only");
        ui.set_call(&aa_wireless::PhoneState { connected: true, ..Default::default() });
        ui.set_wireless(&WirelessState::Pairing { secs_left: 90, request: Some(Confirmation { device: "/org/bluez/hci0/dev_AA".into(), code: 123456 }) }, None);
        ui.set_screen(Screen::Settings);
        assert_focus_graph(&mut ui, &format!("{theme} {w}x{h} pairing code"));
        // N-2: the Software update page with its action (Back, the action, Check when online) and without one.
        ui.set_wireless(&WirelessState::Ready, None);
        ui.set_screen(Screen::SoftwareUpdate);
        ui.set_update(&oneauto_update::ui::Model::default().page());
        let with = assert_focus_graph(&mut ui, &format!("{theme} {w}x{h} update"));
        ui.set_update(&oneauto_update::ui::Model { step: oneauto_update::ui::Step::Checking, ..Default::default() }.page());
        assert_eq!(assert_focus_graph(&mut ui, &format!("{theme} {w}x{h} update, checking")), with - 1, "the action leaves the line while it is gone");
    }
}

/// N-2: About's Check for update opens the Software update page; its action and Check when online are taps at least
/// 64 px tall (in both themes, at 800×480 and 1080p); Restart is no target while the car moves; Back goes to About.
#[test]
fn software_update_page_targets() {
    use oneauto_update::helper::{State, Status};
    use oneauto_update::ui::{Button, Model};
    let status = |state| {
        let running = oneauto_update::format::Release {
            version: oneauto_update::format::Version::parse("0.9.0").unwrap(),
            build: "b".into(),
            kind: oneauto_update::format::Kind::Car,
            from: oneauto_update::format::Version::parse("0.1.0").unwrap(),
        };
        Some(Status { running, slot: None, state, last: None, notice: false })
    };
    for (theme, w, h) in [("oneauto", 800u32, 480u32), ("race", 800, 480), ("oneauto", 1920, 1080)] {
        let mut ui = shell(w, h);
        ui.set_settings(&Settings { core: if theme == "race" { "race" } else { "main" }.into(), scheme: if theme == "race" { "race" } else { "amber" }.into(), ..Default::default() }, false);
        ui.set_screen(Screen::About);
        assert!(distinct(tap_map(&mut ui, w, h).into_iter().flatten()).contains(&UiAction::OpenUpdate), "{theme} {w}x{h}: About");
        ui.set_screen(Screen::SoftwareUpdate);
        let min = 64.0 * h as f32 / 480.0 - 1.0;
        // The tallest run of pixels down the column through `a`'s first tap: its target's height.
        let height = |ui: &mut Ui, a: &UiAction| {
            let x = (0..h as i32).step_by(8).flat_map(|y| (0..w as i32).step_by(8).map(move |x| (x, y))).find(|&(x, y)| tap(ui, x, y).first() == Some(a)).map(|p| p.0);
            let x = x.unwrap_or_else(|| panic!("{theme} {w}x{h}: no tap raises {a:?}"));
            let (mut best, mut run) = (0, 0);
            for y in 0..h as i32 {
                run = if tap(ui, x, y).first() == Some(a) { run + 1 } else { 0 };
                best = best.max(run);
            }
            best as f32
        };
        for (model, a) in [
            (Model::default(), UiAction::Update(Button::Check)),
            (Model { helper: status(State::Ready { target: oneauto_update::format::Version::parse("0.10.0").unwrap() }), ..Model::default() }, UiAction::Update(Button::Restart)),
        ] {
            ui.set_update(&model.page());
            assert!(height(&mut ui, &a) >= min, "{theme} {w}x{h}: {a:?} under 64 px");
        }
        let toggle = UiAction::SetSetting(SettingChange::UpdateCheckOnline(true));
        assert!(height(&mut ui, &toggle) >= min, "{theme} {w}x{h}: Check when online under 64 px");
        // Moving: Restart shows, says why, and is no target.
        let moving = Model { moving: true, helper: status(State::Ready { target: oneauto_update::format::Version::parse("0.10.0").unwrap() }), ..Model::default() };
        ui.set_update(&moving.page());
        assert!(!distinct(tap_map(&mut ui, w, h).into_iter().flatten()).contains(&UiAction::Update(Button::Restart)), "{theme} {w}x{h}: Restart while moving");
        ui.input(UiInput::Key(UiKey::Back));
        assert_eq!(ui.take_actions(), [UiAction::OpenAbout], "{theme} {w}x{h}: Back");
    }
}

/// O-21: over the projection (transparent) a volume change draws the volume at the top centre, over the video; its
/// taps stay the phone's (no panel is routed to the UI); a ringing call's panel wins over it.
#[test]
fn the_volume_overlay_over_the_projection() {
    use aa_wireless::hfp::{Call, Setup};
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    let s = Settings::default();
    ui.set_settings(&s, false);
    ui.set_screen(Screen::Projection);
    let mut buf = vec![0u8; (w * h * 4) as usize];
    let mut alpha = |ui: &mut Ui| {
        ui.redraw();
        ui.render_into(&mut buf);
        px(&buf, w, w / 2, 44)[3]
    };
    assert_eq!(alpha(&mut ui), 0, "nothing over the video");
    ui.set_settings(&Settings { volume: s.volume - 5, ..s.clone() }, false);
    assert_eq!(alpha(&mut ui), 255, "the volume over the video");
    assert!(ui.touch_panel().is_none(), "its taps are the phone's");
    ui.set_phone(true);
    ui.set_call(&aa_wireless::PhoneState { connected: true, call: Call { setup: Setup::Incoming, number: Some("+919845012345".into()), ..Default::default() }, ..Default::default() });
    assert_eq!(alpha(&mut ui), 0, "a ringing call's panel wins");
}

/// pre2: Settings › Sound › Output and microphone, a section of Sound: the output's card and the microphone's (each a
/// sheet of the cards that can), and the chosen card's External DSP profile (a switch); the External DSP start-up
/// volume and ceiling are Volume's. The cards come from the display thread (`set_cards`), read again each second while
/// the section shows and never otherwise. The DSP's rows are dimmed with the reason while the chosen card has the
/// External DSP profile.
#[test]
fn output_and_microphone_page() {
    use oneauto::audio::out::Card;
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    let s = Settings { audio_out: "card:PO100".into(), external_dsp: vec!["PO100".into()], ..Default::default() };
    ui.set_settings(&s, false);
    settings_at(&mut ui, 1, 2);
    assert!(!ui.cards_wanted(), "no card is read while the section is away");
    let (cx, cy, cw, ch) = page_rect(PageKind::Tall, w, h);
    let left = |ui: &mut Ui| -> Vec<UiAction> { (cy..cy + ch).flat_map(|y| tap(ui, cx + cw * 40 / 100, y)).collect() };
    let sound = left(&mut ui);
    assert!(!sound.iter().any(|a| matches!(a, UiAction::SetSetting(SettingChange::Dsp(_)))), "the DSP rows take no step: {sound:?}");
    settings_at(&mut ui, 1, 1);
    assert!(ui.cards_wanted());
    let card = |id: &str, name: &str, play, capture| Card { id: id.into(), driver: "USB-Audio".into(), name: name.into(), play, capture };
    ui.set_cards(vec![card("PO100", "S.M.S.L PO100", true, false), card("Device", "USB Audio Device", false, true)]);
    assert!(!ui.cards_wanted(), "read again a second later");
    let set = UiAction::SetSetting;
    assert!(find_setting(&mut ui, w, h, &set(SettingChange::ExternalDsp("PO100".into(), false))).is_some(), "the profile's switch");
    // The knob: the output's sheet, on the card now; Automatic picked. The microphone's sheet: the card that records.
    let keys = |ui: &mut Ui, ks: &[UiKey]| {
        ks.iter().for_each(|&k| ui.input(UiInput::Key(k)));
        ui.take_actions()
    };
    settings_at(&mut ui, 1, 1);
    assert_eq!(keys(&mut ui, &[UiKey::Enter, UiKey::Up, UiKey::Enter]), [set(SettingChange::AudioOut("auto".into()))]);
    settings_at(&mut ui, 1, 1);
    assert_eq!(keys(&mut ui, &[UiKey::Down, UiKey::Enter, UiKey::Down, UiKey::Enter]), [set(SettingChange::Mic("card:Device".into()))]);
    // Volume: the External DSP's start-up level and ceiling.
    settings_at(&mut ui, 1, 0);
    assert_eq!(keys(&mut ui, &[UiKey::Down, UiKey::Enter, UiKey::Right, UiKey::Enter]), [set(SettingChange::VolumeStartStep(5))]);
    assert_eq!(keys(&mut ui, &[UiKey::Down, UiKey::Enter, UiKey::Left, UiKey::Enter]), [set(SettingChange::VolumeMaxStep(-5))]);
}

/// drive: the UI draws only what changed (swapped buffers): after a run of Drive frames into two alternating buffers,
/// each holds exactly the whole frame, every view; and a whole Drive page in the demo says so in its title.
#[test]
fn partial_frames_match_whole_ones_on_every_drive_view() {
    use oneauto::vehicle::drive::Drive;
    let (w, h) = (800u32, 480u32);
    let mut ui = shell(w, h);
    let ds = oneauto::settings::DriveSettings { demo: true, ..Default::default() };
    ui.set_settings(&Settings { drive: ds.clone(), ..Default::default() }, false);
    ui.set_screen(Screen::Drive);
    let t0 = std::time::Instant::now();
    let mut d = Drive::new(t0);
    let mut bufs = [vec![0u8; (w * h * 4) as usize], vec![0u8; (w * h * 4) as usize]];
    let (mut back, mut at) = (0, t0);
    for view in 0..oneauto::ui::drive::VIEWS.len() {
        ui.set_drive_view(view);
        for _ in 0..30 {
            at += std::time::Duration::from_millis(250);
            let a = d.tick(at, &ds);
            ui.set_drive(&d, &a, at);
            if ui.render_into(&mut bufs[back]) {
                back ^= 1;
            }
        }
        // The other buffer gets the last frame's changes too (the display's stale frame), then both are the whole frame.
        ui.refresh();
        if ui.render_into(&mut bufs[back]) {
            back ^= 1;
        }
        let mut whole = vec![0u8; (w * h * 4) as usize];
        ui.redraw();
        assert!(ui.render_into(&mut whole));
        for (i, b) in bufs.iter().enumerate() {
            let differ = b.as_chunks::<4>().0.iter().zip(whole.as_chunks::<4>().0).filter(|(x, y)| x != y).count();
            assert_eq!(differ, 0, "view {view}: buffer {i} differs from the whole frame in {differ} pixels");
        }
        // A whole frame counts as a change for the next: draw once more into each so the swap order holds.
        for _ in 0..2 {
            ui.refresh();
            if ui.render_into(&mut bufs[back]) {
                back ^= 1;
            }
        }
    }
}

#[test]
fn lights_input_switches_night_only_on_a_change() {
    let mut ui = shell(800, 480);
    ui.lights(Some(true));
    assert_eq!(ui.take_actions(), [], "off by default");
    let mut s = Settings::default();
    s.drive.lights_night = true;
    ui.set_settings(&s, false);
    ui.lights(Some(false));
    assert_eq!(ui.take_actions(), [], "lights off, and night is already off");
    ui.lights(Some(true));
    assert_eq!(ui.take_actions(), [UiAction::SetSetting(SettingChange::Night(true))]);
    ui.lights(Some(true));
    assert_eq!(ui.take_actions(), [], "no change, no action: the Day/night key still works");
    // Night mode Auto follows the input's level, a change or not; Day without one.
    let s = Settings { night_mode: "auto".into(), ..Settings::default() };
    ui.set_settings(&s, false);
    ui.lights(Some(true));
    assert_eq!(ui.take_actions(), [UiAction::SetSetting(SettingChange::Night(true))]);
    ui.set_settings(&Settings { night: true, ..s }, false);
    ui.lights(Some(false));
    assert_eq!(ui.take_actions(), [UiAction::SetSetting(SettingChange::Night(false))]);
}

fn radio_presets() -> Vec<oneauto::radio::Station> {
    use oneauto_radio::arbiter::Mode;
    vec![
        oneauto::radio::Station { mode: Mode::Fm { hz: 91_100_000 }, name: "SURYA FM".into() },
        oneauto::radio::Station { mode: Mode::Fm { hz: 98_300_000 }, name: String::new() },
        oneauto::radio::Station { mode: Mode::Am { hz: 1_035_000 }, name: "MW 1035".into() },
    ]
}

/// f-radio: Media's Radio tile opens the Radio page; its buttons and rows raise the radio's commands; while it is
/// the source, the bottom bar's keys are the radio's and the chip opens its page.
#[test]
fn radio_tile_page_and_keys() {
    use oneauto::radio::{RadioCmd, RadioSettings, RadioView};
    use oneauto_radio::arbiter::Mode;
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    ui.set_media(&sources());
    ui.set_screen(Screen::Media);
    assert!(find(&mut ui, w, h, &UiAction::OpenRadio).is_some(), "the Radio tile");
    ui.set_screen(Screen::Radio);
    let s = RadioSettings { presets: radio_presets(), ..Default::default() };
    ui.set_radio(&RadioView::default(), &s, None, false);
    // Each from a fresh visit: the page's own taps (the list, Edit, a preset's name) change it on the way.
    for a in [UiAction::Radio(RadioCmd::Scan), UiAction::Radio(RadioCmd::Band), UiAction::Radio(RadioCmd::Seek(true)), UiAction::Radio(RadioCmd::Seek(false)), UiAction::Radio(RadioCmd::Toggle), UiAction::Radio(RadioCmd::Save), UiAction::OpenMedia] {
        ui.set_screen(Screen::Home);
        ui.set_screen(Screen::Radio);
        assert!(find(&mut ui, w, h, &a).is_some(), "{a:?} on the page");
    }
    // Tools: the spectrum a megahertz up, the calibration and its saving; Back to the Radio page.
    ui.set_screen(Screen::Home);
    ui.set_screen(Screen::Radio);
    assert!(find(&mut ui, w, h, &UiAction::OpenRadioTools(98_300_000)).is_some(), "Tools, at the station last tuned");
    ui.set_screen(Screen::RadioTools);
    tap(&mut ui, 1, 1);
    assert_eq!(press(&mut ui, &[UiKey::Next, UiKey::Next, UiKey::Next, UiKey::Enter]), [UiAction::Radio(RadioCmd::View(Some(99_300_000)))], "Back, down, up");
    for a in [UiAction::Radio(RadioCmd::Calibrate), UiAction::Radio(RadioCmd::SaveCal), UiAction::OpenRadio] {
        assert!(find(&mut ui, w, h, &a).is_some(), "{a:?} on Tools");
    }
    // Tools › Hobby: the knob's line is Back, the four tabs, Listen and the two steps; Listen tunes the tab's mode (the
    // setting's frequency); the Passes tab has no Listen; Back returns to Tools.
    ui.set_screen(Screen::RadioTools);
    assert!(find(&mut ui, w, h, &UiAction::OpenHobby).is_some(), "Hobby on Tools");
    ui.set_screen(Screen::Hobby);
    tap(&mut ui, 1, 1);
    assert_eq!(press(&mut ui, &[[UiKey::Next; 6].as_slice(), &[UiKey::Enter]].concat()), [UiAction::Radio(RadioCmd::Tune(Mode::Aprs { hz: 145_825_000 }))], "Listen, on APRS");
    assert_eq!(press(&mut ui, &[[UiKey::Next; 2].as_slice(), &[UiKey::Enter]].concat()), [UiAction::SetSetting(SettingChange::AprsHz(144_390_000))], "the next region");
    assert_eq!(press(&mut ui, &[[UiKey::Prev; 5].as_slice(), &[UiKey::Enter]].concat()), [], "the Sondes tab");
    assert_eq!(press(&mut ui, &[[UiKey::Next; 3].as_slice(), &[UiKey::Enter]].concat()), [UiAction::Radio(RadioCmd::Tune(Mode::Sonde { hz: 403_000_000 }))], "Listen, on Sondes");
    assert_eq!(press(&mut ui, &[[UiKey::Prev; 2].as_slice(), &[UiKey::Enter]].concat()), [], "the Passes tab");
    assert_eq!(press(&mut ui, &[[UiKey::Next; 2].as_slice(), &[UiKey::Enter]].concat()), [], "Passes: the step keys only (no Listen), no passes yet");
    assert_eq!(press(&mut ui, &[[UiKey::Prev; 5].as_slice(), &[UiKey::Enter]].concat()), [UiAction::OpenRadioTools(98_300_000)], "Back");
    // Apps › Emergency: a group off asks for the licence first.
    ui.set_screen(Screen::Emergency);
    assert!(find(&mut ui, w, h, &UiAction::Radio(RadioCmd::Squelch)).is_some(), "the squelch");
    ui.set_screen(Screen::Home);
    ui.set_screen(Screen::Emergency);
    tap(&mut ui, 1, 1);
    // Back, Scan, Squelch, Rec, previous, play, next, Save, then the groups: Marine VHF is the second.
    assert_eq!(press(&mut ui, &[[UiKey::Next; 10].as_slice(), &[UiKey::Enter]].concat()), []);
    assert!(find(&mut ui, w, h, &UiAction::Radio(RadioCmd::Licence("marine".into(), true))).is_some(), "the licence question, answered");
    // The knob: the page's thirteen controls, then the first preset, which tunes.
    ui.set_screen(Screen::Home);
    ui.set_screen(Screen::Radio);
    tap(&mut ui, 1, 1);
    assert_eq!(press(&mut ui, &[[UiKey::Next; 14].as_slice(), &[UiKey::Enter]].concat()), [UiAction::Radio(RadioCmd::Tune(Mode::Fm { hz: 91_100_000 }))]);
    // The radio plays: the bar's keys are its own, and Media's chip opens its page.
    ui.set_radio(&RadioView::default(), &s, Some(Mode::Fm { hz: 98_300_000 }), true);
    ui.set_screen(Screen::Home);
    let all: Vec<UiAction> = (0..h as i32).step_by(4).flat_map(|y| (0..w as i32).step_by(8).map(move |x| (x, y))).flat_map(|(x, y)| tap(&mut ui, x, y)).collect();
    assert!(all.contains(&UiAction::Radio(RadioCmd::Next)) && all.contains(&UiAction::Radio(RadioCmd::Toggle)), "the media keys drive the radio");
    assert!(!all.iter().any(|a| matches!(a, UiAction::Media(Cmd::Next))), "not the local player's");
}

/// Offline navigation's pages in every core, at both sizes: the Search page (empty, with results, with the keyboard up),
/// and the Map page asking for a route, previewing it, with the route's problem, guiding and arrived. On each one
/// every control is reachable with the arrows, none is a trap, and each is at least 64 px.
#[test]
fn navigation_pages_are_reachable_and_big_enough_in_every_core() {
    use oneauto::nav::Nav;
    use oneauto::ui::map::Fix;
    use oneauto::ui::navigate::Phase;
    const FIX: Fix = Fix { lat: 12.9716, lon: 77.5946, heading: Some(0.0), kph: Some(0.0), acc_m: 5.0, stale: false };
    for (core, w, h) in [("main", 800u32, 480u32), ("race", 800, 480), ("main", 1920, 1080), ("cockpit", 800, 480), ("editorial", 800, 480), ("mosaic", 800, 480), ("cockpit", 1920, 1080), ("editorial", 1920, 1080), ("mosaic", 1920, 1080)] {
        let scheme = if core == "race" { "race" } else { "amber" };
        let mut ui = shell(w, h);
        let drive = oneauto::settings::DriveSettings { demo: true, ..Default::default() };
        ui.set_settings(&Settings { core: core.into(), scheme: scheme.into(), drive, ..Default::default() }, false);
        ui.set_nav(Nav::demo());
        ui.set_map_reader(std::sync::Arc::new(|| Err(std::io::Error::other("no map reader in this test"))));
        let dir = std::env::temp_dir().join(format!("oneauto-navui-pages-{}-{core}-{w}", std::process::id()));
        let _ = std::fs::create_dir_all(dir.join("data"));
        ui.set_map_dirs(dir.clone(), dir.join("data"));
        let t0 = std::time::Instant::now();
        let mut clock = 0u64;
        let mut pump = |ui: &mut Ui, done: &dyn Fn(&mut Ui) -> bool| {
            for _ in 0..600 {
                clock += 1;
                ui.set_map_fix_at(Some(FIX), t0 + std::time::Duration::from_secs(clock));
                if done(ui) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            panic!("{core} {w}x{h}: never settled");
        };
        let check = |ui: &mut Ui, what: &str| {
            let name = format!("{core} {w}x{h} {what}");
            // beside a dock, tabs or a right-hand column the graph of drawn places can't follow every list (see
            // focus_moves_on_every_page): checked in Main and Race, and wherever every stop is drawn.
            let rail = core == "main" || core == "race";
            let map = ui.focus_map();
            // (While the keyboard is up the field is outlined as typing, not as a stop: the library's search is the same.)
            if !what.contains("typing") && (rail || map.iter().all(|(_, p, _)| p.is_some())) {
                assert_focus_graph(ui, &name);
            }
            for (stop, at, _) in map.into_iter().filter(|s| ["Nav", "Map", "Back", "Entry"].iter().any(|p| s.0.starts_with(p))) {
                if let Some((_, _, aw, ah)) = at {
                    assert!(aw >= 63.5 && ah >= 63.5, "{name}: {stop} is {aw}x{ah}");
                }
            }
        };
        let has = |ui: &mut Ui, stop: &str| ui.focus_map().iter().any(|s| s.0 == stop);
        let press = |ui: &mut Ui, stop: &str| {
            let (x, y, bw, bh) = ui.focus_map().into_iter().find(|s| s.0 == stop).and_then(|s| s.1).unwrap_or_else(|| panic!("{core} {w}x{h}: {stop} is not drawn"));
            tap(ui, (x + bw / 2.0) as i32, (y + bh / 2.0) as i32)
        };
        ui.set_map_fix_at(Some(FIX), t0);
        // Home with offline maps installed: the idle card offers Navigate (with a phone, and without), which opens the search.
        assert!(!has(&mut ui, "NavGo"), "no maps: no Navigate on Home");
        ui.set_offline_maps(true);
        for phone in [true, false] {
            ui.set_phone(phone);
            ui.set_screen(Screen::Home);
            check(&mut ui, "Home, Navigate");
            assert!(has(&mut ui, "NavGo"));
        }
        assert_eq!(press(&mut ui, "NavGo"), [UiAction::OpenNavSearch], "{core} {w}x{h}");
        ui.set_phone(false);
        ui.set_offline_maps(false);
        ui.set_screen(Screen::Map);
        check(&mut ui, "Map, idle");
        assert!(has(&mut ui, "NavGo"));
        ui.set_screen(Screen::NavSearch);
        check(&mut ui, "Search, empty");
        press(&mut ui, "Entry");
        check(&mut ui, "Search, typing");
        let done = ui.key_labels().iter().position(|l| l == "Done").unwrap();
        ui.press_key_index(done);
        press(&mut ui, "NavFuel");
        pump(&mut ui, &|ui| has(ui, "Row(0)"));
        check(&mut ui, "Search, results");
        assert_eq!(press(&mut ui, "Row(0)"), [UiAction::OpenMap]);
        ui.set_screen(Screen::Map);
        pump(&mut ui, &|ui| ui.guide().phase() == Phase::Preview);
        check(&mut ui, "Map, route preview");
        assert!(has(&mut ui, "NavStart") && has(&mut ui, "NavCancel"));
        // Several stops: Add stop opens the search, a second place (typed coordinates) joins, the list has Remove keys.
        assert!(has(&mut ui, "NavAdd") && !has(&mut ui, "NavStops"));
        assert_eq!(press(&mut ui, "NavAdd"), [UiAction::OpenNavSearch]);
        ui.set_screen(Screen::NavSearch);
        press(&mut ui, "Entry");
        for c in "12.9756, 77.6006".chars() {
            for _ in 0..2 {
                let labels = ui.key_labels();
                let key = if c == ' ' { "Space".to_string() } else { c.to_string() };
                if let Some(i) = labels.iter().position(|l| *l == key) {
                    ui.press_key_index(i);
                    break;
                }
                let i = labels.iter().position(|l| l == "123" || l == "ABC").unwrap();
                ui.press_key_index(i);
            }
        }
        let done = ui.key_labels().iter().position(|l| l == "Done").unwrap();
        ui.press_key_index(done);
        assert_eq!(press(&mut ui, "Row(0)"), [UiAction::OpenMap]);
        ui.set_screen(Screen::Map);
        pump(&mut ui, &|ui| ui.guide().phase() == Phase::Preview);
        assert_eq!(ui.guide().stops().len(), 2);
        check(&mut ui, "Map, two stops");
        assert!(has(&mut ui, "NavAdd") && has(&mut ui, "NavStops") && has(&mut ui, "NavStart"));
        assert_eq!(press(&mut ui, "NavStops"), [UiAction::OpenNavStops]);
        ui.set_screen(Screen::NavStops);
        check(&mut ui, "Stops list");
        assert!(has(&mut ui, "NavRm0") && has(&mut ui, "NavRm1") && !has(&mut ui, "NavRm2") && has(&mut ui, "Back") && has(&mut ui, "NavAdd"));
        assert_eq!(press(&mut ui, "Back"), [UiAction::OpenMap]);
        ui.set_screen(Screen::Map);
        pump(&mut ui, &|ui| ui.guide().phase() == Phase::Preview);
        press(&mut ui, "NavStart");
        pump(&mut ui, &|ui| ui.guide().output().is_some());
        check(&mut ui, "Map, guiding");
        assert!(has(&mut ui, "NavStop") && has(&mut ui, "NavSkip"), "Skip stop while a stop is ahead");
        // The pages around: the strip is not a knob stop (a tap opens the map), and nothing else changed.
        ui.set_screen(Screen::Media);
        check(&mut ui, "Media while guiding");
        ui.set_screen(Screen::Map);
        pump(&mut ui, &|ui| ui.guide().phase() == Phase::Arrived);
        check(&mut ui, "Map, arrived");
        assert!(has(&mut ui, "NavDone"));
        press(&mut ui, "NavDone");
        // A route no pack covers: the card says why and offers Maps settings.
        ui.set_screen(Screen::NavSearch);
        press(&mut ui, "Entry");
        for c in "40.5, 10.5".chars() {
            for _ in 0..2 {
                let labels = ui.key_labels();
                let key = if c == ' ' { "Space".to_string() } else { c.to_string() };
                if let Some(i) = labels.iter().position(|l| *l == key) {
                    ui.press_key_index(i);
                    break;
                }
                let i = labels.iter().position(|l| l == "123" || l == "ABC").unwrap();
                ui.press_key_index(i);
            }
        }
        let done = ui.key_labels().iter().position(|l| l == "Done").unwrap();
        ui.press_key_index(done);
        press(&mut ui, "Row(0)");
        ui.set_screen(Screen::Map);
        pump(&mut ui, &|ui| ui.guide().phase() == Phase::Preview);
        check(&mut ui, "Map, no map for the place");
        assert!(has(&mut ui, "NavMaps") && !has(&mut ui, "NavStart"));
        assert_eq!(press(&mut ui, "NavMaps"), [UiAction::OpenMaps]);
    }
}

/// The dashcam's view for the Dashcam page: two clips (the older protected), in `state`.
fn dash_view(drive: bool, state: oneauto_dashcam::recorder::State) -> oneauto::dashcam::View {
    use oneauto_dashcam::store::{Clip, stem_time};
    let clip = |stem: &str, bytes, protected| Clip { stem: stem.into(), bytes, protected, start: stem_time(stem).unwrap(), modified: 0 };
    let clips = if drive { vec![clip("20261203-100500", 45_000_000, true), clip("20261203-100600", 12_000_000, false)] } else { vec![] };
    oneauto::dashcam::View {
        settings: oneauto_dashcam::Settings { enabled: true, ..Default::default() },
        current: drive.then(|| "20261203-100600".to_string()),
        state,
        drive,
        free: drive.then_some(118_000_000_000),
        clips,
        older: 0,
        used: 0,
        incident: false,
        incident_failed: false,
        note: None,
        candidate: None,
    }
}

/// Apps › Dashcam by touch and keys: Save incident now only while recording; a clip tapped enables Play (through the
/// player, from the dashcam source), Protect and Delete; Delete asks and Keep it changes nothing.
#[test]
fn dashcam_page_buttons_and_the_delete_question() {
    use oneauto::dashcam::DashCmd;
    use oneauto_dashcam::recorder::State;
    let mut ui = shell(800, 480);
    ui.set_screen(Screen::Dashcam);
    ui.set_dashcam(dash_view(true, State::Recording));
    let names = |ui: &mut Ui| ui.focus_map().into_iter().map(|s| s.0).collect::<Vec<_>>();
    let before = names(&mut ui);
    assert!(before.contains(&"DashIncident".to_string()) && !before.contains(&"DashPlay".to_string()), "{before:?}");
    ui.set_dashcam(dash_view(true, State::Idle));
    assert!(!names(&mut ui).contains(&"DashIncident".to_string()), "not recording: nothing to save");
    ui.set_dashcam(dash_view(true, State::Recording));
    let k = |ui: &mut Ui, key| ui.input(UiInput::Key(key));
    (0..4).for_each(|_| k(&mut ui, UiKey::Next)); // Back, Save incident, Forget drive, the first row
    k(&mut ui, UiKey::Enter);
    let after = names(&mut ui);
    for b in ["DashPlay", "DashProtect", "DashDelete"] {
        assert!(after.contains(&b.to_string()), "{b} once a clip is chosen: {after:?}");
    }
    // Protect: the newest clip is the first row, unprotected: it asks to protect.
    (0..2).for_each(|_| k(&mut ui, UiKey::Prev));
    k(&mut ui, UiKey::Enter);
    assert_eq!(ui.take_actions(), [UiAction::Dashcam(DashCmd::Protect("20261203-100600".into(), true))]);
    // Delete asks first; Back keeps it.
    k(&mut ui, UiKey::Next);
    k(&mut ui, UiKey::Enter);
    assert_eq!(ui.take_actions(), []);
    assert_eq!(names(&mut ui)[..2], ["DashDelYes", "DashDelNo"], "the question first, then the rail");
    k(&mut ui, UiKey::Back);
    assert!(names(&mut ui).contains(&"DashDelete".to_string()), "kept");
    assert_eq!(ui.take_actions(), []);
}

/// M5: a labelled drive nobody paired is offered with a button that pairs it; the paired drive offers Forget.
#[test]
fn the_dashcam_page_pairs_and_forgets_a_drive() {
    use oneauto::dashcam::DashCmd;
    use oneauto_dashcam::recorder::State;
    let mut ui = Ui::new(800, 480);
    ui.load_shell(false);
    ui.set_screen(Screen::Dashcam);
    let cand = oneauto_dashcam::store::Candidate { fs: "FAT".into(), size: 31_914_983_424 };
    ui.set_dashcam(oneauto::dashcam::View { candidate: Some(cand), ..dash_view(false, State::NoDrive) });
    let k = |ui: &mut Ui, key| ui.input(UiInput::Key(key));
    (0..2).for_each(|_| k(&mut ui, UiKey::Next)); // Back, then the drive button
    k(&mut ui, UiKey::Enter);
    assert_eq!(ui.take_actions(), [UiAction::Dashcam(DashCmd::Pair)]);
    ui.set_dashcam(dash_view(true, State::Idle)); // the same button, now Forget
    k(&mut ui, UiKey::Enter);
    assert_eq!(ui.take_actions(), [UiAction::Dashcam(DashCmd::Forget)]);
}
