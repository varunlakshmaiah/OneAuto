// SPDX-License-Identifier: GPL-3.0-or-later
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
    scan_why(dirs, keys, running).ok()
}

/// `scan`, and when it finds nothing, why, in a sentence for the page: no drive; the drives checked and the best
/// file's reason (another image kind, not newer, needs a newer version first, unsigned, incomplete); more update files
/// than it opens; or update files in a folder only.
pub fn scan_why(dirs: &[&Path], keys: &[[u8; 32]], running: &Release) -> Result<Found, String> {
    let mut best: Option<Found> = None;
    // The best refusal: one whose header read (the newest), over one that didn't.
    let mut refused: Option<(Option<crate::format::Version>, String)> = None;
    let (mut crowded, mut nested) = (None, None);
    let is_update = |e: &fs::DirEntry| {
        let name = e.file_name().to_string_lossy().to_ascii_lowercase();
        !name.starts_with('.') && name.ends_with(".oaupd")
    };
    for dir in dirs {
        let Ok(entries) = fs::read_dir(dir) else { continue };
        let entries: Vec<_> = entries.take(MAX_ENTRIES).filter_map(Result::ok).collect();
        let candidates: Vec<_> = entries.iter().filter(|e| is_update(e) && e.file_type().is_ok_and(|t| t.is_file())).collect();
        if candidates.len() > MAX_OPENED {
            crowded = Some(name_of(dir));
        }
        if candidates.is_empty() && nested.is_none() {
            // Only for the reason: a folder's update files are never offered.
            nested = entries.iter().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).find_map(|d| {
                fs::read_dir(d.path()).ok()?.take(MAX_ENTRIES).filter_map(Result::ok).find(is_update).map(|f| format!("{}/{}", name_of(&d.path()), name_of(&f.path())))
            });
        }
        for e in candidates.into_iter().take(MAX_OPENED) {
            let file = name_of(&e.path());
            let r = match release_of(&e.path(), keys) {
                Ok(r) => r,
                Err(why) => {
                    if refused.is_none() {
                        refused = Some((None, format!("{file} {why}")));
                    }
                    continue;
                }
            };
            let why = if r.kind != running.kind {
                format!("{file} is for the {} image, and this is the {} image", r.kind.as_str(), running.kind.as_str())
            } else if r.version <= running.version {
                format!("{file} is {}, not newer than {}", r.version, running.version)
            } else if r.from > running.version {
                format!("{file} ({}) installs only over {} or later, and this is {}", r.version, r.from, running.version)
            } else {
                if best.as_ref().is_none_or(|b| r.version > b.release.version) {
                    best = Some(Found { path: e.path(), release: r });
                }
                continue;
            };
            if refused.as_ref().is_none_or(|(v, _)| v.as_ref().is_none_or(|v| r.version > *v)) {
                refused = Some((Some(r.version), why));
            }
        }
    }
    if let Some(b) = best {
        return Ok(b);
    }
    if dirs.is_empty() {
        return Err("No USB drive is mounted (sticks must be exFAT, FAT32, ext4 or NTFS: Mac formats aren't read)".into());
    }
    let names: Vec<String> = dirs.iter().map(|d| name_of(d)).collect();
    let checked = format!("Checked {} drive{} ({})", dirs.len(), if dirs.len() == 1 { "" } else { "s" }, names.join(", "));
    Err(match (refused, crowded, nested) {
        (Some((Some(_), why)), _, _) | (Some((None, why)), None, _) => format!("{checked}: {why}"),
        (_, Some(d), _) => format!("{checked}: more than {MAX_OPENED} .oaupd files at the top of {d}, and only {MAX_OPENED} were read"),
        (None, None, Some(f)) => format!("{checked}: {f} is in a folder: put the file at the top of the drive"),
        (None, None, None) => format!("{checked}: no .oaupd file at the top"),
    })
}

fn name_of(p: &Path) -> String {
    p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned())
}

/// The file's release, or why not (after its name): unsigned, not an update file, incomplete.
fn release_of(path: &Path, keys: &[[u8; 32]]) -> Result<Release, String> {
    // L5: non-blocking, no link, then a regular file checked on the open file (a drive's directory entry can lie).
    let mut f = oneauto_data::open(path, File::options().read(true)).map_err(|e| format!("can't be read ({e})"))?;
    let len = f.metadata().map_err(|e| format!("can't be read ({e})"))?.len();
    let h = read_header(&mut f, keys).map_err(|e| match e {
        crate::Error::Signature => "is not signed by a trusted key".to_string(),
        crate::Error::Truncated => format!("is incomplete ({} MB): copy it again", len >> 20),
        _ => "isn't a OneAuto update file".to_string(),
    })?;
    let want = h.len + h.manifest.payload_len();
    if want != len {
        return Err(format!("is incomplete ({} of {} MB): copy it again", len >> 20, want >> 20));
    }
    Ok(h.manifest.release)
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
        std::thread::spawn(move || tx.send(super::release_of(&fifo, &[]).is_err()));
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(3)), Ok(true), "the check hung on a FIFO");
    }
}
