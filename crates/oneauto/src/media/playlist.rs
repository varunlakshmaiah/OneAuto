// SPDX-License-Identifier: GPL-3.0-or-later
//! Playlists on a drive (R161): M3U, M3U8 and PLS, each entry resolved to a media file of the playlist's own source.
//! The files are untrusted: no panic, at most 4 MiB read and the first 10,000 entries tried, and no entry leaves the
//! source. Absolute paths, drive letters, URLs and a `..` above the root are refused, and so is a link anywhere on the
//! way, as the browser refuses them (R148). A `..` that stays inside (`../Music/a.mp3` from `Playlists/`) is the same
//! volume, so it is followed.

use std::ffi::OsStr;
use std::fs;
use std::path::{Component, Path, PathBuf};

use super::browse::{Kind, kind_of};
use super::queue::QItem;
use super::sources::Source;
use super::subs::decode_text;

const FILE_BYTES: usize = 4 << 20;
const ENTRIES: usize = 10_000;
/// An entry longer than PATH_MAX names nothing.
const ENTRY_BYTES: usize = 4096;
/// R148's walk depth: 16 folders, then the file.
const PARTS: usize = 17;

/// An M3U or M3U8 playlist in the folder `base` (from the source's root): one path a line, `#` lines (`#EXTM3U`,
/// `#EXTINF`) ignored, `\` or `/` between names, the text decoded as subtitles are (UTF-8, else Windows-1252).
pub fn parse_m3u(bytes: &[u8], base: &Path, source: &Source) -> Vec<QItem> {
    let text = decode_text(&bytes[..bytes.len().min(FILE_BYTES)]);
    resolve_all(text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')), base, source)
}

/// A PLS playlist in the folder `base`: its `File<n>=` entries in the order of `n`; other keys ignored.
pub fn parse_pls(bytes: &[u8], base: &Path, source: &Source) -> Vec<QItem> {
    let text = decode_text(&bytes[..bytes.len().min(FILE_BYTES)]);
    let mut files: Vec<(u32, &str)> = text
        .lines()
        .filter_map(|l| {
            let (key, value) = l.split_once('=')?;
            let key = key.trim();
            key.get(..4).filter(|k| k.eq_ignore_ascii_case("file"))?;
            Some((key[4..].parse().ok()?, value.trim()))
        })
        .collect();
    files.sort_by_key(|f| f.0); // stable: a repeated number keeps the file's order
    resolve_all(files.into_iter().map(|f| f.1), base, source)
}

fn resolve_all<'a>(entries: impl Iterator<Item = &'a str>, base: &Path, source: &Source) -> Vec<QItem> {
    entries.take(ENTRIES).filter_map(|e| resolve(e, base, &source.root)).map(|rel| QItem { source: source.id.clone(), rel }).collect()
}

/// `entry`, from the folder `base`, as a path from `root` to a real audio or video file, every folder on the way real
/// too (not a link); None if it is absolute, a URL, out of the root, hidden, missing or not media.
fn resolve(entry: &str, base: &Path, root: &Path) -> Option<PathBuf> {
    let b = entry.as_bytes();
    let drive = b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':';
    if b.len() > ENTRY_BYTES || drive || entry.contains("://") || entry.contains('\0') {
        return None;
    }
    let entry = entry.replace('\\', "/");
    if entry.starts_with('/') {
        return None;
    }
    let mut parts: Vec<&OsStr> = Vec::new();
    for c in base.components() {
        match c {
            Component::Normal(n) => parts.push(n),
            Component::CurDir => {}
            _ => return None,
        }
    }
    for name in entry.split('/') {
        match name {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            n if n.starts_with('.') => return None, // hidden, and macOS's ._ files (R148)
            n => parts.push(OsStr::new(n)),
        }
    }
    if parts.len() > PARTS || !matches!(kind_of(&parts.last()?.to_string_lossy()), Some(Kind::Audio | Kind::Video)) {
        return None;
    }
    let mut path = root.to_path_buf();
    for (i, p) in parts.iter().enumerate() {
        path.push(p);
        let m = fs::symlink_metadata(&path).ok()?;
        if !(if i + 1 == parts.len() { m.is_file() } else { m.is_dir() }) {
            return None;
        }
    }
    Some(parts.iter().collect())
}

/// The line naming the source the entries after it are on, in a saved queue.
const SOURCE: &str = "#ONEAUTO-SOURCE:";
/// The longest file name ext4 takes, in bytes.
const NAME_BYTES: usize = 255;

/// R161's "Save queue": `items` as `dir/<name>.m3u8` (`media/playlists` on the data partition), written atomically (G6), at most
/// 10,000 entries. Each entry is its path from its source's root, under a `#ONEAUTO-SOURCE:<id>` line, so other
/// players read it as plain M3U8 and `parse_saved` finds each file on whichever drive holds it. The name is made a safe
/// file name (letters, digits, spaces and `-_.,()&'!+` kept, anything else `_`, no leading dot); one with no letter or
/// digit is refused. An entry that M3U8 can't hold (a name that isn't UTF-8, or holds a line break) is left out.
pub fn save_m3u8(dir: &Path, name: &str, items: &[QItem]) -> std::io::Result<PathBuf> {
    let safe: String = name.trim().chars().map(|c| if c.is_alphanumeric() || " -_.,()&'!+".contains(c) { c } else { '_' }).collect();
    let mut safe = safe.trim().trim_start_matches('.').trim().to_string();
    if !safe.chars().any(char::is_alphanumeric) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "a playlist's name needs a letter or a digit"));
    }
    // Room for ".m3u8", and the ".tmp" of the atomic write.
    let cut = (0..=safe.len().min(NAME_BYTES - ".m3u8.tmp".len())).rev().find(|&n| safe.is_char_boundary(n)).unwrap_or(0);
    safe.truncate(cut);
    let mut text = String::from("#EXTM3U\n");
    let mut on: Option<&str> = None;
    for item in items.iter().take(ENTRIES) {
        let Some(rel) = item.rel.to_str().filter(|r| !r.contains(['\n', '\r'])) else { continue };
        if on != Some(item.source.as_str()) {
            text.push_str(&format!("{SOURCE}{}\n", item.source));
            on = Some(&item.source);
        }
        text.push_str(rel);
        text.push('\n');
    }
    fs::create_dir_all(dir)?;
    let path = dir.join(format!("{safe}.m3u8"));
    crate::data::write_atomic(&path, text.as_bytes())?;
    Ok(path)
}

/// A queue `save_m3u8` saved, against the sources mounted now: each entry resolved as `parse_m3u` resolves one, from
/// its source's root; entries of a source not mounted, or before any source line, are left out.
pub fn parse_saved(bytes: &[u8], sources: &[Source]) -> Vec<QItem> {
    let text = decode_text(&bytes[..bytes.len().min(FILE_BYTES)]);
    let mut on: Option<&Source> = None;
    let mut items = Vec::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()).take(ENTRIES * 2) {
        if let Some(id) = line.strip_prefix(SOURCE) {
            on = sources.iter().find(|s| s.id == id);
        } else if !line.starts_with('#')
            && let Some(source) = on
            && let Some(rel) = resolve(line, Path::new(""), &source.root)
        {
            items.push(QItem { source: source.id.clone(), rel });
            if items.len() == ENTRIES {
                break;
            }
        }
    }
    items
}

/// The most saved playlists listed.
const SAVED: usize = 200;

/// The playlists saved in `dir` (`save_m3u8`'s): their names, in natural order, at most 200. Only regular files named
/// `<name>.m3u8` count (not the `.tmp` of a write, nor anything planted that isn't a file).
pub fn saved(dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir) else { return Vec::new() };
    let mut names: Vec<String> = entries
        .flatten()
        .take(ENTRIES)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| e.file_name().to_str()?.strip_suffix(".m3u8").map(str::to_string))
        .filter(|n| saved_name(n))
        .collect();
    names.sort_by(|a, b| super::browse::natural_cmp(a, b));
    names.truncate(SAVED);
    names
}

/// A name `saved` may list, and so the only names played or deleted: no path in it, nothing hidden.
fn saved_name(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('.') && !name.contains(['/', '\0'])
}

/// The file of the saved playlist `name` in `dir`, if `name` is one `saved` could list.
pub fn saved_path(dir: &Path, name: &str) -> Option<PathBuf> {
    saved_name(name).then(|| dir.join(format!("{name}.m3u8")))
}

/// The saved playlist at `path` (`data::read`: a regular file of at most 4 MiB), against the sources mounted now.
pub fn load_saved(path: &Path, sources: &[Source]) -> std::io::Result<Vec<QItem>> {
    Ok(parse_saved(&crate::data::read(path, FILE_BYTES as u64)?, sources))
}
