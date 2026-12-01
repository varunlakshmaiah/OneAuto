//! Update files on a mounted drive (docs/design/ota-design.md §6): USB, or the internal media partition, both mounted
//! read-only by root's storage helper under /run/media/. Tier 3: OneAuto scans only when the maintainer checks. This is a
//! filter for what to offer; the root helper checks the file again itself (install::admit).

use std::fs::{self, File};
use std::path::{Path, PathBuf};

use crate::format::{Release, read_header};

/// Entries looked at per directory, and update files opened per directory: a drive full of files stays cheap.
const MAX_ENTRIES: usize = 256;
const MAX_OPENED: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub path: PathBuf,
    pub release: Release,
}

/// The newest update for `running` in the top directories of `dirs`: `*.oaupd` in any case, regular files only (no
/// links, no FIFOs), not macOS's `._*` AppleDouble files, signed by a key in `keys`, exactly as long as the manifest
/// says, of the running kind, newer, and installable over it (`from`). Reads at most 16 KiB of each file it opens.
pub fn scan(dirs: &[&Path], keys: &[[u8; 32]], running: &Release) -> Option<Found> {
    let mut best: Option<Found> = None;
    for dir in dirs {
        let Ok(entries) = fs::read_dir(dir) else { continue };
        let candidates = entries.take(MAX_ENTRIES).filter_map(Result::ok).filter(|e| {
            let name = e.file_name().to_string_lossy().to_ascii_lowercase();
            !name.starts_with('.') && name.ends_with(".oaupd") && e.file_type().is_ok_and(|t| t.is_file())
        });
        for e in candidates.take(MAX_OPENED) {
            let Some(r) = release_of(&e.path(), keys) else { continue };
            let fits = r.kind == running.kind && r.version > running.version && r.from <= running.version;
            if fits && best.as_ref().is_none_or(|b| r.version > b.release.version) {
                best = Some(Found { path: e.path(), release: r });
            }
        }
    }
    best
}

fn release_of(path: &Path, keys: &[[u8; 32]]) -> Option<Release> {
    // L5: non-blocking, no link, then a regular file checked on the open file (a drive's directory entry can lie).
    let mut f = oneauto_data::open(path, File::options().read(true)).ok()?;
    let len = f.metadata().ok()?.len();
    let h = read_header(&mut f, keys).ok()?;
    (h.len + h.manifest.payload_len() == len).then_some(h.manifest.release)
}

#[cfg(test)]
mod tests {
    /// L5 (security review 0.10.0): an ext4 directory entry can say "regular file" for a FIFO: the file is opened
    /// non-blocking and checked itself, so the update check never hangs on it.
    #[test]
    fn a_fifo_never_hangs_the_check() {
        let d = std::env::temp_dir().join(format!("oneauto-source-fifo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let fifo = d.join("x.oaupd");
        rustix::fs::mknodat(rustix::fs::CWD, &fifo, rustix::fs::FileType::Fifo, rustix::fs::Mode::from_raw_mode(0o600), 0).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(super::release_of(&fifo, &[]).is_none()));
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(3)), Ok(true), "the check hung on a FIFO");
    }
}
