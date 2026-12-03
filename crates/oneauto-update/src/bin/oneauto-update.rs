// SPDX-License-Identifier: GPL-3.0-or-later
//! /usr/sbin/oneauto-update (docs/design/ota-design.md §7), as root. Load tier 3.
//! - `serve`: started once by oneauto-modules after ui-up. Reads the card's facts (a read-only look at p1, the
//!   command line, the device tree's tryboot flag), concludes the last update (helper::on_start), watches a trial's
//!   health and confirms or rolls it back, then takes OneAuto's requests from its FIFO, one at a time.
//! - `shutdown`: init's shutdown line before the unmount. With the helper's one-shot request in root's /run, it
//!   unmounts everything itself and restarts with `reboot(RESTART2, "0 tryboot")`: the only step QEMU can't run
//!   (tools/qemu-ota.sh models the firmware there).
//! - `install PATH [--older]`, `restart`, `status`: the same requests from a root shell (the dev image, the hardware
//!   plan), and the status file printed.
//!
//! Root writes only the inactive slot's directory on p1, the inactive root partition and p1's two boot sectors, all
//! named from constants and the card that holds the data partition, never from a request.

use std::process::ExitCode;

fn main() -> ExitCode {
    #[cfg(target_os = "linux")]
    return linux::main();
    #[cfg(not(target_os = "linux"))]
    {
        eprintln!("oneauto-update runs on Linux only");
        ExitCode::FAILURE
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::ffi::CString;
    use std::fs::{File, OpenOptions};
    use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
    use std::os::fd::{AsRawFd, OwnedFd};
    use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt, PermissionsExt};
    use std::path::PathBuf;
    use std::process::ExitCode;
    use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
    use std::time::{Duration, Instant};

    use oneauto_update::Error;
    use oneauto_update::bootopts::{Options, apply_sector};
    use oneauto_update::format::{Header, Release, hex32, read_header, verify_payload};
    use oneauto_update::health::{HealthSample, HealthSource, Rule, Verdict, watch};
    use oneauto_update::helper::{
        Base, MAX_INSTALLS, MAX_REQUEST, MAX_STATUS, OLDER, Phase, Record, Request, Start, State, Status, after_trial, may_install, older_confirmed, on_start, parse_request,
    };
    use oneauto_update::index::MAX_BUNDLE;
    use oneauto_update::install::{Card, Running, Sector, admit, commit, install};
    use oneauto_update::slots::{Facts, SECTOR, Slot};
    use rustix::fs::{AtFlags, Mode, OFlags, ResolveFlags};
    use rustix::mount::{MountFlags, UnmountFlags};

    const RUN: &str = "/run/oneauto-update";
    const DATA: &str = "/var/lib/oneauto";
    const STATE_DIR: &str = "update-state";
    const RELEASE: &str = "/etc/oneauto/release";
    const KEYS: &str = "/etc/oneauto/update-keys";
    const UI_UP: &str = "/run/oneauto/ui-up";
    const HEALTHY: &str = "/run/oneauto/healthy";
    const EXITS: &str = "/run/oneauto-exits";
    const DT_TRYBOOT: &str = "/proc/device-tree/chosen/bootloader/tryboot";
    /// users.table's fixed gid: the FIFO is group-writable for OneAuto only.
    const ONEAUTO_GID: u32 = 1001;
    const BLKFLSBUF: libc::c_ulong = 0x1261;
    const FIBMAP: libc::c_ulong = 1;
    const FIGETBSZ: libc::c_ulong = 2;

    fn log(msg: &str) {
        let line = format!("oneauto-update: {msg}\n");
        if let Ok(mut k) = OpenOptions::new().write(true).open("/dev/kmsg") {
            let _ = k.write_all(line.as_bytes());
        }
        eprint!("{line}");
    }

    pub fn main() -> ExitCode {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let r = match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
            ["serve"] => serve(),
            ["shutdown"] => shutdown(),
            ["install", path] => client(&format!("install {path}")),
            // L4: root's confirmation for this file first, where only root can write; then the request.
            ["install", path, "--older"] => std::fs::write(OLDER, format!("{path}\n")).map_err(|e| format!("{OLDER}: {e}")).and_then(|()| client(&format!("install-older {path}"))),
            ["restart"] => client("restart"),
            ["status"] => std::fs::read_to_string(format!("{RUN}/status")).map(|s| print!("{s}")).map_err(|e| format!("{RUN}/status: {e}")),
            _ => {
                eprintln!("usage: oneauto-update serve | shutdown | install PATH [--older] | restart | status");
                return ExitCode::from(2);
            }
        };
        match r {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                log(&e);
                ExitCode::FAILURE
            }
        }
    }

    // ---- init's shutdown line before the unmount ----------------------------------------------------------------

    /// The one-shot request is root's file in root's /run: present only after a `restart` for a slot this boot armed.
    fn shutdown() -> Result<(), String> {
        let flag = format!("{RUN}/tryboot");
        let ok = std::fs::symlink_metadata(&flag).is_ok_and(|m| m.is_file() && m.uid() == 0);
        if !ok {
            return Ok(());
        }
        let _ = std::fs::remove_file(&flag);
        log("restarting into the trial (tryboot)");
        // init's own unmount line comes after this one, and a restart now skips it: the same, here.
        if let Err(e) = std::process::Command::new("/bin/umount").args(["-a", "-r"]).status() {
            log(&format!("umount -a -r: {e}"));
        }
        rustix::fs::sync();
        let arg = CString::new("0 tryboot").expect("no NUL");
        // The Pi's firmware driver turns " tryboot" into the one-shot flag; the watchdog resets to partition 0.
        // SAFETY: `arg` is a NUL-terminated C string that outlives the call, and RESTART2 only reads it; the magic numbers
        // are the kernel's. The call does not return on success.
        let r = unsafe {
            libc::syscall(libc::SYS_reboot, libc::LINUX_REBOOT_MAGIC1, libc::LINUX_REBOOT_MAGIC2, libc::LINUX_REBOOT_CMD_RESTART2, arg.as_ptr())
        };
        Err(format!("reboot(RESTART2, \"0 tryboot\") returned {r}: {}; init reboots normally", io::Error::last_os_error()))
    }

    // ---- a root shell's requests ---------------------------------------------------------------------------------

    fn client(line: &str) -> Result<(), String> {
        parse_request(line.as_bytes()).ok_or("not a request the helper takes (a path under /var/lib/oneauto or /run/media)")?;
        let mut f = OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(format!("{RUN}/request"))
            .map_err(|e| format!("the helper isn't taking requests ({e})"))?;
        f.write_all(format!("{line}\n").as_bytes()).map_err(|e| e.to_string())?;
        drop(f);
        if line == "restart" {
            return Ok(());
        }
        // Until the install ends: its progress, then ready or failed.
        let mut last = String::new();
        loop {
            std::thread::sleep(Duration::from_millis(500));
            let s = std::fs::read_to_string(format!("{RUN}/status")).unwrap_or_default();
            let state = s.lines().find(|l| l.starts_with("state ")).unwrap_or("").to_string();
            if state != last {
                println!("{state}");
                last = state.clone();
            }
            if state.starts_with("state ready") {
                return Ok(());
            }
            if state.starts_with("state failed") || state.starts_with("state unavailable") {
                return Err(state);
            }
        }
    }

    // ---- the card ------------------------------------------------------------------------------------------------

    /// The disk holding the data partition (p5), as /dev/mmcblkN (the SD card: mmcblk0 on the Pi, mmcblk1 in QEMU) or
    /// /dev/sdX (a USB SSD the unit boots from, docs/design/storage.md).
    fn find_card() -> Result<String, String> {
        let mounts = std::fs::read_to_string("/proc/mounts").map_err(|e| e.to_string())?;
        oneauto_update::disk::boot_disk(&mounts).ok_or_else(|| "the data partition (p5) isn't mounted from the SD card or a USB disk".into())
    }

    fn part(card: &str, slot: Slot) -> String {
        oneauto_update::disk::part_name(card, if slot == Slot::A { 6 } else { 3 })
    }

    #[derive(Clone, Copy, PartialEq)]
    enum Mnt {
        None,
        Ro,
        Rw,
    }

    /// p1, the two root partitions and the two sectors, as install::Card wants them. p1 is mounted only while its
    /// files are written (read-write, once) or read back (read-only), and the sectors are written through the raw
    /// partition with p1 unmounted, so neither touches the FAT, a directory entry or p1's boot sector.
    struct RealCard {
        card: String,
        mnt: PathBuf,
        state: Mnt,
        /// Byte offsets of config.txt's and tryboot.txt's one sector in p1.
        sectors: [u64; 2],
        /// The root partition open for writing, and whether it was synced and its cache dropped for the read-back.
        root_w: Option<(Slot, File)>,
    }

    fn flush_dev(dev: &str) -> io::Result<()> {
        let f = File::open(dev)?;
        // SAFETY: `f` is an open file for the call; BLKFLSBUF takes no pointer (its argument is ignored).
        if unsafe { libc::ioctl(f.as_raw_fd(), BLKFLSBUF, 0) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    impl RealCard {
        fn p1(&self) -> String {
            oneauto_update::disk::part_name(&self.card, 1)
        }

        fn ensure(&mut self, want: Mnt) -> io::Result<()> {
            if self.state == want {
                return Ok(());
            }
            if self.state != Mnt::None {
                rustix::fs::sync();
                rustix::mount::unmount(&self.mnt, UnmountFlags::empty())?;
                self.state = Mnt::None;
                flush_dev(&self.p1())?;
            }
            if want == Mnt::None {
                return Ok(());
            }
            let ro = if want == Mnt::Ro { MountFlags::RDONLY } else { MountFlags::empty() };
            let flags = ro | MountFlags::NODEV | MountFlags::NOSUID | MountFlags::NOEXEC | MountFlags::NOATIME;
            // Another root helper (the certificate import, the debug log) may hold p1 the other way for a moment.
            let mut tries = 0;
            loop {
                match rustix::mount::mount(self.p1().as_str(), &self.mnt, "vfat", flags, c"umask=077") {
                    Ok(()) => break,
                    Err(e) if e == rustix::io::Errno::BUSY && tries < 20 => {
                        tries += 1;
                        std::thread::sleep(Duration::from_millis(500));
                    }
                    Err(e) => return Err(e.into()),
                }
            }
            self.state = want;
            Ok(())
        }

        fn file(&self, slot: Slot, name: &str) -> PathBuf {
            self.mnt.join(slot.prefix()).join(name)
        }

        /// The root partition written so far, synced and its cache dropped: read-back sees the card.
        fn end_root_write(&mut self) -> io::Result<()> {
            if let Some((slot, f)) = self.root_w.take() {
                f.sync_all()?;
                drop(f);
                flush_dev(&part(&self.card, slot))?;
            }
            Ok(())
        }

        fn sector_at(&self, s: Sector) -> u64 {
            self.sectors[usize::from(s == Sector::Tryboot)]
        }
    }

    impl Card for RealCard {
        fn read_sector(&mut self, s: Sector) -> io::Result<[u8; SECTOR]> {
            self.ensure(Mnt::None)?;
            flush_dev(&self.p1())?;
            let mut buf = [0u8; SECTOR];
            File::open(self.p1())?.read_exact_at(&mut buf, self.sector_at(s))?;
            Ok(buf)
        }

        fn write_sector(&mut self, s: Sector, data: &[u8; SECTOR]) -> io::Result<()> {
            let old = self.read_sector(s)?;
            // The mapping is p1's own file, still: never write a sector that isn't a boot sector.
            if !old.starts_with(b"[all]\nos_prefix=") {
                return Err(io::Error::other("p1's boot sector moved: not written"));
            }
            let f = OpenOptions::new().write(true).custom_flags(libc::O_SYNC).open(self.p1())?;
            f.write_all_at(data, self.sector_at(s))?;
            f.sync_all()?;
            drop(f);
            if &self.read_sector(s)? != data {
                return Err(io::Error::other("a boot sector didn't read back as written"));
            }
            Ok(())
        }

        fn clear_slot(&mut self, slot: Slot) -> io::Result<()> {
            self.ensure(Mnt::Rw)?;
            log(&format!("writing slot {}'s boot files on p1", slot.prefix()));
            let d = self.mnt.join(slot.prefix());
            match std::fs::remove_dir_all(&d) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
            std::fs::create_dir_all(d.join("overlays"))
        }

        fn write(&mut self, slot: Slot, file: Option<&str>, offset: u64, data: &[u8]) -> io::Result<()> {
            match file {
                Some(name) => {
                    self.ensure(Mnt::Rw)?;
                    let p = self.file(slot, name);
                    let f = OpenOptions::new().write(true).create(true).truncate(offset == 0).open(&p)?;
                    f.write_all_at(data, offset)
                }
                None => {
                    self.ensure(Mnt::None)?;
                    if self.root_w.as_ref().is_none_or(|(s, _)| *s != slot) {
                        log(&format!("writing slot {}'s root partition", slot.prefix()));
                        // O_EXCL on a block device: refused while anything has it mounted (the running root).
                        let f = OpenOptions::new().write(true).custom_flags(libc::O_EXCL).open(part(&self.card, slot))?;
                        self.root_w = Some((slot, f));
                    }
                    let (_, f) = self.root_w.as_ref().expect("opened");
                    f.write_all_at(data, offset)
                }
            }
        }

        fn read(&mut self, slot: Slot, file: Option<&str>, offset: u64, buf: &mut [u8]) -> io::Result<()> {
            self.end_root_write()?;
            match file {
                Some(name) => {
                    self.ensure(Mnt::Ro)?;
                    File::open(self.file(slot, name))?.read_exact_at(buf, offset)
                }
                None => {
                    self.ensure(Mnt::None)?;
                    File::open(part(&self.card, slot))?.read_exact_at(buf, offset)
                }
            }
        }
    }

    /// A partition's size in bytes (sysfs, 512-byte sectors).
    fn part_size(dev: &str) -> io::Result<u64> {
        let name = dev.trim_start_matches("/dev/");
        let s = std::fs::read_to_string(format!("/sys/class/block/{name}/size"))?;
        s.trim().parse::<u64>().map(|n| n * 512).map_err(io::Error::other)
    }

    /// p1's look at startup: the two boot sectors (each exactly one sector, and where it lies) and the firmware pair's
    /// hashes, through a read-only mount; then the raw sectors are checked against the files.
    /// The two boot sectors, their byte offsets in p1, and the firmware pair's hashes.
    type P1Look = ([[u8; SECTOR]; 2], [u64; 2], [[u8; 32]; 2]);

    fn read_card(card: &RealCard) -> Result<P1Look, String> {
        let mut c = RealCard { card: card.card.clone(), mnt: card.mnt.clone(), state: Mnt::None, sectors: [0; 2], root_w: None };
        c.ensure(Mnt::Ro).map_err(|e| format!("mounting p1: {e}"))?;
        let look = || -> Result<_, String> {
            let mut sec = [[0u8; SECTOR]; 2];
            let mut at = [0u64; 2];
            for (i, name) in ["config.txt", "tryboot.txt"].iter().enumerate() {
                let p = c.mnt.join(name);
                let f = File::open(&p).map_err(|_| format!("p1 has no {name}: flash an image with safe updates once (docs/design/ota-design.md §3)"))?;
                if f.metadata().map_err(|e| e.to_string())?.len() != SECTOR as u64 {
                    return Err(format!("{name} on p1 isn't one 512-byte sector (edited by hand?): updates are off until a flash"));
                }
                f.read_exact_at(&mut sec[i], 0).map_err(|e| e.to_string())?;
                let mut blk: libc::c_int = 0;
                let mut bsz: libc::c_int = 0;
                // SAFETY: `f` is an open file; FIBMAP reads and writes one c_int through the pointer and FIGETBSZ writes one,
                // and `blk` and `bsz` are c_int locals that live past both calls.
                if unsafe { libc::ioctl(f.as_raw_fd(), FIBMAP, &mut blk) } != 0 || unsafe { libc::ioctl(f.as_raw_fd(), FIGETBSZ, &mut bsz) } != 0 {
                    return Err(format!("{name}: no block map ({})", io::Error::last_os_error()));
                }
                at[i] = blk as u64 * bsz as u64;
            }
            let fw = ["start4.elf", "fixup4.dat"].map(|n| std::fs::read(c.mnt.join(n)).map(|d| oneauto_update::format::sha256(&d)));
            let [Ok(a), Ok(b)] = fw else { return Err("p1 has no start4.elf or fixup4.dat at its top level".into()) };
            Ok((sec, at, [a, b]))
        };
        let r = look();
        c.ensure(Mnt::None).map_err(|e| format!("unmounting p1: {e}"))?;
        let (sec, at, fw) = r?;
        c.sectors = at;
        for (i, s) in [Sector::Config, Sector::Tryboot].into_iter().enumerate() {
            if c.read_sector(s).map_err(|e| e.to_string())? != sec[i] {
                return Err("p1's boot sectors aren't where the filesystem says: not touching them".into());
            }
        }
        Ok((sec, at, fw))
    }

    // ---- the record, in root's directory on the data partition ---------------------------------------------------

    /// `update-state/` on the data partition, root's 0700, opened without following a link; anything else there is
    /// renamed aside (OneAuto owns the partition's root and could have left it) and the directory made again. Used
    /// through this descriptor only.
    fn state_dir() -> io::Result<OwnedFd> {
        let data = rustix::fs::open(DATA, OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty())?;
        let good = |d: &OwnedFd| rustix::fs::fstat(d).is_ok_and(|s| s.st_uid == 0 && s.st_mode & 0o7777 == 0o700);
        let open = || rustix::fs::openat(&data, STATE_DIR, OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty());
        if let Ok(d) = open()
            && good(&d)
        {
            return Ok(d);
        }
        if rustix::fs::statat(&data, STATE_DIR, AtFlags::SYMLINK_NOFOLLOW).is_ok() {
            let aside = format!("{STATE_DIR}.bad.{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
            rustix::fs::renameat(&data, STATE_DIR, &data, aside.as_str())?;
        }
        rustix::fs::mkdirat(&data, STATE_DIR, Mode::from_raw_mode(0o700))?;
        let d = open()?;
        if !good(&d) {
            return Err(io::Error::other("update-state isn't root's 0700 directory"));
        }
        Ok(d)
    }

    fn read_record(dir: &OwnedFd) -> Option<Record> {
        let fd = rustix::fs::openat(dir, "state", OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC, Mode::empty()).ok()?;
        let f = File::from(fd);
        if !f.metadata().ok()?.is_file() {
            return None;
        }
        let mut s = String::new();
        f.take(MAX_STATUS).read_to_string(&mut s).ok()?;
        Record::parse(&s)
    }

    fn write_record(dir: &OwnedFd, r: &Record) -> io::Result<()> {
        let _ = rustix::fs::unlinkat(dir, "state.tmp", AtFlags::empty());
        let fd = rustix::fs::openat(dir, "state.tmp", OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC, Mode::from_raw_mode(0o600))?;
        let mut f = File::from(fd);
        f.write_all(r.render().as_bytes())?;
        f.sync_all()?;
        rustix::fs::renameat(dir, "state.tmp", dir, "state")?;
        rustix::fs::fsync(dir)?;
        Ok(())
    }

    // ---- the daemon ----------------------------------------------------------------------------------------------

    struct Ctx {
        status: Status,
        card: Option<(RealCard, Facts)>,
        running: Running,
        keys: Vec<[u8; 32]>,
        state: Option<OwnedFd>,
        record: Option<Record>,
        /// The slot and version this run verified and armed: the only thing `restart` restarts into.
        armed: Option<(Slot, oneauto_update::format::Version)>,
        /// L6: installs started this boot.
        installs: u32,
    }

    fn lock(c: &Mutex<Ctx>) -> MutexGuard<'_, Ctx> {
        c.lock().unwrap_or_else(PoisonError::into_inner)
    }

    impl Ctx {
        fn publish(&self) {
            let p = format!("{RUN}/status");
            let tmp = format!("{p}.tmp");
            let r = std::fs::write(&tmp, self.status.render())
                .and_then(|()| std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o644)))
                .and_then(|()| std::fs::rename(&tmp, &p));
            if let Err(e) = r {
                log(&format!("status: {e}"));
            }
        }

        fn save(&mut self, r: Record) {
            if let Some(d) = &self.state
                && let Err(e) = write_record(d, &r)
            {
                log(&format!("the record: {e}"));
            }
            self.status.last = Some(r.clone()).filter(|r| r.phase == Phase::Done);
            self.record = Some(r);
        }
    }

    fn release() -> Result<Release, String> {
        let s = std::fs::read_to_string(RELEASE).map_err(|e| format!("{RELEASE}: {e}"))?;
        let lines: Vec<&str> = s.lines().collect();
        Release::parse(&lines, 1).map_err(|e| format!("{RELEASE}: {e}"))
    }

    fn keys() -> Vec<[u8; 32]> {
        std::fs::read_to_string(KEYS).unwrap_or_default().lines().filter_map(|l| hex32(l.trim())).collect()
    }

    /// root's 0755 directory and its FIFO (root:oneauto 0620), as oneauto-power makes its own.
    fn setup() -> io::Result<()> {
        match std::fs::create_dir(RUN) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
            _ => {}
        }
        let m = std::fs::symlink_metadata(RUN)?;
        if !m.is_dir() || m.uid() != 0 {
            return Err(io::Error::other(format!("{RUN} isn't root's directory")));
        }
        std::fs::set_permissions(RUN, std::fs::Permissions::from_mode(0o755))?;
        let fifo = format!("{RUN}/request");
        let _ = std::fs::remove_file(&fifo);
        let _ = std::fs::remove_file(OLDER); // L4: a confirmation is for the run it was given in
        rustix::fs::mknodat(rustix::fs::CWD, fifo.as_str(), rustix::fs::FileType::Fifo, Mode::from_raw_mode(0o620), 0)?;
        rustix::fs::chown(fifo.as_str(), None, Some(rustix::fs::Gid::from_raw(ONEAUTO_GID)))?;
        // mknod's mode passes through the umask (022 at boot), which drops the group's write: set it outright.
        std::fs::set_permissions(&fifo, std::fs::Permissions::from_mode(0o620))?;
        std::fs::create_dir_all(format!("{RUN}/p1"))?;
        std::fs::set_permissions(format!("{RUN}/p1"), std::fs::Permissions::from_mode(0o700))
    }

    fn serve() -> Result<(), String> {
        // Idle I/O and nice 19: audio and logging never wait behind an install.
        // SAFETY: both are system calls with integer arguments only (no pointer, nothing of ours is read or written); a
        // failure just leaves the priorities as they were.
        unsafe {
            libc::setpriority(libc::PRIO_PROCESS, 0, 19);
            libc::syscall(libc::SYS_ioprio_set, 1, 0, 3 << 13);
        }
        setup().map_err(|e| format!("setup: {e}"))?;
        let running_release = release()?;
        let mut ctx = Ctx {
            status: Status { running: running_release.clone(), slot: None, state: State::Idle, last: None, notice: false },
            card: None,
            running: Running { release: running_release, firmware: [[0; 32]; 2] },
            keys: keys(),
            state: state_dir().map_err(|e| log(&format!("no record (the data partition): {e}"))).ok(),
            record: None,
            armed: None,
            installs: 0,
        };
        ctx.record = ctx.state.as_ref().and_then(read_record);
        let mut start = Start::Normal;
        match open_card() {
            Ok((card, facts, firmware)) => {
                ctx.running.firmware = firmware;
                ctx.status.slot = Some(facts.booted);
                let (new, s) = on_start(&facts, ctx.record.clone());
                if let Some(r) = new {
                    ctx.save(r);
                }
                start = s;
                ctx.card = Some((card, facts));
            }
            Err(why) => {
                log(&format!("no updates on this card: {why}"));
                ctx.status.state = State::Unavailable(why);
            }
        }
        if ctx.keys.is_empty() {
            ctx.status.state = State::Unavailable("this system has no update key: flash a version built after the release key was made".into());
        }
        ctx.status.last = ctx.record.clone().filter(|r| r.phase == Phase::Done);
        // The outcome on Home once: this start, then never again.
        if let Some(r) = ctx.record.clone().filter(|r| r.phase == Phase::Done && !r.shown) {
            ctx.status.notice = true;
            ctx.save(Record { shown: true, ..r });
        }
        if let Start::Trial(slot) = start {
            let target = ctx.record.as_ref().filter(|r| r.slot == slot).map_or(ctx.running.release.version.clone(), |r| r.version.clone());
            ctx.status.state = State::Trial { target };
            log(&format!("slot {} is on trial: confirming it once it runs properly", slot.prefix()));
        }
        ctx.publish();
        let r = &ctx.running.release;
        log(&format!("ready: {} {} in slot {}", r.version, r.kind.as_str(), ctx.status.slot.map_or("?", |s| s.prefix())));
        let ctx = Arc::new(Mutex::new(ctx));
        if let Start::Trial(slot) = start {
            let c = ctx.clone();
            std::thread::spawn(move || trial(&c, slot));
        }
        requests(&ctx)
    }

    fn open_card() -> Result<(RealCard, Facts, [[u8; 32]; 2]), String> {
        let mut card = RealCard { card: find_card()?, mnt: PathBuf::from(format!("{RUN}/p1")), state: Mnt::None, sectors: [0; 2], root_w: None };
        let (sec, at, fw) = read_card(&card)?;
        card.sectors = at;
        let cmdline = std::fs::read_to_string("/proc/cmdline").map_err(|e| e.to_string())?;
        let flag = std::fs::read(DT_TRYBOOT).unwrap_or_default();
        let facts = Facts::read(&sec[0], &cmdline, &flag).map_err(|e| e.to_string())?;
        Ok((card, facts, fw))
    }

    // ---- the trial -----------------------------------------------------------------------------------------------

    fn boottime() -> Duration {
        let t = rustix::time::clock_gettime(rustix::time::ClockId::Boottime);
        Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
    }

    /// What root sees of OneAuto: the first frame's file (a stat, never an open), its healthy report (the same), and
    /// root's own count of its restarts.
    struct Seen {
        ui_up: Option<Duration>,
    }

    impl HealthSource for Seen {
        fn sample(&mut self) -> HealthSample {
            if self.ui_up.is_none() && std::fs::symlink_metadata(UI_UP).is_ok() {
                self.ui_up = Some(boottime());
            }
            let healthy = std::fs::symlink_metadata(HEALTHY).is_ok_and(|m| m.is_file());
            let exits = std::fs::read_to_string(EXITS).ok().and_then(|s| s.split(' ').next()?.trim().parse().ok()).unwrap_or(0);
            HealthSample { ui_up: self.ui_up, healthy, exits }
        }
    }

    fn trial(ctx: &Mutex<Ctx>, slot: Slot) {
        let v = watch(&Rule::default(), &mut Seen { ui_up: None }, boottime, std::thread::sleep);
        let mut c = lock(ctx);
        let rec = c.record.clone().filter(|r| r.slot == slot).unwrap_or_else(|| Record {
            phase: Phase::Trying,
            slot,
            version: c.running.release.version.clone(),
            previous: c.running.release.version.clone(),
            outcome: None,
            reason: String::new(),
            shown: false,
        });
        let v = match v {
            Verdict::Confirm => {
                log(&format!("confirming slot {}: config.txt names it from now on", slot.prefix()));
                let Some((card, facts)) = c.card.as_mut() else { return };
                match commit(card, facts) {
                    Ok(()) => {
                        facts.committed = slot;
                        Verdict::Confirm
                    }
                    Err(e) => Verdict::RollBack(format!("the switch to the new version couldn't be written ({e})")),
                }
            }
            v => v,
        };
        let r = after_trial(&rec, &v);
        match v {
            Verdict::RollBack(why) => {
                // Shown by the old system at its start.
                c.save(r);
                log(&format!("rolling back: {why}"));
                c.status.state = State::Failed(why);
                c.publish();
                drop(c);
                reboot();
            }
            _ => {
                c.save(Record { shown: true, ..r });
                c.status.notice = true;
                log(&format!("updated: {} confirmed in slot {}", rec.version, slot.prefix()));
                c.status.state = State::Idle;
                c.publish();
            }
        }
    }

    /// A clean reboot through init (its shutdown lines run, the data partition unmounts).
    fn reboot() {
        if let Err(e) = std::process::Command::new("/sbin/reboot").status() {
            log(&format!("reboot: {e}"));
        }
    }

    // ---- requests ------------------------------------------------------------------------------------------------

    /// One request a writer: the open waits for one; the read waits at most 2 s, so a writer that never writes holds
    /// up only its own request. A failed open waits a second: the loop never spins.
    fn requests(ctx: &Mutex<Ctx>) -> Result<(), String> {
        let fifo = format!("{RUN}/request");
        loop {
            let f = match File::open(&fifo) {
                Ok(f) => f,
                Err(e) => {
                    log(&format!("{fifo}: {e}"));
                    std::thread::sleep(Duration::from_secs(1));
                    continue;
                }
            };
            let mut buf = Vec::new();
            let deadline = Instant::now() + Duration::from_secs(2);
            let mut chunk = [0u8; 1024];
            while buf.len() <= MAX_REQUEST && Instant::now() < deadline {
                let mut p = [rustix::event::PollFd::new(&f, rustix::event::PollFlags::IN)];
                let left = deadline.saturating_duration_since(Instant::now());
                let ts = rustix::time::Timespec { tv_sec: left.as_secs() as i64, tv_nsec: left.subsec_nanos() as i64 };
                if rustix::event::poll(&mut p, Some(&ts)).unwrap_or(0) == 0 {
                    break;
                }
                match (&f).read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                }
                if buf.ends_with(b"\n") {
                    break;
                }
            }
            match parse_request(&buf) {
                // L4: an older version only with the root shell's confirmation of this file (used up either way).
                Some(Request::Install { base, rel, allow_older: true }) => {
                    let marker = std::fs::read_to_string(OLDER).unwrap_or_default();
                    let _ = std::fs::remove_file(OLDER);
                    if older_confirmed(&marker, base, &rel) {
                        do_install(ctx, base, &rel, true)
                    } else {
                        log("install-older refused: only from a root shell (oneauto-update install PATH --older)");
                    }
                }
                Some(Request::Install { base, rel, allow_older }) => do_install(ctx, base, &rel, allow_older),
                Some(Request::Restart) => do_restart(ctx),
                Some(Request::BootOptions) => do_bootopts(ctx),
                // A writer that opened and wrote nothing (or holds the FIFO open) costs a 2 s wait, never a log line.
                None if buf.is_empty() => {}
                None => log("a request it doesn't take: ignored"),
            }
        }
    }

    fn fail(ctx: &Mutex<Ctx>, why: String) {
        log(&format!("install stopped: {why}"));
        let mut c = lock(ctx);
        c.status.state = State::Failed(why);
        c.publish();
    }

    /// Opens `rel` beneath `base` itself: no symlink anywhere on the way, no magic link, never above the base; a
    /// regular file only, at most a bundle's size.
    fn open_beneath(base: Base, rel: &str) -> Result<File, String> {
        let dir = rustix::fs::open(base.dir(), OFlags::DIRECTORY | OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::empty())
            .map_err(|e| format!("{}: {e}", base.dir()))?;
        let how = ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS;
        let fd = rustix::fs::openat2(&dir, rel, OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC, Mode::empty(), how)
            .map_err(|e| format!("the update file: {e}"))?;
        let f = File::from(fd);
        let m = f.metadata().map_err(|e| e.to_string())?;
        if !m.is_file() || m.len() > MAX_BUNDLE {
            return Err("not an update file (not a regular file, or too big)".into());
        }
        Ok(f)
    }

    fn do_install(ctx: &Mutex<Ctx>, base: Base, rel: &str, allow_older: bool) {
        let mut c = lock(ctx);
        if matches!(c.status.state, State::Unavailable(_) | State::Trial { .. }) {
            log("install refused: no update can be installed now");
            return;
        }
        // L6: a few a boot; then a restart first.
        if !may_install(c.installs) {
            drop(c);
            return fail(ctx, format!("{MAX_INSTALLS} installs this boot already: restart first"));
        }
        c.installs += 1;
        c.armed = None;
        let (keys, running) = (c.keys.clone(), c.running.clone());
        drop(c);
        let checked = (|| -> Result<(File, Header), String> {
            let f = open_beneath(base, rel)?;
            let len = f.metadata().map_err(|e| e.to_string())?.len();
            let mut r = BufReader::new(&f);
            let h = read_header(&mut r, &keys).map_err(|e| e.to_string())?;
            admit(&h.manifest, &running, allow_older).map_err(|e| e.to_string())?;
            if h.len + h.manifest.payload_len() != len {
                return Err(Error::Truncated.to_string());
            }
            let mut c = lock(ctx);
            c.status.state = State::Installing { target: h.manifest.release.version.clone(), done: 0, total: h.manifest.payload_len() };
            c.publish();
            drop(c);
            // Every part's hash, before anything is written.
            verify_payload(&mut r, &h.manifest).map_err(|e| e.to_string())?;
            Ok((f, h))
        })();
        let (mut f, h) = match checked {
            Ok(x) => x,
            Err(why) => return fail(ctx, why),
        };
        let target = h.manifest.release.version.clone();
        log(&format!("writing {target} into the inactive slot"));
        if let Err(e) = f.seek(SeekFrom::Start(h.len)) {
            return fail(ctx, e.to_string());
        }
        let mut c = lock(ctx);
        let Some((mut card, facts)) = c.card.take() else {
            drop(c);
            return fail(ctx, "no card".into());
        };
        drop(c);
        let size_ok = facts.writable().map(|s| part_size(&part(&card.card, s)).unwrap_or(0) >= h.manifest.root.len);
        let mut last = Instant::now();
        let r = match size_ok {
            Some(false) => Err(Error::Refused("the inactive root partition is too small".into())),
            _ => install(&mut card, &facts, &h, &mut BufReader::new(&mut f), &mut |done, total| {
                if last.elapsed() > Duration::from_millis(500) || done == total {
                    last = Instant::now();
                    let mut c = lock(ctx);
                    c.status.state = State::Installing { target: target.clone(), done, total };
                    c.publish();
                }
            }),
        };
        let _ = card.ensure(Mnt::None);
        let mut c = lock(ctx);
        c.card = Some((card, facts));
        match r {
            Ok(slot) => {
                log(&format!("{target} is in slot {} and read back; tryboot.txt names it: restart to try it", slot.prefix()));
                c.armed = Some((slot, target.clone()));
                // The trial's sector carries the hardware options too (its config.txt is the build's own).
                if let Some((card, _)) = c.card.as_mut() {
                    apply_options(card, &[Sector::Tryboot]);
                }
                c.status.state = State::Ready { target };
                c.publish();
            }
            Err(e) => {
                drop(c);
                fail(ctx, e.to_string());
            }
        }
    }

    /// The options file as the helper takes it: OneAuto's `boot-options`, opened beneath the data partition, 256 bytes.
    fn read_options() -> Options {
        let text = open_beneath(Base::Data, "boot-options").ok().map(|f| {
            let mut s = String::new();
            let _ = f.take(256).read_to_string(&mut s);
            s
        });
        Options::parse(&text.unwrap_or_default())
    }

    /// `sectors` of the card with the options applied, each rewritten only if it changes. Errors are logged, never fatal.
    fn apply_options(card: &mut RealCard, sectors: &[Sector]) -> bool {
        let o = read_options();
        let mut ok = true;
        for &s in sectors {
            let r = card.read_sector(s).map_err(|e| e.to_string()).and_then(|old| {
                let new = apply_sector(&old, &o).map_err(|e| e.to_string())?;
                if new != old { card.write_sector(s, &new).map_err(|e| e.to_string()) } else { Ok(()) }
            });
            if let Err(e) = r {
                log(&format!("hardware options ({}): {s:?}: {e}", o.text().trim_end()));
                ok = false;
            }
        }
        ok
    }

    /// Only while nothing is being written or tried: both sectors name the committed slot then.
    fn do_bootopts(ctx: &Mutex<Ctx>) {
        let mut c = lock(ctx);
        if !matches!(c.status.state, State::Idle) {
            log("hardware options refused: an update is being written or tried");
            return;
        }
        let Some((card, _)) = c.card.as_mut() else { return log("hardware options: no card") };
        if apply_options(card, &[Sector::Config, Sector::Tryboot]) {
            log("hardware options written to the boot sectors: they apply at the next start");
        }
        let _ = card.ensure(Mnt::None);
    }

    fn do_restart(ctx: &Mutex<Ctx>) {
        let mut c = lock(ctx);
        let Some((slot, version)) = c.armed.clone() else {
            log("restart refused: no update is ready");
            return;
        };
        let previous = c.running.release.version.clone();
        c.save(Record { phase: Phase::Trying, slot, version, previous, outcome: None, reason: String::new(), shown: false });
        let flag = format!("{RUN}/tryboot");
        if let Err(e) = std::fs::write(&flag, b"1\n") {
            log(&format!("{flag}: {e}"));
            return;
        }
        log(&format!("restarting to try slot {}", slot.prefix()));
        drop(c);
        reboot();
    }
}
