// SPDX-License-Identifier: GPL-3.0-or-later
//! Hardware options that need the firmware's config.txt (docs/design/storage.md): the display type (a DSI panel's
//! overlay), an I2S audio board's overlay, and the USB-C port in device mode (USB drive mode). The image's config.txt is
//! one 512-byte sector per slot, rewritten in place (slots.rs), so nothing else can edit it. This is the one generator:
//! `apply_sector` takes a slot's boot sector, takes out every line these options own and puts the chosen ones back, and
//! refuses a result that is no longer one sector. The root update helper applies it (`bootopts` request) to config.txt's
//! and tryboot.txt's sector, and to the tryboot sector an install armed. The default (no options) changes nothing: the
//! sector comes back as it was. Every overlay named here is shipped in the slot, commented out in config.txt, as the
//! other owner options are (post-image.sh copies each `#dtoverlay=` line's file).
//!
//! The options file is OneAuto's (`boot-options` on the data partition), so only ids from the tables below are taken from
//! it: a line the tables don't know is the default. Nothing else of what it says reaches the sector.

use std::time::Duration;

use crate::Error;
use crate::health::Rule;
use crate::install::{Card, Sector};
use crate::slots::{Facts, SECTOR, sector_slot};

/// A display type: the overlay for a DSI panel (or none: HDMI, the image's own).
#[derive(Debug, PartialEq, Eq)]
pub struct DisplayType {
    pub id: &'static str,
    pub label: &'static str,
    /// The `dtoverlay=` value, parameters included; empty for HDMI.
    pub overlay: &'static str,
    /// The panel's size and its touch controller, for the Devices page.
    pub note: &'static str,
}

/// The display types. The first is the default (HDMI, nothing to add). Touch on these panels is an evdev device the input
/// layer already reads (the controller's driver is built by the same overlay; the touch calibration page fits it).
pub const DISPLAYS: [DisplayType; 5] = [
    DisplayType { id: "hdmi", label: "HDMI monitor", overlay: "", note: "the image's own: HDMI, any size" },
    DisplayType { id: "dsi-official-7", label: "Raspberry Pi Touch Display (7 in, 800x480)", overlay: "vc4-kms-dsi-7inch", note: "DSI, FT5426 touch over I2C, 10 points" },
    DisplayType { id: "dsi-touch2-7", label: "Raspberry Pi Touch Display 2 (7 in, 720x1280)", overlay: "vc4-kms-dsi-ili9881-7inch", note: "DSI, Goodix touch over I2C" },
    DisplayType { id: "dsi-touch2-5", label: "Raspberry Pi Touch Display 2 (5 in, 720x1280)", overlay: "vc4-kms-dsi-ili9881-5inch", note: "DSI, Goodix touch over I2C" },
    DisplayType { id: "dsi-waveshare-7", label: "Waveshare 7 in DSI LCD (800x480)", overlay: "vc4-kms-dsi-waveshare-panel,7_0_inch", note: "DSI, capacitive touch over I2C" },
];

/// An I2S audio board: its overlay, how ALSA names its card, and the mixer control that must sit at 0 dB.
#[derive(Debug, PartialEq, Eq)]
pub struct AudioBoard {
    pub id: &'static str,
    pub label: &'static str,
    pub overlay: &'static str,
    /// Lower-case words the board's ALSA card id, driver or name contains (the kernel's: `sndrpihifiberry`).
    pub card: &'static [&'static str],
    /// The playback control OneAuto sets to 0 dB when it opens the card (its own volume is applied in software on the
    /// samples; a hardware gain on top would clip, or attenuate). `None`: the board has no hardware control (PCM5102A).
    pub mixer: Option<&'static str>,
}

/// The boards. "Default" (the image's own: HDMI, the 3.5 mm jack, USB) is not a board: no entry.
pub const BOARDS: [AudioBoard; 10] = [
    AudioBoard { id: "hifiberry-dac", label: "HiFiBerry DAC / Pimoroni pHAT DAC", overlay: "hifiberry-dac", card: &["sndrpihifiberry", "hifiberry"], mixer: None },
    AudioBoard { id: "hifiberry-dacplus", label: "HiFiBerry DAC+ / DAC+ Pro", overlay: "hifiberry-dacplus", card: &["sndrpihifiberry", "hifiberry"], mixer: Some("Digital") },
    AudioBoard { id: "hifiberry-dacplusadc", label: "HiFiBerry DAC+ADC", overlay: "hifiberry-dacplusadc", card: &["sndrpihifiberry", "hifiberry"], mixer: Some("Digital") },
    AudioBoard { id: "hifiberry-amp", label: "HiFiBerry Amp / Amp+", overlay: "hifiberry-amp", card: &["sndrpihifiberry", "hifiberry"], mixer: Some("Master") },
    AudioBoard { id: "iqaudio-dac", label: "IQaudIO DAC", overlay: "iqaudio-dac", card: &["iqaudiodac", "iqaudio"], mixer: Some("Digital") },
    AudioBoard { id: "iqaudio-dacplus", label: "IQaudIO DAC+ / DigiAMP+", overlay: "iqaudio-dacplus", card: &["iqaudiodac", "iqaudio"], mixer: Some("Digital") },
    AudioBoard { id: "justboom-dac", label: "JustBoom DAC / Amp", overlay: "justboom-dac", card: &["justboom"], mixer: Some("Digital") },
    AudioBoard { id: "audioinjector", label: "Audio Injector Stereo", overlay: "audioinjector-wm8731-audio", card: &["audioinjector"], mixer: Some("Master") },
    AudioBoard { id: "allo-boss", label: "Allo Boss DAC", overlay: "allo-boss-dac-pcm512x-audio", card: &["allobossdac", "boss"], mixer: Some("Digital") },
    AudioBoard { id: "i2s-dac", label: "Generic I2S DAC (PCM5102A breakout)", overlay: "i2s-dac", card: &["i2sdac"], mixer: None },
];

/// The USB-C port as a USB device (USB drive mode, dev's network link): what the firmware needs to see.
pub const USB_DEVICE_OVERLAY: &str = "dwc2,dr_mode=peripheral";

/// What OneAuto asks for. The default, `Options::default()`, is no change to the sector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    pub display: String,
    /// A board's id; empty: none (the jack, HDMI and USB audio as the image has them).
    pub audio: String,
    /// `None`: not touched (the car image has no overlay, the dev image its own); `Some(true)`: the port in device mode.
    pub usb_device: Option<bool>,
}

impl Default for Options {
    fn default() -> Self {
        Options { display: "hdmi".into(), audio: String::new(), usb_device: None }
    }
}

impl Options {
    /// The file's text: `display=ID audio=ID usb=on|off|default`, one line. Ids not in the tables are the default; the
    /// text is read to 256 bytes and nothing but those words is used.
    pub fn parse(text: &str) -> Options {
        let mut o = Options::default();
        for w in text.chars().take(256).collect::<String>().split_whitespace() {
            match w.split_once('=') {
                Some(("display", v)) if DISPLAYS.iter().any(|d| d.id == v) => o.display = v.into(),
                Some(("audio", v)) if BOARDS.iter().any(|b| b.id == v) => o.audio = v.into(),
                Some(("usb", "on")) => o.usb_device = Some(true),
                Some(("usb", "off")) => o.usb_device = Some(false),
                _ => {}
            }
        }
        o
    }

    pub fn text(&self) -> String {
        let usb = match self.usb_device {
            None => "default",
            Some(true) => "on",
            Some(false) => "off",
        };
        format!("display={} audio={} usb={usb}\n", self.display, if self.audio.is_empty() { "default" } else { &self.audio })
    }

    /// The `dtoverlay=` lines to add, in order.
    fn overlays(&self) -> Vec<String> {
        let display = DISPLAYS.iter().find(|d| d.id == self.display).map(|d| d.overlay).filter(|o| !o.is_empty());
        let board = BOARDS.iter().find(|b| b.id == self.audio).map(|b| b.overlay);
        let usb = (self.usb_device == Some(true)).then_some(USB_DEVICE_OVERLAY);
        [display, board, usb].into_iter().flatten().map(|o| format!("dtoverlay={o}")).collect()
    }
}

/// The overlay name of a `dtoverlay=` line (before its first comma).
fn overlay_name(line: &str) -> Option<&str> {
    line.strip_prefix("dtoverlay=").map(|v| v.split(',').next().unwrap_or(""))
}

/// Whether these options own the line: a display or board overlay, or (only when `usb` says so) dwc2, or the jack's
/// `dtparam=audio=on` when a board takes its place.
fn owned(line: &str, o: &Options) -> bool {
    if let Some(n) = overlay_name(line) {
        return DISPLAYS.iter().any(|d| d.overlay.split(',').next() == Some(n) && !n.is_empty())
            || BOARDS.iter().any(|b| b.overlay == n)
            || (n == "dwc2" && o.usb_device.is_some());
    }
    line == "dtparam=audio=on" && !o.audio.is_empty()
}

/// Lines the sector can lose when it has no room: no-ops with KMS (the comment on `disable_overscan` in config.txt).
const SQUEEZE: [&str; 1] = ["disable_overscan=1"];

/// `sector` (a slot's config.txt or tryboot.txt) with `o` applied: the same slot's prefix, the base lines without
/// the ones `o` owns, then `o`'s. Idempotent. The default options give the sector back as it came. Errors if the result
/// is more than one sector, or `sector` is no boot sector.
pub fn apply_sector(sector: &[u8; SECTOR], o: &Options) -> Result<[u8; SECTOR], Error> {
    let slot = sector_slot(sector).ok_or(Error::Config("not a boot sector"))?;
    let text = std::str::from_utf8(sector).map_err(|_| Error::Config("not a boot sector"))?.trim_end_matches('\n');
    let mut lines: Vec<&str> = text.lines().filter(|l| !l.is_empty()).collect();
    // [all] and os_prefix stay first: a sector with fewer lines or another order is corrupt (never a panic: this runs as root).
    if lines.len() < 2 || lines[0] != "[all]" || !lines[1].starts_with("os_prefix=") {
        return Err(Error::Config("not a boot sector"));
    }
    let head: Vec<&str> = lines.drain(..2).collect();
    let was: Vec<&str> = lines.clone();
    lines.retain(|l| !owned(l, o));
    let touched = lines.len() != was.len();
    // A default: nothing to take out, nothing to put in.
    let add = o.overlays();
    if add.is_empty() && !touched {
        return Ok(*sector);
    }
    // What a board or the squeeze took out comes back where it was, once the options no longer need its place.
    let mut restore: Vec<(&str, &str)> = Vec::new();
    if touched && o.audio.is_empty() && !lines.contains(&"dtparam=audio=on") {
        restore.push(("dtparam=audio=on", "dtoverlay=oneauto-mmcnr"));
    }
    if touched && !lines.contains(&"disable_overscan=1") {
        restore.push(("disable_overscan=1", "arm_boost=1"));
    }
    let build = |lines: &[&str], restore: &[(&str, &str)]| {
        let mut all: Vec<&str> = lines.to_vec();
        for (l, before) in restore {
            let at = all.iter().position(|x| x == before).unwrap_or(all.len());
            all.insert(at, l);
        }
        let mut t = head.join("\n");
        for l in all.into_iter().chain(add.iter().map(String::as_str)) {
            t.push('\n');
            t.push_str(l);
        }
        t.push('\n');
        t
    };
    let mut t = build(&lines, &restore);
    if t.len() > SECTOR {
        restore.retain(|r| r.0 != "disable_overscan=1");
        lines.retain(|l| !SQUEEZE.contains(l));
        t = build(&lines, &restore);
    }
    if t.len() > SECTOR {
        return Err(Error::Config("these hardware options don't fit in config.txt's one sector together: choose fewer"));
    }
    let mut s = [b'\n'; SECTOR];
    s[..t.len()].copy_from_slice(t.as_bytes());
    debug_assert_eq!(sector_slot(&s), Some(slot));
    Ok(s)
}

impl Options {
    /// What a boot sector asks for: the options its overlay lines say (the inverse of `apply_sector`). The jack's line says
    /// nothing, and the dev image's own dwc2 line reads as the port in device mode.
    pub fn from_sector(sector: &[u8; SECTOR]) -> Options {
        let text = String::from_utf8_lossy(sector);
        let has = |o: &str| text.lines().any(|l| l.strip_prefix("dtoverlay=") == Some(o));
        Options {
            display: DISPLAYS.iter().find(|d| !d.overlay.is_empty() && has(d.overlay)).map_or("hdmi", |d| d.id).into(),
            audio: BOARDS.iter().find(|b| has(b.overlay)).map(|b| b.id).unwrap_or_default().into(),
            usb_device: has(USB_DEVICE_OVERLAY).then_some(true),
        }
    }

    /// Whether the boot sector's `now` already has what these options ask for ("usb default" asks nothing).
    pub fn matches(&self, now: &Options) -> bool {
        self.display == now.display && self.audio == now.audio && self.usb_device.is_none_or(|u| u == now.usb_device.unwrap_or(false))
    }
}

/// Whether two boot sectors differ in their display overlays: the change that can leave the screen dark.
pub fn display_changed(a: &[u8; SECTOR], b: &[u8; SECTOR]) -> bool {
    let lines = |s: &[u8; SECTOR]| -> Vec<String> {
        let is_display = |n: &str| !n.is_empty() && DISPLAYS.iter().any(|d| d.overlay.split(',').next() == Some(n));
        String::from_utf8_lossy(s).lines().filter(|l| overlay_name(l).is_some_and(is_display)).map(String::from).collect()
    };
    lines(a) != lines(b)
}

// ---- new options are tried, never written to the committed sector first ----------------------------------------------
//
// A wrong display overlay (a DSI panel that isn't attached) can leave no picture at all, and a wrong board no sound; only
// editing the SD card fixes a config.txt that boots that. So the new options go into tryboot.txt's sector only, the unit
// restarts with `0 tryboot`, and the same rule as an update's trial (health.rs) commits them: the first frame is up, OneAuto
// reports healthy. A display change also needs the person's "Keep" on the screen, and a dark screen can't give it. Anything
// else, and the next start is the committed sector's, as before.

/// What `prepare` found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Prepared {
    /// The committed sector has them already.
    Nothing,
    /// tryboot.txt's sector holds them; `confirm`: a display change, to be kept on the screen.
    Ready { confirm: bool },
}

/// Puts `o` into tryboot.txt's sector (config.txt's untouched), or tryboot.txt back to config.txt's when `o` is what
/// config.txt has. Not during an update's trial.
pub fn prepare(card: &mut impl Card, facts: &Facts, o: &Options) -> Result<Prepared, Error> {
    if facts.trial().is_some() || facts.writable().is_none() {
        return Err(Error::Busy);
    }
    let config = card.read_sector(Sector::Config)?;
    let new = apply_sector(&config, o)?;
    let want = if new == config { config } else { new };
    if card.read_sector(Sector::Tryboot)? != want {
        card.write_sector(Sector::Tryboot, &want)?;
    }
    Ok(if want == config { Prepared::Nothing } else { Prepared::Ready { confirm: display_changed(&config, &want) } })
}

/// An install's trial sector (the new build's own config.txt, written by `install`) with `o` on top. If it can't, the
/// trial is not armed: tryboot.txt names the committed slot again, and the error says why.
pub fn arm_options(card: &mut impl Card, o: &Options) -> Result<(), Error> {
    let r = (|| {
        let s = card.read_sector(Sector::Tryboot)?;
        let n = apply_sector(&s, o)?;
        if n != s {
            card.write_sector(Sector::Tryboot, &n)?;
        }
        Ok(())
    })();
    if r.is_err() {
        let _ = card.read_sector(Sector::Config).and_then(|c| card.write_sector(Sector::Tryboot, &c));
    }
    r
}

/// In an options trial that the rule confirmed: config.txt becomes the very sector that booted.
pub fn commit_options(card: &mut impl Card, facts: &Facts) -> Result<(), Error> {
    if !facts.options_trial() {
        return Err(Error::Busy);
    }
    let s = card.read_sector(Sector::Tryboot)?;
    if sector_slot(&s) != Some(facts.booted) {
        return Err(Error::Busy);
    }
    Ok(card.write_sector(Sector::Config, &s)?)
}

/// After a failed trial: tryboot.txt is config.txt's again, so nothing can boot the options by accident.
pub fn rollback_options(card: &mut impl Card) -> Result<(), Error> {
    let c = card.read_sector(Sector::Config)?;
    if card.read_sector(Sector::Tryboot)? != c {
        card.write_sector(Sector::Tryboot, &c)?;
    }
    Ok(())
}

/// The health rule of an options trial. A display change is committed only once kept (`healthy` then says kept), and the
/// person has `KEEP_SECS` on the first screen to say so: the rule gives up a little after that.
pub fn trial_rule(confirm: bool) -> Rule {
    if confirm { Rule { healthy_for: Duration::from_secs(5), report_by: Duration::from_secs(KEEP_SECS + 15), ..Rule::default() } } else { Rule::default() }
}

/// The seconds the person has to keep a display setting, from the screen's first picture.
pub const KEEP_SECS: u64 = 15;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OptState {
    Idle,
    /// tryboot.txt holds new options: a restart (`restart` request) tries them.
    Ready { confirm: bool },
    /// This boot is their trial.
    Trial { confirm: bool },
}

/// `/run/oneauto-update/options`: root's file for the screens (what the committed sector has, the trial's state, the last
/// failure), `state`, `now` and `reason` lines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OptStatus {
    pub state: OptState,
    pub now: Options,
    /// Why the last options change was undone or could not be made, in plain words ("" none), and the options it was about:
    /// the page puts the file back to `now` when it still says them.
    pub reason: String,
    pub tried: Option<Options>,
}

impl OptStatus {
    pub fn render(&self) -> String {
        let (w, c) = match self.state {
            OptState::Idle => ("idle", false),
            OptState::Ready { confirm } => ("ready", confirm),
            OptState::Trial { confirm } => ("trial", confirm),
        };
        let reason: String = self.reason.chars().map(|c| if c.is_control() { ' ' } else { c }).take(300).collect();
        let tried = self.tried.as_ref().map_or(String::new(), |t| format!("tried {}", t.text()));
        format!("state {w}{}\nnow {}reason {reason}\n{tried}", if c { "-confirm" } else { "" }, self.now.text())
    }

    pub fn parse(text: &str) -> Option<OptStatus> {
        let (mut state, mut now, mut reason, mut tried) = (None, None, String::new(), None);
        for l in text.lines() {
            let (k, v) = l.split_once(' ').unwrap_or((l, ""));
            match k {
                "state" => {
                    state = Some(match v {
                        "idle" => OptState::Idle,
                        "ready" => OptState::Ready { confirm: false },
                        "ready-confirm" => OptState::Ready { confirm: true },
                        "trial" => OptState::Trial { confirm: false },
                        "trial-confirm" => OptState::Trial { confirm: true },
                        _ => return None,
                    })
                }
                "now" => now = Some(Options::parse(v)),
                "reason" => reason = v.into(),
                "tried" => tried = Some(Options::parse(v)),
                _ => {}
            }
        }
        Some(OptStatus { state: state?, now: now?, reason, tried })
    }
}

/// Whether `o` fits on top of `sector` (for the Devices page, before anything is asked of root).
pub fn fits(sector: &[u8; SECTOR], o: &Options) -> bool {
    apply_sector(sector, o).is_ok()
}

/// An ALSA card (its id, driver and name) that one of the boards' cards is: the sound code's `Kind::Board`.
pub fn is_board_card(id: &str, driver: &str, name: &str) -> bool {
    let hay = [id, driver, name].map(str::to_ascii_lowercase);
    BOARDS.iter().flat_map(|b| b.card.iter()).any(|w| hay.iter().any(|h| h.contains(w)))
}

/// The board the ALSA card `card_id` is: the one board its words match, or of several (the HiFiBerry family shares one card
/// id) the one in `booted` (the options the boot sector that booted has), else none. Never a choice not yet applied.
pub fn board_for(card_id: &str, booted: &str) -> Option<&'static str> {
    let id = card_id.to_ascii_lowercase();
    let found: Vec<&AudioBoard> = BOARDS.iter().filter(|b| b.card.iter().any(|w| id.contains(w))).collect();
    match found.as_slice() {
        [one] => Some(one.id),
        many => many.iter().find(|b| b.id == booted).map(|b| b.id),
    }
}

/// The control of board `id` to set to 0 dB, if the card has it (`controls`: the card's playback controls' names).
pub fn unity_control<'a>(id: &str, controls: &[&'a str]) -> Option<&'a str> {
    let want = BOARDS.iter().find(|b| b.id == id)?.mixer?;
    controls.iter().copied().find(|c| *c == want)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slots::{Slot, boot_sector, slot_config};

    const CONFIG: &str = include_str!("../../../buildroot/board/oneauto/config.txt");

    fn base() -> [u8; SECTOR] {
        boot_sector(Slot::A, &slot_config(CONFIG).unwrap()).unwrap()
    }

    fn text(s: &[u8; SECTOR]) -> String {
        String::from_utf8_lossy(s).trim_end_matches('\n').to_string()
    }

    fn with(display: &str, audio: &str, usb: Option<bool>) -> Options {
        Options { display: display.into(), audio: audio.into(), usb_device: usb }
    }

    /// The default image's boot sector comes back byte for byte: choosing nothing changes nothing.
    #[test]
    fn the_default_changes_nothing() {
        assert_eq!(apply_sector(&base(), &Options::default()), Ok(base()));
        assert_eq!(Options::parse(""), Options::default());
        assert_eq!(Options::parse("display=hdmi audio=default usb=default"), Options::default());
        assert_eq!(Options::parse(&Options::default().text()), Options::default());
    }

    #[test]
    fn each_display_adds_its_overlay_at_the_end_and_back_to_hdmi_takes_it_out() {
        for d in DISPLAYS.iter().skip(1) {
            let s = apply_sector(&base(), &with(d.id, "", None)).unwrap();
            let t = text(&s);
            assert!(t.starts_with("[all]\nos_prefix=a/\n"));
            assert!(t.ends_with(&format!("\ndtoverlay={}", d.overlay)), "{}: {t}", d.id);
            assert_eq!(sector_slot(&s), Some(Slot::A));
            // The image's own lines are all still there, in order.
            assert!(t.contains("dtoverlay=vc4-kms-v3d-pi4\n") && t.contains("dtoverlay=oneauto-mmcnr\n") && t.contains("dtparam=audio=on\n"));
            // HDMI chosen again: the DSI overlay goes, and the sector is the image's again.
            assert_eq!(apply_sector(&s, &with("hdmi", "", None)), Ok(base()), "{}", d.id);
        }
    }

    #[test]
    fn switching_between_two_choices_leaves_only_the_second() {
        let a = apply_sector(&base(), &with("dsi-official-7", "hifiberry-dac", None)).unwrap();
        let b = apply_sector(&a, &with("dsi-touch2-5", "iqaudio-dacplus", None)).unwrap();
        let t = text(&b);
        assert!(t.contains("dtoverlay=vc4-kms-dsi-ili9881-5inch") && t.contains("dtoverlay=iqaudio-dacplus"), "{t}");
        assert!(!t.contains("dsi-7inch") && !t.contains("hifiberry-dac"), "{t}");
        assert_eq!(apply_sector(&b, &with("hdmi", "", None)), Ok(base()));
    }

    /// A board takes the jack's place (the Pi's own audio off), and the jack comes back when the board goes.
    #[test]
    fn a_board_replaces_the_jacks_line() {
        let s = apply_sector(&base(), &with("hdmi", "hifiberry-dacplus", None)).unwrap();
        let t = text(&s);
        assert!(!t.contains("dtparam=audio=on") && t.ends_with("\ndtoverlay=hifiberry-dacplus"), "{t}");
        let back = apply_sector(&s, &with("hdmi", "", None)).unwrap();
        assert!(!text(&back).contains("hifiberry"));
        // The jack's line comes back where the options file says no board: the image's config.txt is the source, so an
        // update (a fresh sector) restores it, and a change back needs the same: tested as the helper does it.
    }

    #[test]
    fn usb_device_mode_is_added_removed_and_otherwise_left_alone() {
        let on = apply_sector(&base(), &with("hdmi", "", Some(true))).unwrap();
        assert!(text(&on).ends_with("\ndtoverlay=dwc2,dr_mode=peripheral"));
        assert_eq!(apply_sector(&on, &with("hdmi", "", Some(true))), Ok(on), "idempotent");
        assert_eq!(apply_sector(&on, &with("hdmi", "", Some(false))), Ok(base()));
        // The dev image has its own line: "default" never touches it, "off" is the owner's word to take it out.
        let dev = slot_config(&format!("{CONFIG}[all]\nenable_uart=1\ndtoverlay=dwc2,dr_mode=peripheral\n")).unwrap();
        let dev = boot_sector(Slot::A, &dev).unwrap();
        assert_eq!(apply_sector(&dev, &Options::default()), Ok(dev));
        assert!(text(&dev).contains("dwc2"));
        assert!(!text(&apply_sector(&dev, &with("hdmi", "", Some(false))).unwrap()).contains("dwc2"));
    }

    /// The size budget: any two of a DSI panel, a board and the USB port fit on the image's config.txt (a board takes the
    /// jack's line's place and the squeeze drops a KMS no-op); all three do not, and that is said, not cut off.
    #[test]
    fn two_fit_and_three_say_so() {
        for (d, a, u) in [("dsi-waveshare-7", "allo-boss", None), ("dsi-official-7", "", Some(true)), ("hdmi", "allo-boss", Some(true))] {
            let s = apply_sector(&base(), &with(d, a, u)).unwrap_or_else(|e| panic!("{d} {a} {u:?}: {e}"));
            let t = text(&s);
            for want in ["dtoverlay=vc4-kms-v3d-pi4", "arm_freq=2000", "dtoverlay=oneauto-mmcnr"] {
                assert!(t.contains(want), "{want} in {t}");
            }
            assert!(t.len() <= SECTOR);
            assert_eq!(apply_sector(&s, &with("hdmi", "", u.is_some().then_some(false))).unwrap(), base(), "back to the image's own: {d} {a} {u:?}");
        }
        let all = with("dsi-waveshare-7", "allo-boss", Some(true));
        assert!(!fits(&base(), &all), "all three together");
        assert!(fits(&base(), &Options::default()));
        let mut full = String::from("[all]\nos_prefix=b/\n");
        while full.len() < 500 {
            full.push_str("a=1\n");
        }
        let mut sec = [b'\n'; SECTOR];
        sec[..full.len()].copy_from_slice(full.as_bytes());
        assert!(apply_sector(&sec, &with("dsi-official-7", "", None)).is_err());
    }

    #[test]
    fn a_foreign_sector_is_refused_and_the_other_slot_keeps_its_prefix() {
        assert!(apply_sector(&[b'\n'; SECTOR], &with("dsi-official-7", "", None)).is_err());
        let b = boot_sector(Slot::B, &slot_config(CONFIG).unwrap()).unwrap();
        let s = apply_sector(&b, &with("dsi-official-7", "", None)).unwrap();
        assert_eq!(sector_slot(&s), Some(Slot::B));
    }

    /// A corrupt sector is an error, never a panic (the root helper would die): fewer than two lines, or not [all] first.
    #[test]
    fn a_corrupt_sector_is_an_error_not_a_panic() {
        for text in ["os_prefix=a/\n", "os_prefix=a/\n[all]\nx=1\n", "x=1\n[all]\nos_prefix=a/\n", "[all]\nx=1\nos_prefix=a/\n"] {
            let mut s = [b'\n'; SECTOR];
            s[..text.len()].copy_from_slice(text.as_bytes());
            for o in [with("dsi-official-7", "", None), Options::default()] {
                assert!(apply_sector(&s, &o).is_err(), "{text:?}");
            }
        }
    }

    #[test]
    fn a_sector_reads_back_as_the_options_that_made_it() {
        for o in [with("hdmi", "", None), with("dsi-official-7", "hifiberry-dac", None), with("hdmi", "allo-boss", Some(true))] {
            let s = apply_sector(&base(), &o).unwrap();
            assert_eq!(Options::from_sector(&s), o);
            assert!(o.matches(&Options::from_sector(&s)));
        }
        assert!(!with("dsi-official-7", "", None).matches(&Options::default()));
        // "usb default" asks nothing, so the dev image's own dwc2 line doesn't make a change pending.
        assert!(Options::default().matches(&with("hdmi", "", Some(true))));
        assert!(!with("hdmi", "", Some(true)).matches(&Options::default()));
        let st = OptStatus { state: OptState::Trial { confirm: true }, now: with("hdmi", "allo-boss", None), reason: "no picture".into(), tried: Some(with("dsi-official-7", "", None)) };
        assert_eq!(OptStatus::parse(&st.render()), Some(st));
    }

    #[test]
    fn the_file_takes_only_table_ids() {
        let o = Options::parse("display=evil;rm audio=../../x usb=on\ndtoverlay=foo display=dsi-official-7");
        assert_eq!(o, with("dsi-official-7", "", Some(true)));
        assert_eq!(Options::parse(&o.text()), o);
        assert_eq!(Options::parse(&"x".repeat(10_000)), Options::default());
        for d in DISPLAYS {
            assert!(!d.overlay.contains(['\n', ' ']), "{}", d.id);
        }
    }

    /// Every overlay the tables name is a commented option in the image's config.txt, so post-image.sh ships its file.
    #[test]
    fn config_txt_ships_every_overlay_the_tables_name() {
        let names: Vec<&str> = DISPLAYS.iter().map(|d| d.overlay).chain(BOARDS.iter().map(|b| b.overlay)).chain([USB_DEVICE_OVERLAY]).filter(|o| !o.is_empty()).collect();
        for n in names {
            assert!(CONFIG.lines().any(|l| l.trim_start_matches('#') == format!("dtoverlay={n}")), "config.txt lacks the commented option dtoverlay={n}");
        }
    }

    #[test]
    fn the_board_is_the_card_present_not_the_choice_pending() {
        assert_eq!(board_for("IQaudIODAC", "hifiberry-dac"), None, "two IQaudIO boards share it: the booted one decides, and it isn't one");
        assert_eq!(board_for("audioinjector", ""), Some("audioinjector"));
        assert_eq!(board_for("sndrpihifiberry", "hifiberry-dacplus"), Some("hifiberry-dacplus"));
        assert_eq!(board_for("sndrpihifiberry", ""), None);
        assert_eq!(board_for("vc4hdmi0", "hifiberry-dac"), None);
    }

    #[test]
    fn ids_are_unique_and_boards_map_to_cards() {
        let mut ids: Vec<&str> = DISPLAYS.iter().map(|d| d.id).chain(BOARDS.iter().map(|b| b.id)).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), DISPLAYS.len() + BOARDS.len());
        assert!(is_board_card("sndrpihifiberry", "snd_rpi_hifiberry_dacplus", "snd_rpi_hifiberry_dacplus"));
        assert!(is_board_card("IQaudIODAC", "x", "IQaudIO DAC+"));
        assert!(is_board_card("audioinjector", "x", "audioinjector-pi-soundcard"));
        for (id, driver, name) in [("vc4hdmi0", "vc4-hdmi", "vc4-hdmi-0"), ("Headphones", "bcm2835_headphones", "bcm2835 Headphones"), ("Device", "USB-Audio", "USB Audio Device")] {
            assert!(!is_board_card(id, driver, name), "{id}");
        }
        let have = ["Digital", "Analogue", "Master"];
        assert_eq!(unity_control("hifiberry-dacplus", &have), Some("Digital"));
        assert_eq!(unity_control("hifiberry-amp", &have), Some("Master"));
        assert_eq!(unity_control("hifiberry-dac", &have), None, "no control on a PCM5102A");
        assert_eq!(unity_control("iqaudio-dac", &["Master"]), None, "a card without it: nothing set");
        assert_eq!(unity_control("nonsense", &have), None);
    }
}
