// SPDX-License-Identifier: GPL-3.0-or-later
//! The folder browser (R148): a source's folders and media files, listed and walked with caps, never
//! through a link or into a special file, with names made safe to show.

use std::cmp::Ordering;
use std::ffi::OsStr;
use std::fs::Metadata;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

use super::sources::Source;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Folder,
    Audio,
    Video,
    Playlist,
}

/// A folder or media file: its name to show, and its path from the source's root.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub name: String,
    pub rel: PathBuf,
    pub kind: Kind,
}

/// What a walk saw: files given to the callback, folders read, and whether a cap cut it short.
#[derive(Debug, Default, PartialEq)]
pub struct WalkStats {
    pub files: usize,
    pub dirs: usize,
    pub capped: bool,
}

const AUDIO: [&str; 17] = ["mp3", "m4a", "aac", "flac", "alac", "wav", "aif", "aiff", "ogg", "oga", "opus", "wma", "ape", "ac3", "eac3", "dts", "mka"];
const VIDEO: [&str; 15] = ["mp4", "m4v", "mov", "mkv", "webm", "avi", "ts", "m2ts", "mts", "flv", "ogv", "mpg", "mpeg", "vob", "wmv"];
const PLAYLIST: [&str; 3] = ["m3u", "m3u8", "pls"];
/// R148's caps: folders below the root, entries read a folder, files a walk, characters a name.
const DEPTH: usize = 16;
const PER_DIR: usize = 5_000;
const PER_VOLUME: usize = 50_000;
const NAME_CHARS: usize = 255;

/// The folders, then the media files, of `rel` in `source`, each in natural order; at most 5,000 entries read.
pub fn list(source: &Source, rel: &Path) -> io::Result<Vec<Item>> {
    let (dir, depth) = (inside(source, rel)?, rel.components().count());
    let mut items: Vec<Item> = std::fs::read_dir(dir)?
        .flatten()
        .take(PER_DIR)
        .filter(|e| !skipped(&e.file_name()))
        .filter_map(|e| {
            let (raw, t) = (e.file_name(), e.file_type().ok()?);
            let name = display_name(&raw);
            // file_type does not follow links: a link is neither, and is left out like a FIFO or a device.
            let kind = if t.is_dir() && depth < DEPTH {
                Kind::Folder
            } else if t.is_file() {
                kind_of(&name)?
            } else {
                return None;
            };
            Some(Item { name, rel: rel.join(&raw), kind })
        })
        .collect();
    items.sort_by(|a, b| (a.kind != Kind::Folder).cmp(&(b.kind != Kind::Folder)).then_with(|| natural_cmp(&a.name, &b.name)));
    Ok(items)
}

/// `rel` under the source's root: plain names only (no `..`, no root), each a real folder, not a link.
fn inside(source: &Source, rel: &Path) -> io::Result<PathBuf> {
    let refuse = |why: &str| io::Error::new(io::ErrorKind::InvalidInput, format!("{}: {why}", rel.display()));
    let mut dir = source.root.clone();
    for (i, c) in rel.components().enumerate() {
        let Component::Normal(name) = c else { return Err(refuse("not a path inside the source")) };
        if i >= DEPTH {
            return Err(refuse("too deep"));
        }
        dir.push(name);
        if !std::fs::symlink_metadata(&dir)?.is_dir() {
            return Err(refuse("not a folder"));
        }
    }
    Ok(dir)
}

/// Hidden names (and so macOS's `._` files), and Windows' system folders.
fn skipped(name: &OsStr) -> bool {
    let b = name.as_bytes();
    b.starts_with(b".") || b.eq_ignore_ascii_case(b"System Volume Information") || b.eq_ignore_ascii_case(b"$RECYCLE.BIN")
}

/// The kind of media a file name's extension (any case) says it is.
pub fn kind_of(file_name: &str) -> Option<Kind> {
    let (stem, ext) = file_name.rsplit_once('.')?;
    let ext = ext.to_ascii_lowercase();
    let is = |list: &[&str]| !stem.is_empty() && list.contains(&ext.as_str());
    [(&AUDIO[..], Kind::Audio), (&VIDEO[..], Kind::Video), (&PLAYLIST[..], Kind::Playlist)].into_iter().find(|(list, _)| is(list)).map(|(_, k)| k)
}

/// Names as people sort them: runs of digits by value ("2" before "10"), the rest ignoring case;
/// a tie falls back to the plain order, so it is a total order.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut x, mut y) = (a, b);
    while !x.is_empty() && !y.is_empty() {
        let ((cx, rx), (cy, ry)) = (chunk(x), chunk(y));
        let digits = |s: &str| s.starts_with(|c: char| c.is_ascii_digit());
        let o = match (digits(cx), digits(cy)) {
            (true, true) => {
                let (p, q) = (cx.trim_start_matches('0'), cy.trim_start_matches('0'));
                p.len().cmp(&q.len()).then_with(|| p.cmp(q))
            }
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            (false, false) => cx.chars().flat_map(char::to_lowercase).cmp(cy.chars().flat_map(char::to_lowercase)),
        };
        if o != Ordering::Equal {
            return o;
        }
        (x, y) = (rx, ry);
    }
    x.is_empty().cmp(&y.is_empty()).reverse().then_with(|| a.cmp(b))
}

/// The leading run of digits, or of anything else, and the rest.
fn chunk(s: &str) -> (&str, &str) {
    let digit = s.starts_with(|c: char| c.is_ascii_digit());
    s.split_at(s.find(|c: char| c.is_ascii_digit() != digit).unwrap_or(s.len()))
}

/// A file name to show: invalid UTF-8 and control characters as U+FFFD, at most 255 characters.
pub fn display_name(raw: &OsStr) -> String {
    raw.to_string_lossy().chars().map(|c| if c.is_control() { '\u{fffd}' } else { c }).take(NAME_CHARS).collect()
}

/// Every regular file of `source` (not hidden, not through a link) to `f`, with its path from the
/// root: at most 16 folders deep, 5,000 entries a folder and 50,000 files.
pub fn walk(source: &Source, f: &mut dyn FnMut(&Path, &Metadata)) -> WalkStats {
    let mut stats = WalkStats::default();
    let mut todo = vec![PathBuf::new()];
    while let Some(rel) = todo.pop() {
        let Ok(entries) = std::fs::read_dir(source.root.join(&rel)) else { continue };
        stats.dirs += 1;
        let depth = rel.components().count();
        for (i, e) in entries.flatten().enumerate() {
            if i == PER_DIR {
                stats.capped = true;
                break;
            }
            let Ok(meta) = e.metadata() else { continue }; // DirEntry::metadata does not follow links
            if skipped(&e.file_name()) {
                continue;
            }
            let path = rel.join(e.file_name());
            if meta.is_dir() && depth < DEPTH {
                todo.push(path);
            } else if meta.is_dir() {
                stats.capped = true;
            } else if meta.is_file() {
                if stats.files == PER_VOLUME {
                    stats.capped = true;
                    return stats;
                }
                f(&path, &meta);
                stats.files += 1;
            }
        }
    }
    stats
}
