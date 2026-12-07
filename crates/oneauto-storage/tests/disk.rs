// SPDX-License-Identifier: GPL-3.0-or-later
//! The helper's I/O (R146, R147) on file-backed disks: the real BlockDisk on a file, and a Sys
//! stand-in that records each call and runs the real mkfs.exfat (Docker: exfatprogs, dosfstools and
//! e2fsprogs). Linux only: BlockDisk needs O_DSYNC and fadvise, and the tools are Linux's.
#![cfg(target_os = "linux")]

use std::cell::RefCell;
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use oneauto_storage::run::{Disk, Sys, card_of, forget, hotplug, internal, pair};
use oneauto_storage::sys::{BlockDisk, MOUNT_FLAGS};
use oneauto_storage::*;

mod common;
use common::image_s0;

const MIB: u64 = 2048;
/// The smallest card with a 256 MiB p4 (524_288 sectors): 4557 MiB with the last MiB Imager zeroes, sparse.
const CARD: u64 = P4_START as u64 + 256 * MIB + P4_TAIL;
/// The kernel's p4 on it, in bytes, as BLKPG takes it.
fn blkpg4() -> String {
    format!("blkpg /dev/mmcblk0 4 {} 268435456", P4_START as u64 * 512)
}
const EXFAT_DATA: &str = "uid=1012,gid=1001,fmask=0137,dmask=0027,iocharset=utf8";

/// A file in the temp dir, removed when dropped.
struct Tmp(PathBuf);
impl Tmp {
    fn new(name: &str) -> Tmp {
        let p = std::env::temp_dir().join(format!("oneauto-storage-{}-{name}", std::process::id()));
        let _ = fs::remove_file(&p);
        Tmp(p)
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// A card of `sectors` (a sparse file) with the image's sector 0 and a pattern at the start of each of p1, p2's
/// EBRs, p5, p6 and p3, and just below p4 (so a stray write shows).
fn card(name: &str, sectors: u64, s0: &[u8; 512]) -> Tmp {
    let t = Tmp::new(name);
    let f = File::create(&t.0).unwrap();
    f.set_len(sectors * 512).unwrap();
    f.write_all_at(s0, 0).unwrap();
    for start in [8192u64, 139_264, 147_456, 409_600, 417_792, 4_612_096, P4_START as u64 - 8] {
        if start < sectors {
            f.write_all_at(&[0x5A; 4096], start * 512).unwrap();
        }
    }
    t
}

/// FNV-1a over the data extents of [from, to), each with its offset (SEEK_DATA, SEEK_HOLE): what the card holds
/// there, holes included by their absence, without reading the gigabytes of holes of a sparse card.
fn hash(p: &Path, from: u64, to: u64) -> u64 {
    use rustix::fs::{SeekFrom as S, seek};
    let f = File::open(p).unwrap();
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    let eat = |h: &mut u64, bytes: &[u8]| bytes.iter().for_each(|&b| *h = (*h ^ b as u64).wrapping_mul(0x100_0000_01b3));
    let mut pos = from;
    while pos < to {
        let Ok(start) = seek(&f, S::Data(pos)) else { break }; // ENXIO: no data past pos
        if start >= to {
            break;
        }
        let end = seek(&f, S::Hole(start)).unwrap().min(to);
        let mut buf = vec![0; (end - start) as usize];
        f.read_exact_at(&mut buf, start).unwrap();
        eat(&mut h, &start.to_le_bytes());
        eat(&mut h, &buf);
        pos = end;
    }
    h
}

fn sector0(p: &Path) -> [u8; 512] {
    let mut s = [0; 512];
    File::open(p).unwrap().read_exact_at(&mut s, 0).unwrap();
    s
}

fn area(p: &Path, len: usize) -> Vec<u8> {
    let mut a = vec![0; len];
    File::open(p).unwrap().read_exact_at(&mut a, P4_START as u64 * 512).unwrap();
    a
}

fn run(args: &[&str]) {
    let st = Command::new(args[0]).args(&args[1..]).stdout(std::process::Stdio::null()).status().unwrap();
    assert!(st.success(), "{args:?}");
}

/// The Sys stand-in. `card` is the file behind mmcblk0, for mkfs into p4's region.
#[derive(Default)]
struct Fake {
    calls: RefCell<Vec<String>>,
    mounted: RefCell<Vec<(String, String)>>,
    sysfs: RefCell<HashMap<String, String>>,
    nodes: HashMap<String, PathBuf>,
    card: Option<PathBuf>,
    /// The maintainer's oneauto-format-media on p1 (B-H5).
    asked: bool,
    /// /etc/oneauto/usb-filesystems (S-H1); None: the image's default.
    usb_fs: Option<String>,
    /// The paired dashcam drive's volume id (root's state), the note of an unpaired labelled one, and whether fsck.fat finds damage.
    paired: RefCell<String>,
    candidate: RefCell<String>,
    fsck_bad: bool,
    /// The disk "/" is on, when the test says (a USB SSD boot); None: the data partition's mount's.
    boot: Option<String>,
}

impl Fake {
    fn card(card: &Path) -> Fake {
        Fake { card: Some(card.to_owned()), ..Fake::default() }
    }
    fn call(&self, c: String) {
        self.calls.borrow_mut().push(c);
    }
    /// Every call but the log lines.
    fn ops(&self) -> Vec<String> {
        self.calls.borrow().iter().filter(|c| !c.starts_with("log ")).cloned().collect()
    }
    fn logs(&self) -> String {
        self.calls.borrow().iter().filter_map(|c| c.strip_prefix("log ")).collect::<Vec<_>>().join("\n")
    }
    /// The kernel's p4 as it reads it from the table at boot.
    fn kernel_p4(self, sectors: u32) -> Fake {
        self.sysfs.borrow_mut().insert("mmcblk0p4/start".into(), P4_START.to_string());
        self.sysfs.borrow_mut().insert("mmcblk0p4/size".into(), sectors.to_string());
        self
    }
}

impl Sys for Fake {
    fn blkpg_add(&self, disk: &Path, pno: i32, start: u64, len: u64) -> io::Result<()> {
        self.call(format!("blkpg {} {pno} {start} {len}", disk.display()));
        let dev = format!("mmcblk0p{pno}");
        self.sysfs.borrow_mut().insert(format!("{dev}/start"), (start / 512).to_string());
        self.sysfs.borrow_mut().insert(format!("{dev}/size"), (len / 512).to_string());
        Ok(())
    }
    fn wait_node(&self, dev: &str, _: Duration) -> io::Result<PathBuf> {
        self.call(format!("wait {dev}"));
        match self.nodes.get(dev) {
            Some(p) => Ok(p.clone()),
            None if dev.starts_with("mmcblk") => Ok(PathBuf::from(format!("/dev/{dev}"))),
            None => Err(io::ErrorKind::NotFound.into()),
        }
    }
    /// The real mkfs.exfat on a scratch file of p4's size, copied into the card at p4's start.
    fn mkfs_exfat(&self, dev: &Path) -> io::Result<()> {
        self.call(format!("mkfs {}", dev.display()));
        let sys = self.sysfs.borrow();
        let start: u64 = sys["mmcblk0p4/start"].parse().unwrap();
        let size: u64 = sys["mmcblk0p4/size"].parse().unwrap();
        // A name of its own: the tests run at once, and p4 starts at the same sector on each card.
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let t = Tmp::new(&format!("mkfs-{start}-{}", N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
        File::create(&t.0)?.set_len(size * 512)?;
        run(&["mkfs.exfat", "-L", "ONEAUTO", "-b", "4M", t.0.to_str().unwrap()]);
        let (mut src, dst) = (File::open(&t.0)?, OpenOptions::new().write(true).open(self.card.as_ref().unwrap())?);
        let mut buf = vec![0; 1 << 20];
        for i in 0..size * 512 / (1 << 20) {
            src.read_exact(&mut buf)?;
            if i < 32 || buf.iter().any(|&b| b != 0) {
                dst.write_all_at(&buf, start * 512 + i * (1 << 20))?;
            }
        }
        Ok(())
    }
    fn mount(&self, dev: &Path, at: &Path, fstype: &str, data: &str) -> io::Result<()> {
        self.call(format!("mount {} {} {fstype} {data}", dev.display(), at.display()));
        self.mounted.borrow_mut().push((dev.display().to_string(), at.display().to_string()));
        Ok(())
    }
    fn mount_rw(&self, dev: &Path, at: &Path, fstype: &str, data: &str) -> io::Result<()> {
        self.call(format!("mount-rw {} {} {fstype} {data}", dev.display(), at.display()));
        self.mounted.borrow_mut().push((dev.display().to_string(), at.display().to_string()));
        Ok(())
    }
    fn umount_detach(&self, at: &Path) -> io::Result<()> {
        self.call(format!("umount {}", at.display()));
        self.mounted.borrow_mut().retain(|(_, a)| Path::new(a) != at);
        Ok(())
    }
    fn note(&self, dev: &str, text: Option<&str>) {
        self.call(format!("note {dev} {}", text.unwrap_or("-")));
    }
    fn log(&self, line: &str) {
        self.call(format!("log {line}"));
    }
    fn mounts(&self) -> String {
        let mut s = "/dev/root / squashfs ro,relatime 0 0\n/dev/mmcblk0p5 /var/lib/oneauto ext4 rw 0 0\n".to_string();
        for (d, a) in self.mounted.borrow().iter() {
            s += &format!("{d} {a} vfat ro,nosuid,nodev,noexec,noatime 0 0\n");
        }
        s
    }
    fn boot_disk(&self) -> Option<String> {
        self.boot.clone().or_else(|| card_of(&self.mounts()))
    }
    fn read_sys(&self, path: &str) -> io::Result<String> {
        self.sysfs.borrow().get(path).cloned().ok_or(io::ErrorKind::NotFound.into())
    }
    fn write_sys(&self, path: &str, value: &str) -> io::Result<()> {
        self.call(format!("sysfs {path}={value}"));
        Ok(())
    }
    fn format_asked(&self) -> bool {
        self.asked
    }
    fn fsck_fat(&self, dev: &Path) -> bool {
        self.call(format!("fsck {}", dev.display()));
        !self.fsck_bad
    }
    fn paired(&self) -> String {
        self.paired.borrow().clone()
    }
    fn set_paired(&self, id: Option<&str>) -> io::Result<()> {
        self.call(format!("paired {}", id.unwrap_or("-")));
        *self.paired.borrow_mut() = id.unwrap_or("").to_string();
        Ok(())
    }
    fn set_candidate(&self, text: Option<&str>) {
        self.call(format!("candidate {}", text.unwrap_or("-")));
        *self.candidate.borrow_mut() = text.unwrap_or("").to_string();
    }
    fn candidate(&self) -> String {
        self.candidate.borrow().clone()
    }
    fn usb_filesystems(&self) -> String {
        self.usb_fs.clone().unwrap_or_else(|| "exfat vfat ntfs ext4".into())
    }
}

/// BlockDisk with its sector-0 writes recorded, by the type they give entry 4.
struct Rec<'a>(&'a BlockDisk, &'a Fake);
impl Disk for Rec<'_> {
    fn read_at(&self, off: u64, buf: &mut [u8]) -> io::Result<()> {
        self.0.read_at(off, buf)
    }
    fn write_sector0(&self, s: &[u8; 512]) -> io::Result<()> {
        self.1.call(format!("write {:02x}", s[494 + 4]));
        self.0.write_sector0(s)
    }
    fn sectors(&self) -> io::Result<u64> {
        self.0.sectors()
    }
}

fn internal_on(c: &Tmp, f: &Fake) -> Result<(), String> {
    internal(&Rec(&BlockDisk::open(&c.0).unwrap(), f), f, "mmcblk0")
}

/// Everything below p4 but sector 0: p1, the EBRs, data, root A and root B.
fn below_p4(c: &Tmp) -> u64 {
    hash(&c.0, 512, P4_START as u64 * 512)
}

// ---- internal ----

#[test]
fn fresh_card_creates_formats_flips() {
    let c = card("fresh", CARD, &image_s0());
    let before = below_p4(&c);
    let f = Fake::card(&c.0);
    internal_on(&c, &f).unwrap();
    assert_eq!(
        f.ops(),
        [
            "write da",
            &blkpg4(),
            "wait mmcblk0p4",
            "mkfs /dev/mmcblk0p4",
            "write 07",
            "wait mmcblk0p4",
            &format!("mount /dev/mmcblk0p4 /run/media/internal exfat {EXFAT_DATA}"),
            "note mmcblk0p4 -",
        ]
    );
    let s0 = sector0(&c.0);
    let m = Mbr::parse(&s0).unwrap();
    assert_eq!(m.entry(4), Entry { boot: 0, kind: 0x07, start: P4_START, sectors: 524_288 });
    assert_eq!(s0[..494], image_s0()[..494]);
    assert_eq!(below_p4(&c), before, "p1 to p3 untouched");
    // exfat_adoptable's checksum agrees with exfatprogs'.
    assert!(exfat_adoptable(&area(&c.0, 12 * 512), 524_288));
    let logs = f.logs();
    for want in ["created p4 on mmcblk0", "formatting mmcblk0p4", "formatted mmcblk0p4", "mounted mmcblk0p4 at /run/media/internal (exfat)"] {
        assert!(logs.contains(want), "{want:?} in {logs}");
    }
}

#[test]
fn sector0_written_once_with_dsync_then_verified() {
    let t = Tmp::new("dsync");
    fs::write(&t.0, vec![0xEE; 1 << 20]).unwrap();
    let d = BlockDisk::open(&t.0).unwrap();
    let fl = rustix::fs::fcntl_getfl(&d.0).unwrap();
    assert!(fl.contains(rustix::fs::OFlags::DSYNC), "{fl:?}");
    let s = Mbr::parse(&image_s0()).unwrap().with_entry(4, pending(CARD).unwrap());
    d.write_sector0(&s).unwrap();
    let all = fs::read(&t.0).unwrap();
    assert_eq!(all[..512], s);
    assert!(all[512..].iter().all(|&b| b == 0xEE), "only sector 0 written");
    let mut back = [0; 512];
    d.read_at(0, &mut back).unwrap();
    assert_eq!(back, s);
    assert_eq!(d.sectors().unwrap(), 2048);
    // A fresh card's whole first boot writes sector 0 exactly twice.
    let c = card("twice", CARD, &image_s0());
    let f = Fake::card(&c.0);
    internal_on(&c, &f).unwrap();
    assert_eq!(f.ops().iter().filter(|o| o.starts_with("write")).count(), 2);
}

#[test]
fn mount_flags_are_ro_nodev_nosuid_noexec_noatime() {
    use rustix::mount::MountFlags as F;
    assert_eq!(MOUNT_FLAGS, F::RDONLY | F::NODEV | F::NOSUID | F::NOEXEC | F::NOATIME | F::NOSYMFOLLOW);
}

#[test]
fn second_run_mounts_only() {
    let c = card("second", CARD, &image_s0());
    internal_on(&c, &Fake::card(&c.0)).unwrap();
    let (s0, before) = (sector0(&c.0), hash(&c.0, 0, CARD * 512));
    let f = Fake::card(&c.0).kernel_p4(524_288);
    internal_on(&c, &f).unwrap();
    assert_eq!(f.ops(), ["wait mmcblk0p4", &format!("mount /dev/mmcblk0p4 /run/media/internal exfat {EXFAT_DATA}"), "note mmcblk0p4 -"]);
    assert_eq!(sector0(&c.0), s0);
    assert_eq!(hash(&c.0, 0, CARD * 512), before, "nothing written");
    // Already mounted (a second start in the same boot): nothing at all.
    let f2 = Fake::card(&c.0);
    f2.mounted.borrow_mut().push(("/dev/mmcblk0p4".into(), INTERNAL.into()));
    internal_on(&c, &f2).unwrap();
    assert_eq!(f2.ops(), Vec::<String>::new());
}

#[test]
fn pending_type_formats_again() {
    // Cut between the first write and the flip: entry 4 is the pending one, p4 a half-made exFAT.
    let s0 = Mbr::parse(&image_s0()).unwrap().with_entry(4, pending(CARD).unwrap());
    let c = card("pending", CARD, &s0);
    let mut half = vec![0u8; 64 * 1024];
    half[3..11].copy_from_slice(b"EXFAT   ");
    half.iter_mut().skip(512).step_by(7).for_each(|b| *b = 0x33);
    File::options().write(true).open(&c.0).unwrap().write_all_at(&half, P4_START as u64 * 512).unwrap();
    let before = below_p4(&c);
    let f = Fake::card(&c.0).kernel_p4(524_288);
    internal_on(&c, &f).unwrap();
    assert_eq!(
        f.ops(),
        [
            "wait mmcblk0p4",
            "mkfs /dev/mmcblk0p4",
            "write 07",
            "wait mmcblk0p4",
            &format!("mount /dev/mmcblk0p4 /run/media/internal exfat {EXFAT_DATA}"),
            "note mmcblk0p4 -",
        ]
    );
    assert_eq!(Mbr::parse(&sector0(&c.0)).unwrap().entry(4).kind, 0x07);
    assert!(exfat_adoptable(&area(&c.0, 12 * 512), 524_288));
    assert_eq!(below_p4(&c), before);
}

#[test]
fn pending_never_formatted_when_the_kernels_p4_differs() {
    let s0 = Mbr::parse(&image_s0()).unwrap().with_entry(4, pending(CARD).unwrap());
    for (start, size) in [(P4_START + 8192, 524_288), (P4_START, 524_288 - 8192), (0, 0)] {
        let c = card("kernel-differs", CARD, &s0);
        let f = Fake::card(&c.0);
        if size > 0 {
            f.sysfs.borrow_mut().insert("mmcblk0p4/start".into(), start.to_string());
            f.sysfs.borrow_mut().insert("mmcblk0p4/size".into(), size.to_string());
        }
        assert!(internal_on(&c, &f).is_err());
        assert_eq!(f.ops(), ["wait mmcblk0p4"]);
        assert_eq!(sector0(&c.0), s0);
    }
    // Nor when p4 is mounted.
    let c = card("pending-mounted", CARD, &s0);
    let f = Fake::card(&c.0).kernel_p4(524_288);
    f.mounted.borrow_mut().push(("/dev/mmcblk0p4".into(), "/mnt".into()));
    assert!(internal_on(&c, &f).is_err());
    assert!(!f.ops().iter().any(|o| o.starts_with("mkfs") || o.starts_with("write")));
}

#[test]
fn reflashed_table_adopts_without_mkfs() {
    let c = card("reflash", CARD, &image_s0());
    internal_on(&c, &Fake::card(&c.0)).unwrap();
    let serial = sniff(&area(&c.0, 64 * 1024)).1.unwrap();
    // The maintainer reflashes: sector 0 (and p1 to p3) are the image's again, p4's entry is gone.
    File::options().write(true).open(&c.0).unwrap().write_all_at(&image_s0(), 0).unwrap();
    let f = Fake::card(&c.0);
    internal_on(&c, &f).unwrap();
    assert_eq!(
        f.ops(),
        [
            "write 07",
            &blkpg4(),
            "wait mmcblk0p4",
            &format!("mount /dev/mmcblk0p4 /run/media/internal exfat {EXFAT_DATA}"),
            "note mmcblk0p4 -",
        ]
    );
    assert!(f.logs().contains("adopted the exFAT at 4300 MiB as p4 on mmcblk0: type 07, 524288 sectors"), "{}", f.logs());
    assert_eq!(sniff(&area(&c.0, 64 * 1024)).1.unwrap(), serial, "the same exFAT");
}

/// B-H5: the card re-flashed over the maintainer's exFAT, which no longer passes the adoption test (its checksum broken
/// here): nothing on the card changes, nothing is mounted, and the Media screen says so. With the maintainer's word (a
/// file on p1), it is formatted.
#[test]
fn reflash_over_an_unadoptable_exfat_changes_nothing() {
    let c = card("unadoptable", CARD, &image_s0());
    internal_on(&c, &Fake::card(&c.0)).unwrap();
    File::options().write(true).open(&c.0).unwrap().write_all_at(&image_s0(), 0).unwrap();
    let mut s = area(&c.0, 512);
    s[300] ^= 1;
    File::options().write(true).open(&c.0).unwrap().write_all_at(&s, P4_START as u64 * 512).unwrap();
    let before = hash(&c.0, 0, CARD * 512);
    let f = Fake::card(&c.0);
    internal_on(&c, &f).unwrap();
    assert_eq!(f.ops(), [format!("note mmcblk0p4 {KEPT_EXFAT}")]);
    assert!(f.logs().contains("not changed"), "{}", f.logs());
    assert_eq!(hash(&c.0, 0, CARD * 512), before, "nothing written");
    // An old card's data, not ours: the same.
    let c2 = card("olddata", CARD, &image_s0());
    File::options().write(true).open(&c2.0).unwrap().write_all_at(&[0x77; 4096], P4_START as u64 * 512 + 65536).unwrap();
    let f = Fake::card(&c2.0);
    internal_on(&c2, &f).unwrap();
    assert_eq!(f.ops(), [format!("note mmcblk0p4 {KEPT_DATA}")]);
    // The maintainer's word: formatted, then mounted.
    let f = Fake { asked: true, ..Fake::card(&c.0) };
    internal_on(&c, &f).unwrap();
    assert_eq!(&f.ops()[..4], ["write da", &blkpg4(), "wait mmcblk0p4", "mkfs /dev/mmcblk0p4"]);
    assert!(f.logs().contains("oneauto-format-media"), "{}", f.logs());
    assert!(exfat_adoptable(&area(&c.0, 12 * 512), 524_288));
    // Its word never formats one that can be adopted.
    File::options().write(true).open(&c.0).unwrap().write_all_at(&image_s0(), 0).unwrap();
    let f = Fake { asked: true, ..Fake::card(&c.0) };
    internal_on(&c, &f).unwrap();
    assert!(!f.ops().iter().any(|o| o.starts_with("mkfs")) && f.ops()[0] == "write 07", "{:?}", f.ops());
}

#[test]
fn mac_reformat_survives_a_reflash() {
    // p4 reformatted as FAT32 on the Mac, then the card reflashed: the entry comes back, no mkfs.
    let c = card("macfat", CARD, &image_s0());
    let t = Tmp::new("macfat-p4");
    File::create(&t.0).unwrap().set_len(256 << 20).unwrap();
    run(&["mkfs.vfat", "-F", "32", "-i", "0BADF00D", t.0.to_str().unwrap()]);
    let mut head = vec![0; 1 << 20];
    File::open(&t.0).unwrap().read_exact(&mut head).unwrap();
    File::options().write(true).open(&c.0).unwrap().write_all_at(&head, P4_START as u64 * 512).unwrap();
    let f = Fake::card(&c.0);
    internal_on(&c, &f).unwrap();
    assert_eq!(f.ops()[0], "write 0c");
    assert!(!f.ops().iter().any(|o| o.starts_with("mkfs")));
    assert!(f.ops().iter().any(|o| o.starts_with("mount /dev/mmcblk0p4 /run/media/internal vfat ")));
}

#[test]
fn foreign_table_logs_and_returns() {
    let mut s0 = image_s0();
    s0[440..444].copy_from_slice(&0x1234_5678u32.to_le_bytes());
    for s0 in [s0, [0; 512]] {
        let c = card("foreign", CARD, &s0);
        let before = hash(&c.0, 0, CARD * 512);
        let f = Fake::card(&c.0);
        internal_on(&c, &f).unwrap();
        assert_eq!(f.ops(), Vec::<String>::new());
        assert!(f.logs().contains("not OneAuto's partition table"), "{}", f.logs());
        assert_eq!(hash(&c.0, 0, CARD * 512), before);
    }
}

#[test]
fn card_too_small_for_the_layout() {
    // Below 4365 MiB (an 8 GB card is the smallest that holds the layout): nothing read past sector 0, nothing
    // written, one log line, and a note the Media screen shows.
    for sectors in [256 * MIB, 7_744_512, MIN_CARD - 1] {
        let c = card("small", sectors, &image_s0());
        let before = hash(&c.0, 0, sectors * 512);
        let f = Fake::card(&c.0);
        internal_on(&c, &f).unwrap();
        let note = format!("note mmcblk0p4 This card is too small for OneAuto: it has {} MiB and needs 4365 MiB (8 GB or larger). No internal storage.", sectors / MIB);
        assert_eq!(f.ops(), [note], "{sectors}");
        let want = format!("mmcblk0: too small for OneAuto's layout ({} MiB; it needs 4365 MiB): no media partition, nothing written", sectors / MIB);
        assert_eq!(f.logs(), want);
        assert_eq!(hash(&c.0, 0, sectors * 512), before);
    }
}

#[test]
fn old_exfat_inside_root_a_is_never_read() {
    // R116: a card that had media at 256 MiB (0.8 to 0.9.0-pre1), flashed with this image. That exFAT now lies inside
    // root A: the helper reads only sector 0 and the first MiB (then 64 KiB) at 4300 MiB, makes a new p4 there,
    // and leaves the old one's bytes alone.
    struct Reads<'a>(&'a BlockDisk, RefCell<Vec<(u64, usize)>>);
    impl Disk for Reads<'_> {
        fn read_at(&self, off: u64, buf: &mut [u8]) -> io::Result<()> {
            self.1.borrow_mut().push((off, buf.len()));
            self.0.read_at(off, buf)
        }
        fn write_sector0(&self, s: &[u8; 512]) -> io::Result<()> {
            self.0.write_sector0(s)
        }
        fn sectors(&self) -> io::Result<u64> {
            self.0.sectors()
        }
    }
    let c = card("old-exfat", CARD, &image_s0());
    let t = Tmp::new("old-exfat-p4");
    File::create(&t.0).unwrap().set_len(256 << 20).unwrap();
    run(&["mkfs.exfat", "-L", "ONEAUTO", t.0.to_str().unwrap()]);
    let mut old = vec![0; 4 << 20];
    File::open(&t.0).unwrap().read_exact(&mut old).unwrap();
    File::options().write(true).open(&c.0).unwrap().write_all_at(&old, 256 << 20).unwrap();
    let old_hash = hash(&c.0, 256 << 20, (256 << 20) + old.len() as u64);
    let f = Fake::card(&c.0);
    let d = Reads(&BlockDisk::open(&c.0).unwrap(), RefCell::new(Vec::new()));
    internal(&d, &f, "mmcblk0").unwrap();
    let p4 = P4_START as u64 * 512;
    for &(off, len) in d.1.borrow().iter() {
        assert!(off == 0 && len == 512 || off == p4 && len <= AREA, "read {len} at {off}");
    }
    assert_eq!(f.ops()[0], blkpg4());
    assert!(f.ops().contains(&"mkfs /dev/mmcblk0p4".to_string()), "{:?}", f.ops());
    assert!(f.logs().contains("created p4 on mmcblk0: type da, 524288 sectors"), "{}", f.logs());
    assert_eq!(Mbr::parse(&sector0(&c.0)).unwrap().entry(4), Entry { boot: 0, kind: 0x07, start: P4_START, sectors: 524_288 });
    assert_eq!(hash(&c.0, 256 << 20, (256 << 20) + old.len() as u64), old_hash, "the old exFAT's bytes");
}

#[test]
fn failed_write_puts_the_table_back() {
    // The first sector-0 write tears (half the new sector lands) and fails: the helper writes the
    // table the card booted with back, and stops.
    struct Torn<'a>(&'a BlockDisk, RefCell<u32>);
    impl Disk for Torn<'_> {
        fn read_at(&self, off: u64, buf: &mut [u8]) -> io::Result<()> {
            self.0.read_at(off, buf)
        }
        fn write_sector0(&self, s: &[u8; 512]) -> io::Result<()> {
            *self.1.borrow_mut() += 1;
            if *self.1.borrow() == 1 {
                let mut torn = *s;
                torn[256..].fill(0xFF);
                self.0.0.write_all_at(&torn, 0)?;
                return Err(io::Error::other("sector 0 read back differs"));
            }
            self.0.write_sector0(s)
        }
        fn sectors(&self) -> io::Result<u64> {
            self.0.sectors()
        }
    }
    let c = card("torn", CARD, &image_s0());
    let f = Fake::card(&c.0);
    let d = BlockDisk::open(&c.0).unwrap();
    assert!(internal(&Torn(&d, RefCell::new(0)), &f, "mmcblk0").is_err());
    assert_eq!(sector0(&c.0), image_s0());
    assert_eq!(f.ops(), Vec::<String>::new());
}

#[test]
fn unreadable_area_is_never_formatted() {
    // A read error at P4_START is not a blank area: the maintainer's exFAT may be there. Nothing is written.
    struct Blind<'a>(&'a BlockDisk, &'a Fake);
    impl Disk for Blind<'_> {
        fn read_at(&self, off: u64, buf: &mut [u8]) -> io::Result<()> {
            if off >= P4_START as u64 * 512 {
                return Err(io::Error::from_raw_os_error(5));
            }
            self.0.read_at(off, buf)
        }
        fn write_sector0(&self, s: &[u8; 512]) -> io::Result<()> {
            self.1.call("write".into());
            self.0.write_sector0(s)
        }
        fn sectors(&self) -> io::Result<u64> {
            self.0.sectors()
        }
    }
    let c = card("blind", CARD, &image_s0());
    let f = Fake::card(&c.0);
    let d = BlockDisk::open(&c.0).unwrap();
    assert!(internal(&Blind(&d, &f), &f, "mmcblk0").is_err());
    assert_eq!(f.ops(), Vec::<String>::new());
    assert_eq!(sector0(&c.0), image_s0());
}

#[test]
fn card_from_data_mount() {
    let m = "/dev/root / squashfs ro 0 0\n/dev/mmcblk1p5 /var/lib/oneauto ext4 rw,noatime 0 0\n";
    assert_eq!(card_of(m).as_deref(), Some("mmcblk1"));
    assert_eq!(card_of("/dev/sda5 /var/lib/oneauto ext4 rw 0 0").as_deref(), Some("sda"), "a USB SSD boot");
    for bad in [
        "",
        "/dev/sda4 /var/lib/oneauto ext4 rw 0 0",
        "/dev/mmcblk0p3 /var/lib/oneauto ext4 rw 0 0",
        "/dev/mmcblk0p6 /var/lib/oneauto ext4 rw 0 0",
        "/dev/mmcblk0p5 /mnt ext4 rw 0 0",
        "/dev/mmcblk10p5 /var/lib/oneauto ext4 rw 0 0",
    ] {
        assert_eq!(card_of(bad), None, "{bad}");
    }
}

// ---- hotplug ----

fn env(kv: &[(&str, &str)]) -> HashMap<String, String> {
    kv.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

fn add(dev: &str, devtype: &str) -> HashMap<String, String> {
    env(&[("ACTION", "add"), ("MDEV", dev), ("DEVTYPE", devtype), ("SUBSYSTEM", "block")])
}

/// A filesystem image made by `mkfs` (its arguments, then the file).
fn volume(name: &str, mb: u64, mkfs: &[&str]) -> Tmp {
    let t = Tmp::new(name);
    File::create(&t.0).unwrap().set_len(mb << 20).unwrap();
    let mut a = mkfs.to_vec();
    a.push(t.0.to_str().unwrap());
    run(&a);
    t
}

fn with_nodes(nodes: &[(&str, &Tmp)]) -> Fake {
    Fake { nodes: nodes.iter().map(|(d, t)| (d.to_string(), t.0.clone())).collect(), ..Fake::default() }
}

#[test]
fn hotplug_mounts_partition_with_id() {
    let v = volume("vfat", 64, &["mkfs.vfat", "-F", "32", "-i", "1234ABCD"]);
    let f = with_nodes(&[("sdb1", &v)]);
    hotplug(&add("sdb1", "partition"), &f).unwrap();
    let p = v.0.display();
    assert_eq!(
        f.ops(),
        ["wait sdb1", &format!("mount {p} /run/media/usb-1234-abcd vfat uid=1012,gid=1001,fmask=0137,dmask=0027,utf8,shortname=mixed"), "note sdb1 -"]
    );
    // exFAT, and ext4 with noload, each at its own id.
    let x = volume("exfat", 64, &["mkfs.exfat"]);
    let id = sniff(&fs::read(&x.0).unwrap()[..65536]).1.unwrap();
    let f = with_nodes(&[("sdb2", &x)]);
    hotplug(&add("sdb2", "partition"), &f).unwrap();
    assert_eq!(f.ops()[1], format!("mount {} /run/media/usb-{id} exfat {EXFAT_DATA}", x.0.display()));
    let e = volume("ext4", 64, &["mke2fs", "-q", "-t", "ext4", "-U", "9ecb0001-0203-0405-0607-08090a0b0c0d", "-F"]);
    let f = with_nodes(&[("sdb3", &e)]);
    hotplug(&add("sdb3", "partition"), &f).unwrap();
    assert_eq!(f.ops()[1], format!("mount {} /run/media/usb-9ecb0001-0203-0405-0607-08090a0b0c0d ext4 noload", e.0.display()));
}

#[test]
fn hotplug_same_id_twice_and_twice_added() {
    let a = volume("same-a", 64, &["mkfs.vfat", "-i", "00000000"]);
    let b = volume("same-b", 64, &["mkfs.vfat", "-i", "00000000"]);
    let f = with_nodes(&[("sdb1", &a), ("sdc1", &b)]);
    hotplug(&add("sdb1", "partition"), &f).unwrap();
    hotplug(&add("sdc1", "partition"), &f).unwrap();
    hotplug(&add("sdc1", "partition"), &f).unwrap(); // a repeat: already mounted
    let mounts: Vec<_> = f.ops().into_iter().filter(|o| o.starts_with("mount")).collect();
    assert_eq!(mounts.len(), 2);
    assert!(mounts[0].contains(" /run/media/usb-0000-0000 "));
    assert!(mounts[1].contains(" /run/media/usb-sdc1 "), "the same serial falls back to the device name");
}

#[test]
fn hotplug_superfloppy_mounts_disk() {
    let v = volume("floppy", 64, &["mkfs.vfat", "-i", "CAFE0001"]);
    let f = with_nodes(&[("sdc", &v)]);
    f.sysfs.borrow_mut().insert("sdc/removable".into(), "0".into());
    hotplug(&add("sdc", "disk"), &f).unwrap();
    assert_eq!(f.ops()[..2], ["wait sdc".to_string(), format!("mount {} /run/media/usb-cafe-0001 vfat uid=1012,gid=1001,fmask=0137,dmask=0027,utf8,shortname=mixed", v.0.display())]);
    // A disk with a partition table: nothing to mount on the disk itself, and no note.
    let t = card("table", 64 * MIB, &image_s0());
    let f = with_nodes(&[("sdd", &t)]);
    hotplug(&add("sdd", "disk"), &f).unwrap();
    assert_eq!(f.ops(), ["wait sdd", "note sdd -"]);
}

#[test]
fn hotplug_skips_efi_system_partition() {
    let v = volume("efi", 64, &["mkfs.vfat", "-F", "32"]);
    let f = with_nodes(&[("sdb1", &v)]);
    let mut e = add("sdb1", "partition");
    e.insert("PARTNAME".into(), "EFI System Partition".into());
    hotplug(&e, &f).unwrap();
    assert_eq!(f.ops(), Vec::<String>::new());
    assert!(f.logs().contains("EFI System Partition"));
    e.insert("PARTNAME".into(), "Untitled".into());
    hotplug(&e, &f).unwrap();
    assert!(f.ops().iter().any(|o| o.starts_with("mount")));
}

/// S-H1: the filesystems mounted from USB are one root-owned setting's (/etc/oneauto/usb-filesystems); one it leaves
/// out is not mounted, and the Media screen says so. The internal card's media partition doesn't read it.
#[test]
fn usb_filesystems_follow_the_setting() {
    let t = Tmp::new("ntfs-off");
    let mut b = vec![0u8; 1 << 20];
    b[..3].copy_from_slice(&[0xEB, 0x52, 0x90]);
    b[3..11].copy_from_slice(b"NTFS    ");
    b[72..80].copy_from_slice(&0x0123_4567_89AB_CDEFu64.to_le_bytes());
    b[510..512].copy_from_slice(&[0x55, 0xAA]);
    fs::write(&t.0, &b).unwrap();
    let f = Fake { usb_fs: Some("# FAT and exFAT only\nexfat vfat\n".into()), ..with_nodes(&[("sdb1", &t)]) };
    hotplug(&add("sdb1", "partition"), &f).unwrap();
    assert_eq!(f.ops(), ["wait sdb1", "note sdb1 NTFS drives aren't read here (this image reads exFAT and FAT). Format it as exFAT."]);
    // An empty or unreadable setting reads FAT and exFAT only, never more.
    let f = Fake { usb_fs: Some(String::new()), ..with_nodes(&[("sdb1", &t)]) };
    hotplug(&add("sdb1", "partition"), &f).unwrap();
    assert!(!f.ops().iter().any(|o| o.starts_with("mount")), "{:?}", f.ops());
    // The image's default, as today: NTFS mounts.
    let f = with_nodes(&[("sdb1", &t)]);
    hotplug(&add("sdb1", "partition"), &f).unwrap();
    assert!(f.ops()[1].starts_with("mount ") && f.ops()[1].contains(" ntfs3 "), "{:?}", f.ops());
}

#[test]
fn hotplug_ntfs_mounts_read_only() {
    // R164: an NTFS boot sector (OEM id "NTFS    ", serial at 72) mounts through ntfs3 with exFAT's options, at its
    // serial; the flags (read-only, nodev, nosuid, noexec) are sys.rs's one constant.
    let t = Tmp::new("ntfs");
    let mut b = vec![0u8; 1 << 20];
    b[..3].copy_from_slice(&[0xEB, 0x52, 0x90]);
    b[3..11].copy_from_slice(b"NTFS    ");
    b[72..80].copy_from_slice(&0x0123_4567_89AB_CDEFu64.to_le_bytes());
    b[510..512].copy_from_slice(&[0x55, 0xAA]);
    fs::write(&t.0, &b).unwrap();
    let f = with_nodes(&[("sdb1", &t)]);
    hotplug(&add("sdb1", "partition"), &f).unwrap();
    let mount = format!("mount {} /run/media/usb-0123456789abcdef ntfs3 {EXFAT_DATA}", t.0.display());
    assert_eq!(f.ops(), ["wait sdb1", &mount, "note sdb1 -"]);
}

#[test]
fn hotplug_remove_detaches_and_removes_dir() {
    let f = Fake::default();
    for (d, a) in [
        ("/dev/sdb1", "/run/media/usb-aaaa-bbbb"),
        ("/dev/sdb2", "/run/media/usb-sdb2"),
        ("/dev/sdbb1", "/run/media/usb-cccc-dddd"),
        ("/dev/sdb3", "/mnt/other"),
        ("/dev/sdb", "/run/media/usb-sdb"),
        ("/dev/mmcblk0p4", "/run/media/internal"),
    ] {
        f.mounted.borrow_mut().push((d.into(), a.into()));
    }
    let rm = |dev: &str, t: &str| env(&[("ACTION", "remove"), ("MDEV", dev), ("DEVTYPE", t)]);
    hotplug(&rm("sdb1", "partition"), &f).unwrap();
    assert_eq!(f.ops(), ["umount /run/media/usb-aaaa-bbbb", "note sdb1 -"]);
    f.calls.borrow_mut().clear();
    hotplug(&rm("sdb", "disk"), &f).unwrap();
    assert_eq!(f.ops(), ["umount /run/media/usb-sdb2", "umount /run/media/usb-sdb", "note sdb -"]);
    let left: Vec<_> = f.mounted.borrow().iter().map(|(_, a)| a.clone()).collect();
    assert_eq!(left, ["/run/media/usb-cccc-dddd", "/mnt/other", "/run/media/internal"]);
}

#[test]
fn hotplug_change_without_medium_detaches() {
    // A card reader's card taken out: the disk can't be opened, and its mounts go.
    let f = Fake { nodes: [("sde".to_string(), PathBuf::from("/nonexistent/sde"))].into(), ..Fake::default() };
    f.mounted.borrow_mut().push(("/dev/sde1".into(), "/run/media/usb-1111-2222".into()));
    hotplug(&env(&[("ACTION", "change"), ("MDEV", "sde"), ("DEVTYPE", "disk")]), &f).unwrap();
    assert_eq!(f.ops(), ["wait sde", "umount /run/media/usb-1111-2222", "note sde -"]);
    // A partition's change is nothing to do.
    let f = Fake::default();
    hotplug(&env(&[("ACTION", "change"), ("MDEV", "sde1"), ("DEVTYPE", "partition")]), &f).unwrap();
    assert_eq!(f.ops(), Vec::<String>::new());
}

#[test]
fn hotplug_bad_mdev_rejected() {
    let v = volume("bad", 64, &["mkfs.vfat"]);
    for (dev, t) in [
        ("../sda", "disk"),
        ("sda;x", "disk"),
        ("mmcblk0p1", "partition"),
        ("mmcblk0p4", "partition"),
        ("", "disk"),
        ("sda1/../../x", "partition"),
        ("sda1", "disk"),
        ("sda", "partition"),
        ("sda", "whatever"),
    ] {
        let f = with_nodes(&[(dev, &v)]);
        for action in ["add", "remove", "change"] {
            assert!(hotplug(&env(&[("ACTION", action), ("MDEV", dev), ("DEVTYPE", t)]), &f).is_err(), "{action} {dev:?} {t:?}");
        }
        assert_eq!(f.ops(), Vec::<String>::new(), "{dev:?}");
    }
    // An unknown action on a good device: nothing.
    let f = with_nodes(&[("sda", &v)]);
    hotplug(&env(&[("ACTION", "bind"), ("MDEV", "sda"), ("DEVTYPE", "disk")]), &f).unwrap();
    assert_eq!(f.ops(), Vec::<String>::new());
}

#[test]
fn hotplug_rescan_without_devtype_mounts() {
    // mdev's rescan after a uevent overrun sets ACTION=add and no DEVTYPE: the name says disk or partition.
    let v = volume("rescan", 64, &["mkfs.vfat", "-i", "ABCD0123"]);
    let f = with_nodes(&[("sdf1", &v)]);
    hotplug(&env(&[("ACTION", "add"), ("MDEV", "sdf1")]), &f).unwrap();
    assert!(f.ops()[1].contains(" /run/media/usb-abcd-0123 vfat "), "{:?}", f.ops());
}

#[test]
fn removable_disk_gets_poll_2000() {
    let reader = card("reader", 64 * MIB, &image_s0());
    let f = with_nodes(&[("sdd", &reader)]);
    f.sysfs.borrow_mut().insert("sdd/removable".into(), "1".into());
    hotplug(&add("sdd", "disk"), &f).unwrap();
    assert_eq!(f.ops()[0], "sysfs sdd/events_poll_msecs=2000");
    // Not removable, or a partition: no polling.
    for (dev, devtype, removable) in [("sdd", "disk", "0"), ("sdd1", "partition", "1")] {
        let f = with_nodes(&[(dev, &reader)]);
        f.sysfs.borrow_mut().insert(format!("{dev}/removable"), removable.into());
        hotplug(&add(dev, devtype), &f).unwrap();
        assert!(!f.ops().iter().any(|o| o.starts_with("sysfs")), "{dev} {removable}");
    }
}

#[test]
fn hotplug_random_env_never_panics() {
    let mut r = common::rnd(77);
    let f = Fake::default();
    let words = ["add", "remove", "change", "sda", "sda1", "sdzz99", "disk", "partition", "", "../", "EFI System Partition", "\u{0}"];
    for _ in 0..5000 {
        let mut e = HashMap::new();
        for k in ["ACTION", "MDEV", "DEVTYPE", "PARTNAME"] {
            if !r().is_multiple_of(4) {
                e.insert(k.to_string(), words[(r() % words.len() as u64) as usize].to_string());
            }
        }
        let _ = hotplug(&e, &f);
    }
}

// ---- the dashcam's drive ----

/// The volume id of the filesystem image `t`, as the helper reads it.
fn id_of(t: &Tmp) -> String {
    let mut head = vec![0; 64 * 1024];
    File::open(&t.0).unwrap().read_exact(&mut head).unwrap();
    sniff(&head).1.unwrap()
}

/// A Fake with these nodes, and `paired` the drive the owner paired (its volume id in root's state).
fn cam_fake(nodes: &[(&str, &Tmp)], paired: Option<&Tmp>) -> Fake {
    let f = with_nodes(nodes);
    if let Some(p) = paired {
        *f.paired.borrow_mut() = id_of(p);
    }
    f
}

/// A drive labelled OneAutoCam (FAT or ext4) is mounted read-write at its own place only when it is the one the owner
/// paired (M5 of the cameras review): a stranger's stick with that label is read-only like any other, and noted for the
/// page. Any other label, exFAT with that label (not read), or a second paired drive is mounted read-only.
#[test]
fn the_paired_dashcam_drive_is_mounted_read_write_and_only_it() {
    let v = volume("camvfat", 64, &["mkfs.vfat", "-F", "32", "-n", "ONEAUTOCAM", "-i", "1234ABCD"]);
    let f = cam_fake(&[("sdb1", &v)], Some(&v));
    hotplug(&add("sdb1", "partition"), &f).unwrap();
    let ops = f.ops();
    assert!(ops.contains(&format!("fsck {}", v.0.display())), "a FAT drive is checked before it is written: {ops:?}");
    assert!(ops.contains(&format!("mount-rw {} /run/media/dashcam vfat uid=1001,gid=1001,fmask=0117,dmask=0007,utf8,shortname=mixed,flush", v.0.display())), "{ops:?}");
    assert!(f.logs().contains("read-write: the dashcam's drive"));
    // ext4, with the journal replayed; the label's case does not matter.
    let e = volume("camext4", 64, &["mke2fs", "-q", "-t", "ext4", "-L", "oneautocam", "-F"]);
    let f = cam_fake(&[("sdb2", &e)], Some(&e));
    hotplug(&add("sdb2", "partition"), &f).unwrap();
    assert_eq!(f.ops()[1], format!("mount-rw {} /run/media/dashcam ext4 commit=1,errors=remount-ro", e.0.display()));
    assert!(!f.ops().iter().any(|o| o.starts_with("fsck")), "ext4's journal is replayed by the mount, no fsck.fat");
    // Another label, or an exFAT drive: read-only.
    let o = volume("camother", 64, &["mkfs.vfat", "-F", "32", "-n", "ONEAUTOCAM2", "-i", "1234ABCD"]);
    let f = cam_fake(&[("sdb3", &o)], Some(&o));
    hotplug(&add("sdb3", "partition"), &f).unwrap();
    assert!(f.ops()[1].starts_with("mount ") && !f.ops()[1].contains("dashcam"), "{:?}", f.ops());
    let x = volume("camexfat", 64, &["mkfs.exfat", "-L", "OneAutoCam"]);
    let f = cam_fake(&[("sdb4", &x)], Some(&x));
    hotplug(&add("sdb4", "partition"), &f).unwrap();
    assert!(f.ops()[1].starts_with("mount "), "exFAT is not offered for recording: {:?}", f.ops());
    // A second one while the first is there (both with the paired id, say a cloned stick): only the first.
    let w = volume("camvfat2", 64, &["mkfs.vfat", "-F", "32", "-n", "ONEAUTOCAM", "-i", "1234ABCD"]);
    let f = cam_fake(&[("sdb1", &v), ("sdc1", &w)], Some(&v));
    hotplug(&add("sdb1", "partition"), &f).unwrap();
    hotplug(&add("sdc1", "partition"), &f).unwrap();
    let ops = f.ops();
    assert!(ops.iter().filter(|o| o.starts_with("mount-rw")).count() == 1 && ops.iter().any(|o| o.starts_with("mount ") && o.contains("/run/media/usb-")), "{ops:?}");
    // The setting that leaves ext4 out leaves the dashcam's ext4 drive out too.
    let f = Fake { usb_fs: Some("exfat vfat".into()), ..cam_fake(&[("sdb2", &e)], Some(&e)) };
    hotplug(&add("sdb2", "partition"), &f).unwrap();
    assert!(!f.ops().iter().any(|o| o.starts_with("mount")), "{:?}", f.ops());
}

/// M5: a labelled drive that is not paired (nothing paired, or another drive's id) is only read, noted with its size for
/// the page, and the note goes when it is unplugged.
#[test]
fn a_labelled_stick_nobody_paired_is_read_only_and_offered() {
    let v = volume("camstranger", 64, &["mkfs.vfat", "-F", "32", "-n", "ONEAUTOCAM", "-i", "1234ABCD"]);
    for paired in ["", "5678-abcd"] {
        let f = with_nodes(&[("sdb1", &v)]);
        *f.paired.borrow_mut() = paired.into();
        f.sysfs.borrow_mut().insert("sdb1/size".into(), "131072".into());
        hotplug(&add("sdb1", "partition"), &f).unwrap();
        let ops = f.ops();
        assert!(!ops.iter().any(|o| o.starts_with("mount-rw") || o.starts_with("fsck")), "{paired:?}: {ops:?}");
        assert!(ops.iter().any(|o| o.starts_with("mount ") && o.contains("/run/media/usb-1234-abcd")), "mounted read-only like any stick: {ops:?}");
        assert_eq!(f.candidate.borrow().as_str(), "sdb1 FAT 1234-abcd 67108864", "{paired:?}");
        // Unplugged: the offer goes.
        f.mounted.borrow_mut().iter_mut().for_each(|m| m.0 = "/dev/sdb1".into());
        hotplug(&env(&[("ACTION", "remove"), ("MDEV", "sdb1"), ("DEVTYPE", "partition")]), &f).unwrap();
        assert_eq!(f.candidate.borrow().as_str(), "");
    }
}

/// "Use this drive": root's `pair` takes the drive it noted itself (the page cannot name one), checks it is still that
/// volume, records its id, and mounts it read-write; the drive paired before goes back to read-only. "Forget drive" removes
/// the pairing and the drive is read-only again, offered again.
#[test]
fn pairing_and_forgetting_the_dashcam_drive() {
    let v = volume("campair", 64, &["mkfs.vfat", "-F", "32", "-n", "ONEAUTOCAM", "-i", "1234ABCD"]);
    let f = with_nodes(&[("sdb1", &v)]);
    f.sysfs.borrow_mut().insert("sdb1/size".into(), "131072".into());
    assert!(pair(&f).unwrap_err().contains("no drive labelled"), "nothing to pair before a drive is plugged in");
    hotplug(&add("sdb1", "partition"), &f).unwrap();
    f.mounted.borrow_mut().iter_mut().for_each(|m| m.0 = "/dev/sdb1".into());
    pair(&f).unwrap();
    assert_eq!(f.paired.borrow().as_str(), "1234-abcd");
    let ops = f.ops();
    assert!(ops.iter().any(|o| o.starts_with("mount-rw") && o.contains("/run/media/dashcam")), "{ops:?}");
    assert!(ops.contains(&"umount /run/media/usb-1234-abcd".to_string()), "out of its read-only mount first: {ops:?}");
    assert_eq!(f.candidate.borrow().as_str(), "", "no longer waiting");
    // Forget: the pairing is gone, the drive is unmounted from the dashcam's place and read again as any stick.
    f.mounted.borrow_mut().iter_mut().for_each(|m| m.0 = "/dev/sdb1".into());
    forget(&f).unwrap();
    assert_eq!(f.paired.borrow().as_str(), "");
    assert!(f.ops().iter().any(|o| o == "umount /run/media/dashcam"));
    assert_eq!(f.candidate.borrow().as_str(), "sdb1 FAT 1234-abcd 67108864", "offered again");
    // A note for a stick that was swapped for another since is refused, and dropped.
    let other = volume("camswap", 64, &["mkfs.vfat", "-F", "32", "-n", "ONEAUTOCAM", "-i", "9999EEEE"]);
    let g = with_nodes(&[("sdb1", &other)]);
    *g.candidate.borrow_mut() = "sdb1 FAT 1234-abcd 67108864".into();
    assert!(pair(&g).unwrap_err().contains("not the drive that was noted"));
    assert_eq!((g.paired.borrow().as_str(), g.candidate.borrow().as_str()), ("", ""));
    // Notes that are not a drive are refused: root takes nothing from a file it did not write, and names no path.
    for bad in ["sdb1 FAT ../../x 1", "mmcblk0p4 FAT 1234-abcd 1", "sdb1 FAT 1234-abcd", "../sdb1 FAT 1234-abcd 1"] {
        let h = with_nodes(&[("sdb1", &v)]);
        *h.candidate.borrow_mut() = bad.into();
        assert!(pair(&h).is_err(), "{bad:?}");
        assert!(h.paired.borrow().is_empty());
    }
}

/// M16: a FAT drive fsck.fat cannot make clean is not written to.
#[test]
fn a_damaged_fat_drive_is_not_mounted_read_write() {
    let v = volume("camfsck", 64, &["mkfs.vfat", "-F", "32", "-n", "ONEAUTOCAM", "-i", "1234ABCD"]);
    let f = Fake { fsck_bad: true, ..cam_fake(&[("sdb1", &v)], Some(&v)) };
    hotplug(&add("sdb1", "partition"), &f).unwrap();
    let ops = f.ops();
    assert!(!ops.iter().any(|o| o.starts_with("mount-rw")), "{ops:?}");
    assert!(ops.iter().any(|o| o.starts_with("mount ")), "still readable: {ops:?}");
    assert!(f.logs().contains("fsck.fat found damage"));
}

#[test]
fn unplugging_the_dashcam_drive_unmounts_it() {
    let f = Fake::default();
    for (d, a) in [("/dev/sdb1", "/run/media/dashcam"), ("/dev/sdc1", "/run/media/usb-aaaa-bbbb")] {
        f.mounted.borrow_mut().push((d.into(), a.into()));
    }
    hotplug(&env(&[("ACTION", "remove"), ("MDEV", "sdb1"), ("DEVTYPE", "partition")]), &f).unwrap();
    assert_eq!(f.ops(), ["umount /run/media/dashcam", "note sdb1 -"]);
    assert_eq!(f.mounted.borrow().len(), 1);
}

/// docs/design/storage.md: a unit booted from a USB SSD (root on sda6): sda and its partitions are the boot disk, never a
/// drive under /run/media/usb-*; any other sd disk still is.
#[test]
fn hotplug_leaves_the_boot_ssd_alone() {
    let v = volume("ssd-p1", 64, &["mkfs.vfat", "-i", "1234ABCD"]);
    let f = Fake { boot: Some("sda".into()), nodes: [("sda1".to_string(), v.0.clone())].into(), ..Fake::default() };
    for (dev, t) in [("sda", "disk"), ("sda1", "partition"), ("sda4", "partition")] {
        hotplug(&add(dev, t), &f).unwrap();
    }
    assert!(f.ops().is_empty(), "{:?}", f.ops());
    assert!(f.logs().contains("sda1: the boot disk, not a USB drive"));
    let g = Fake { boot: Some("sda".into()), nodes: [("sdb1".to_string(), v.0.clone())].into(), ..Fake::default() };
    hotplug(&add("sdb1", "partition"), &g).unwrap();
    assert!(g.ops().iter().any(|o| o.starts_with("mount ")), "a second USB drive still mounts: {:?}", g.ops());
}
