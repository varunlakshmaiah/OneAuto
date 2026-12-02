// SPDX-License-Identifier: GPL-3.0-or-later
//! Resume (R157) and the bad-file list with its crash marker (R148). Both files sit on the data partition and are written atomically
//! (G6); both are read as untrusted: anything that does not parse or fit is dropped, never a panic.

use std::collections::VecDeque;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::queue::{MAX_ITEMS, QItem, Repeat, escape, unescape};
use crate::data::write_atomic;

/// On the data partition, beside the settings.
pub const RESUME_PATH: &str = "/var/lib/oneauto/media/resume.toml";
pub const BAD_PATH: &str = "/var/lib/oneauto/media/bad.txt";
/// OneAuto's own tmpfs directory: a power cut clears it, so only a crash in this boot leaves a marker.
pub const RUN_DIR: &str = "/run/oneauto";
const MARKER: &str = "media-playing";
const MAX_BAD: usize = 200;
const MAX_VIDEOS: usize = 200;
/// A queue of `MAX_ITEMS` long paths fits.
const MAX_RESUME_FILE: u64 = 16 << 20;
const MAX_BAD_FILE: u64 = 1 << 20;

/// Where a video was stopped.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VideoPos {
    pub item: QItem,
    pub ms: u64,
}

/// What `media/resume.toml` holds (R157).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Resume {
    /// The last music owner was Local: resume at start.
    pub local: bool,
    pub items: Vec<QItem>,
    /// Indexes into `items`, in play order.
    pub order: Vec<usize>,
    /// The current item's place in `order`.
    pub index: usize,
    pub position_ms: u64,
    pub shuffle: bool,
    pub repeat: Repeat,
    /// The newest last, at most 200.
    pub videos: Vec<VideoPos>,
    /// g-batch: the files played (opened), the newest last, at most `MAX_RECENT`: each source's "Recently played".
    pub recent: Vec<QItem>,
}

/// g-batch: how many played files `Resume::recent` keeps, across every source.
pub const MAX_RECENT: usize = 100;

impl Resume {
    /// Records where `item` stopped, as the newest; the oldest goes past 200.
    pub fn set_video(&mut self, item: &QItem, ms: u64) {
        self.videos.retain(|v| v.item != *item);
        self.videos.push(VideoPos { item: item.clone(), ms });
        let over = self.videos.len().saturating_sub(MAX_VIDEOS);
        self.videos.drain(..over);
    }

    pub fn video(&self, item: &QItem) -> Option<u64> {
        self.videos.iter().find(|v| v.item == *item).map(|v| v.ms)
    }
}

/// Reads `path` through `data::read` if it is a regular file under its cap (a FIFO, link or directory planted there fails
/// at once); anything else is `None`, and logged unless the file is just missing.
fn read_capped(path: &Path, cap: u64) -> Option<Vec<u8>> {
    crate::data::read(path, cap)
        .inspect_err(|e| {
            if e.kind() != io::ErrorKind::NotFound {
                log::warn!("media: {}: {e}; ignored", path.display());
            }
        })
        .ok()
}

/// The saved state, or the default (nothing to resume) when it is missing, does not parse, or does not fit:
/// an order that is not a permutation of the items is reset to folder order, an index past the end to 0.
pub fn load_resume(p: &Path) -> Resume {
    let Some(bytes) = read_capped(p, MAX_RESUME_FILE) else { return Resume::default() };
    let parsed = std::str::from_utf8(&bytes).map_err(|e| e.to_string()).and_then(|t| toml::from_str::<Resume>(t).map_err(|e| e.message().to_string()));
    let mut r = match parsed {
        Ok(r) => r,
        Err(e) => {
            log::warn!("media: {}: {e}; nothing to resume", p.display());
            return Resume::default();
        }
    };
    if r.items.len() > MAX_ITEMS {
        return Resume::default();
    }
    let mut sorted = r.order.clone();
    sorted.sort_unstable();
    if !sorted.iter().copied().eq(0..r.items.len()) {
        (r.order, r.shuffle) = ((0..r.items.len()).collect(), false);
    }
    if r.index >= r.items.len() {
        r.index = 0;
    }
    let over = r.videos.len().saturating_sub(MAX_VIDEOS);
    r.videos.drain(..over);
    r
}

/// Writes `r` atomically, making `media/` if need be.
pub fn save_resume(p: &Path, r: &Resume) -> io::Result<()> {
    let body = toml::to_string(r).map_err(io::Error::other)?;
    make_parent(p)?;
    write_atomic(p, body.as_bytes())
}

fn make_parent(p: &Path) -> io::Result<()> {
    p.parent().filter(|d| !d.as_os_str().is_empty()).map_or(Ok(()), std::fs::create_dir_all)
}

/// An item as one line: the source and the path, escaped, a tab between.
fn line(i: &QItem) -> String {
    format!("{}\t{}\n", escape(Path::new(&i.source)), escape(&i.rel))
}

fn parse_line(l: &[u8]) -> Option<QItem> {
    let l = std::str::from_utf8(l).ok()?;
    let (source, rel) = l.split_once('\t')?;
    let source = unescape(source)?.into_os_string().into_string().ok()?;
    Some(QItem { source, rel: unescape(rel)? })
}

/// The files that crashed OneAuto (R148): skipped by resume and automatic advance. At most 200, the oldest dropped.
#[derive(Clone, Debug, Default)]
pub struct BadFiles {
    items: VecDeque<QItem>,
}

impl BadFiles {
    /// `media/bad.txt`, one item a line; a line that does not parse is dropped.
    pub fn load(p: &Path) -> Self {
        let mut b = BadFiles::default();
        for i in read_capped(p, MAX_BAD_FILE).unwrap_or_default().split(|&c| c == b'\n').filter_map(parse_line) {
            b.add(&i);
        }
        b
    }

    pub fn add(&mut self, i: &QItem) {
        if !self.has(i) {
            self.items.push_back(i.clone());
        }
        if self.items.len() > MAX_BAD {
            self.items.pop_front();
        }
    }

    pub fn has(&self, i: &QItem) -> bool {
        self.items.contains(i)
    }

    /// Oldest first.
    pub fn items(&self) -> impl Iterator<Item = &QItem> {
        self.items.iter()
    }

    /// Writes the list atomically, making `media/` if need be.
    pub fn save(&self, p: &Path) -> io::Result<()> {
        make_parent(p)?;
        write_atomic(p, self.items.iter().map(line).collect::<String>().as_bytes())
    }
}

/// R148: written before a file is opened, in `run` (`RUN_DIR`).
pub fn write_crash_marker(run: &Path, i: &QItem) -> io::Result<()> {
    std::fs::write(run.join(MARKER), line(i))
}

/// At each clean close.
pub fn clear_crash_marker(run: &Path) {
    let _ = std::fs::remove_file(run.join(MARKER));
}

/// At start: the file the last OneAuto died decoding in this boot, if any. The marker is removed either way.
pub fn take_crash_marker(run: &Path) -> Option<QItem> {
    let p = run.join(MARKER);
    let bytes = read_capped(&p, 64 << 10);
    let _ = std::fs::remove_file(&p);
    parse_line(bytes?.strip_suffix(b"\n")?)
}
