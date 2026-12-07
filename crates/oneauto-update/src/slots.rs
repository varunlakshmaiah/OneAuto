// SPDX-License-Identifier: GPL-3.0-or-later
//! Slots A and B (docs/design/ota-design.md §3). A slot is a directory on p1 (a/ or b/: kernel, DTB, overlays, cmdline.txt;
//! the VideoCore firmware is shared at p1's top level, D2) and a root partition (p6 or p3, R116). p1's config.txt names the default slot and tryboot.txt the one a
//! `reboot "0 tryboot"` boots once. Each is exactly one 512-byte sector, rewritten in place, so switching slots is a
//! single sector write. Which slot is in which state is read off the card each boot; nothing else is stored.

use crate::Error;

pub const SECTOR: usize = 512;
/// p6's and p3's size: 2 GiB each (R116, genimage.cfg).
pub const ROOT_SLOT_BYTES: u64 = 2 << 30;
/// The firmware's limit on a config.txt line.
const MAX_LINE: usize = 98;
/// Keys only `boot_sector` sets, or that would load something from outside the slot.
const OWNED: [&str; 9] =
    ["os_prefix", "overlay_prefix", "start_file", "fixup_file", "start_x", "start_debug", "include", "cmdline", "initramfs"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    A,
    B,
}

impl Slot {
    pub fn other(self) -> Slot {
        if self == Slot::A { Slot::B } else { Slot::A }
    }

    /// The slot's directory on p1, with the slash os_prefix needs.
    pub fn prefix(self) -> &'static str {
        if self == Slot::A { "a/" } else { "b/" }
    }

    /// The slot's root partition (R116): p6, the second logical partition in the extended p2 (after the data
    /// partition, p5), or the primary p3 after it. The disk signature is genimage.cfg's.
    pub fn partuuid(self) -> &'static str {
        if self == Slot::A { "0ea0be4b-06" } else { "0ea0be4b-03" }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotState {
    /// Neither the default nor on trial: the one an install writes. It may be empty, old or half written.
    Inactive,
    /// Booted once through tryboot.txt, waiting for the health rule (health.rs).
    Trial,
    /// The one config.txt boots.
    Confirmed,
}

/// A build's config.txt, checked: the lines that go into the boot sector, and the files they name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotConfig {
    pub kernel: String,
    pub device_tree: String,
    /// The dtoverlay= names: each must be overlays/<name>.dtbo in the slot.
    pub overlays: Vec<String>,
    /// Without comments or blank lines.
    pub body: String,
}

/// Checks a build's config.txt. Every path the firmware loads must resolve inside the slot's directory, so no `/`
/// and none of the keys `boot_sector` owns; `kernel=` and `device_tree=` are required so the firmware never searches.
pub fn slot_config(text: &str) -> Result<SlotConfig, Error> {
    let mut body = String::new();
    let (mut kernel, mut device_tree, mut overlays) = (None, None, Vec::new());
    for l in text.lines().map(str::trim_end).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        if l.len() > MAX_LINE || !l.bytes().all(|b| (0x20..0x7f).contains(&b)) {
            return Err(Error::Config("config.txt: a line too long or not plain text"));
        }
        if l.contains('/') {
            return Err(Error::Config("config.txt: a path outside the slot"));
        }
        if OWNED.contains(&l.split(['=', ' ']).next().unwrap_or("")) {
            return Err(Error::Config("config.txt sets a key the updater owns"));
        }
        match l.split_once('=') {
            Some(("kernel", v)) => kernel = Some(v.to_string()),
            Some(("device_tree", v)) => device_tree = Some(v.to_string()),
            Some(("dtoverlay", v)) => overlays.push(v.split(',').next().unwrap_or("").to_string()),
            _ => {}
        }
        body += l;
        body.push('\n');
    }
    match (kernel, device_tree) {
        (Some(kernel), Some(device_tree)) => Ok(SlotConfig { kernel, device_tree, overlays, body }),
        _ => Err(Error::Config("config.txt: kernel= and device_tree= are required")),
    }
}

/// config.txt or tryboot.txt for `slot`: the slot's prefix, then the build's lines (self-contained: the bootloader
/// can't follow an include). Padded with newlines to one sector. post-image.sh makes the image's the same way.
pub fn boot_sector(slot: Slot, c: &SlotConfig) -> Result<[u8; SECTOR], Error> {
    let text = format!("[all]\nos_prefix={}\n{}", slot.prefix(), c.body);
    if text.len() > SECTOR {
        return Err(Error::Config("config.txt is over one sector"));
    }
    let mut s = [b'\n'; SECTOR];
    s[..text.len()].copy_from_slice(text.as_bytes());
    Ok(s)
}

/// The slot a boot sector names: its one os_prefix line. A torn or foreign sector names none.
pub fn sector_slot(s: &[u8]) -> Option<Slot> {
    let mut found = std::str::from_utf8(s).ok()?.lines().filter_map(|l| l.strip_prefix("os_prefix="));
    let slot = match found.next()? {
        "a/" => Slot::A,
        "b/" => Slot::B,
        _ => return None,
    };
    found.next().is_none().then_some(slot)
}

/// The slot's cmdline.txt: its root partition, then the build's own arguments (one line, without root=).
pub fn cmdline(slot: Slot, args: &str) -> Result<String, Error> {
    let a = args.strip_suffix('\n').unwrap_or(args);
    let plain = a.bytes().all(|b| (0x20..0x7f).contains(&b));
    if a.is_empty() || a.len() > 1024 || !plain || a.split(' ').any(|t| t.starts_with("root=")) {
        return Err(Error::Config("cmdline.txt: one line of kernel arguments, without root="));
    }
    Ok(format!("root=PARTUUID={} {a}\n", slot.partuuid()))
}

/// The slot this boot runs from: root= in /proc/cmdline.
pub fn booted(proc_cmdline: &str) -> Option<Slot> {
    match proc_cmdline.split_whitespace().find_map(|t| t.strip_prefix("root=PARTUUID="))? {
        "0ea0be4b-06" => Some(Slot::A),
        "0ea0be4b-03" => Some(Slot::B),
        _ => None,
    }
}

/// What the card says this boot: the whole state machine's state (design §6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Facts {
    /// The slot config.txt names.
    pub committed: Slot,
    pub booted: Slot,
    /// The bootloader's tryboot flag for this boot.
    pub tryboot: bool,
}

impl Facts {
    /// From p1's config.txt, /proc/cmdline and /proc/device-tree/chosen/bootloader/tryboot (a big-endian cell, 1
    /// when the flag was set).
    pub fn read(config: &[u8], proc_cmdline: &str, tryboot: &[u8]) -> Result<Facts, Error> {
        Ok(Facts {
            committed: sector_slot(config).ok_or(Error::Config("config.txt names no slot"))?,
            booted: booted(proc_cmdline).ok_or(Error::Config("not booted from a slot"))?,
            // Absent on a bootloader too old for tryboot (before 2021-03-18): no safe update there.
            tryboot: match tryboot {
                [0, 0, 0, f] if *f < 2 => *f == 1,
                _ => return Err(Error::Config("the bootloader doesn't report the tryboot flag: too old for safe updates")),
            },
        })
    }

    /// The slot on trial: booted through tryboot.txt, not yet the default.
    pub fn trial(&self) -> Option<Slot> {
        (self.tryboot && self.booted != self.committed).then_some(self.booted)
    }

    /// A boot through tryboot.txt of the committed slot itself: new hardware options on trial (bootopts.rs).
    pub fn options_trial(&self) -> bool {
        self.tryboot && self.booted == self.committed
    }

    /// The slot an install may write: the one neither booted nor the default. None during a trial, and None when
    /// config.txt names a slot that didn't boot without the flag (something else changed the card: hands off).
    pub fn writable(&self) -> Option<Slot> {
        (self.booted == self.committed).then_some(self.committed.other())
    }

    pub fn state(&self, s: Slot) -> SlotState {
        if s == self.committed {
            SlotState::Confirmed
        } else if self.trial() == Some(s) {
            SlotState::Trial
        } else {
            SlotState::Inactive
        }
    }
}
