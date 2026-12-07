// SPDX-License-Identifier: GPL-3.0-or-later
//! Hardware options and storage (docs/design/storage.md; load tier 3: nothing here runs until Settings › Vehicle › Devices
//! opens its pages). The boot options (display type, I2S audio board, USB-C as a USB device) are OneAuto's `boot-options`
//! file on the data partition; the root update helper turns it into config.txt's lines when asked (`bootopts` request) and
//! they apply at the next start. USB drive mode is root's `oneauto-storage-mode`, asked through oneauto-power (`z`, `l`),
//! whose state is a root-owned file read here. All paths hang off a root directory so the tests use a temporary one.

use std::io::Write;
use std::path::Path;

use oneauto_update::bootopts::{BOARDS, DISPLAYS, OptState, OptStatus, Options};

/// OneAuto's own file (the data partition), and the root helper's state for USB drive mode.
pub const OPTIONS: &str = "var/lib/oneauto/boot-options";
pub const STORAGE_STATE: &str = "run/oneauto-late/storage-mode";
/// The root update helper's word on the options (bootopts.rs): what config.txt has, the trial, the last failure.
pub const OPTIONS_STATE: &str = "run/oneauto-update/options";
pub const HELPER_FIFO: &str = "run/oneauto-update/request";

/// What the hardware pages show, read twice a second while they are open.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Hw {
    /// The file as it is now, and as it was when this process first read it (the boot's, as only this page changes it).
    pub options: Options,
    pub at_boot: Option<Options>,
    /// The helper's file: what the boot sector has now (so a choice the helper couldn't take, or a trial that went back,
    /// shows as it is), and where a change stands. `None` without a helper (the dev host).
    pub opt: Option<OptStatus>,
    /// "SD card" or "USB drive", from the data partition's mount; the data partition's device; the root slot.
    pub booted_from: String,
    pub data_dev: String,
    pub root: String,
    /// The USB-C port is in device mode now (the OTG controller's node is on: dtoverlay=dwc2 applied) and a controller bound.
    pub device_mode: bool,
    /// Root's USB drive mode state: its first word and the rest.
    pub storage: (String, String),
    /// The DRM connectors sysfs lists, the main screen's (set by the display thread), and whether the second screen runs.
    pub outputs: Vec<oneauto_screen::second::Output>,
    pub primary: String,
    pub second_running: bool,
}

impl Hw {
    /// A change is waiting for a restart: the file asks for what the boot sector doesn't have (the helper's word; the first
    /// read of this process only where there is no helper).
    pub fn pending(&self) -> bool {
        match &self.opt {
            Some(s) => !self.options.matches(&s.now),
            None => self.at_boot.as_ref().is_some_and(|b| *b != self.options),
        }
    }

    /// The helper has the change ready in tryboot.txt: a restart tries it. `Some(true)`: a display change, to be kept.
    pub fn ready(&self) -> Option<bool> {
        match self.opt.as_ref()?.state {
            OptState::Ready { confirm } => Some(confirm),
            _ => None,
        }
    }

    /// Why the last change was undone or refused ("" none).
    pub fn failure(&self) -> &str {
        self.opt.as_ref().map_or("", |s| s.reason.as_str())
    }

    /// USB drive mode is running (or starting or ending): the media partition is not the unit's.
    pub fn storage_active(&self) -> bool {
        matches!(self.storage.0.as_str(), "starting" | "waiting" | "connected" | "finishing")
    }
}

/// How many of display, board and USB-C device mode `o` chooses: boot options' config.txt sector holds two (storage.md).
pub fn chosen(o: &Options) -> usize {
    usize::from(o.display != "hdmi") + usize::from(!o.audio.is_empty()) + usize::from(o.usb_device == Some(true))
}

pub const MAX_CHOSEN: usize = 2;

/// The boot disk's name from the data partition's mount line: where the unit booted from.
pub fn booted_from(mounts: &str) -> (String, String) {
    let dev = mounts.lines().filter_map(|l| l.split_whitespace().take(2).collect::<Vec<_>>().try_into().ok()).find_map(|[d, at]: [&str; 2]| (at == "/var/lib/oneauto").then(|| d.to_string())).unwrap_or_default();
    let name = dev.rsplit('/').next().unwrap_or("");
    let from = if name.starts_with("mmcblk") {
        "SD card"
    } else if name.starts_with("sd") {
        "USB drive"
    } else {
        ""
    };
    (from.into(), dev)
}

/// The root slot from the command line's `root=PARTUUID=...-NN`: the image's two (-06 is A, -03 is B).
pub fn root_slot(cmdline: &str) -> String {
    let part = cmdline.split_whitespace().find_map(|w| w.strip_prefix("root=")).unwrap_or("");
    match part.rsplit('-').next() {
        Some("06") => "slot A (partition 6)".into(),
        Some("03") => "slot B (partition 3)".into(),
        _ if part.is_empty() => String::new(),
        _ => part.to_string(),
    }
}

/// Root's state file: "WORD text".
pub fn storage_state(text: &str) -> (String, String) {
    let t = text.lines().next().unwrap_or("").trim();
    match t.split_once(' ') {
        Some((w, rest)) => (w.to_string(), rest.to_string()),
        None => (t.to_string(), String::new()),
    }
}

pub fn read(root: &Path, previous: Option<&Hw>) -> Hw {
    let text = |p: &str, max| crate::data::read_text(&root.join(p), max).unwrap_or_default();
    let options = Options::parse(&text(OPTIONS, 256));
    let (from, data_dev) = booted_from(&text("proc/mounts", 16 << 10));
    let dwc2 = std::fs::read(root.join("proc/device-tree/soc/usb@7e980000/status")).is_ok_and(|s| s.starts_with(b"okay"));
    let udc = std::fs::read_dir(root.join("sys/class/udc")).is_ok_and(|mut d| d.next().is_some());
    Hw {
        at_boot: previous.and_then(|p| p.at_boot.clone()).or_else(|| Some(options.clone())),
        opt: OptStatus::parse(&text(OPTIONS_STATE, 1024)),
        options,
        booted_from: from,
        data_dev,
        root: root_slot(&text("proc/cmdline", 2048)),
        device_mode: dwc2 && udc,
        storage: storage_state(&text(STORAGE_STATE, 256)),
        outputs: oneauto_screen::second::outputs(&root.join("sys/class/drm")),
        primary: previous.map(|p| p.primary.clone()).unwrap_or_default(),
        second_running: previous.is_some_and(|p| p.second_running),
    }
}

/// What a row of the hardware pages asks.
#[derive(Clone, Debug, PartialEq)]
pub enum HwCmd {
    /// A display type (an id of `DISPLAYS`), an audio board (an id of `BOARDS`, "" none), USB-C as a device or host.
    Display(String),
    Audio(String),
    UsbDevice(bool),
    /// USB drive mode: start (after the media stopped), and end.
    StorageStart,
    StorageEnd,
    /// Restart into the trial of the options the helper has ready (`restart` to the update helper).
    TryRestart,
}

/// The file's new text for `c` over `now`, or why not (a third choice, an id not in the tables). Pure.
pub fn apply(now: &Options, c: &HwCmd) -> Result<Options, String> {
    let mut o = now.clone();
    match c {
        HwCmd::Display(id) if DISPLAYS.iter().any(|d| d.id == id) => o.display = id.clone(),
        HwCmd::Audio(id) if id.is_empty() || BOARDS.iter().any(|b| b.id == id) => o.audio = id.clone(),
        HwCmd::UsbDevice(on) => o.usb_device = Some(*on).filter(|on| *on),
        _ => return Err("not a hardware option".into()),
    }
    if chosen(&o) > MAX_CHOSEN {
        return Err("a display, an audio board and USB-C as a device do not all fit the boot sector: turn one off first".into());
    }
    Ok(o)
}

/// Writes the options file (atomically, a line) and asks the root update helper to put it into the boot sectors.
pub fn write_options(root: &Path, o: &Options) -> Result<(), String> {
    let path = root.join(OPTIONS);
    crate::data::write_atomic(&path, o.text().as_bytes()).map_err(|e| format!("{}: {e}", path.display()))
}

/// One request line to the update helper's FIFO, without waiting: no reader means no helper.
pub fn ask_helper(path: &Path, line: &str) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new().write(true).custom_flags(libc::O_NONBLOCK).open(path)?.write_all(format!("{line}\n").as_bytes())
}

/// Runs an option command: the file, then the helper's `bootopts`. Storage commands are root requests (the display thread's).
pub fn run_option(root: &Path, c: &HwCmd) -> Result<(), String> {
    let helper = |line: &str| ask_helper(&root.join(HELPER_FIFO), line).map_err(|e| format!("the update helper isn't taking requests: {e}"));
    if *c == HwCmd::TryRestart {
        return helper("restart");
    }
    let now = Options::parse(&crate::data::read_text(&root.join(OPTIONS), 256).unwrap_or_default());
    let o = apply(&now, c)?;
    write_options(root, &o)?;
    helper("bootopts")
}

/// The display thread's look at the helper's file (a few seconds, early after the start): true while a display setting is on
/// trial and wants its Keep. A setting the helper refused or undid is taken out of the file too, so the page shows what the
/// unit has; nothing else is ever written here.
pub fn settle(root: &Path) -> bool {
    let Some(s) = OptStatus::parse(&crate::data::read_text(&root.join(OPTIONS_STATE), 1024).unwrap_or_default()) else { return false };
    let file = Options::parse(&crate::data::read_text(&root.join(OPTIONS), 256).unwrap_or_default());
    if s.state == OptState::Idle && !s.reason.is_empty() && s.tried.as_ref().is_some_and(|t| *t == file) && !file.matches(&s.now) {
        let _ = write_options(root, &s.now);
    }
    s.state == (OptState::Trial { confirm: true })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("oneauto-hw-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn booted_from_the_data_partitions_mount() {
        assert_eq!(booted_from("/dev/mmcblk0p5 /var/lib/oneauto ext4 rw 0 0\n"), ("SD card".into(), "/dev/mmcblk0p5".into()));
        assert_eq!(booted_from("x / y\n/dev/sda5 /var/lib/oneauto ext4 rw 0 0\n/dev/sdb1 /run/media/usb-sdb1 exfat ro 0 0\n"), ("USB drive".into(), "/dev/sda5".into()));
        assert_eq!(booted_from(""), (String::new(), String::new()));
    }

    #[test]
    fn root_slot_names_the_two_partuuids() {
        assert_eq!(root_slot("console=tty1 root=PARTUUID=0ea0be4b-06 ro"), "slot A (partition 6)");
        assert_eq!(root_slot("root=PARTUUID=0ea0be4b-03 ro"), "slot B (partition 3)");
        assert_eq!(root_slot("ro quiet"), "");
    }

    #[test]
    fn a_third_choice_is_said_not_truncated() {
        let a = apply(&Options::default(), &HwCmd::Display("dsi-official-7".into())).unwrap();
        let b = apply(&a, &HwCmd::Audio("hifiberry-dac".into())).unwrap();
        assert_eq!(chosen(&b), 2);
        assert!(apply(&b, &HwCmd::UsbDevice(true)).unwrap_err().contains("turn one off"));
        // Back to the default is always possible, and an id outside the tables is refused.
        assert_eq!(apply(&b, &HwCmd::Display("hdmi".into())).unwrap().display, "hdmi");
        assert!(apply(&b, &HwCmd::Audio("made-up".into())).is_err());
        assert_eq!(apply(&b, &HwCmd::Audio(String::new())).unwrap().audio, "");
        // USB-C host again is "not touched" (the default), not "off".
        let c = apply(&Options::default(), &HwCmd::UsbDevice(true)).unwrap();
        assert_eq!(c.usb_device, Some(true));
        assert_eq!(apply(&c, &HwCmd::UsbDevice(false)).unwrap().usb_device, None);
    }

    #[test]
    fn the_file_is_written_whole_and_the_helper_asked_and_pending_shows() {
        let d = tmp("opts");
        std::fs::create_dir_all(d.join("var/lib/oneauto")).unwrap();
        std::fs::create_dir_all(d.join("run/oneauto-update")).unwrap();
        // No FIFO: the file is written and the missing helper said.
        let e = run_option(&d, &HwCmd::Display("dsi-touch2-7".into())).unwrap_err();
        assert!(e.contains("isn't taking requests"), "{e}");
        assert_eq!(std::fs::read_to_string(d.join(OPTIONS)).unwrap(), "display=dsi-touch2-7 audio=default usb=default\n");
        let first = read(&d, None);
        assert_eq!(first.options.display, "dsi-touch2-7");
        assert!(!first.pending());
        // The snapshot is the first read's; a change after it is pending.
        write_options(&d, &apply(&first.options, &HwCmd::Audio("allo-boss".into())).unwrap()).unwrap();
        let second = read(&d, Some(&first));
        assert!(second.pending());
        assert_eq!(second.at_boot.as_ref().unwrap().audio, "");
        // The text the helper reads is the one the UI wrote (the helper's own parse).
        assert_eq!(Options::parse(&std::fs::read_to_string(d.join(OPTIONS)).unwrap()), second.options);
    }

    /// The helper's word beats this process's first read: after an app restart a change the helper never took is still
    /// pending, and one it undid (a dark screen) puts the file back to what the unit has.
    #[test]
    fn the_helpers_word_decides_pending_and_a_failed_trial_resets_the_file() {
        let d = tmp("settle");
        std::fs::create_dir_all(d.join("var/lib/oneauto")).unwrap();
        std::fs::create_dir_all(d.join("run/oneauto-update")).unwrap();
        let dsi = Options { display: "dsi-official-7".into(), ..Options::default() };
        write_options(&d, &dsi).unwrap();
        let status = |state: OptState, reason: &str, tried: Option<&Options>| {
            let s = OptStatus { state, now: Options::default(), reason: reason.into(), tried: tried.cloned() };
            std::fs::write(d.join(OPTIONS_STATE), s.render()).unwrap();
        };
        // A fresh process (its first read is the changed file) still sees the change as pending.
        status(OptState::Idle, "", None);
        let h = read(&d, None);
        assert!(h.pending() && h.ready().is_none());
        status(OptState::Ready { confirm: true }, "", None);
        assert_eq!(read(&d, None).ready(), Some(true));
        // On trial and asking for Keep.
        status(OptState::Trial { confirm: true }, "", None);
        assert!(settle(&d));
        // The trial failed (no picture): the helper says what it tried; the file goes back to the committed options.
        status(OptState::Idle, "The new hardware setting was undone: no picture.", Some(&dsi));
        assert!(!settle(&d));
        assert_eq!(Options::parse(&std::fs::read_to_string(d.join(OPTIONS)).unwrap()), Options::default());
        let h = read(&d, None);
        assert!(!h.pending() && h.failure().contains("undone"));
        // The person's newer choice is never taken back by an older failure.
        let board = Options { audio: "allo-boss".into(), ..Options::default() };
        write_options(&d, &board).unwrap();
        assert!(!settle(&d));
        assert_eq!(Options::parse(&std::fs::read_to_string(d.join(OPTIONS)).unwrap()), board);
        // Restart is a request to the helper, not a plain reboot.
        let e = run_option(&d, &HwCmd::TryRestart).unwrap_err();
        assert!(e.contains("isn't taking requests"), "{e}");
    }

    #[test]
    fn storage_state_and_device_mode_come_from_the_roots_files() {
        let d = tmp("state");
        assert_eq!(read(&d, None).storage, (String::new(), String::new()));
        std::fs::create_dir_all(d.join("run/oneauto-late")).unwrap();
        std::fs::write(d.join(STORAGE_STATE), "waiting connect the USB-C cable\n").unwrap();
        let h = read(&d, None);
        assert_eq!(h.storage, ("waiting".into(), "connect the USB-C cable".into()));
        assert!(h.storage_active() && !h.device_mode);
        std::fs::create_dir_all(d.join("proc/device-tree/soc/usb@7e980000")).unwrap();
        std::fs::write(d.join("proc/device-tree/soc/usb@7e980000/status"), b"okay\0").unwrap();
        assert!(!read(&d, None).device_mode, "no controller bound yet");
        std::fs::create_dir_all(d.join("sys/class/udc/fe980000.usb")).unwrap();
        assert!(read(&d, None).device_mode);
    }
}
