// SPDX-License-Identifier: GPL-3.0-or-later
//! Settings › Vehicle › Devices: the two hardware pages after the device kinds (docs/design/storage.md): "Hardware options"
//! (booted from, display type, audio board, USB-C mode: each a boot option that takes effect after a restart) and "USB drive
//! mode" (the media partition shown to a computer on the USB-C port, with its warnings and status). Pure: rows come from
//! `Hw` (crate::hardware) and say what a tap asks; the display thread does it.

use oneauto_update::bootopts::{BOARDS, DISPLAYS};

use super::UiAction;
use super::devices::{Go, Row, info, row};
use crate::hardware::{Hw, HwCmd, MAX_CHOSEN, chosen};
use crate::power::Request;

/// The pages, in the list after the device kinds: (name, what the list says before the page is opened).
pub const PANELS: [(&str, &str); 3] = [
    ("Hardware options", "booted-from, display type, audio board, USB-C mode"),
    ("USB drive mode", "copy maps and music from a computer over the USB-C port"),
    ("Second screen and rotation", "a second HDMI monitor, and why the panel cannot be turned"),
];

fn hw_cmd(c: HwCmd) -> Go {
    Go::Ui(Box::new(UiAction::Hw(c)))
}

/// The list's line for page `n`.
pub fn list_line(n: usize, hw: &Hw) -> String {
    let (name, what) = PANELS[n];
    match n {
        0 if hw.pending() => format!("{name}: a change waits for a restart"),
        1 if hw.storage_active() => format!("{name}: {}", hw.storage.1),
        1 if hw.device_mode => format!("{name}: ready (USB-C is a USB device)"),
        _ => format!("{name}: {what}"),
    }
}

/// What a waiting change needs, and why the last one didn't happen. A change is tried, not written for good: the helper
/// puts it in the trial boot sector, a restart boots it once, and it stays only once the screen is up (a display change:
/// once Keep is tapped on it); a screen that stays dark, or no Keep in 15 s, and the next start is the old setting again.
fn change_rows(hw: &Hw) -> Vec<Row> {
    let mut rows = Vec::new();
    if !hw.failure().is_empty() {
        rows.push(Row { bad: true, ..info(hw.failure(), "Undone") });
    }
    if hw.pending() {
        match hw.ready() {
            Some(true) => rows.push(row("Restart now to try the new display setting", "Keep in 15 s", Go::Ui(Box::new(UiAction::Hw(HwCmd::TryRestart))))),
            Some(false) => rows.push(row("Restart now to try the change", "It stays once the unit has started properly", Go::Ui(Box::new(UiAction::Hw(HwCmd::TryRestart))))),
            None => rows.push(info("Waiting for the system to take the change (an update may be running)", "Waiting")),
        }
    }
    rows
}

fn restart_row(hw: &Hw) -> Vec<Row> {
    if hw.opt.is_some() {
        return change_rows(hw);
    }
    // No helper (a dev host): a plain restart is what applies it.
    vec![row("Restart now", "Applies the change", Go::Ui(Box::new(UiAction::Power(Request::Reboot))))]
}

/// The page's rows, its line beside Back (the status line), and the top button's label ("" none).
pub fn panel(n: usize, hw: &Hw, s: &crate::settings::Settings) -> (Vec<Row>, String, &'static str) {
    match n {
        0 => options(hw),
        1 => usb_drive(hw),
        _ => second_screen(hw, &s.screen.second),
    }
}

fn options(hw: &Hw) -> (Vec<Row>, String, &'static str) {
    let o = &hw.options;
    let mut rows = Vec::new();
    let booted = if hw.booted_from.is_empty() { "not known".to_string() } else { format!("{} ({})", hw.booted_from, hw.data_dev) };
    rows.push(info(format!("Booted from: {booted}"), ""));
    rows.push(info(format!("Root: {}", if hw.root.is_empty() { "not known" } else { &hw.root }), "From the boot command line"));
    // A choice that would be the third is refused in words, not truncated (the boot sector holds two).
    let full = chosen(o) >= MAX_CHOSEN;
    let mark = |on: bool| if on { "Chosen" } else { "" };
    rows.push(info("Display type (HDMI is the default; a DSI panel needs its ribbon cable; touch works by itself):", "After restart"));
    for d in &DISPLAYS {
        let on = o.display == d.id;
        let blocked = !on && d.id != "hdmi" && o.display == "hdmi" && full;
        rows.push(row(format!("{}: {}", d.label, d.note), if blocked { "Turn another option off first" } else { mark(on) }, if blocked { Go::Nothing } else { hw_cmd(HwCmd::Display(d.id.into())) }));
    }
    rows.push(info("Audio board (an I2S DAC on the header; the jack, HDMI and USB audio stay for none):", "After restart"));
    rows.push(row("None", mark(o.audio.is_empty()), hw_cmd(HwCmd::Audio(String::new()))));
    for b in &BOARDS {
        let on = o.audio == b.id;
        let blocked = !on && o.audio.is_empty() && full;
        let zero = if b.mixer.is_some() { "its volume control is set to 0 dB by OneAuto" } else { "no hardware volume" };
        rows.push(row(format!("{}: {zero}", b.label), if blocked { "Turn another option off first" } else { mark(on) }, if blocked { Go::Nothing } else { hw_cmd(HwCmd::Audio(b.id.into())) }));
    }
    rows.push(info("USB-C port:", "After restart"));
    let dev = o.usb_device == Some(true);
    rows.push(row("USB-C as a host: for a drive, a camera or an adapter (the default)", mark(!dev), hw_cmd(HwCmd::UsbDevice(false))));
    let blocked = !dev && full;
    rows.push(row("USB-C as a USB device: for USB drive mode; the unit then cannot use USB-C as a host", if blocked { "Turn another option off first" } else { mark(dev) }, if blocked { Go::Nothing } else { hw_cmd(HwCmd::UsbDevice(true)) }));
    if hw.opt.is_some() || hw.pending() {
        rows.extend(restart_row(hw));
    }
    let note = if hw.pending() { "Changed: tried at the next restart, and kept once it runs (Restart now below)." } else { "Each choice is tried at a restart and kept once it runs; any two of the three fit." };
    (rows, note.into(), "")
}

fn usb_drive(hw: &Hw) -> (Vec<Row>, String, &'static str) {
    let (word, text) = (hw.storage.0.as_str(), hw.storage.1.as_str());
    let mut rows = Vec::new();
    if hw.storage_active() {
        // The status screen: what root says, and the way out.
        rows.push(info(format!("USB drive mode: {text}"), match word {
            "starting" => "Starting",
            "waiting" => "Waiting for the computer",
            "connected" => "Connected",
            _ => "Giving storage back",
        }));
        rows.push(info("Internal storage is the computer's now: music, video, the map and offline routes are not available until it is back", ""));
        rows.push(info("Eject the drive on the computer when you are done, or stop here", ""));
        if word != "finishing" {
            rows.push(row("Stop and give internal storage back", "", hw_cmd(HwCmd::StorageEnd)));
        }
        return (rows, format!("USB drive mode: {text}"), "");
    }
    // The last result of an earlier run: said once, above the rest.
    let last = match word {
        "finished" => Some((text.to_string(), false)),
        "refused" | "error" => Some((text.to_string(), true)),
        _ => None,
    };
    if let Some((t, bad)) = last {
        rows.push(Row { bad, ..info(t, "Last time") });
    }
    rows.push(info("Plug the Pi's USB-C port into a computer: it then also powers the unit. Use it on the bench with the computer as the only supply, or a data-only cable; never in the car with the supply on", "Warning"));
    rows.push(info("While it runs, music, video, the map and offline routes stop: internal storage is the computer's. Not while an update is being installed", "Warning"));
    rows.push(info("Copy a map pack to the maps folder, music to the music folder; eject the drive on the computer. The unit then checks the disk (read only) and brings its media and maps back by themselves", ""));
    if hw.device_mode {
        rows.push(row("Start USB drive mode", "Stops the music first", hw_cmd(HwCmd::StorageStart)));
    } else if hw.options.usb_device == Some(true) {
        rows.push(info("USB-C as a USB device is chosen: restart to use it", "After restart"));
        rows.extend(restart_row(hw));
    } else {
        rows.push(info("Needs USB-C as a USB device, chosen in Hardware options: a restart is needed, and the unit cannot use the USB-C port as a host then", ""));
        rows.push(row("Choose USB-C as a USB device", "Then restart", hw_cmd(HwCmd::UsbDevice(true))));
    }
    let note = if hw.device_mode { "USB-C is a USB device: ready" } else { "USB-C is a host: not ready" };
    (rows, note.into(), "")
}

fn second_screen(hw: &Hw, s: &oneauto_screen::second::Second) -> (Vec<Row>, String, &'static str) {
    use oneauto_screen::second::{SecondChange, SecondMode, second_of};
    let set = |c| Go::Set(crate::settings::SettingChange::Screen(oneauto_screen::Change::Second(c)));
    let found = second_of(&hw.outputs, &hw.primary).map(|o| o.name.clone());
    let mut rows = Vec::new();
    rows.push(match (&found, hw.second_running) {
        (Some(n), true) => info(format!("Second screen: {n} is showing it"), "Running"),
        (Some(n), false) if s.mode == SecondMode::Off => info(format!("Second screen: {n} found; the mode below is Off"), "Off"),
        (Some(n), false) => info(format!("Second screen: {n} found; it starts within a few seconds"), "Starting"),
        (None, _) => Row { bad: s.mode != SecondMode::Off, ..info("Second screen: none found. Plug a monitor into the Pi's other HDMI port; it is looked for after the first frame, then every few seconds", "") },
    });
    for m in SecondMode::ALL {
        rows.push(row(m.words(), if s.mode == m { "In use" } else { "" }, set(SecondChange::Mode(m))));
    }
    rows.push(row(format!("Night on the second screen: {}", s.night.words()), "Change", set(SecondChange::NightNext)));
    rows.push(row(format!("Brightness of the second screen: {} %", s.brightness), "Tap: dimmer", set(SecondChange::BrightnessStep(-1))));
    rows.push(row(format!("Turn the second screen: {}°", s.rotation), "Tap: 90° more", set(SecondChange::RotationNext)));
    rows.push(info("Touch works on the main screen only: the second one shows, it takes no taps. Its picture is its own: reverse's video and Android Auto stay on the main screen", ""));
    rows.push(info("The main screen cannot be turned in software: its video, camera and map planes are placed by the display hardware and every touch region would need mirroring, so a panel mounted upside down uses its own flip (for a DSI panel, the overlay's own options)", "Main screen"));
    (rows, "A second HDMI monitor: off by default. Changes apply at once; unplugging it stops it, plugging it in starts it.".into(), "")
}

#[cfg(test)]
mod tests {
    use super::*;
    use oneauto_update::bootopts::Options;

    fn hw(o: Options, at_boot: Options) -> Hw {
        Hw { options: o, at_boot: Some(at_boot), ..Default::default() }
    }

    #[test]
    fn every_option_row_asks_a_table_id_and_says_after_restart() {
        let (rows, note, _) = options(&hw(Options::default(), Options::default()));
        assert!(note.contains("restart"));
        let asked: Vec<HwCmd> = rows.iter().filter_map(|r| if let Go::Ui(a) = &r.go { if let UiAction::Hw(c) = &**a { Some(c.clone()) } else { None } } else { None }).collect();
        assert_eq!(asked.iter().filter(|c| matches!(c, HwCmd::Display(_))).count(), DISPLAYS.len());
        assert_eq!(asked.iter().filter(|c| matches!(c, HwCmd::Audio(_))).count(), BOARDS.len() + 1);
        assert_eq!(asked.iter().filter(|c| matches!(c, HwCmd::UsbDevice(_))).count(), 2);
        assert!(!rows.iter().any(|r| r.text == "Restart now"), "nothing pending");
        // Booted from, and the root row, are text only.
        assert!(rows[0].info && rows[0].text.starts_with("Booted from: not known"));
    }

    #[test]
    fn a_change_offers_restart_now_and_a_third_choice_is_blocked() {
        let two = Options { display: "dsi-official-7".into(), audio: "hifiberry-dac".into(), usb_device: None };
        let (rows, note, _) = options(&hw(two, Options::default()));
        assert!(note.contains("tried at the next restart"));
        assert_eq!(rows.last().unwrap().text, "Restart now");
        assert_eq!(rows.last().unwrap().go, Go::Ui(Box::new(UiAction::Power(Request::Reboot))));
        let usb = rows.iter().find(|r| r.text.starts_with("USB-C as a USB device")).unwrap();
        assert_eq!((usb.go.clone(), usb.note.as_str()), (Go::Nothing, "Turn another option off first"));
        // The chosen ones can still be changed, and a different display is not blocked while one is chosen.
        let other = rows.iter().find(|r| r.text.starts_with("Raspberry Pi Touch Display 2 (5 in")).unwrap();
        assert_eq!(other.go, hw_cmd(HwCmd::Display("dsi-touch2-5".into())));
    }

    /// With the update helper's word: a change is tried (Restart now to try it), a display change says Keep, a waiting
    /// helper and an undone change are said in words.
    #[test]
    fn a_change_is_tried_and_the_page_says_where_it_stands() {
        use oneauto_update::bootopts::{OptState, OptStatus};
        let dsi = Options { display: "dsi-official-7".into(), ..Options::default() };
        let with = |state, reason: &str, o: &Options| Hw { options: o.clone(), opt: Some(OptStatus { state, now: Options::default(), reason: reason.into(), tried: None }), ..Default::default() };
        let last = |h: &Hw| options(h).0.last().unwrap().clone();
        let r = last(&with(OptState::Ready { confirm: true }, "", &dsi));
        assert!(r.text.contains("Restart now to try the new display setting") && r.note.contains("Keep"), "{r:?}");
        assert_eq!(r.go, hw_cmd(HwCmd::TryRestart));
        assert_eq!(last(&with(OptState::Ready { confirm: false }, "", &dsi)).go, hw_cmd(HwCmd::TryRestart));
        // The helper hasn't taken it (an update runs): no restart that would do nothing.
        let r = last(&with(OptState::Idle, "", &dsi));
        assert!(r.text.starts_with("Waiting for the system") && r.go == Go::Nothing);
        // A trial that was undone: said, in red, and nothing pending (the file is put back to what the unit has).
        let h = with(OptState::Idle, "The new hardware setting was undone: no picture.", &Options::default());
        let rows = options(&h).0;
        assert!(rows.iter().any(|r| r.bad && r.text.contains("undone")));
        assert!(!rows.iter().any(|r| r.text.starts_with("Restart")));
        assert_eq!(list_line(0, &with(OptState::Idle, "", &dsi)), "Hardware options: a change waits for a restart");
    }

    #[test]
    fn usb_drive_mode_says_what_it_needs_then_starts_then_shows_status() {
        let mut h = Hw::default();
        let (rows, ..) = usb_drive(&h);
        assert!(rows.iter().any(|r| r.text.starts_with("Needs USB-C as a USB device")));
        assert!(rows.iter().any(|r| r.go == hw_cmd(HwCmd::UsbDevice(true))));
        assert!(rows.iter().filter(|r| r.note == "Warning").count() >= 2);
        h.options.usb_device = Some(true);
        let (rows, ..) = usb_drive(&h);
        assert!(rows.iter().any(|r| r.text == "Restart now"));
        h.device_mode = true;
        let (rows, note, _) = usb_drive(&h);
        assert!(rows.iter().any(|r| r.go == hw_cmd(HwCmd::StorageStart)) && note.contains("ready"));
        h.storage = ("waiting".into(), "connect the USB-C cable".into());
        let (rows, note, _) = usb_drive(&h);
        assert!(note.contains("connect the USB-C cable") && rows.iter().any(|r| r.go == hw_cmd(HwCmd::StorageEnd)));
        assert!(!rows.iter().any(|r| r.go == hw_cmd(HwCmd::StorageStart)));
        h.storage = ("refused".into(), "internal storage is still in use".into());
        let (rows, ..) = usb_drive(&h);
        assert!(rows[0].bad && rows[0].text.contains("still in use"));
    }
}
