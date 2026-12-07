// SPDX-License-Identifier: GPL-3.0-or-later
//! The media sources (R144): what `oneauto-storage` mounted under `/run/media`, found in
//! `/proc/self/mountinfo` and named from sysfs, and the helper's notes on drives it would not mount.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Read};
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::browse::{display_name, natural_cmp};

/// A mounted volume: `id` is its mount point's name (`internal`, `usb-<id>`), `bytes` its size (0 if unknown).
#[derive(Clone, Debug, PartialEq)]
pub struct Source {
    pub id: String,
    pub root: PathBuf,
    pub name: String,
    pub bytes: u64,
    pub removable: bool,
}

const MEDIA: &str = "/run/media";
/// The dashcam's drive (oneauto-storage's dashcam mount, under the folder's name): oneauto can write to it, so it is no
/// media source: never browsed, scanned into the library, resumed or offered on the Media screen. Only the Dashcam page
/// plays its clips, by this id, through [`dashcam_root`].
pub const DASHCAM: &str = "dashcam";

/// Where the dashcam page's clips are played from.
pub fn dashcam_root() -> PathBuf {
    Path::new(MEDIA).join(DASHCAM)
}
/// The notes the Media screen shows at most, and the bytes read of each.
const NOTES: usize = 8;
const NOTE_BYTES: u64 = 1024;

/// The volumes mounted directly under `/run/media`, internal first, then by name. `sys_block` is
/// `/sys/block`: USB names come from the disk's vendor and model, sizes from the mounted device.
pub fn sources(mountinfo: &str, sys_block: &Path) -> Vec<Source> {
    let mut found: Vec<Source> = Vec::new();
    for (root, dev) in mountinfo.lines().filter_map(mount) {
        let Some(id) = root.file_name().and_then(OsStr::to_str).map(str::to_string).filter(|id| id != DASHCAM) else { continue };
        let (disk, sectors) = size(sys_block, &dev);
        let internal = id == "internal";
        let name = if internal { "Internal storage".to_string() } else { usb_name(sys_block, &disk) };
        let s = Source { id, root, name, bytes: sectors * 512, removable: !internal };
        // The last mount on a point is the one seen there.
        match found.iter_mut().find(|f| f.root == s.root) {
            Some(f) => *f = s,
            None => found.push(s),
        }
    }
    found.sort_by(|a, b| a.removable.cmp(&b.removable).then_with(|| natural_cmp(&a.name, &b.name)).then_with(|| a.id.cmp(&b.id)));
    found
}

/// A mountinfo line's mount point, if directly under `/run/media`, and its device's name (`sda1`).
fn mount(line: &str) -> Option<(PathBuf, String)> {
    let fields: Vec<&str> = line.split(' ').collect();
    let point = PathBuf::from(OsString::from_vec(unescape(fields.get(4)?)));
    if point.parent() != Some(Path::new(MEDIA)) || point.file_name().is_none() {
        return None;
    }
    // After the optional fields: "-", the filesystem type, then the mount source.
    let dash = 6 + fields.iter().skip(6).position(|&f| f == "-")?;
    let source = String::from_utf8(unescape(fields.get(dash + 2)?)).ok()?;
    let dev = Path::new(&source).file_name()?.to_str()?.to_string();
    Some((point, dev))
}

/// Mountinfo's octal escapes (`\040` is a space); anything else stays as it is.
fn unescape(field: &str) -> Vec<u8> {
    let b = field.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let octal = b.get(i + 1..i + 4).filter(|d| b[i] == b'\\' && d.iter().all(|c| (b'0'..=b'7').contains(c)));
        match octal {
            Some(d) => {
                out.push(d.iter().fold(0u32, |v, c| v * 8 + u32::from(c - b'0')) as u8);
                i += 4;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    out
}

/// The device's disk (`sda` for `sda1`, `mmcblk0` for `mmcblk0p4`), and its size in 512-byte sectors (0 if unknown).
fn size(sys_block: &Path, dev: &str) -> (String, u64) {
    let read = |p: PathBuf| std::fs::read_to_string(p).ok().and_then(|s| s.trim().parse::<u64>().ok());
    if let Some(sectors) = read(sys_block.join(dev).join("size")) {
        return (dev.to_string(), sectors); // a whole disk, no partition table
    }
    let base = dev.trim_end_matches(|c: char| c.is_ascii_digit());
    let disk = base.strip_suffix('p').filter(|d| d.ends_with(|c: char| c.is_ascii_digit())).unwrap_or(base);
    (disk.to_string(), read(sys_block.join(disk).join(dev).join("size")).unwrap_or(0))
}

/// "Vendor Model" from the disk's sysfs, or "USB drive".
fn usb_name(sys_block: &Path, disk: &str) -> String {
    let field = |f: &str| std::fs::read(sys_block.join(disk).join("device").join(f)).map(|b| String::from_utf8_lossy(&b).trim().to_string()).unwrap_or_default();
    let name = format!("{} {}", field("vendor"), field("model"));
    match name.trim() {
        "" => "USB drive".to_string(),
        name => display_name(OsStr::new(name)),
    }
}

/// The helper's notes in `dir` (`/run/oneauto-late/storage/<dev>`), as "<dev>: <note>", by device, at most 8.
pub fn notes(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    // Regular files only: opening a FIFO would block. A dot file is the helper's note being written (`.<dev>.tmp`).
    let mut files: Vec<OsString> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()) && !e.file_name().as_encoded_bytes().starts_with(b"."))
        .map(|e| e.file_name())
        .collect();
    files.sort();
    files
        .iter()
        .filter_map(|name| {
            let mut text = Vec::new();
            File::open(dir.join(name)).ok()?.take(NOTE_BYTES).read_to_end(&mut text).ok()?;
            let text = String::from_utf8_lossy(&text);
            let text = text.trim();
            (!text.is_empty()).then(|| display_name(OsStr::new(&format!("{}: {text}", name.to_string_lossy()))))
        })
        .take(NOTES)
        .collect()
}

/// `/proc/self/mountinfo`, polled: the kernel flags each change of the mount table with POLLPRI.
pub struct MountWatch {
    file: File,
}

impl MountWatch {
    pub fn open() -> io::Result<Self> {
        Ok(Self { file: File::open("/proc/self/mountinfo")? })
    }

    /// True if the mount table changed since the last call (or the open), waiting up to `timeout` for it.
    pub fn changed(&mut self, timeout: Duration) -> bool {
        use rustix::event::{PollFd, PollFlags, poll};
        let timeout = rustix::time::Timespec { tv_sec: timeout.as_secs() as i64, tv_nsec: timeout.subsec_nanos().into() };
        let mut fds = [PollFd::new(&self.file, PollFlags::PRI)];
        poll(&mut fds, Some(&timeout)).is_ok_and(|n| n > 0) && fds[0].revents().intersects(PollFlags::PRI | PollFlags::ERR)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// M4 (cameras review): the dashcam's drive is mounted under /run/media and oneauto can write to it, so it is no
    /// media source (the library, browsing and resume never see it); its clips are played by the Dashcam page.
    #[test]
    fn the_dashcam_drive_is_no_source() {
        let info = "30 22 8:1 / /run/media/internal ro - exfat /dev/mmcblk0p4 ro\n\
                    31 22 8:17 / /run/media/usb-1234-abcd ro - vfat /dev/sdb1 ro\n\
                    32 22 8:33 / /run/media/dashcam rw - ext4 /dev/sdc1 rw\n";
        let ids: Vec<String> = sources(info, Path::new("/nonexistent")).into_iter().map(|s| s.id).collect();
        assert_eq!(ids, ["internal", "usb-1234-abcd"]);
        assert_eq!(dashcam_root(), Path::new("/run/media/dashcam"));
    }
}
