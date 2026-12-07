// SPDX-License-Identifier: GPL-3.0-or-later
//! The drive and the clips on it. A clip is `<stem>.ts` (the video), `<stem>.srt` (position and speed once a second, a
//! subtitle file any player shows) and, when protected, an empty `<stem>.keep`. A stem is `YYYYMMDD-HHMMSS` in UTC
//! (and `-N` if the clock gave the same second twice); nothing else is ever a clip, and a name from outside is checked
//! against that shape before it becomes a path.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Where the storage helper mounts the drive labelled OneAutoCam (read-write, nosuid, nodev, noexec).
pub const MOUNT: &str = "/run/media/dashcam";
/// The folder on it the clips are in (the helper makes it, owned by oneauto).
pub const DIR: &str = "OneAutoCam";
/// The most directory entries a scan looks at: the drive is the owner's but its contents are not trusted (millions of
/// names must not hold the thread or fill a list); 20,000 is about 200 hours of 30 s clips with their sidecars.
pub const SCAN_MAX: usize = 20_000;
/// The most a clip's video can hold (a 300 s segment at 12 Mbit/s with sound is under 0.5 GB). A file reporting more (a
/// sparse file, a damaged drive) counts as this, so no listing can make retention delete the clips around it.
pub const CLIP_MAX: u64 = 1 << 30;
/// The same for a sidecar (a line a second).
const SRT_MAX: u64 = 1 << 20;
/// Retention keeps this much of the drive free beyond the next segment, whatever the budget says.
pub const RESERVE: u64 = 256 << 20;

/// Where the storage helper (root) notes a drive labelled OneAutoCam that is plugged in and not paired: a line
/// `<dev> <FAT|ext4> <volume id> <bytes>`, in root's /run/oneauto-late.
pub const CANDIDATE: &str = "/run/oneauto-late/dashcam-candidate";

/// A drive labelled OneAutoCam that is plugged in but not paired: it is mounted read-only like any stick, and the page
/// offers "Use this drive".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub fs: String,
    pub size: u64,
}

/// The helper's note at `path`, if it is one (a file of root's: read bounded, and only the filesystem and size are used).
pub fn candidate(path: &Path) -> Option<Candidate> {
    use std::io::Read;
    let mut s = String::new();
    fs::File::open(path).ok()?.take(256).read_to_string(&mut s).ok()?;
    let mut f = s.split_whitespace();
    let (_dev, fs, _id, size) = (f.next()?, f.next()?, f.next()?, f.next()?);
    if !matches!(fs, "FAT" | "ext4") || f.next().is_some() {
        return None;
    }
    Some(Candidate { fs: fs.into(), size: size.parse().ok()? })
}

/// The drive, as the recorder sees it.
pub trait Drive {
    /// The clips' folder, if the drive is there and writable; none when no drive is plugged in (or it went away).
    fn root(&self) -> Option<PathBuf>;
    /// Free bytes on it.
    fn free(&self) -> Option<u64>;
}

/// The real drive: the helper's mount point.
pub struct UsbDrive {
    mount: PathBuf,
}

impl UsbDrive {
    pub fn real() -> UsbDrive {
        UsbDrive { mount: MOUNT.into() }
    }

    pub fn at(mount: impl Into<PathBuf>) -> UsbDrive {
        UsbDrive { mount: mount.into() }
    }
}

impl Drive for UsbDrive {
    fn root(&self) -> Option<PathBuf> {
        let root = self.mount.join(DIR);
        // A mount point and a folder it holds: an unplugged drive's mount is gone (the helper detaches it).
        let m = fs::metadata(&self.mount).ok()?;
        let p = fs::metadata(self.mount.parent()?).ok()?;
        use std::os::unix::fs::MetadataExt;
        (m.dev() != p.dev() && root.is_dir() && rustix::fs::access(&root, rustix::fs::Access::WRITE_OK).is_ok()).then_some(root)
    }

    fn free(&self) -> Option<u64> {
        let v = rustix::fs::statvfs(&self.mount).ok()?;
        Some(v.f_bavail.saturating_mul(v.f_frsize))
    }
}

/// `YYYYMMDD-HHMMSS` or with `-N`: the shape of a clip's stem.
pub fn valid_stem(s: &str) -> bool {
    let b = s.as_bytes();
    let (head, tail) = (b.get(..15), b.get(15..));
    head.is_some_and(|h| h[..8].iter().all(u8::is_ascii_digit) && h[8] == b'-' && h[9..].iter().all(u8::is_ascii_digit))
        && tail.is_some_and(|t| t.is_empty() || (t.len() <= 4 && t[0] == b'-' && t.len() > 1 && t[1..].iter().all(u8::is_ascii_digit)))
}

/// The stem for a time (UTC).
pub fn stem_for(unix: u64) -> String {
    let (y, mo, d, h, mi, s) = crate::civil(unix);
    format!("{y:04}{mo:02}{d:02}-{h:02}{mi:02}{s:02}")
}

/// The time a stem names (None for a shape that is not one).
pub fn stem_time(stem: &str) -> Option<u64> {
    if !valid_stem(stem) {
        return None;
    }
    let n = |r: std::ops::Range<usize>| stem[r].parse::<u32>().ok();
    let (y, mo, d) = (i64::from(n(0..4)?), n(4..6)?, n(6..8)?);
    let (h, mi, s) = (n(9..11)?, n(11..13)?, n(13..15)?);
    ((1..=12).contains(&mo) && (1..=31).contains(&d) && h < 24 && mi < 60 && s < 61).then(|| crate::unix(y, mo, d, h, mi, s))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Clip {
    pub stem: String,
    /// The video, the sidecar and the marker together.
    pub bytes: u64,
    pub protected: bool,
    /// When it started (from its name).
    pub start: u64,
    /// The newest write to it, for ordering when the names say little (a clock that was wrong at boot).
    pub modified: u64,
}

fn ts(root: &Path, stem: &str) -> PathBuf {
    root.join(format!("{stem}.ts"))
}
pub fn srt(root: &Path, stem: &str) -> PathBuf {
    root.join(format!("{stem}.srt"))
}
fn keep(root: &Path, stem: &str) -> PathBuf {
    root.join(format!("{stem}.keep"))
}

/// Whether the clip has its marker. An answer the drive cannot give (an I/O error) is "yes": a clip is never deleted
/// on the strength of a read that failed.
fn is_kept(root: &Path, stem: &str) -> bool {
    keep(root, stem).try_exists().unwrap_or(true)
}

/// The clips in `root`, oldest first (by the time of the last write, then name), from at most [`SCAN_MAX`] directory
/// entries, each counted at most [`CLIP_MAX`] bytes. Anything that is not a clip's file is left alone and uncounted.
pub fn list(root: &Path) -> Vec<Clip> {
    let Ok(dir) = fs::read_dir(root) else { return Vec::new() };
    let mut out: Vec<Clip> = Vec::new();
    for e in dir.flatten().take(SCAN_MAX) {
        let Some(name) = e.file_name().to_str().map(String::from) else { continue };
        let Some(stem) = name.strip_suffix(".ts") else { continue };
        let Some(start) = stem_time(stem) else { continue };
        let Ok(m) = e.metadata() else { continue };
        if !m.is_file() {
            continue;
        }
        let len = |p: PathBuf| fs::symlink_metadata(p).map_or(0, |m| m.len().min(SRT_MAX));
        let modified = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
        out.push(Clip { stem: stem.into(), bytes: m.len().min(CLIP_MAX) + len(srt(root, stem)), protected: is_kept(root, stem), start, modified });
    }
    out.sort_by(|a, b| (a.modified, &a.stem).cmp(&(b.modified, &b.stem)));
    out
}

pub fn protect(root: &Path, stem: &str) -> io::Result<()> {
    if !valid_stem(stem) {
        return Err(io::Error::new(io::ErrorKind::NotFound, "no such clip"));
    }
    // Made even before the video file exists: the recorder protects a segment the muxer has just named.
    fs::File::create(keep(root, stem))?.sync_all()
}

pub fn unprotect(root: &Path, stem: &str) -> io::Result<()> {
    if !valid_stem(stem) {
        return Err(io::Error::new(io::ErrorKind::NotFound, "no such clip"));
    }
    fs::remove_file(keep(root, stem)).or_else(|e| if e.kind() == io::ErrorKind::NotFound { Ok(()) } else { Err(e) })
}

/// Deletes a clip: video, sidecar and marker. A protected clip is only deleted when `force` (the owner chose Delete on
/// it); retention never does.
pub fn delete(root: &Path, stem: &str, force: bool) -> io::Result<()> {
    if !valid_stem(stem) {
        return Err(io::Error::new(io::ErrorKind::NotFound, "no such clip"));
    }
    if !force && is_kept(root, stem) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "protected"));
    }
    // The video last: a clip is listed by it, so a half-deleted one is not a clip with no sidecar.
    for p in [keep(root, stem), srt(root, stem), ts(root, stem)] {
        fs::remove_file(p).or_else(|e| if e.kind() == io::ErrorKind::NotFound { Ok(()) } else { Err(e) })?;
    }
    Ok(())
}

/// Appends to a sidecar and puts it on the drive.
pub fn append_synced(path: &Path, text: &str) -> io::Result<()> {
    use std::io::Write;
    let mut f = fs::OpenOptions::new().create(true).append(true).open(path)?;
    f.write_all(text.as_bytes())?;
    f.sync_data()
}

/// Puts what has been written to `path` on the drive (fdatasync): the last second of a recording is the most a power cut costs.
pub fn sync(path: &Path) -> io::Result<()> {
    fs::File::open(path)?.sync_data()
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Made {
    pub deleted: Vec<String>,
    /// The budget or the free space still falls short with only protected clips (or the current one) left to delete.
    pub full: bool,
}

/// Makes room: deletes the oldest unprotected clips (never `current`, nor any clip modified after it) until what the
/// folder holds plus `need` (the next segment) is within `cap`, and the drive keeps [`RESERVE`] free beyond `need`.
pub fn make_room(root: &Path, cap: u64, free: Option<u64>, need: u64, current: Option<&str>) -> Made {
    let clips = list(root);
    let mut total: u64 = clips.iter().map(|c| c.bytes).sum();
    let mut free = free;
    let mut out = Made::default();
    let short = |total: u64, free: Option<u64>| total + need > cap || free.is_some_and(|f| f < RESERVE + need);
    let cur_at = current.and_then(|c| clips.iter().position(|x| x.stem == c)).unwrap_or(clips.len());
    for (i, c) in clips.iter().enumerate() {
        if !short(total, free) {
            break;
        }
        if c.protected || i >= cur_at {
            continue;
        }
        if delete(root, &c.stem, false).is_ok() {
            total = total.saturating_sub(c.bytes);
            free = free.map(|f| f + c.bytes);
            out.deleted.push(c.stem.clone());
        }
    }
    out.full = short(total, free);
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A fresh folder under the system's temp, removed at the end of the test by hand.
    pub fn tmp(tag: &str) -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let d = std::env::temp_dir().join(format!("oneauto-dashcam-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    /// A clip of `n` bytes whose last write was `age` seconds after the epoch (so order is by age).
    pub fn clip(root: &Path, stem: &str, n: usize, age: u64, kept: bool) {
        let p = ts(root, stem);
        // Sparse: the tests hold gigabytes of clips without writing them.
        let f = fs::File::create(&p).unwrap();
        f.set_len(n as u64).unwrap();
        f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(age)).unwrap();
        if kept {
            fs::write(keep(root, stem), b"").unwrap();
        }
    }

    #[test]
    fn stems_are_a_time_or_nothing() {
        assert_eq!(stem_for(1_796_292_300), "20261203-100500");
        assert_eq!(stem_time("20261203-100500"), Some(1_796_292_300));
        assert_eq!(stem_time("20261203-100500-2"), Some(1_796_292_300));
        for bad in ["", "x", "../etc/passwd", "20261203-100500/..", "20261303-100500", "20261203-250000", "20261203-100500-", "20261203-100500-12345", "20261203_100500", "2026120a-100500", "20261203-100500.ts"] {
            assert_eq!(stem_time(bad), None, "{bad:?}");
            assert!(valid_stem(bad) || (protect(Path::new("/nonexistent"), bad).is_err() && delete(Path::new("/nonexistent"), bad, true).is_err()));
        }
    }

    #[test]
    fn listing_counts_a_clips_files_and_ignores_the_rest() {
        let d = tmp("list");
        clip(&d, "20261203-100000", 1000, 10, false);
        clip(&d, "20261203-100100", 2000, 20, true);
        fs::write(srt(&d, "20261203-100000"), vec![b'x'; 50]).unwrap();
        fs::write(d.join("notes.txt"), "x").unwrap();
        fs::write(d.join("20261203-100200.srt"), "orphan").unwrap();
        fs::create_dir(d.join("20261203-100300.ts")).unwrap();
        let l = list(&d);
        assert_eq!(l.iter().map(|c| (c.stem.as_str(), c.bytes, c.protected)).collect::<Vec<_>>(), [("20261203-100000", 1050, false), ("20261203-100100", 2000, true)]);
        assert!(list(&d.join("missing")).is_empty());
        let _ = fs::remove_dir_all(d);
    }

    /// M7 of the cameras review: a drive is not trusted. A sparse file reporting terabytes counts as one clip's most, so
    /// retention cannot be tricked into deleting the clips around it; a folder of millions of names is read only so far.
    #[test]
    fn a_hostile_drive_cannot_make_retention_delete_everything() {
        let d = tmp("hostile");
        clip(&d, "20261203-100000", 1 << 41, 1, false); // 2 TiB, sparse
        clip(&d, "20261203-100100", 1000, 2, false);
        clip(&d, "20261203-100200", 1000, 3, false);
        assert_eq!(list(&d)[0].bytes, CLIP_MAX);
        // A 32 GB budget holds all three: nothing is deleted.
        assert!(make_room(&d, 32 << 30, None, 1000, Some("20261203-100200")).deleted.is_empty());
        let _ = fs::remove_dir_all(&d);
        let d = tmp("many");
        for i in 0..SCAN_MAX as u64 + 50 {
            fs::File::create(d.join(format!("{}.ts", stem_for(1_796_292_300 + i)))).unwrap();
        }
        assert_eq!(list(&d).len(), SCAN_MAX, "bounded by the entries looked at, not by what is there");
        let _ = fs::remove_dir_all(d);
    }

    /// M9: a marker that cannot be looked for (the drive's I/O error: here a path under a file) counts as there.
    #[test]
    fn an_unreadable_marker_protects_the_clip() {
        let d = tmp("eio");
        let file = d.join("not-a-folder");
        fs::write(&file, "x").unwrap();
        assert!(is_kept(&file, "20261203-100000"), "ENOTDIR is not 'no marker'");
        assert_eq!(delete(&file, "20261203-100000", false).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        assert!(!is_kept(&d, "20261203-100000"), "a clean 'not found' is still unprotected");
        let _ = fs::remove_dir_all(d);
    }

    #[test]
    fn protect_and_delete_follow_the_policy() {
        let d = tmp("policy");
        clip(&d, "20261203-100000", 10, 1, false);
        fs::write(srt(&d, "20261203-100000"), "s").unwrap();
        protect(&d, "20261203-100000").unwrap();
        assert!(list(&d)[0].protected);
        assert_eq!(delete(&d, "20261203-100000", false).unwrap_err().kind(), io::ErrorKind::PermissionDenied, "retention may not");
        unprotect(&d, "20261203-100000").unwrap();
        unprotect(&d, "20261203-100000").unwrap();
        protect(&d, "20261203-100000").unwrap();
        delete(&d, "20261203-100000", true).unwrap();
        assert!(fs::read_dir(&d).unwrap().next().is_none(), "video, sidecar and marker all gone");
        let _ = fs::remove_dir_all(d);
    }

    #[test]
    fn room_is_made_from_the_oldest_unprotected_and_never_the_current() {
        let d = tmp("room");
        // Five clips of 100 bytes, the second protected, the fifth the one being written.
        for (i, s) in ["20261203-100000", "20261203-100100", "20261203-100200", "20261203-100300", "20261203-100400"].iter().enumerate() {
            clip(&d, s, 100, 10 + i as u64, i == 1);
        }
        // Budget 450: 500 held + 100 needed is 600, so 150 over: two clips go (the first and the third).
        let m = make_room(&d, 450, None, 100, Some("20261203-100400"));
        assert_eq!(m.deleted, ["20261203-100000", "20261203-100200"]);
        // 300 held + 100 = 400, within 450.
        assert!(!m.full);
        // A budget no deletion can meet (the protected and the current stay): full.
        let m = make_room(&d, 150, None, 100, Some("20261203-100400"));
        assert_eq!(m.deleted, ["20261203-100300"]);
        assert!(m.full);
        assert_eq!(list(&d).iter().map(|c| c.stem.as_str()).collect::<Vec<_>>(), ["20261203-100100", "20261203-100400"]);
        let _ = fs::remove_dir_all(d);
    }

    #[test]
    fn a_nearly_full_drive_is_cleared_by_free_space_not_only_by_the_budget() {
        let d = tmp("free");
        clip(&d, "20261203-100000", 1000, 1, false);
        clip(&d, "20261203-100100", 1000, 2, false);
        clip(&d, "20261203-100200", 1000, 3, false);
        // Plenty of budget, but the drive is 1500 bytes short of RESERVE+need: two clips must go.
        let free = RESERVE + 100 - 1500;
        let m = make_room(&d, 1 << 40, Some(free), 100, Some("20261203-100200"));
        assert_eq!(m.deleted.len(), 2);
        assert!(!m.full);
        let _ = fs::remove_dir_all(d);
    }
}
