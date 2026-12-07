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
    /// `fsck.fat -a` on the dashcam's FAT drive before it is mounted read-write (a power cut in a car leaves it dirty): true
    /// if it may be mounted (clean, repaired, or no checker in this image), false if the check found what it cannot repair
    /// or did not finish in time. The default checks nothing.
    fn fsck_fat(&self, _dev: &Path) -> bool {
        true
    }
    /// The paired dashcam drive's volume id, as root recorded it ("" if none): lower-case hex and '-'.
    fn paired(&self) -> String {
        String::new()
    }
    /// Records (or, with none, removes) the paired id in root's state.
    fn set_paired(&self, _id: Option<&str>) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
    /// The note of the labelled drive plugged in and not paired (`DASHCAM_CANDIDATE`), written or removed; read back.
    fn set_candidate(&self, _text: Option<&str>) {}
    fn candidate(&self) -> String {
        String::new()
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
    /// The disk "/" is on (sysfs's link for its device number), known before the data partition is mounted; by
    /// default the data partition's mount's.
    fn boot_disk(&self) -> Option<String> {
        card_of(&self.mounts())
    }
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

/// The boot disk: the one under the data partition's mount at /var/lib/oneauto (`/dev/mmcblkNp5` on the card, R116,
/// or `/dev/sdX5` on a USB SSD the unit boots from: docs/design/storage.md).
pub fn card_of(mounts_text: &str) -> Option<String> {
    let (src, _) = mounts(mounts_text).find(|&(_, at)| at == "/var/lib/oneauto")?;
    let dev = src.strip_prefix("/dev/")?;
    let disk = dev.strip_suffix("p5").filter(|d| d.starts_with("mmcblk")).or_else(|| dev.strip_suffix('5').filter(|d| d.starts_with("sd")))?;
    (part_name(disk, 5)? == dev && valid_dev(&part_name(disk, 4)?)).then(|| disk.to_string())
}

pub fn internal(disk: &dyn Disk, sys: &dyn Sys, card: &str) -> Result<(), String> {
    let p4 = part_name(card, 4).filter(|p| valid_dev(p)).ok_or_else(|| format!("{card:?} isn't the boot disk"))?;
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
    // A USB SSD the unit boots from is the boot disk, not a drive to mount under /run/media/usb-*.
    if sys.boot_disk().is_some_and(|b| dev.strip_prefix(b.as_str()).is_some_and(|r| r.bytes().all(|c| c.is_ascii_digit()))) {
        sys.log(&format!("{dev}: the boot disk, not a USB drive"));
        return Ok(());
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
    // The dashcam's drive: labelled OneAutoCam (FAT or ext4) AND the one the owner paired, by its volume id: read-write
    // at its own place, if no other is there already. A label alone is a stranger's stick: it is mounted read-only like
    // any other, and noted for the Dashcam page, which offers "Use this drive".
    if let Some((fstype, data)) = dashcam_options(fs).filter(|_| label_is(&head, fs, DASHCAM_LABEL) && usb_allowed(fs, &conf)) {
        let paired = id.as_deref().is_some_and(|i| !i.is_empty() && i == sys.paired());
        if !paired {
            match id.as_deref() {
                Some(i) => {
                    let bytes = sys.read_sys(&format!("{dev}/size")).ok().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0).saturating_mul(512);
                    sys.set_candidate(Some(&format!("{dev} {} {i} {bytes}", fs.name())));
                    sys.log(&format!("{dev}: labelled {DASHCAM_LABEL} but not paired: mounted read-only; the Dashcam page offers it"));
                }
                None => sys.log(&format!("{dev}: labelled {DASHCAM_LABEL} but it has no volume id to pair by: mounted read-only")),
            }
        } else if mounts(&text).any(|(_, t)| t == DASHCAM_MOUNT) {
            sys.log(&format!("{dev}: a dashcam drive is already mounted: this one is not"));
        } else if fs == Fs::Vfat && !sys.fsck_fat(&node) {
            // A dirty or damaged FAT is not written to: read-only, like a stick, and the log says why.
            sys.log(&format!("{dev}: fsck.fat found damage it cannot repair: mounted read-only, not as the dashcam's drive"));
        } else {
            sys.mount_rw(&node, Path::new(DASHCAM_MOUNT), fstype, &data).map_err(|e| format!("mounting {dev} at {DASHCAM_MOUNT}: {e}"))?;
            sys.note(dev, None);
            clear_candidate(sys, dev, false);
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
    clear_candidate(sys, dev, disk);
}

/// Removes the dashcam page's note of an unpaired labelled drive when it is `dev` (or, for a disk, one of its partitions).
fn clear_candidate(sys: &dyn Sys, dev: &str, disk: bool) {
    let c = sys.candidate();
    let first = c.split_whitespace().next().unwrap_or("");
    if !first.is_empty() && (first == dev || disk && first.strip_prefix(dev).is_some_and(|r| r.bytes().all(|b| b.is_ascii_digit()))) {
        sys.set_candidate(None);
    }
}

/// The partition mounted at the dashcam's place (`sdb1`), if any.
fn dashcam_dev(text: &str) -> Option<String> {
    let (src, _) = mounts(text).find(|&(_, at)| at == DASHCAM_MOUNT)?;
    src.strip_prefix("/dev/").filter(|d| valid_dev(d) && d.starts_with("sd")).map(String::from)
}

/// A disk is sdX, a partition sdXN (a drive formatted with no partition table is the disk).
fn is_disk(dev: &str) -> bool {
    !dev.ends_with(|c: char| c.is_ascii_digit())
}

fn volume_id_ok(id: &str) -> bool {
    !id.is_empty() && id.len() <= 36 && id.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f' | b'-'))
}

/// `oneauto-storage pair` (root, asked by oneauto-power for the Dashcam page's "Use this drive"): the labelled drive the
/// helper noted at its plug-in becomes the dashcam's. oneauto asks only; which drive is the helper's own note, checked
/// again against what is plugged in now (the stick may have been swapped since). Its volume id goes into root's state, and
/// it is mounted again, read-write. A drive already paired is let go (it is only read from now on).
pub fn pair(sys: &dyn Sys) -> Result<(), String> {
    let note = sys.candidate();
    let f: Vec<&str> = note.split_whitespace().collect();
    let [dev, _fs, id, _size] = f[..] else { return Err("no drive labelled OneAutoCam is waiting to be used".into()) };
    if !dev.starts_with("sd") || !valid_dev(dev) || !volume_id_ok(id) {
        return Err(format!("the note {note:?} is not a drive"));
    }
    let node = sys.wait_node(dev, Duration::from_secs(2)).map_err(|e| format!("{dev}: {e}"))?;
    let mut head = Vec::with_capacity(HEAD);
    File::open(&node).and_then(|f| f.take(HEAD as u64).read_to_end(&mut head)).map_err(|e| format!("{dev}: {e}"))?;
    let (fs, now) = sniff(&head);
    if dashcam_options(fs).is_none() || !label_is(&head, fs, DASHCAM_LABEL) || now.as_deref() != Some(id) {
        sys.set_candidate(None);
        return Err(format!("{dev} is not the drive that was noted any more: not paired"));
    }
    let old = dashcam_dev(&sys.mounts());
    sys.set_paired(Some(id)).map_err(|e| format!("recording the pairing: {e}"))?;
    sys.log(&format!("{dev}: paired as the dashcam's drive ({id})"));
    // The old drive out of the dashcam's place (it is only read from now on), then the new one in.
    for d in old.iter().map(String::as_str).chain([dev]) {
        detach(sys, d, is_disk(d));
    }
    add(sys, dev, is_disk(dev))?;
    if let Some(o) = old.filter(|o| o != dev) {
        add(sys, &o, is_disk(&o))?;
    }
    Ok(())
}

/// `oneauto-storage forget` ("Forget drive"): the pairing is removed, and the drive at the dashcam's place goes back to
/// being read like any stick (and offered again, with Use this drive).
pub fn forget(sys: &dyn Sys) -> Result<(), String> {
    sys.set_paired(None).map_err(|e| format!("removing the pairing: {e}"))?;
    sys.log("the dashcam's drive is forgotten");
    if let Some(dev) = dashcam_dev(&sys.mounts()) {
        detach(sys, &dev, is_disk(&dev));
        add(sys, &dev, is_disk(&dev))?;
    }
    Ok(())
}
