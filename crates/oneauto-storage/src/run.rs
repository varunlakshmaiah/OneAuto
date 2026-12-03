// SPDX-License-Identifier: GPL-3.0-or-later
//! The helper's two commands over the Disk and Sys seams, so the tests run them on files.
//! `internal` (R146): the card's p4, once per boot. `hotplug` (R147): mdev's USB `sd*` events.
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::*;

pub trait Disk {
    fn read_at(&self, off: u64, buf: &mut [u8]) -> io::Result<()>;
    /// One 512-byte write at 0, on the card when it returns (O_DSYNC), then read back and compared.
    fn write_sector0(&self, s: &[u8; 512]) -> io::Result<()>;
    fn sectors(&self) -> io::Result<u64>;
}

pub trait Sys {
    fn blkpg_add(&self, disk: &Path, pno: i32, start_bytes: u64, len_bytes: u64) -> io::Result<()>;
    /// /dev/<dev> from mdev, or mknod from sysfs; always the kernel's device of that name.
    fn wait_node(&self, dev: &str, timeout: Duration) -> io::Result<PathBuf>;
    /// /usr/sbin/mkfs.exfat -L ONEAUTO -b 4M
    fn mkfs_exfat(&self, dev: &Path) -> io::Result<()>;
    /// MS_RDONLY|MS_NODEV|MS_NOSUID|MS_NOEXEC|MS_NOATIME, making the directory first.
    fn mount(&self, dev: &Path, at: &Path, fstype: &str, data: &str) -> io::Result<()>;
    /// umount2(MNT_DETACH), then rmdir.
    fn umount_detach(&self, at: &Path) -> io::Result<()>;
    /// The dashcam's drive: the same flags as `mount` less MS_RDONLY, then `DASHCAM_DIR` made on it, owned by oneauto.
    /// Nothing but this one drive is ever mounted writable; an implementation without it refuses.
    fn mount_rw(&self, _dev: &Path, _at: &Path, _fstype: &str, _data: &str) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
    /// /run/oneauto-late/storage/<dev>, written or removed.
    fn note(&self, dev: &str, text: Option<&str>);
    /// /dev/kmsg, as "oneauto-storage: <line> <uptime>s".
    fn log(&self, line: &str);
    // Beyond the plan's interface: what hotplug and the format check read and write.
    /// /proc/self/mounts.
    fn mounts(&self) -> String;
    /// /sys/class/block/<path>, trimmed.
    fn read_sys(&self, path: &str) -> io::Result<String>;
    fn write_sys(&self, path: &str, value: &str) -> io::Result<()>;
    /// B-H5: the maintainer asked for p4's area to be formatted (oneauto-format-media on p1, which oneauto-logcopy check
    /// found at boot: /run/oneauto-format-media, in root's /run).
    fn format_asked(&self) -> bool;
    /// S-H1: the setting at `USB_FILESYSTEMS` (4 KiB at most; empty if unreadable).
    fn usb_filesystems(&self) -> String;
}

const NODE_WAIT: Duration = Duration::from_secs(10);
const HEAD: usize = 64 * 1024;
const BYTES: u64 = 512;

/// The (source, target) pairs of a mounts file.
fn mounts(text: &str) -> impl Iterator<Item = (&str, &str)> {
    text.lines().filter_map(|l| {
        let mut f = l.split_whitespace();
        Some((f.next()?, f.next()?))
    })
}

/// The card: the disk under the data partition's mount at /var/lib/oneauto (`/dev/mmcblkNp5`, R116).
pub fn card_of(mounts_text: &str) -> Option<String> {
    let (src, _) = mounts(mounts_text).find(|&(_, at)| at == "/var/lib/oneauto")?;
    let card = src.strip_prefix("/dev/")?.strip_suffix("p5")?;
    valid_dev(&format!("{card}p4")).then(|| card.to_string())
}

pub fn internal(disk: &dyn Disk, sys: &dyn Sys, card: &str) -> Result<(), String> {
    let p4 = format!("{card}p4");
    if !p4.starts_with("mmcblk") || !valid_dev(&p4) {
        return Err(format!("{card:?} isn't the card"));
    }
    if mounts(&sys.mounts()).any(|(_, at)| at == INTERNAL) {
        sys.log("internal media already mounted");
        return Ok(());
    }
    let s0 = read_s0(disk)?;
    let Ok(mbr) = Mbr::parse(&s0) else {
        sys.log(&format!("{card}: not OneAuto's partition table, left alone"));
        return Ok(());
    };
    let n = disk.sectors().map_err(|e| format!("{card}'s size: {e}"))?;
    // A read error at P4_START isn't a blank area (the maintainer's exFAT may be there): stop, nothing written.
    let mut area = vec![0; AREA];
    if n < P4_START as u64 + AREA as u64 / BYTES {
        area.clear();
    } else {
        disk.read_at(P4_START as u64 * BYTES, &mut area).map_err(|e| format!("reading {card} at {} MiB: {e}", P4_START / 2048))?;
    }
    match plan(&mbr, n, &area) {
        Plan::Foreign => sys.log(&format!("{card}: not OneAuto's partition table, left alone")),
        Plan::NoRoom => {
            // R116: the card is smaller than the layout. The Media screen shows the note; the boot goes on.
            let (have, need) = (n / 2048, MIN_CARD / 2048);
            sys.note(&p4, Some(&format!("This card is too small for OneAuto: it has {have} MiB and needs {need} MiB (8 GB or larger). No internal storage.")));
            sys.log(&format!("{card}: too small for OneAuto's layout ({have} MiB; it needs {need} MiB): no media partition, nothing written"));
        }
        Plan::LeaveAlone(why) => sys.log(&format!("{card}: {why}, left alone")),
        Plan::Keep(note) if !sys.format_asked() => {
            sys.note(&p4, Some(note));
            let what = if note == KEPT_EXFAT { "an exFAT that can't be adopted" } else { "data that isn't empty" };
            sys.log(&format!("{card}: no p4 over {what} at {} MiB: not changed, not mounted (oneauto-format-media on p1 formats it)", P4_START / 2048));
        }
        plan @ (Plan::Create { .. } | Plan::Keep(_)) => {
            let (kind, sectors) = match plan {
                Plan::Create { kind, sectors } => (kind, sectors),
                _ => {
                    sys.log(&format!("{card}: the user asked for a format (oneauto-format-media on p1)"));
                    (TYPE_PENDING, p4_sectors(n).ok_or("no room for p4")?)
                }
            };
            set_p4(disk, [0; 16], Entry { boot: 0, kind, start: P4_START, sectors })?;
            sys.log(&match kind {
                TYPE_PENDING => format!("created p4 on {card}: type da, {sectors} sectors"),
                _ => format!("adopted the {} at {} MiB as p4 on {card}: type {kind:02x}, {sectors} sectors", sniff(&area).0.name(), P4_START / 2048),
            });
            let (start, len) = (P4_START as u64 * BYTES, sectors as u64 * BYTES);
            sys.blkpg_add(Path::new(&format!("/dev/{card}")), 4, start, len).map_err(|e| format!("BLKPG add {p4}: {e}"))?;
            sys.log(&format!("added {p4} to the kernel"));
            if kind == TYPE_PENDING {
                format(disk, sys, &p4, sectors)?;
            }
            return mount_internal(disk, sys, &p4);
        }
        Plan::Format => {
            format(disk, sys, &p4, mbr.entry(4).sectors)?;
            return mount_internal(disk, sys, &p4);
        }
        Plan::Mount => return mount_internal(disk, sys, &p4),
    }
    Ok(())
}

fn read_s0(disk: &dyn Disk) -> Result<[u8; 512], String> {
    let mut s = [0; 512];
    disk.read_at(0, &mut s).map_err(|e| format!("reading sector 0: {e}"))?;
    Ok(s)
}

/// Entry 4 from `expect` (as read now, not as planned) to `e`: the one way the helper writes sector 0.
fn set_p4(disk: &dyn Disk, expect: [u8; 16], e: Entry) -> Result<(), String> {
    let old = read_s0(disk)?;
    let mbr = Mbr::parse(&old).map_err(|e| e.to_string())?;
    if !mbr.is_oneauto() || mbr.raw_entry(4) != expect {
        return Err("sector 0 isn't what the plan read: not writing it".into());
    }
    let new = mbr.with_entry(4, e);
    if new[..494] != old[..494] || new[510..] != old[510..] {
        return Err("a write would change more than entry 4: not writing it".into());
    }
    if let Err(err) = disk.write_sector0(&new) {
        // The write or its read-back failed: put back the table the card booted with.
        let back = disk.write_sector0(&old).map_or_else(|e| format!("failed too: {e}"), |_| "done".into());
        return Err(format!("writing sector 0: {err}; writing the old one back: {back}"));
    }
    Ok(())
}

/// mkfs.exfat on p4 and the flip to 0x07: only once the kernel's p4 is the table's, and unmounted.
fn format(disk: &dyn Disk, sys: &dyn Sys, p4: &str, sectors: u32) -> Result<(), String> {
    let node = sys.wait_node(p4, NODE_WAIT).map_err(|e| format!("{p4}: {e}"))?;
    let geo = (sys.read_sys(&format!("{p4}/start")), sys.read_sys(&format!("{p4}/size")));
    if !matches!(&geo, (Ok(a), Ok(b)) if *a == P4_START.to_string() && *b == sectors.to_string()) {
        return Err(format!("the kernel's {p4} isn't the table's ({geo:?}): not formatting"));
    }
    if mounts(&sys.mounts()).any(|(src, _)| Path::new(src) == node) {
        return Err(format!("{p4} is mounted: not formatting"));
    }
    sys.log(&format!("formatting {p4}"));
    sys.mkfs_exfat(&node).map_err(|e| format!("mkfs.exfat {p4}: {e}"))?;
    sys.log(&format!("formatted {p4}"));
    let pending = Entry { boot: 0, kind: TYPE_PENDING, start: P4_START, sectors };
    set_p4(disk, pending.bytes(), Entry { kind: TYPE_EXFAT, ..pending })?;
    sys.log(&format!("{p4} is type 07"));
    Ok(())
}

fn mount_internal(disk: &dyn Disk, sys: &dyn Sys, p4: &str) -> Result<(), String> {
    let node = sys.wait_node(p4, NODE_WAIT).map_err(|e| format!("{p4}: {e}"))?;
    let mut head = vec![0; HEAD];
    if disk.read_at(P4_START as u64 * BYTES, &mut head).is_err() {
        head.clear();
    }
    mount_or_note(sys, p4, &node, Path::new(INTERNAL), &head)
}

fn mount_or_note(sys: &dyn Sys, dev: &str, node: &Path, at: &Path, head: &[u8]) -> Result<(), String> {
    let (fs, _) = sniff(head);
    match mount_options(fs) {
        Some((fstype, data)) => {
            sys.mount(node, at, fstype, &data).map_err(|e| format!("mounting {dev} at {}: {e}", at.display()))?;
            sys.note(dev, None);
            sys.log(&format!("mounted {dev} at {} ({fstype})", at.display()));
        }
        None => {
            sys.note(dev, note_for(fs));
            sys.log(&format!("{dev}: {}, not mounted", fs.name()));
        }
    }
    Ok(())
}

pub fn hotplug(env: &HashMap<String, String>, sys: &dyn Sys) -> Result<(), String> {
    let get = |k: &str| env.get(k).map_or("", String::as_str);
    let (action, dev) = (get("ACTION"), get("MDEV"));
    // Anything else from the uevent is refused before it's used.
    if !dev.starts_with("sd") || !valid_dev(dev) {
        return Err(format!("MDEV {dev:?} refused"));
    }
    // A disk is sdX, a partition sdXN. mdev's rescan (after a uevent overrun) sets no DEVTYPE.
    let disk = !dev.ends_with(|c: char| c.is_ascii_digit());
    match (get("DEVTYPE"), disk) {
        ("", _) | ("disk", true) | ("partition", false) => {}
        (t, _) => return Err(format!("DEVTYPE {t:?} for {dev}")),
    }
    match action {
        "add" => {
            if disk && sys.read_sys(&format!("{dev}/removable")).is_ok_and(|r| r == "1") {
                // A card reader reports a new card only if the kernel polls it (research §4).
                match sys.write_sys(&format!("{dev}/events_poll_msecs"), "2000") {
                    Ok(()) => sys.log(&format!("{dev}: removable, polled every 2 s")),
                    Err(e) => sys.log(&format!("{dev}: events_poll_msecs: {e}")),
                }
            }
            if !disk && get("PARTNAME") == "EFI System Partition" {
                sys.log(&format!("{dev}: an EFI System Partition, not mounted"));
                return Ok(());
            }
            add(sys, dev, disk)
        }
        // A disk's media changed: opening it rescans the partitions (their own events follow).
        "change" if disk => add(sys, dev, disk),
        "remove" => {
            detach(sys, dev, disk);
            Ok(())
        }
        _ => Ok(()),
    }
}

fn add(sys: &dyn Sys, dev: &str, disk: bool) -> Result<(), String> {
    let node = sys.wait_node(dev, Duration::from_secs(2)).map_err(|e| format!("{dev}: {e}"))?;
    let mut head = Vec::with_capacity(HEAD);
    if let Err(e) = File::open(&node).and_then(|f| f.take(HEAD as u64).read_to_end(&mut head)) {
        // No medium (a card reader without its card): what it had mounted goes.
        sys.log(&format!("{dev}: {e}"));
        detach(sys, dev, disk);
        return Ok(());
    }
    let text = sys.mounts();
    if mounts(&text).any(|(src, _)| Path::new(src) == node) {
        return Ok(());
    }
    let (fs, id) = sniff(&head);
    let conf = sys.usb_filesystems();
    if mount_options(fs).is_some() && !usb_allowed(fs, &conf) {
        sys.note(dev, Some(&usb_note(fs, &conf)));
        sys.log(&format!("{dev}: {}, which {USB_FILESYSTEMS} leaves out: not mounted", fs.name()));
        return Ok(());
    }
    // The dashcam's drive (label OneAutoCam, FAT or ext4): read-write at its own place, if no other is there already.
    if let Some((fstype, data)) = dashcam_options(fs).filter(|_| label_is(&head, fs, DASHCAM_LABEL) && usb_allowed(fs, &conf)) {
        if mounts(&text).any(|(_, t)| t == DASHCAM_MOUNT) {
            sys.log(&format!("{dev}: a dashcam drive is already mounted: this one is not"));
        } else {
            sys.mount_rw(&node, Path::new(DASHCAM_MOUNT), fstype, &data).map_err(|e| format!("mounting {dev} at {DASHCAM_MOUNT}: {e}"))?;
            sys.note(dev, None);
            sys.log(&format!("mounted {dev} at {DASHCAM_MOUNT} ({fstype}, read-write: the dashcam's drive)"));
            return Ok(());
        }
    }
    let mut at = mount_point(id.as_deref(), dev);
    if mounts(&text).any(|(_, t)| t == at) {
        at = mount_point(None, dev);
    }
    mount_or_note(sys, dev, &node, Path::new(&at), &head)
}

/// Unmounts what `dev` (and, for a disk, its partitions) has under /run/media/usb-*.
fn detach(sys: &dyn Sys, dev: &str, disk: bool) {
    let text = sys.mounts();
    let ours = format!("{MEDIA}/usb-");
    for (src, at) in mounts(&text) {
        // The dashcam's drive too (its mount point is not under usb-*).
        let ours = if at == DASHCAM_MOUNT { DASHCAM_MOUNT } else { ours.as_str() };
        let Some(rest) = src.strip_prefix("/dev/").and_then(|s| s.strip_prefix(dev)) else { continue };
        if (rest.is_empty() || disk && rest.bytes().all(|c| c.is_ascii_digit())) && at.starts_with(ours) {
            match sys.umount_detach(Path::new(at)) {
                Ok(()) => sys.log(&format!("unmounted {at} ({dev} removed)")),
                Err(e) => sys.log(&format!("unmounting {at}: {e}")),
            }
        }
    }
    sys.note(dev, None);
}
