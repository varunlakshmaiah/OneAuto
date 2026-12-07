// SPDX-License-Identifier: GPL-3.0-or-later
//! Power cuts at every write of a simulated update. The card is the proposed layout (design §3): p1 with a/ and b/,
//! a one-sector config.txt and tryboot.txt, and two root partitions. The firmware below is a model of start4.elf,
//! written apart from the code under test, and it boots only a slot whose files are whole and from one build.
//!
//! Fault model (design §7): the power goes off before any write, and a write in progress lands whole or not at all
//! (sector atomicity, what ext4 and every SD filesystem assume). `a_torn_write_matters_only_at_the_commit` drops
//! that assumption and shows which single write is then exposed. The model's writes are the updater's own; vfat's
//! FAT-table and directory-entry writes sit below them, and design §8 counts those separately.

use std::collections::BTreeMap;
use std::io;

mod common;

use oneauto_update::format::{Kind, pack, public_key, read_header};
use oneauto_update::health::{HealthSample, Rule, Verdict};
use oneauto_update::install::{Card, Sector, commit, install};
use oneauto_update::slots::{Facts, SECTOR, Slot, SlotState, boot_sector, cmdline, slot_config};
use oneauto_update::{Error, slots};

const SEED: [u8; 32] = [7; 32];
const BOARD: &str = include_str!("../../../buildroot/board/oneauto/config.txt");
const ARGS: &str = "rootfstype=squashfs ro rootwait quiet loglevel=0\n";

/// One build's files, as the packer gets them.
#[derive(Clone)]
struct Build {
    version: String,
    boot: Vec<(String, Vec<u8>)>,
    root: Vec<u8>,
}

impl Build {
    fn new(version: &str) -> Build {
        let tag = |what: &str, n: usize| -> Vec<u8> { format!("{what} {version} ").bytes().cycle().take(n).collect() };
        let f = |n: &str, d: Vec<u8>| (n.to_string(), d);
        // Every overlay config.txt names, commented out or not, is in the slot (post-image.sh): the hardware options'.
        let options: Vec<(String, Vec<u8>)> = BOARD
            .lines()
            .filter_map(|l| l.strip_prefix("#dtoverlay="))
            .map(|o| o.split(',').next().unwrap_or(""))
            .map(|o| (format!("overlays/{o}.dtbo"), tag(o, 300)))
            .collect();
        let mut b = Build {
            version: version.into(),
            boot: vec![
                f("config.txt", BOARD.as_bytes().to_vec()),
                f("cmdline.txt", ARGS.as_bytes().to_vec()),
                f("Image", tag("kernel", 150_000)),
                f("bcm2711-rpi-4-b.dtb", tag("dtb", 3_000)),
                f("overlays/README", Vec::new()),
                f("overlays/vc4-kms-v3d-pi4.dtbo", tag("vc4", 800)),
                f("overlays/oneauto-mmcnr.dtbo", tag("mmcnr", 300)),
                f("overlays/i2c-rtc.dtbo", tag("rtc", 300)),
                // drive: the board's 1-Wire bus for the temperature probe.
                f("overlays/w1-gpio.dtbo", tag("w1", 300)),
            ],
            root: tag("squashfs", 300_000),
        };
        let have: Vec<String> = b.boot.iter().map(|e| e.0.clone()).collect();
        b.boot.extend(options.into_iter().filter(|o| !have.contains(&o.0)));
        b
    }

    fn file(&self, name: &str) -> Option<&[u8]> {
        self.boot.iter().find(|(n, _)| n == name).map(|(_, d)| d.as_slice())
    }

    fn update(&self) -> Vec<u8> {
        let refs: Vec<(&str, &[u8])> = self.boot.iter().map(|(n, d)| (n.as_str(), d.as_slice())).collect();
        pack(&common::release(&self.version, Kind::Car, "0.1.0"), common::FIRMWARE, &refs, &self.root, &SEED).unwrap()
    }
}

#[derive(Clone)]
struct Disk {
    config: Vec<u8>,
    tryboot: Vec<u8>,
    dirs: [BTreeMap<String, Vec<u8>>; 2],
    roots: [Vec<u8>; 2],
}

fn idx(s: Slot) -> usize {
    if s == Slot::A { 0 } else { 1 }
}

/// start4.elf as far as the design relies on it: config.txt, or tryboot.txt when the flag is set; the last
/// os_prefix, kernel and device_tree (the firmware pair itself is p1's shared one); every file the boot reads, from the prefix's directory
/// (os_prefix is ignored when the kernel or DTB is missing, and p1's top level has no kernel); then the kernel mounts
/// the root its cmdline names, which must be the same build's (its modules live there). Returns the slot, the build
/// and the cmdline.
fn firmware(d: &Disk, flag: bool, builds: &[Build]) -> Option<(Slot, String, String)> {
    let text = String::from_utf8_lossy(if flag { &d.tryboot } else { &d.config }).into_owned();
    let mut kv = BTreeMap::new();
    let mut overlays = Vec::new();
    for line in text.lines() {
        if let Some((k, v)) = line.split_once('=') {
            if k == "dtoverlay" {
                overlays.push(format!("overlays/{v}.dtbo"));
            } else {
                kv.insert(k.to_string(), v.to_string());
            }
        }
    }
    let prefix = kv.get("os_prefix")?.clone();
    let slot = match prefix.as_str() {
        "a/" => Slot::A,
        "b/" => Slot::B,
        _ => return None,
    };
    let dir = &d.dirs[idx(slot)];
    let mut need = vec![kv.get("kernel")?.clone(), kv.get("device_tree")?.clone(), "overlays/README".into()];
    need.extend(overlays);
    let b = builds.iter().find(|b| need.iter().all(|n| dir.get(n).map(Vec::as_slice) == b.file(n)))?;
    if b.version.contains("broken") {
        return None; // this build's kernel hangs before userspace
    }
    let cmd = String::from_utf8(dir.get("cmdline.txt")?.clone()).ok()?;
    let part = match cmd.split_whitespace().find_map(|t| t.strip_prefix("root=PARTUUID=0ea0be4b-"))? {
        "06" => 0,
        "03" => 1,
        _ => return None,
    };
    (d.roots[part].get(..b.root.len())? == b.root.as_slice()).then(|| (slot, b.version.clone(), cmd))
}

#[derive(Debug, PartialEq)]
enum Outcome {
    Committed,
    RolledBack,
    Hung,
}

struct Sim {
    disk: Disk,
    builds: Vec<Build>,
    /// The tryboot flag: set by reboot "0 tryboot", read and cleared by the bootloader, lost when the power goes.
    flag: bool,
    /// What the last boot ran.
    facts: Option<Facts>,
    version: Option<String>,
    writes: usize,
    cut_at: Option<usize>,
    torn: bool,
    off: bool,
}

fn cut() -> io::Error {
    io::Error::other("power cut")
}

impl Sim {
    /// A card as the proposed genimage.cfg writes it: `b` in slot A, slot B empty.
    fn flash(b: &Build) -> Sim {
        let mut dirs = [BTreeMap::new(), BTreeMap::new()];
        for (n, d) in &b.boot {
            dirs[0].insert(n.clone(), d.clone());
        }
        dirs[0].insert("cmdline.txt".into(), cmdline(Slot::A, ARGS).unwrap().into_bytes());
        let sector = boot_sector(Slot::A, &slot_config(BOARD).unwrap()).unwrap().to_vec();
        let disk = Disk { config: sector.clone(), tryboot: sector, dirs, roots: [b.root.clone(), Vec::new()] };
        let mut s = Sim {
            disk,
            builds: vec![b.clone()],
            flag: false,
            facts: None,
            version: None,
            writes: 0,
            cut_at: None,
            torn: false,
            off: false,
        };
        assert!(s.power_on());
        s
    }

    fn boot(&mut self) -> bool {
        let flag = std::mem::take(&mut self.flag);
        let Some((_, version, cmd)) = firmware(&self.disk, flag, &self.builds) else {
            (self.facts, self.version) = (None, None);
            return false;
        };
        // What the root helper reads: config.txt, /proc/cmdline and /proc/device-tree/chosen/bootloader/tryboot.
        self.facts = Some(Facts::read(&self.disk.config, &cmd, &[0, 0, 0, flag as u8]).unwrap());
        self.version = Some(version);
        true
    }

    fn power_on(&mut self) -> bool {
        (self.off, self.cut_at, self.flag) = (false, None, false);
        self.boot()
    }

    fn reboot(&mut self, tryboot: bool) -> bool {
        self.flag = tryboot;
        self.boot()
    }

    fn write_op(&mut self, apply: impl FnOnce(&mut Disk, bool)) -> io::Result<()> {
        if self.off {
            return Err(cut());
        }
        let n = self.writes;
        self.writes += 1;
        if Some(n) == self.cut_at {
            self.off = true;
            if self.torn {
                apply(&mut self.disk, true);
            }
            return Err(cut());
        }
        apply(&mut self.disk, false);
        Ok(())
    }

    /// The whole update as OneAuto and the root helper run it: install, the user's "Restart now" into the trial,
    /// the health watch, then the commit or a plain reboot. Stops at the first write the power cut fails.
    fn update(&mut self, b: &Build, healthy: bool) -> Result<Outcome, Error> {
        if !self.builds.iter().any(|x| x.version == b.version) {
            self.builds.push(b.clone());
        }
        let file = b.update();
        let mut r = file.as_slice();
        let header = read_header(&mut r, &[public_key(&SEED)])?;
        let facts = self.facts.expect("booted");
        install(self, &facts, &header, &mut r, &mut |_, _| {})?;
        if !self.reboot(true) {
            return Ok(Outcome::Hung);
        }
        let facts = self.facts.unwrap();
        assert_eq!(facts.trial(), Some(facts.committed.other()), "booted the trial");
        let h = HealthSample { ui_up: Some(std::time::Duration::from_secs(2)), healthy: true, exits: u64::from(!healthy) };
        match Rule::default().decide(std::time::Duration::from_secs(40), &h) {
            Verdict::Confirm => {
                commit(self, &facts)?;
                Ok(Outcome::Committed)
            }
            Verdict::RollBack(_) => {
                assert!(self.reboot(false));
                Ok(Outcome::RolledBack)
            }
            Verdict::Wait => unreachable!(),
        }
    }
}

fn garbage(n: usize, seed: usize) -> Vec<u8> {
    (0..n).map(|i| (i.wrapping_mul(31).wrapping_add(seed * 7) % 251) as u8).collect()
}

impl Card for Sim {
    fn read_sector(&mut self, s: Sector) -> io::Result<[u8; SECTOR]> {
        if self.off {
            return Err(cut());
        }
        let v = if s == Sector::Config { &self.disk.config } else { &self.disk.tryboot };
        let mut out = [b'\n'; SECTOR];
        out[..v.len().min(SECTOR)].copy_from_slice(&v[..v.len().min(SECTOR)]);
        Ok(out)
    }

    fn write_sector(&mut self, s: Sector, data: &[u8; SECTOR]) -> io::Result<()> {
        let n = self.writes;
        self.write_op(|d, torn| {
            let v = if torn { garbage(SECTOR, n) } else { data.to_vec() };
            if s == Sector::Config { d.config = v } else { d.tryboot = v }
        })
    }

    fn clear_slot(&mut self, slot: Slot) -> io::Result<()> {
        self.write_op(|d, torn| {
            let dir = &mut d.dirs[idx(slot)];
            if torn {
                let first = dir.keys().next().cloned();
                first.map(|k| dir.remove(&k));
            } else {
                dir.clear();
            }
        })
    }

    fn write(&mut self, slot: Slot, file: Option<&str>, offset: u64, data: &[u8]) -> io::Result<()> {
        let n = self.writes;
        self.write_op(|d, torn| {
            let v = match file {
                Some(name) => d.dirs[idx(slot)].entry(name.to_string()).or_default(),
                None => &mut d.roots[idx(slot)],
            };
            let bytes = if torn { garbage(data.len(), n) } else { data.to_vec() };
            let end = offset as usize + bytes.len();
            if v.len() < end {
                v.resize(end, 0);
            }
            v[offset as usize..end].copy_from_slice(&bytes);
        })
    }

    fn read(&mut self, slot: Slot, file: Option<&str>, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        if self.off {
            return Err(cut());
        }
        let v = match file {
            Some(name) => self.disk.dirs[idx(slot)].get(name).ok_or(io::ErrorKind::NotFound)?,
            None => &self.disk.roots[idx(slot)],
        };
        let src = v.get(offset as usize..offset as usize + buf.len()).ok_or(io::ErrorKind::UnexpectedEof)?;
        buf.copy_from_slice(src);
        Ok(())
    }
}

/// Writes in one whole update, from the first install write to the commit.
fn writes_in_an_update() -> usize {
    let mut sim = Sim::flash(&Build::new("0.7.0"));
    assert_eq!(sim.update(&Build::new("0.8.0"), true), Ok(Outcome::Committed));
    sim.writes
}

#[test]
fn every_power_cut_during_an_update_boots_a_whole_slot() {
    let (v1, v2) = (Build::new("0.7.0"), Build::new("0.8.0"));
    let n = writes_in_an_update();
    assert!(n > 15, "{n} writes: the test cuts at each of them");
    println!("{n} writes in one update");
    // From a fresh card, and from one whose last trial (of B) rolled back, so tryboot.txt still names B as the
    // update starts rewriting B.
    let rolled_back = || {
        let mut sim = Sim::flash(&v1);
        assert_eq!(sim.update(&Build::new("0.7.5"), false), Ok(Outcome::RolledBack));
        sim
    };
    for (k, start) in (0..n).flat_map(|k| [(k, false), (k, true)]) {
        let mut sim = if start { rolled_back() } else { Sim::flash(&v1) };
        sim.cut_at = Some(sim.writes + k);
        assert!(sim.update(&v2, true).is_err(), "write {k} was cut");
        // With the flag lost, config.txt boots the old system, whole; and tryboot.txt, had the reboot happened,
        // would have booted a whole slot too: both always name a complete slot.
        assert!(sim.power_on(), "write {k}: the card does not boot");
        assert_eq!(sim.version.as_deref(), Some("0.7.0"), "write {k}");
        assert!(firmware(&sim.disk, true, &sim.builds).is_some(), "write {k}: tryboot.txt names a broken slot");
        // And the update simply runs again from wherever it stopped.
        assert_eq!(sim.update(&v2, true), Ok(Outcome::Committed), "write {k}: retry");
        assert!(sim.power_on());
        assert_eq!(sim.version.as_deref(), Some("0.8.0"), "write {k}: after the retry");
    }
    // No cut: the commit landed, and the next power-on (no flag) boots the new system from B.
    let mut sim = Sim::flash(&v1);
    assert_eq!(sim.update(&v2, true), Ok(Outcome::Committed));
    assert!(sim.power_on());
    assert_eq!(sim.version.as_deref(), Some("0.8.0"));
    assert_eq!(sim.facts.unwrap().committed, Slot::B);
}

#[test]
fn a_torn_write_matters_only_at_the_commit() {
    let (v1, v2) = (Build::new("0.7.0"), Build::new("0.8.0"));
    let n = writes_in_an_update();
    let mut unbootable = Vec::new();
    for k in 0..n {
        let mut sim = Sim::flash(&v1);
        (sim.cut_at, sim.torn) = (Some(k), true);
        assert!(sim.update(&v2, true).is_err());
        if !sim.power_on() {
            unbootable.push(k);
        }
    }
    // The commit is the last write: one 512-byte sector, the residual risk the design names (§7).
    assert_eq!(unbootable, vec![n - 1]);
}

#[test]
fn an_unhealthy_trial_rolls_back_and_can_be_retried() {
    let mut sim = Sim::flash(&Build::new("0.7.0"));
    assert_eq!(sim.update(&Build::new("0.8.0"), false), Ok(Outcome::RolledBack));
    assert_eq!(sim.version.as_deref(), Some("0.7.0"));
    let f = sim.facts.unwrap();
    assert_eq!((f.state(Slot::A), f.state(Slot::B), f.writable()), (SlotState::Confirmed, SlotState::Inactive, Some(Slot::B)));
    assert_eq!(sim.update(&Build::new("0.8.0"), true), Ok(Outcome::Committed));
    assert!(sim.power_on());
    assert_eq!(sim.version.as_deref(), Some("0.8.0"));
}

#[test]
fn a_kernel_that_never_boots_falls_back_at_the_next_power_on() {
    let mut sim = Sim::flash(&Build::new("0.7.0"));
    assert_eq!(sim.update(&Build::new("0.8.0-broken"), true), Ok(Outcome::Hung));
    // A hang before userspace: no watchdog yet, so the screen stays dark until the ignition is cycled.
    assert!(sim.power_on());
    assert_eq!(sim.version.as_deref(), Some("0.7.0"));
}

#[test]
fn updates_alternate_slots_and_keep_the_previous_one_whole() {
    let mut sim = Sim::flash(&Build::new("0.7.0"));
    for (v, slot, previous) in [("0.8.0", Slot::B, "0.7.0"), ("0.9.0", Slot::A, "0.8.0"), ("1.0.0", Slot::B, "0.9.0")] {
        assert_eq!(sim.update(&Build::new(v), true), Ok(Outcome::Committed));
        assert!(sim.power_on());
        assert_eq!((sim.version.as_deref(), sim.facts.unwrap().committed), (Some(v), slot));
        // The other slot still holds the previous system, whole: a manual "go back" could boot it.
        let mut d = sim.disk.clone();
        d.config = boot_sector(slot.other(), &slot_config(BOARD).unwrap()).unwrap().to_vec();
        assert_eq!(firmware(&d, false, &sim.builds).map(|x| x.1), Some(previous.to_string()));
    }
}

#[test]
fn a_damaged_update_file_never_arms_the_trial() {
    let mut sim = Sim::flash(&Build::new("0.7.0"));
    let v2 = Build::new("0.8.0");
    sim.builds.push(v2.clone());
    let mut file = v2.update();
    let last = file.len() - 1;
    file[last] ^= 1; // the root image's last byte: past the signature, caught by its hash
    let mut r = file.as_slice();
    let header = read_header(&mut r, &[public_key(&SEED)]).unwrap();
    let facts = sim.facts.unwrap();
    assert_eq!(install(&mut sim, &facts, &header, &mut r, &mut |_, _| {}), Err(Error::Hash("root".into())));
    // tryboot.txt still names A, so even a tryboot restart comes back to 0.7.0.
    assert!(sim.reboot(true));
    assert_eq!(sim.version.as_deref(), Some("0.7.0"));
}

#[test]
fn nothing_is_written_during_a_trial_and_progress_is_reported() {
    let mut sim = Sim::flash(&Build::new("0.7.0"));
    let v2 = Build::new("0.8.0");
    sim.builds.push(v2.clone());
    let file = v2.update();
    let mut r = file.as_slice();
    let header = read_header(&mut r, &[public_key(&SEED)]).unwrap();
    let facts = sim.facts.unwrap();
    let mut last = (0, 0);
    install(&mut sim, &facts, &header, &mut r, &mut |done, total| last = (done, total)).unwrap();
    assert_eq!(last.0, last.1, "progress ends at 100%");
    assert_eq!(last.1, header.manifest.payload_len());
    assert!(sim.reboot(true));
    let trial = sim.facts.unwrap();
    let before = sim.writes;
    let mut r = file.as_slice();
    let header = read_header(&mut r, &[public_key(&SEED)]).unwrap();
    assert_eq!(install(&mut sim, &trial, &header, &mut r, &mut |_, _| {}), Err(Error::Busy));
    assert_eq!(sim.writes, before);
    // And commit does nothing outside a trial.
    assert!(sim.power_on());
    let normal = sim.facts.unwrap();
    assert_eq!(commit(&mut sim, &normal), Err(Error::Busy));
    assert_eq!(sim.writes, before);
    assert_eq!(slots::sector_slot(&sim.disk.config), Some(Slot::A));
}

// ---- new hardware options are a trial, never a write to the committed sector first (bootopts.rs) ----------------------

use oneauto_update::bootopts::{Options, Prepared, arm_options, commit_options, prepare, rollback_options, trial_rule};

fn dsi() -> Options {
    Options { display: "dsi-official-7".into(), audio: String::new(), usb_device: None }
}

/// Whether the sector the firmware would read (`flag`: tryboot.txt) loads the DSI panel's overlay.
fn panel_overlay(d: &Disk, flag: bool) -> bool {
    String::from_utf8_lossy(if flag { &d.tryboot } else { &d.config }).contains("dtoverlay=vc4-kms-dsi-7inch")
}

/// A display change a dark screen can't keep: the committed sector is never touched, the trial boots the overlay, no
/// first picture (or no "Keep") rolls it back, and the next start, and every one after it, is the old sector's.
#[test]
fn a_display_option_that_leaves_the_screen_dark_reverts_by_itself() {
    let before = Sim::flash(&Build::new("0.7.0")).disk.config;
    let secs = std::time::Duration::from_secs;
    for (name, sample, at) in [
        // Dark: the first frame never comes.
        ("no first frame", HealthSample { ui_up: None, healthy: false, exits: 0 }, 91),
        // The frame comes, OneAuto is up, nobody taps Keep (the screen can't be seen).
        ("not kept", HealthSample { ui_up: Some(secs(2)), healthy: false, exits: 0 }, 40),
    ] {
        let mut sim = Sim::flash(&Build::new("0.7.0"));
        let facts = sim.facts.unwrap();
        assert_eq!(prepare(&mut sim, &facts, &dsi()), Ok(Prepared::Ready { confirm: true }), "{name}");
        assert_eq!(sim.disk.config, before, "{name}: the committed sector is untouched");
        // A power cycle (no tryboot restart) boots the committed sector.
        assert!(sim.power_on() && !panel_overlay(&sim.disk, false));
        assert!(sim.reboot(true), "{name}: the trial boots");
        let f = sim.facts.unwrap();
        assert!(f.options_trial() && f.trial().is_none(), "{name}");
        match trial_rule(true).decide(secs(at), &sample) {
            Verdict::RollBack(_) => rollback_options(&mut sim).unwrap(),
            v => panic!("{name}: {v:?}"),
        }
        assert!(sim.reboot(false));
        assert_eq!((&sim.disk.config, &sim.disk.tryboot), (&before, &before), "{name}");
        // A stray tryboot restart afterwards boots nothing new either.
        assert!(sim.reboot(true) && !panel_overlay(&sim.disk, true), "{name}");
    }
}

#[test]
fn a_kept_display_option_is_committed_and_survives_power_cuts_at_every_write() {
    let before = Sim::flash(&Build::new("0.7.0")).disk.config;
    // The trial sector, then (kept and healthy) the commit: two writes, each one cut in turn.
    let cycle = |cut: Option<usize>| -> (Sim, bool) {
        let mut sim = Sim::flash(&Build::new("0.7.0"));
        sim.cut_at = cut;
        let facts = sim.facts.unwrap();
        if prepare(&mut sim, &facts, &dsi()).is_err() {
            return (sim, false);
        }
        assert!(sim.reboot(true));
        let facts = sim.facts.unwrap();
        let h = HealthSample { ui_up: Some(std::time::Duration::from_secs(2)), healthy: true, exits: 0 };
        assert_eq!(trial_rule(true).decide(std::time::Duration::from_secs(12), &h), Verdict::Confirm);
        let done = commit_options(&mut sim, &facts).is_ok();
        (sim, done)
    };
    let (sim, done) = cycle(None);
    assert!(done && panel_overlay(&sim.disk, false), "committed: config.txt has the overlay now");
    for k in 0..2 {
        let (mut sim, done) = cycle(Some(k));
        assert!(!done, "write {k} was cut");
        assert!(sim.power_on(), "write {k}: the card boots");
        assert!(slots::sector_slot(&sim.disk.config) == Some(Slot::A));
        assert!(sim.disk.config == before || panel_overlay(&sim.disk, false), "write {k}: whole, old or new");
    }
}

/// Nothing to do when the options are committed already, and an update's trial is never disturbed.
#[test]
fn options_already_committed_or_during_an_update_trial_change_nothing() {
    let mut sim = Sim::flash(&Build::new("0.7.0"));
    let facts = sim.facts.unwrap();
    let writes = sim.writes;
    assert_eq!(prepare(&mut sim, &facts, &Options::default()), Ok(Prepared::Nothing));
    assert_eq!(sim.writes, writes);
    // A non-display option: no Keep needed (the health rule alone commits it).
    let board = Options { audio: "hifiberry-dac".into(), ..Options::default() };
    assert_eq!(prepare(&mut sim, &facts, &board), Ok(Prepared::Ready { confirm: false }));
    // Back to what config.txt has: tryboot.txt follows.
    assert_eq!(prepare(&mut sim, &facts, &Options::default()), Ok(Prepared::Nothing));
    assert_eq!(sim.disk.tryboot, sim.disk.config);
    assert_eq!(commit_options(&mut sim, &facts), Err(Error::Busy), "no trial, no commit");
    // During an update's trial.
    let mut sim = Sim::flash(&Build::new("0.7.0"));
    let v2 = Build::new("0.8.0");
    sim.builds.push(v2.clone());
    let file = v2.update();
    let mut r = file.as_slice();
    let header = read_header(&mut r, &[public_key(&SEED)]).unwrap();
    let f = sim.facts.unwrap();
    install(&mut sim, &f, &header, &mut r, &mut |_, _| {}).unwrap();
    assert!(sim.reboot(true));
    let trial = sim.facts.unwrap();
    let writes = sim.writes;
    assert_eq!(prepare(&mut sim, &trial, &dsi()), Err(Error::Busy));
    assert_eq!(sim.writes, writes);
}

/// The new build's config.txt is so full that the chosen options no longer fit its sector. The install must not arm the
/// trial (a DSI-only unit would boot plain HDMI, pass the health check and commit a dark screen).
#[test]
fn an_install_whose_options_do_not_fit_is_not_armed() {
    // The board's config.txt without its comments (the manifest limits a config.txt's size), padded to one line short of full.
    let mut full = slot_config(BOARD).unwrap().body;
    let body = full.len() + "[all]\nos_prefix=a/\n".len();
    for _ in 0..506usize.saturating_sub(body).div_ceil(4) {
        full.push_str("p=1\n");
    }
    let mut v2 = Build::new("0.8.0");
    v2.boot[0].1 = full.into_bytes();
    let mut sim = Sim::flash(&Build::new("0.7.0"));
    sim.builds.push(v2.clone());
    let file = v2.update();
    let mut r = file.as_slice();
    let header = read_header(&mut r, &[public_key(&SEED)]).unwrap();
    let f = sim.facts.unwrap();
    install(&mut sim, &f, &header, &mut r, &mut |_, _| {}).unwrap();
    assert_eq!(slots::sector_slot(&sim.disk.tryboot), Some(Slot::B), "install armed the new slot");
    assert!(arm_options(&mut sim, &dsi()).is_err());
    assert_eq!(sim.disk.tryboot, sim.disk.config, "not armed: tryboot.txt names the committed slot again");
    assert!(sim.reboot(true));
    assert_eq!(sim.version.as_deref(), Some("0.7.0"));
    // The same options on a build with room ride along in the trial's sector.
    let mut sim = Sim::flash(&Build::new("0.7.0"));
    let ok = Build::new("0.8.0");
    sim.builds.push(ok.clone());
    let file = ok.update();
    let mut r = file.as_slice();
    let header = read_header(&mut r, &[public_key(&SEED)]).unwrap();
    let f = sim.facts.unwrap();
    install(&mut sim, &f, &header, &mut r, &mut |_, _| {}).unwrap();
    arm_options(&mut sim, &dsi()).unwrap();
    assert!(panel_overlay(&sim.disk, true) && slots::sector_slot(&sim.disk.tryboot) == Some(Slot::B));
}
