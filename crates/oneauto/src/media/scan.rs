// SPDX-License-Identifier: GPL-3.0-or-later
//! The library scan (R156): a source's media files into its index, on a thread of its own at nice 19 and the idle
//! I/O class, after the source mounts. Incremental: an entry is kept, with what playback learnt, while its size and
//! mtime match.

use std::collections::HashMap;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use super::browse::{Kind, kind_of, walk};
use super::library::{Entry, Index};
use super::sources::Source;
use super::tags::{Tags, clean, read_tags};

const IOPRIO_WHO_PROCESS: libc::c_int = 1;
const IOPRIO_CLASS_IDLE: libc::c_int = 3;
const IOPRIO_CLASS_SHIFT: libc::c_int = 13;

/// `source`'s audio and video files (R148's bounded walk), each new or changed one's tags read, unchanged ones taken
/// from `old`. Lowers the calling thread's priority for good: call it on the scan's own thread. If `stop` is set (the
/// source went) or its root can't be read, it returns `old` as it was, never a part of a new index.
pub fn scan(source: &Source, old: &Index, stop: &AtomicBool) -> Index {
    lower_priority();
    let known: HashMap<&Path, &Entry> = old.entries.iter().map(|e| (e.rel.as_path(), e)).collect();
    let mut entries = Vec::new();
    let stats = walk(source, &mut |rel, meta| {
        // The walk can't be cut short; after a stop the rest is only listed (and a gone source lists nothing).
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let kind = match rel.file_name().and_then(|n| kind_of(&n.to_string_lossy())) {
            Some(k @ (Kind::Audio | Kind::Video)) => k,
            _ => return,
        };
        let (size, mtime) = (meta.len(), meta.mtime());
        if let Some(e) = known.get(rel).filter(|e| e.size == size && e.mtime == mtime && e.kind == kind) {
            entries.push((*e).clone());
            return;
        }
        // Videos (and WMA) are named by their file until playback learns better.
        let mut tags = if kind == Kind::Audio { read_tags(&source.root.join(rel)).unwrap_or_default() } else { Tags::default() };
        if tags.title.is_none() {
            tags.title = rel.file_stem().and_then(|s| clean(&s.to_string_lossy()));
        }
        entries.push(Entry { rel: rel.to_path_buf(), size, mtime, kind, tags });
    });
    if stop.load(Ordering::Relaxed) || stats.dirs == 0 {
        return old.clone();
    }
    Index { entries }
}

/// Nice 19 and the idle I/O class, for this thread only (Linux takes a thread id for both). Best effort: a scan at
/// normal priority is still a scan. The album art loader's thread runs so too.
pub(crate) fn lower_priority() {
    // SAFETY: two syscalls on this thread's own id, with no pointers.
    unsafe {
        let tid = libc::gettid();
        libc::setpriority(libc::PRIO_PROCESS, tid as libc::id_t, 19);
        libc::syscall(libc::SYS_ioprio_set, IOPRIO_WHO_PROCESS, tid, IOPRIO_CLASS_IDLE << IOPRIO_CLASS_SHIFT);
    }
}
