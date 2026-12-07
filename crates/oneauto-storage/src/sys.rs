// SPDX-License-Identifier: GPL-3.0-or-later
//! The real system (Linux): the card's block device, BLKPG, mknod, mkfs.exfat, mount(2), the notes
//! and /dev/kmsg. Everything root creates is root's, with explicit modes: mdev runs the helper with
//! umask 0.
use std::ffi::c_void;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Seek, SeekFrom, Write};
use std::os::unix::fs::{DirBuilderExt, FileExt, FileTypeExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use rustix::fs::{Advice, CWD, FileType, Mode, OFlags};
use rustix::ioctl::{Ioctl, IoctlOutput, Opcode, ioctl, opcode};
use rustix::mount::{MountFlags, UnmountFlags};

use crate::MEDIA;
use crate::run::{Disk, Sys};

/// Root-written state (R142): root's, 0755, never under /run/oneauto (which oneauto can write).
pub const LATE: &str = "/run/oneauto-late";
/// Every mount (R144). The data string can't undo these: mount(2) takes them as flags.
pub const MOUNT_FLAGS: MountFlags = MountFlags::RDONLY
    .union(MountFlags::NODEV)
    .union(MountFlags::NOSUID)
    .union(MountFlags::NOEXEC)
    .union(MountFlags::NOATIME)
    // S-H1: no link on a drive (ext4 and NTFS have them) is ever followed, whatever reads it.
    .union(MountFlags::NOSYMFOLLOW);

const FSCK_FAT: &str = "/usr/sbin/fsck.fat";
const FSCK_SECS: u64 = 40;

/// `bin args dev`, killed after `secs`: its exit code, none if it could not run or was killed.
fn run_bounded(bin: &Path, args: &[&str], dev: &Path, secs: u64) -> Option<i32> {
    let mut c = Command::new(bin).args(args).arg(dev).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().ok()?;
    let end = Instant::now() + Duration::from_secs(secs);
    loop {
        match c.try_wait() {
            Ok(Some(st)) => return st.code(),
            Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(100)),
            _ => {
                let _ = c.kill();
                let _ = c.wait();
                return None;
            }
        }
    }
}

/// Root's file at `p` (a state directory of root's), whole or removed: written beside it and renamed, so a reader never
/// sees half of it, and what was at `p` (a link, say) is replaced and never followed.
fn write_root_file(p: &Path, text: Option<&str>, mode: u32) -> io::Result<()> {
    let Some(text) = text else {
        return fs::remove_file(p).or_else(|e| if e.kind() == io::ErrorKind::NotFound { Ok(()) } else { Err(e) });
    };
    let tmp = p.with_extension("tmp");
    let _ = fs::remove_file(&tmp);
    let mut f = OpenOptions::new().write(true).create_new(true).mode(mode).open(&tmp)?;
    f.write_all(text.as_bytes())?;
    f.sync_all()?;
    fs::rename(&tmp, p)
}

/// The whole card, opened O_DSYNC.
pub struct BlockDisk(pub File);

impl BlockDisk {
    pub fn open(path: &Path) -> io::Result<BlockDisk> {
        let flags = (OFlags::DSYNC | OFlags::CLOEXEC).bits() as i32;
        OpenOptions::new().read(true).write(true).custom_flags(flags).open(path).map(BlockDisk)
    }
}

impl Disk for BlockDisk {
    fn read_at(&self, off: u64, buf: &mut [u8]) -> io::Result<()> {
        // From the card, not the cache: p4's node and this one cache separately, so after mkfs.exfat
        // wrote through p4 this node would still hold the old bytes, and a read-back would be the cache.
        rustix::fs::fadvise(&self.0, 0, None, Advice::DontNeed)?;
        self.0.read_exact_at(buf, off)
    }
    fn write_sector0(&self, s: &[u8; 512]) -> io::Result<()> {
        self.0.write_all_at(s, 0)?;
        let mut back = [0; 512];
        self.read_at(0, &mut back)?;
        if back != *s {
            return Err(io::Error::other("sector 0 read back differs"));
        }
        Ok(())
    }
    fn sectors(&self) -> io::Result<u64> {
        Ok((&self.0).seek(SeekFrom::End(0))? / 512)
    }
}

/// `include/uapi/linux/blkpg.h`.
#[repr(C)]
struct BlkpgPartition {
    start: i64,
    length: i64,
    pno: i32,
    devname: [u8; 64],
    volname: [u8; 64],
}
#[repr(C)]
struct BlkpgIoctlArg {
    op: i32,
    flags: i32,
    datalen: i32,
    data: *mut c_void,
}
const BLKPG_ADD_PARTITION: i32 = 1;

struct Blkpg(*mut BlkpgIoctlArg);

// SAFETY: `as_ptr` is blkpg_add's argument, which outlives the call, and its data pointer is the
// partition struct there; the kernel only reads both.
unsafe impl Ioctl for Blkpg {
    type Output = ();
    const IS_MUTATING: bool = false;
    fn opcode(&self) -> Opcode {
        opcode::none(0x12, 105) // BLKPG = _IO(0x12, 105)
    }
    fn as_ptr(&mut self) -> *mut c_void {
        self.0.cast()
    }
    unsafe fn output_from_ptr(_: IoctlOutput, _: *mut c_void) -> rustix::io::Result<()> {
        Ok(())
    }
}

/// A directory of root's, 0755; one that's already there is kept if it's a real directory.
pub fn make_dir(p: &Path) -> io::Result<()> {
    match DirBuilder::new().mode(0o755).create(p) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => match fs::symlink_metadata(p) {
            Ok(m) if m.is_dir() && m.uid() == 0 => Ok(()),
            _ => Err(io::Error::other(format!("{} isn't root's directory", p.display()))),
        },
        r => r,
    }
}

fn devno(dev: &str) -> io::Result<u64> {
    let s = fs::read_to_string(format!("/sys/class/block/{dev}/dev"))?;
    let bad = || io::Error::other(format!("{dev}'s dev: {s:?}"));
    let (maj, min) = s.trim().split_once(':').ok_or_else(bad)?;
    Ok(rustix::fs::makedev(maj.parse().map_err(|_| bad())?, min.parse().map_err(|_| bad())?))
}

pub struct RealSys;

impl Sys for RealSys {
    fn blkpg_add(&self, disk: &Path, pno: i32, start_bytes: u64, len_bytes: u64) -> io::Result<()> {
        let fd = File::open(disk)?;
        let too_big = |_| io::Error::other("partition beyond i64");
        let mut p = BlkpgPartition {
            start: start_bytes.try_into().map_err(too_big)?,
            length: len_bytes.try_into().map_err(too_big)?,
            pno,
            devname: [0; 64],
            volname: [0; 64],
        };
        let mut arg = BlkpgIoctlArg {
            op: BLKPG_ADD_PARTITION,
            flags: 0,
            datalen: size_of::<BlkpgPartition>() as i32,
            data: (&raw mut p).cast(),
        };
        // SAFETY: see `Blkpg`; `arg` and `p` live to the end of this function.
        unsafe { ioctl(&fd, Blkpg(&raw mut arg)) }?;
        Ok(())
    }

    fn wait_node(&self, dev: &str, timeout: Duration) -> io::Result<PathBuf> {
        let node = PathBuf::from(format!("/dev/{dev}"));
        let want = devno(dev)?;
        let check = || match fs::symlink_metadata(&node) {
            Ok(m) if m.file_type().is_block_device() && m.rdev() == want => Ok(true),
            Ok(_) => Err(io::Error::other(format!("{} isn't {dev}'s block device", node.display()))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        };
        let end = Instant::now() + timeout;
        while Instant::now() < end {
            if check()? {
                return Ok(node);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        // mdev didn't make it: make it, root's only (R144).
        match rustix::fs::mknodat(CWD, &node, FileType::BlockDevice, Mode::from_raw_mode(0o600), want) {
            Ok(()) | Err(rustix::io::Errno::EXIST) => {}
            Err(e) => return Err(e.into()),
        }
        if check()? { Ok(node) } else { Err(io::Error::other(format!("no {}", node.display()))) }
    }

    fn mkfs_exfat(&self, dev: &Path) -> io::Result<()> {
        let st = Command::new("/usr/sbin/mkfs.exfat")
            .args(["-L", "ONEAUTO", "-b", "4M"])
            .arg(dev)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?;
        if st.success() { Ok(()) } else { Err(io::Error::other(format!("mkfs.exfat: {st}"))) }
    }

    fn mount(&self, dev: &Path, at: &Path, fstype: &str, data: &str) -> io::Result<()> {
        make_dir(Path::new(MEDIA))?;
        make_dir(at)?;
        let data = std::ffi::CString::new(data).map_err(io::Error::other)?;
        rustix::mount::mount(dev, at, fstype, MOUNT_FLAGS, data.as_c_str()).map_err(|e| {
            let _ = fs::remove_dir(at);
            e.into()
        })
    }

    fn mount_rw(&self, dev: &Path, at: &Path, fstype: &str, data: &str) -> io::Result<()> {
        make_dir(Path::new(MEDIA))?;
        make_dir(at)?;
        let data = std::ffi::CString::new(data).map_err(io::Error::other)?;
        rustix::mount::mount(dev, at, fstype, MOUNT_FLAGS.difference(MountFlags::RDONLY), data.as_c_str()).map_err(|e| {
            let _ = fs::remove_dir(at);
            io::Error::from(e)
        })?;
        // The clips' folder, owned by oneauto, whatever the drive's own owners are (FAT's are the mount's). A folder
        // that is already there but is a link or a file is left alone: the dashcam then finds no folder and says so.
        let dir = at.join(crate::policy::DASHCAM_DIR);
        match fs::symlink_metadata(&dir) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => DirBuilder::new().mode(0o770).create(&dir)?,
            Err(e) => return Err(e),
            Ok(m) if !m.is_dir() => return Ok(()),
            Ok(_) => {}
        }
        std::os::unix::fs::lchown(&dir, Some(crate::policy::ONEAUTO_UID), Some(crate::policy::ONEAUTO_GID))?;
        fs::set_permissions(&dir, std::os::unix::fs::PermissionsExt::from_mode(0o770))
    }

    fn fsck_fat(&self, dev: &Path) -> bool {
        let bin = Path::new(FSCK_FAT);
        if !bin.exists() {
            self.log("no fsck.fat in this image: the FAT drive is mounted as it is (ext4 is the better format for a dashcam)");
            return true;
        }
        // -a repairs what is safe (a dirty flag, a lost cluster chain) and exits 1 if it found anything; a second, read-only
        // pass (-n) must then find the volume clean. Each pass has FSCK_SECS: a big, slow drive is not waited for for good.
        match run_bounded(bin, &["-a"], dev, FSCK_SECS) {
            Some(0) => true,
            Some(1) => {
                self.log("fsck.fat repaired the dashcam's drive");
                run_bounded(bin, &["-n"], dev, FSCK_SECS) == Some(0)
            }
            r => {
                self.log(&format!("fsck.fat -a on the dashcam's drive: {r:?}"));
                false
            }
        }
    }

    fn paired(&self) -> String {
        use std::io::Read;
        let p = Path::new(crate::DASHCAM_PAIRED);
        // Root's own file in root's directory, a regular one: anything else is not a pairing.
        match fs::symlink_metadata(p) {
            Ok(m) if m.is_file() && m.uid() == 0 => {}
            _ => return String::new(),
        }
        let mut s = String::new();
        let _ = File::open(p).and_then(|f| f.take(64).read_to_string(&mut s));
        s.trim().to_ascii_lowercase()
    }

    fn set_paired(&self, id: Option<&str>) -> io::Result<()> {
        write_root_file(Path::new(crate::DASHCAM_PAIRED), id.map(|i| format!("{i}\n")).as_deref(), 0o600)
    }

    fn set_candidate(&self, text: Option<&str>) {
        let p = Path::new(crate::DASHCAM_CANDIDATE);
        let r = make_dir(Path::new(LATE)).and_then(|()| write_root_file(p, text.map(|t| format!("{t}\n")).as_deref(), 0o644));
        if let Err(e) = r {
            self.log(&format!("note of the dashcam drive: {e}"));
        }
    }

    fn candidate(&self) -> String {
        use std::io::Read;
        let mut s = String::new();
        let _ = File::open(crate::DASHCAM_CANDIDATE).and_then(|f| f.take(256).read_to_string(&mut s));
        s
    }

    fn umount_detach(&self, at: &Path) -> io::Result<()> {
        rustix::mount::unmount(at, UnmountFlags::DETACH)?;
        fs::remove_dir(at)
    }

    fn note(&self, dev: &str, text: Option<&str>) {
        let dir = Path::new(LATE).join("storage");
        let path = dir.join(dev);
        let r = match text {
            None => fs::remove_file(&path).or_else(|e| if e.kind() == io::ErrorKind::NotFound { Ok(()) } else { Err(e) }),
            Some(t) => make_dir(&dir).and_then(|()| {
                let tmp = dir.join(format!(".{dev}.tmp"));
                let _ = fs::remove_file(&tmp);
                let mut f = OpenOptions::new().write(true).create_new(true).mode(0o644).open(&tmp)?;
                f.write_all(format!("{t}\n").as_bytes())?;
                fs::rename(&tmp, &path)
            }),
        };
        if let Err(e) = r {
            self.log(&format!("note for {dev}: {e}"));
        }
    }

    fn log(&self, line: &str) {
        let up = fs::read_to_string("/proc/uptime").unwrap_or_default();
        let up = up.split_whitespace().next().unwrap_or("?");
        let msg = format!("oneauto-storage: {line} {up}s\n");
        // One write is one kernel log record.
        let _ = OpenOptions::new().write(true).open("/dev/kmsg").and_then(|mut f| f.write_all(msg.as_bytes()));
    }

    fn mounts(&self) -> String {
        fs::read_to_string("/proc/self/mounts").unwrap_or_default()
    }

    fn read_sys(&self, path: &str) -> io::Result<String> {
        Ok(fs::read_to_string(format!("/sys/class/block/{path}"))?.trim().to_string())
    }

    fn write_sys(&self, path: &str, value: &str) -> io::Result<()> {
        fs::write(format!("/sys/class/block/{path}"), value)
    }
    fn usb_filesystems(&self) -> String {
        use std::io::Read;
        let mut s = String::new();
        let _ = File::open(crate::USB_FILESYSTEMS).and_then(|f| f.take(4096).read_to_string(&mut s));
        s
    }
    fn boot_disk(&self) -> Option<String> {
        let st = rustix::fs::stat("/").ok()?;
        let link = fs::read_link(format!("/sys/dev/block/{}:{}", rustix::fs::major(st.st_dev), rustix::fs::minor(st.st_dev))).ok()?;
        crate::policy::disk_of_link(&link.to_string_lossy()).or_else(|| crate::run::card_of(&self.mounts()))
    }
    fn format_asked(&self) -> bool {
        // Root's /run (0755): oneauto can make nothing here, so its being there at all is the maintainer's word.
        fs::symlink_metadata("/run/oneauto-format-media").is_ok()
    }
}
