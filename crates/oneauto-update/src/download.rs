// SPDX-License-Identifier: GPL-3.0-or-later
//! The check and the download (docs/design/ota-design.md §4 steps 1-2), in OneAuto, unprivileged. Tier 3: only when the
//! owner checks, or once a boot with `update_check = "notify"` once the internet is reachable.
//!
//! seam(net): `Fetch` is the shared HTTPS fetch the `net` branch builds (certificates checked against the image's CA
//! bundle, HTTPS only, at most 5 redirects, a size limit). GitHub's stable index URL redirects twice, to
//! `release-assets.githubusercontent.com`, whose signed URLs expire: so every attempt starts at the stable URL again,
//! and nothing here stores a redirected one. `FileFetch` serves `file://` URLs (a drive, the tests).

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::Duration;

use crate::format::hex;
use crate::index::{self, Index, MAX_INDEX};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchError {
    /// A definite answer: HTTP 4xx, a range the server ignored, a scheme or host refused. No retry.
    Refused(String),
    /// The network dropped or timed out: worth another try after a pause.
    Network(String),
}

pub trait Fetch {
    /// Whether the internet is reachable now (the `net` branch's check).
    fn reachable(&self) -> bool;
    /// GET `url`, its body from byte `from` (a `Range` request when above 0), into `out`, at most `limit` bytes.
    /// The bytes written. A server that answers a range request with the whole body is `Refused`; a body cut short
    /// is `Network`.
    fn get(&self, url: &str, from: u64, limit: u64, out: &mut dyn Write) -> Result<u64, FetchError>;
}

/// `file://` URLs: an index or a bundle on a drive, and the tests.
pub struct FileFetch;

impl Fetch for FileFetch {
    fn reachable(&self) -> bool {
        true
    }

    fn get(&self, url: &str, from: u64, limit: u64, out: &mut dyn Write) -> Result<u64, FetchError> {
        let path = url.strip_prefix("file://").ok_or_else(|| FetchError::Refused(format!("not a file URL: {url}")))?;
        let mut f = oneauto_data::open(Path::new(path), OpenOptions::new().read(true)).map_err(|e| FetchError::Refused(format!("{path}: {e}")))?;
        f.seek(SeekFrom::Start(from)).map_err(|e| FetchError::Refused(e.to_string()))?;
        io::copy(&mut f.take(limit), out).map_err(|e| FetchError::Network(e.to_string()))
    }
}

/// Why a check found nothing to offer, in the maintainer's words.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CheckError {
    /// A private repository answers 404 without a token (design D7): the same as nothing published.
    #[error("Updates aren't published yet, or the update address is wrong ({0})")]
    NotPublished(String),
    #[error("OneAuto couldn't reach the update server ({0})")]
    Unreachable(String),
    #[error("The update server sent a file that isn't a signed OneAuto index")]
    BadIndex,
}

/// Fetches and checks the index at `url`: one try (the maintainer checks again).
pub fn check_index(fetch: &dyn Fetch, url: &str, keys: &[[u8; 32]]) -> Result<Index, CheckError> {
    let mut buf = Vec::new();
    match fetch.get(url, 0, MAX_INDEX + 1, &mut buf) {
        Err(FetchError::Refused(w)) => Err(CheckError::NotPublished(w)),
        Err(FetchError::Network(w)) => Err(CheckError::Unreachable(w)),
        Ok(_) => index::parse(&buf, keys).map_err(|_| CheckError::BadIndex),
    }
}

/// What to download: from the index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Want {
    pub url: String,
    pub size: u64,
    pub sha256: [u8; 32],
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DlError {
    #[error("not enough room on the card's data partition: {} MB needed, {} MB free. The card's music partition and a USB stick have room: copy the .oaupd file there from a computer and tap Check again", need >> 20, free >> 20)]
    NoRoom { need: u64, free: u64 },
    #[error("the update server refused: {0}")]
    Refused(String),
    #[error("the connection kept dropping: {0}")]
    Network(String),
    #[error("the download doesn't match the index's SHA-256")]
    Hash,
    #[error("stopped")]
    Cancelled,
    #[error("{0}")]
    Io(String),
}

impl From<io::Error> for DlError {
    fn from(e: io::Error) -> Self {
        DlError::Io(e.to_string())
    }
}

/// Free room left on the data partition beside a download: settings, the log and the library still need to save.
pub const RESERVE: u64 = 16 << 20;
const TRIES: u32 = 8;
pub const NAME: &str = "oneauto.oaupd";

/// The pause before try `n + 1` (after `n` failures): 2 s doubling, at most 60 s.
fn backoff(n: u32) -> Duration {
    Duration::from_secs((2u64 << (n - 1).min(5)).min(60))
}

/// Bytes `get` writes: appended to the part, never past `left`, counted for the progress, stopped by `cancel`.
struct Sink<'a> {
    file: &'a mut File,
    left: u64,
    done: u64,
    total: u64,
    over: bool,
    progress: &'a mut dyn FnMut(u64, u64),
    cancel: &'a AtomicBool,
}

impl Write for Sink<'_> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        if self.cancel.load(Relaxed) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "stopped"));
        }
        if b.len() as u64 > self.left {
            self.over = true;
            return Err(io::Error::other("longer than the index says"));
        }
        self.file.write_all(b)?;
        (self.left, self.done) = (self.left - b.len() as u64, self.done + b.len() as u64);
        (self.progress)(self.done, self.total);
        Ok(b.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn sha256_file(p: &Path) -> io::Result<[u8; 32]> {
    let mut f = oneauto_data::open(p, OpenOptions::new().read(true))?;
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match f.read(&mut buf)? {
            0 => return Ok(ctx.finish().as_ref().try_into().expect("32 bytes")),
            n => ctx.update(&buf[..n]),
        }
    }
}

/// Downloads `w` into `dir` as `oneauto.oaupd`, resuming a part an earlier try or boot left (its note,
/// `oneauto.oaupd.want`, names the bundle it is), only with `free()` at least what is missing plus `RESERVE`, and
/// checks the whole file against the index's SHA-256. At most 8 tries, each after a longer pause; a definite refusal
/// ends them. A cancelled or failed download keeps its part for the next time; a wrong hash keeps nothing.
pub fn download(
    fetch: &dyn Fetch,
    w: &Want,
    dir: &Path,
    free: impl Fn() -> io::Result<u64>,
    progress: &mut dyn FnMut(u64, u64),
    cancel: &AtomicBool,
    sleep: &mut dyn FnMut(Duration),
) -> Result<PathBuf, DlError> {
    let (done, part, note) = (dir.join(NAME), dir.join(format!("{NAME}.part")), dir.join(format!("{NAME}.want")));
    let said = format!("{} {}\n", hex(&w.sha256), w.size);
    let known = oneauto_data::read_text(&note, 128).ok().is_some_and(|n| n == said);
    if known && std::fs::symlink_metadata(&done).is_ok_and(|m| m.is_file() && m.len() == w.size) {
        return Ok(done);
    }
    if !known {
        for p in [&done, &part, &note] {
            let _ = std::fs::remove_file(p);
        }
        oneauto_data::write_atomic(&note, said.as_bytes())?;
    }
    let mut file = oneauto_data::open_or_aside(&part, OpenOptions::new().append(true).create(true))?;
    let mut have = file.metadata()?.len();
    if have > w.size {
        file.set_len(0)?;
        have = 0;
    }
    let need = w.size - have + RESERVE;
    let mut room = free()?;
    if room < need {
        // Other bundles here (an earlier version's, or one copied in by hand as update.oaupd) only take room.
        for e in std::fs::read_dir(dir)?.flatten() {
            let p = e.path();
            if p != done && p.extension().is_some_and(|x| x == "oaupd") && e.file_type().is_ok_and(|t| t.is_file()) {
                let _ = std::fs::remove_file(&p);
            }
        }
        room = free()?;
    }
    if room < need {
        return Err(DlError::NoRoom { need, free: room });
    }
    let (mut failures, mut restarted) = (0, false);
    while have < w.size {
        if cancel.load(Relaxed) {
            return Err(DlError::Cancelled);
        }
        let mut sink = Sink { file: &mut file, left: w.size - have, done: have, total: w.size, over: false, progress: &mut *progress, cancel };
        let r = fetch.get(&w.url, have, w.size - have, &mut sink);
        let over = sink.over;
        file.sync_data()?;
        have = file.metadata()?.len();
        match r {
            _ if cancel.load(Relaxed) => return Err(DlError::Cancelled),
            _ if over => return Err(DlError::Refused("the server sent more than the index says".into())),
            Ok(_) if have >= w.size => {}
            // A server that ignored the range: start once more from the beginning.
            Err(FetchError::Refused(_)) if have > 0 && !restarted => {
                (restarted, have) = (true, 0);
                file.set_len(0)?;
            }
            Err(FetchError::Refused(why)) => return Err(DlError::Refused(why)),
            Ok(_) | Err(FetchError::Network(_)) => {
                failures += 1;
                if failures >= TRIES {
                    let why = match r {
                        Err(FetchError::Network(w)) => w,
                        _ => "the body ended early".into(),
                    };
                    return Err(DlError::Network(why));
                }
                sleep(backoff(failures));
            }
        }
    }
    drop(file);
    if sha256_file(&part)? != w.sha256 {
        let _ = std::fs::remove_file(&part);
        let _ = std::fs::remove_file(&note);
        return Err(DlError::Hash);
    }
    oneauto_data::rename_or_aside(&part, &done)?;
    Ok(done)
}

/// Free bytes for an unprivileged writer on the filesystem holding `dir`.
pub fn free_space(dir: &Path) -> io::Result<u64> {
    let s = rustix::fs::statvfs(dir)?;
    Ok(s.f_bavail.saturating_mul(s.f_frsize))
}
