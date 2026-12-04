// SPDX-License-Identifier: GPL-3.0-or-later
//! Where a download lands (docs/design/ota-design.md D4 and section 4a).
//!
//! The data partition (p5, journaled ext4, 128 MB) is the default and stays the default: today's bundle is 46-52 MB and
//! fits. When it does not (a larger bundle one day), and only when the owner turned `[update] stage_on_media` on, the
//! download may go to the media partition (p4, exFAT, no journal, read-only by design) through a short write window:
//!
//! 1. the root helper remounts p4 read-write and makes ONE directory (`oneauto-update/`) OneAuto's own (`Media::open`);
//! 2. the ordinary resumable download runs there, with its mandatory SHA-256 over the whole file before the final name
//!    exists (`download::download`, unchanged);
//! 3. the directory is fsynced, the window is closed in every case, error or not (`Closing`), p4 is read-only again;
//! 4. the file is hashed once more from the read-only mount: a bundle the card did not keep faithfully is refused.
//!
//! A power cut inside the window leaves, at worst, a `.part` file in `oneauto-update/` (the next try resumes it) and
//! exFAT's "dirty" flag; the final `oneauto.oaupd` never exists unless step 2 passed, and the music files are never
//! written (the window is one directory, one file at a time). Nothing needs a new partition: layout changes for new
//! images (a raw staging partition, design 4a) are optional and not needed by this path.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use crate::download::{self, DlError, Fetch, Want};

/// What the media partition's write window needs from the system (the root helper's `stage-open` and `stage-close`).
pub trait Media {
    /// Make p4 writable for one directory and return it. Must fail (not hang) when the partition is missing or not
    /// exFAT/FAT, or the helper is absent.
    fn open(&self) -> io::Result<PathBuf>;
    /// p4 read-only again, after a sync. Called exactly once per `open`, on every path.
    fn close(&self) -> io::Result<()>;
}

/// The media partition's free space, asked inside the window, with the directory it is asked of.
pub type MediaFree<'a> = &'a dyn Fn(&Path) -> io::Result<u64>;

/// Where the file ended up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Staged {
    Data(PathBuf),
    Media(PathBuf),
}

impl Staged {
    pub fn path(&self) -> &Path {
        match self {
            Staged::Data(p) | Staged::Media(p) => p,
        }
    }
}

/// Closes the window when dropped, even on a panic or an early return: the window must never outlive the download.
struct Closing<'a>(&'a dyn Media, bool);

impl Drop for Closing<'_> {
    fn drop(&mut self) {
        if !self.1 {
            let _ = self.0.close();
        }
    }
}

fn fsync_dir(d: &Path) -> io::Result<()> {
    std::fs::File::open(d)?.sync_all()
}

fn sha_matches(p: &Path, want: &[u8; 32], size: u64) -> bool {
    let Ok(m) = std::fs::symlink_metadata(p) else { return false };
    if !m.is_file() || m.len() != size {
        return false;
    }
    let Ok(mut f) = oneauto_data::open(p, std::fs::OpenOptions::new().read(true)) else { return false };
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match io::Read::read(&mut f, &mut buf) {
            Ok(0) => return ctx.finish().as_ref() == want,
            Ok(n) => ctx.update(&buf[..n]),
            Err(_) => return false,
        }
    }
}

/// Downloads `w`: to `data` when it has room for it (as before), else, with `media` given, through the write window.
/// `data_free` and `media_free` give the free bytes of each place (the second is asked inside the window).
#[allow(clippy::too_many_arguments)]
pub fn stage(
    fetch: &dyn Fetch,
    w: &Want,
    data: &Path,
    data_free: &dyn Fn() -> io::Result<u64>,
    media: Option<(&dyn Media, MediaFree)>,
    progress: &mut dyn FnMut(u64, u64),
    cancel: &AtomicBool,
    sleep: &mut dyn FnMut(Duration),
) -> Result<Staged, DlError> {
    let first = download::download(fetch, w, data, data_free, progress, cancel, sleep);
    let (Err(DlError::NoRoom { .. }), Some((m, free))) = (&first, media) else {
        return first.map(Staged::Data);
    };
    let dir = m.open().map_err(|e| DlError::Io(format!("the music partition can't be opened for the download: {e}")))?;
    let mut guard = Closing(m, false);
    let r = download::download(fetch, w, &dir, || free(&dir), progress, cancel, sleep);
    let done = r?;
    fsync_dir(&dir)?;
    guard.1 = true;
    m.close().map_err(|e| DlError::Io(format!("the music partition could not be made read-only again: {e}")))?;
    // Mandatory: what the read-only mount serves is what the index promised.
    if !sha_matches(&done, &w.sha256, w.size) {
        return Err(DlError::Hash);
    }
    Ok(Staged::Media(done))
}
