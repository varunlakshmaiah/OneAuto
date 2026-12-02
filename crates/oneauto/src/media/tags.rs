// SPDX-License-Identifier: GPL-3.0-or-later
//! Tags (R156): lofty reads a file's tags and audio properties from its headers, without decoding it. The files are
//! untrusted: lofty runs under catch_unwind, reads at most 64 MiB of a file and allocates at most its default 16 MiB
//! a tag item, cover art is read only by `read_picture` (Task 24), and every string comes out as a display name (R148): no
//! control characters, at most 255 characters.

use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;

use lofty::config::ParseOptions;
use lofty::picture::{Picture, PictureType};
use lofty::prelude::*;
use lofty::probe::Probe;

use super::browse::display_name;

/// The most lofty reads of one file.
const READ: u64 = 64 << 20;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tags {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    pub track: Option<u32>,
    pub disc: Option<u32>,
    pub year: Option<u32>,
    pub duration_ms: Option<u64>,
    pub rate: Option<u32>,
    pub bits: Option<u8>,
}

/// The tags and properties of the file at `path`; None if lofty can't read it (WMA, Matroska, damage) or panics.
pub fn read_tags(path: &Path) -> Option<Tags> {
    catch_unwind(AssertUnwindSafe(|| read(path))).ok().flatten()
}

fn read(path: &Path) -> Option<Tags> {
    let input = BufReader::new(Budget { file: File::open(path).ok()?, left: READ });
    let file = Probe::new(input).options(ParseOptions::new().read_cover_art(false)).guess_file_type().ok()?.read().ok()?;
    let tag = file.primary_tag().or_else(|| file.first_tag());
    let p = file.properties();
    Some(Tags {
        title: tag.and_then(|t| t.title()).and_then(|s| clean(&s)),
        artist: tag.and_then(|t| t.artist()).and_then(|s| clean(&s)),
        album: tag.and_then(|t| t.album()).and_then(|s| clean(&s)),
        album_artist: tag.and_then(|t| t.get_string(ItemKey::AlbumArtist)).and_then(clean),
        track: tag.and_then(|t| t.track()),
        disc: tag.and_then(|t| t.disk()),
        year: tag.and_then(|t| t.date()).map(|d| u32::from(d.year)).filter(|&y| y > 0),
        duration_ms: u64::try_from(p.duration().as_millis()).ok().filter(|&ms| ms > 0),
        rate: p.sample_rate().filter(|&r| r > 0),
        bits: p.bit_depth().filter(|&b| b > 0),
    })
}

/// The picture embedded in the file at `path` (Task 24): any tag's front cover, else its first picture, if at most
/// `max` bytes. The same caps as `read_tags`: catch_unwind and 64 MiB read; lofty allocates at most 16 MiB an item.
pub fn read_picture(path: &Path, max: usize) -> Option<Vec<u8>> {
    catch_unwind(AssertUnwindSafe(|| {
        let input = BufReader::new(Budget { file: File::open(path).ok()?, left: READ });
        let file = Probe::new(input).options(ParseOptions::new().read_cover_art(true)).guess_file_type().ok()?.read().ok()?;
        let pictures: Vec<&Picture> = file.tags().iter().flat_map(|t| t.pictures()).collect();
        let best = pictures.iter().find(|p| p.pic_type() == PictureType::CoverFront).or(pictures.first())?;
        (best.data().len() <= max).then(|| best.data().to_vec())
    }))
    .ok()
    .flatten()
}

/// A tag string as a display name, or None if it is blank.
pub(crate) fn clean(s: &str) -> Option<String> {
    let s = display_name(OsStr::new(s.trim()));
    Some(s.trim().to_string()).filter(|s| !s.is_empty())
}

/// A file that reads as ending once 64 MiB have been read from it, so a frame-sync search through a big file of noise
/// stops there. Seeks are free: lofty seeks over the audio to tags at the end, and to the end for the length.
struct Budget {
    file: File,
    left: u64,
}

impl Read for Budget {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let end = buf.len().min(usize::try_from(self.left).unwrap_or(usize::MAX));
        let n = self.file.read(&mut buf[..end])?;
        self.left -= n as u64;
        Ok(n)
    }
}

impl Seek for Budget {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.file.seek(to)
    }
}
