// SPDX-License-Identifier: GPL-3.0-or-later
//! Files on the data partition (p5), for every crate of OneAuto's that has one (`oneauto::the data partition` is this crate). Its root
//! is oneauto's own, so a OneAuto compromised once could leave a FIFO, a link or a directory where a file should be,
//! for every boot after (security review R-I2, P-I3). Here no open waits (O_NONBLOCK: a FIFO with no writer fails at
//! once), none follows a link at the last component (O_NOFOLLOW), only a regular file is taken (fstat), reads are
//! capped, and a write's temp file is made new (O_EXCL), never reopened. A directory where a file or its temp file goes
//! (which unlink and rename refuse) is renamed aside and the write tried again (re-review F-M2), so a planted one can't
//! stop the saves for good.

#[cfg(target_os = "linux")]
pub mod sandbox;

use std::fs::{File, OpenOptions};
use std::io::{Error, ErrorKind, Read, Result, Write};
use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rustix::fs::OFlags;

/// `opts` on `path`, with no wait and no link followed; anything but a regular file is an error.
pub fn open(path: &Path, opts: &mut OpenOptions) -> Result<File> {
    let f = opts.custom_flags((OFlags::NONBLOCK | OFlags::NOFOLLOW).bits() as i32).open(path)?;
    if !f.metadata()?.is_file() {
        return Err(Error::new(ErrorKind::InvalidInput, "not a regular file"));
    }
    Ok(f)
}

/// `open`, and when what is at `path` is what oneauto could plant instead of the file (a directory, FIFO, link or
/// socket), that renamed aside and the open tried once more: for a file that is opened, not replaced, such as a log. A
/// device node (which oneauto can't make) is only refused.
pub fn open_or_aside(path: &Path, opts: &mut OpenOptions) -> Result<File> {
    let planted = |m: std::fs::Metadata| {
        let t = m.file_type();
        !t.is_file() && !t.is_block_device() && !t.is_char_device()
    };
    match open(path, opts) {
        Err(_) if std::fs::symlink_metadata(path).is_ok_and(planted) => {
            aside(path)?;
            open(path, opts)
        }
        r => r,
    }
}

/// Renames what is at `path` to `<path>.junk.<nanoseconds>`: one rename, which never opens, follows or walks it (a
/// tree of any depth costs the same), so it can't block or take long. A name already there is not reused. The new name.
pub fn aside(path: &Path) -> Result<PathBuf> {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    for n in nanos..nanos + 8 {
        let mut to = path.as_os_str().to_owned();
        to.push(format!(".junk.{n}"));
        let to = PathBuf::from(to);
        if std::fs::symlink_metadata(&to).is_err() {
            std::fs::rename(path, &to)?;
            return Ok(to);
        }
    }
    Err(Error::new(ErrorKind::AlreadyExists, "no free name to move it aside"))
}

/// `rename(from, to)`; when a directory is at `to` (planted: rename refuses it), that is renamed aside first.
pub fn rename_or_aside(from: &Path, to: &Path) -> Result<()> {
    match std::fs::rename(from, to) {
        Err(_) if is_dir(to) => {
            aside(to)?;
            std::fs::rename(from, to)
        }
        r => r,
    }
}

fn is_dir(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir())
}

/// The whole file, if it is a regular file of at most `max` bytes.
pub fn read(path: &Path, max: u64) -> Result<Vec<u8>> {
    let f = open(path, OpenOptions::new().read(true))?;
    let too_big = |len: u64| Error::new(ErrorKind::InvalidData, format!("{len} bytes, over the {max}-byte cap"));
    let len = f.metadata()?.len();
    if len > max {
        return Err(too_big(len));
    }
    let mut buf = Vec::new();
    f.take(max + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > max {
        return Err(too_big(buf.len() as u64)); // it grew since the fstat
    }
    Ok(buf)
}

/// `read`, as UTF-8.
pub fn read_text(path: &Path, max: u64) -> Result<String> {
    String::from_utf8(read(path, max)?).map_err(|_| Error::new(ErrorKind::InvalidData, "not UTF-8"))
}

/// A temp file beside `path`, fsync, rename over `path`, fsync the directory (G6: a power cut leaves the old file or
/// the new one, never a mix). Whatever was at the temp path is unlinked first, and the new one is made with O_EXCL,
/// so a FIFO or a link planted there is never opened. A directory at the temp path or at `path` is renamed aside.
pub fn write_atomic(path: &Path, body: &[u8]) -> Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    match std::fs::remove_file(&tmp) {
        Err(_) if is_dir(&tmp) => {
            aside(&tmp)?;
        }
        Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let mut f = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
    f.write_all(body)?;
    f.sync_all()?;
    drop(f);
    rename_or_aside(&tmp, path)?;
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    File::open(dir)?.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustix::fs::{CWD, FileType, Mode, mknodat};
    use std::sync::mpsc;
    use std::time::Duration;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("oneauto-data-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn fifo(p: &Path) {
        mknodat(CWD, p, FileType::Fifo, Mode::from_raw_mode(0o600), 0).unwrap();
    }

    /// `f` on its own thread, which must answer within 2 s: a blocked open fails the test instead of hanging it.
    fn quick<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || tx.send(f()));
        rx.recv_timeout(Duration::from_secs(2)).expect("blocked")
    }

    #[test]
    fn reads_a_regular_file_and_nothing_else() {
        let d = dir("read");
        let file = d.join("f");
        std::fs::write(&file, "abc").unwrap();
        assert_eq!(read_text(&file, 3).unwrap(), "abc");
        assert!(read(&file, 2).unwrap_err().to_string().contains("cap"));
        assert_eq!(read(&d.join("missing"), 9).unwrap_err().kind(), ErrorKind::NotFound);
        fifo(&d.join("fifo"));
        std::os::unix::fs::symlink(&file, d.join("link")).unwrap();
        std::os::unix::fs::symlink("/dev/zero", d.join("devlink")).unwrap();
        std::fs::create_dir(d.join("dir")).unwrap();
        for bad in ["fifo", "link", "devlink", "dir"] {
            let p = d.join(bad);
            assert!(quick(move || read(&p, 64)).is_err(), "{bad}");
        }
        std::fs::write(d.join("bin"), [0xff, 0xfe]).unwrap();
        assert!(read_text(&d.join("bin"), 9).is_err());
    }

    #[test]
    fn writes_past_whatever_was_planted_at_the_temp_path() {
        let d = dir("write");
        let target = d.join("t.toml");
        let tmp = d.join("t.toml.tmp");
        let outside = d.join("outside");
        std::fs::write(&outside, "keep").unwrap();
        for plant in ["fifo", "link"] {
            match plant {
                "fifo" => fifo(&tmp),
                _ => std::os::unix::fs::symlink(&outside, &tmp).unwrap(),
            }
            let t = target.clone();
            quick(move || write_atomic(&t, b"new")).unwrap();
            assert_eq!(std::fs::read(&target).unwrap(), b"new", "{plant}");
            assert!(!tmp.exists(), "{plant}");
        }
        assert_eq!(std::fs::read(&outside).unwrap(), b"keep", "the link's target untouched");
        // A FIFO at the file itself is replaced by the rename, never opened.
        let _ = std::fs::remove_file(&target);
        fifo(&target);
        let t = target.clone();
        quick(move || write_atomic(&t, b"x")).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"x");
    }

    /// Re-review F-M2: a directory (with a tree in it) at the temp path or at the file is moved aside whole, and the
    /// save goes through; nothing in the tree is touched.
    #[test]
    fn a_planted_directory_is_moved_aside_and_the_save_goes_through() {
        let d = dir("aside");
        let target = d.join("t.toml");
        let tmp = d.join("t.toml.tmp");
        for at in [&tmp, &target] {
            let _ = std::fs::remove_file(at); // the first round's save left the file
            std::fs::create_dir_all(at.join("a/b/c")).unwrap();
            std::fs::write(at.join("a/b/c/f"), "planted").unwrap();
            let t = target.clone();
            quick(move || write_atomic(&t, b"new")).unwrap();
            assert_eq!(std::fs::read(&target).unwrap(), b"new", "{}", at.display());
            assert!(!tmp.exists());
        }
        let junk: Vec<_> = std::fs::read_dir(&d).unwrap().flatten().map(|e| e.file_name().into_string().unwrap()).filter(|n| n.contains(".junk.")).collect();
        assert_eq!(junk.len(), 2, "{junk:?}");
        for j in &junk {
            assert_eq!(std::fs::read(d.join(j).join("a/b/c/f")).unwrap(), b"planted", "{j}: the tree moved whole");
        }
        // The next save needs nothing moved.
        write_atomic(&target, b"again").unwrap();
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 3);
    }

    /// A log's open: a directory, FIFO or link at it is moved aside, and the file opened; a regular file is kept.
    #[test]
    fn open_or_aside_takes_the_path_back() {
        let d = dir("open");
        let log = d.join("log");
        let outside = d.join("outside");
        std::fs::write(&outside, "keep").unwrap();
        for plant in ["dir", "fifo", "link"] {
            match plant {
                "dir" => std::fs::create_dir(&log).unwrap(),
                "fifo" => fifo(&log),
                _ => std::os::unix::fs::symlink(&outside, &log).unwrap(),
            }
            let l = log.clone();
            let mut f = quick(move || open_or_aside(&l, OpenOptions::new().create(true).append(true))).unwrap();
            f.write_all(plant.as_bytes()).unwrap();
            assert_eq!(std::fs::read(&log).unwrap(), plant.as_bytes(), "{plant}");
            std::fs::remove_file(&log).unwrap();
        }
        assert_eq!(std::fs::read(&outside).unwrap(), b"keep", "the link's target untouched");
        std::fs::write(&log, "old").unwrap();
        let mut f = open_or_aside(&log, OpenOptions::new().create(true).append(true)).unwrap();
        f.write_all(b"+").unwrap();
        assert_eq!(std::fs::read(&log).unwrap(), b"old+");
    }
}
