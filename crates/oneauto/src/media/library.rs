// SPDX-License-Identifier: GPL-3.0-or-later
//! The library (R156): one index a volume, from the scan and what playback learns, as Artists, Albums, Songs and
//! Videos. On the data partition it is `media/library-<id>.tsv`, written atomically (G6): at most 50,000 entries and 16 MiB a volume,
//! and with the other volumes' at most 4 files and 16 MiB in all, the least recently saved dropped first.
//!
//! The format: the line `oneauto-library 1`, then one line an entry of 14 tab-separated fields: rel, size, mtime,
//! kind (`a` or `v`), title, artist, album, album artist, track, disc, year, duration ms, rate, bits. An empty field is
//! no value. Tab, newline, CR and backslash are written `\t \n \r \\`, and bytes of a name that aren't UTF-8 `\xHH`.
//! A line that doesn't read back is dropped, and a file that doesn't is ignored: the next scan finds the files again.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::time::SystemTime;

use super::browse::{Kind, natural_cmp};
use super::queue::QItem;
use super::tags::{Tags, clean};
use crate::data::write_atomic;

const HEADER: &str = "oneauto-library 1";
const ENTRIES: usize = 50_000;
const BYTES: usize = 16 << 20;
const VOLUMES: usize = 4;
const FIELDS: usize = 14;

/// A media file of a volume: its path from the root, the size and mtime that tell a rescan it is unchanged, and tags.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub rel: PathBuf,
    pub size: u64,
    pub mtime: i64,
    pub kind: Kind,
    pub tags: Tags,
}

/// An album: by its album artist, else its artist ("" when neither is tagged), and its name ("" when untagged).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AlbumKey {
    pub artist: String,
    pub album: String,
}

/// One volume's media files.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Index {
    pub entries: Vec<Entry>,
}

impl Index {
    /// The index saved at `p`; empty if it is missing, over 16 MiB, not a regular file (`data::read`) or not this format.
    pub fn load(p: &Path) -> Index {
        let Ok(bytes) = crate::data::read(p, BYTES as u64) else { return Index::default() };
        let mut lines = bytes.split(|&b| b == b'\n');
        if lines.next() != Some(HEADER.as_bytes()) {
            return Index::default();
        }
        Index { entries: lines.filter_map(parse_line).take(ENTRIES).collect() }
    }

    /// Writes the index to `p` atomically, as many entries as fit 50,000 and 16 MiB, then removes other volumes'
    /// `library-*.tsv` beside it past 4 files or 16 MiB in all, the least recently saved first. Save after every scan,
    /// changed or not: the file's mtime is the volume's last use.
    pub fn save(&self, p: &Path) -> io::Result<()> {
        let mut out = format!("{HEADER}\n").into_bytes();
        let mut line = Vec::new();
        for e in self.entries.iter().filter(|e| matches!(e.kind, Kind::Audio | Kind::Video)).take(ENTRIES) {
            line.clear();
            write_line(&mut line, e);
            if out.len() + line.len() > BYTES {
                break;
            }
            out.extend_from_slice(&line);
        }
        write_atomic(p, &out)?;
        prune(p, out.len() as u64);
        Ok(())
    }

    /// Every album's artist, in natural order.
    pub fn artists(&self) -> Vec<String> {
        let mut v: Vec<String> = self.songs_all().map(|e| key(e).artist).collect();
        v.sort_by(|a, b| natural_cmp(a, b));
        v.dedup();
        v
    }

    /// The albums of `artist` (an album's artist, as `artists` lists them), or all, by name.
    pub fn albums(&self, artist: Option<&str>) -> Vec<AlbumKey> {
        let mut v: Vec<AlbumKey> = self.songs_all().map(key).filter(|k| artist.is_none_or(|a| k.artist == a)).collect();
        v.sort_by(|a, b| natural_cmp(&a.album, &b.album).then_with(|| natural_cmp(&a.artist, &b.artist)));
        v.dedup();
        v
    }

    /// An album's songs: by disc (none is disc 1), then track; untracked ones last, by file name.
    pub fn songs(&self, album: &AlbumKey) -> Vec<&Entry> {
        let mut v: Vec<&Entry> = self.songs_all().filter(|e| key(e) == *album).collect();
        v.sort_by(|a, b| song_order(a, b));
        v
    }

    /// Every song, for the Songs tab: by title (an untagged one's is its file stem), then path, in natural order.
    pub fn all_songs(&self) -> Vec<&Entry> {
        let title = |e: &Entry| e.tags.title.clone().unwrap_or_default();
        let mut v: Vec<&Entry> = self.songs_all().collect();
        v.sort_by(|a, b| natural_cmp(&title(a), &title(b)).then_with(|| natural_cmp(&a.rel.to_string_lossy(), &b.rel.to_string_lossy())));
        v
    }

    /// The videos, by path in natural order.
    pub fn videos(&self) -> Vec<&Entry> {
        let mut v: Vec<&Entry> = self.entries.iter().filter(|e| e.kind == Kind::Video).collect();
        v.sort_by(|a, b| natural_cmp(&a.rel.to_string_lossy(), &b.rel.to_string_lossy()));
        v
    }

    /// Tags playback found for `rel` (the pipeline's TAG messages: lofty reads no WMA or Matroska), over the entry's.
    pub fn learn(&mut self, rel: &Path, t: Tags) {
        let Some(e) = self.entries.iter_mut().find(|e| e.rel == rel) else { return };
        let o = &mut e.tags;
        for (to, from) in [(&mut o.title, t.title), (&mut o.artist, t.artist), (&mut o.album, t.album), (&mut o.album_artist, t.album_artist)] {
            if let Some(s) = from.as_deref().and_then(clean) {
                *to = Some(s);
            }
        }
        o.track = t.track.or(o.track);
        o.disc = t.disc.or(o.disc);
        o.year = t.year.or(o.year);
        o.duration_ms = t.duration_ms.or(o.duration_ms);
        o.rate = t.rate.or(o.rate);
        o.bits = t.bits.or(o.bits);
    }

    fn songs_all(&self) -> impl Iterator<Item = &Entry> {
        self.entries.iter().filter(|e| e.kind == Kind::Audio)
    }
}

/// A song or video of a `Library`: its source's place in the library and its entry's in that source's index.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Ref {
    pub src: u16,
    pub i: u32,
}

/// An album of a `Library` and its songs, by disc and track.
#[derive(Clone, Debug, PartialEq)]
pub struct Album {
    pub key: AlbumKey,
    pub songs: Vec<Ref>,
}

/// A search result: an artist or album (its place in `artists` or `albums`), or a song or video.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    Artist(usize),
    Album(usize),
    Song(Ref),
}

/// Every mounted source's index as one library, for the screens (Task 23) and search (Task 25). Everything is sorted
/// once, here: build it off the UI thread (the scan's, after each scan; about 0.1 s for 50,000 songs on a Pi), then
/// share it. Names sort as people read them: natural order, ignoring case and accents, untagged ("") last.
pub struct Library {
    sources: Vec<(String, Arc<Index>)>,
    artists: Vec<String>,
    albums: Vec<Album>,
    songs: Vec<Ref>,
    videos: Vec<Ref>,
    /// The search's word indexes: artists, albums, then songs and videos (`found`).
    words: [Words; 3],
    found: Vec<Ref>,
}

/// One library is equal only to itself: it is shared (`Arc`), never compared item by item.
impl PartialEq for Library {
    fn eq(&self, other: &Library) -> bool {
        std::ptr::eq(self, other)
    }
}

impl std::fmt::Debug for Library {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Library({} sources, {} songs, {} videos)", self.sources.len(), self.songs.len(), self.videos.len())
    }
}

impl Library {
    /// The library of these sources (id and index), at most 65,536 of them.
    pub fn new(sources: Vec<(String, Arc<Index>)>) -> Library {
        let mut all: Vec<(Ref, &Entry)> = Vec::new();
        for (src, (_, index)) in sources.iter().enumerate().take(usize::from(u16::MAX) + 1) {
            for (i, e) in index.entries.iter().enumerate().take(u32::MAX as usize) {
                all.push((Ref { src: src as u16, i: i as u32 }, e));
            }
        }
        let (songs_all, videos_all): (Vec<_>, Vec<_>) = all.into_iter().partition(|(_, e)| e.kind == Kind::Audio);
        let mut groups: HashMap<AlbumKey, Vec<(Ref, &Entry)>> = HashMap::new();
        for &(r, e) in &songs_all {
            groups.entry(key(e)).or_default().push((r, e));
        }
        let mut albums: Vec<Album> = groups
            .into_iter()
            .map(|(key, mut songs)| {
                songs.sort_by(|a, b| song_order(a.1, b.1));
                Album { key, songs: songs.into_iter().map(|s| s.0).collect() }
            })
            .collect();
        albums.sort_by(|a, b| album_order(&a.key, &b.key));
        let mut artists: Vec<String> = albums.iter().map(|a| a.key.artist.clone()).collect();
        artists.sort_by(|a, b| name_order(a, b));
        artists.dedup();
        let mut songs: Vec<(String, Ref, &Entry)> = songs_all.iter().map(|&(r, e)| (fold(&title(e)), r, e)).collect();
        songs.sort_by(|a, b| a.0.is_empty().cmp(&b.0.is_empty()).then_with(|| natural_cmp(&a.0, &b.0)).then_with(|| natural_cmp(&a.2.rel.to_string_lossy(), &b.2.rel.to_string_lossy())));
        let mut videos = videos_all;
        videos.sort_by(|a, b| natural_cmp(&a.1.rel.to_string_lossy(), &b.1.rel.to_string_lossy()).then_with(|| a.0.src.cmp(&b.0.src)));
        let found: Vec<(Ref, &Entry)> = songs.iter().map(|s| (s.1, s.2)).chain(videos.iter().copied()).collect();
        let words = [
            Words::new(artists.iter().map(|a| vec![a.clone()])),
            Words::new(albums.iter().map(|a| vec![a.key.album.clone()])),
            Words::new(found.iter().map(|(_, e)| vec![title(e), e.rel.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()])),
        ];
        let (songs, videos) = (songs.into_iter().map(|s| s.1).collect(), videos.into_iter().map(|v| v.0).collect());
        let found = found.into_iter().map(|f| f.0).collect();
        Library { sources, artists, albums, songs, videos, words, found }
    }

    /// A source's place in the library (`Ref::src`), if it was scanned.
    pub fn source(&self, id: &str) -> Option<u16> {
        self.sources.iter().position(|(s, _)| s == id).and_then(|i| u16::try_from(i).ok())
    }

    /// The title tag of a file in the library, if it has one: a search through its source, for one file at a time
    /// (O-11: Continue on a source's page).
    pub fn title_of(&self, item: &QItem) -> Option<&str> {
        let (_, index) = self.sources.iter().find(|(id, _)| *id == item.source)?;
        index.entries.iter().find(|e| e.rel == item.rel)?.tags.title.as_deref()
    }

    /// A song's or video's source id and entry.
    pub fn entry(&self, r: Ref) -> (&str, &Entry) {
        let (id, index) = &self.sources[usize::from(r.src)];
        (id, &index.entries[r.i as usize])
    }

    /// A song or video as the queue takes it.
    pub fn item(&self, r: Ref) -> QItem {
        let (source, e) = self.entry(r);
        QItem { source: source.to_string(), rel: e.rel.clone() }
    }

    /// The albums' artists (an album's album artist, else its artist; "" for untagged).
    pub fn artists(&self) -> &[String] {
        &self.artists
    }

    /// Every album, by name, then artist.
    pub fn albums(&self) -> &[Album] {
        &self.albums
    }

    /// The places in `albums` of an artist's albums.
    pub fn albums_of(&self, artist: &str) -> Vec<usize> {
        (0..self.albums.len()).filter(|&i| self.albums[i].key.artist == artist).collect()
    }

    /// An artist's place in `artists`.
    pub fn artist(&self, name: &str) -> Option<usize> {
        self.artists.binary_search_by(|a| name_order(a, name)).ok()
    }

    /// An album's place in `albums`.
    pub fn album(&self, key: &AlbumKey) -> Option<usize> {
        self.albums.binary_search_by(|a| album_order(&a.key, key)).ok()
    }

    /// Every song, by title.
    pub fn songs(&self) -> &[Ref] {
        &self.songs
    }

    /// Every video, by path.
    pub fn videos(&self) -> &[Ref] {
        &self.videos
    }

    /// Artists, then albums, then songs and videos (by title or file name) with a word starting with `q`, ignoring
    /// case, accents and punctuation; at most `limit`. Each keystroke is a binary search in a sorted list of words, not
    /// a pass over the library.
    pub fn search(&self, q: &str, limit: usize) -> Vec<Hit> {
        let mut q = fold(q);
        if q.is_empty() {
            return Vec::new();
        }
        q.truncate((0..=WORD.min(q.len())).rev().find(|&n| q.is_char_boundary(n)).unwrap_or(0));
        let mut hits = Vec::new();
        for (kind, words) in self.words.iter().enumerate() {
            let mut seen = HashSet::new();
            for d in words.find(&q) {
                if hits.len() >= limit {
                    return hits;
                }
                if seen.insert(d) {
                    hits.push(match kind {
                        0 => Hit::Artist(d),
                        1 => Hit::Album(d),
                        _ => Hit::Song(self.found[d]),
                    });
                }
            }
        }
        hits
    }
}

/// A song's name to list and search: its title, else its file name.
fn title(e: &Entry) -> String {
    e.tags.title.clone().unwrap_or_else(|| e.rel.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default())
}

/// Names as people read them: untagged last, then natural order ignoring case and accents, then exactly.
fn name_order(a: &str, b: &str) -> Ordering {
    let (fa, fb) = (fold(a), fold(b));
    fa.is_empty().cmp(&fb.is_empty()).then_with(|| natural_cmp(&fa, &fb)).then_with(|| a.cmp(b))
}

fn album_order(a: &AlbumKey, b: &AlbumKey) -> Ordering {
    name_order(&a.album, &b.album).then_with(|| name_order(&a.artist, &b.artist))
}

/// An album's songs: by disc (none is disc 1), then track; untracked ones last, by file name.
fn song_order(a: &Entry, b: &Entry) -> Ordering {
    let order = |e: &Entry| (e.tags.disc.unwrap_or(1), e.tags.track.unwrap_or(u32::MAX));
    order(a).cmp(&order(b)).then_with(|| natural_cmp(&a.rel.to_string_lossy(), &b.rel.to_string_lossy()))
}

/// Text as search compares it: lower case, accents off (precomposed Latin letters and combining marks, so a macOS
/// file name, decomposed, is the same name), and each run of anything but letters and digits one space, trimmed.
fn fold(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut space = false;
    for c in s.chars().flat_map(char::to_lowercase) {
        if ('\u{300}'..='\u{36f}').contains(&c) {
            continue;
        }
        if !c.is_alphanumeric() {
            space = !out.is_empty();
            continue;
        }
        if std::mem::take(&mut space) {
            out.push(' ');
        }
        match c {
            'ß' => out.push_str("ss"),
            'æ' => out.push_str("ae"),
            'œ' => out.push_str("oe"),
            'þ' => out.push_str("th"),
            c => out.push(base(c)),
        }
    }
    out
}

/// A lower-case Latin letter without its accent.
fn base(c: char) -> char {
    match c {
        'à'..='å' | 'ā' | 'ă' | 'ą' => 'a',
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => 'c',
        'ď' | 'đ' | 'ð' => 'd',
        'è'..='ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => 'e',
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => 'g',
        'ĥ' | 'ħ' => 'h',
        'ì'..='ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' => 'i',
        'ĵ' => 'j',
        'ķ' => 'k',
        'ĺ' | 'ļ' | 'ľ' | 'ŀ' | 'ł' => 'l',
        'ñ' | 'ń' | 'ņ' | 'ň' => 'n',
        'ò'..='ö' | 'ø' | 'ō' | 'ŏ' | 'ő' => 'o',
        'ŕ' | 'ŗ' | 'ř' => 'r',
        'ś' | 'ŝ' | 'ş' | 'š' | 'ș' => 's',
        'ţ' | 'ť' | 'ŧ' | 'ț' => 't',
        'ù'..='ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => 'u',
        'ŵ' => 'w',
        'ý' | 'ÿ' | 'ŷ' => 'y',
        'ź' | 'ż' | 'ž' => 'z',
        c => c,
    }
}

/// How much of a word's text, from its start, search compares: a longer query is cut to this.
const WORD: usize = 64;

/// A search index: the folded text of every document's names, and the place of each word in it, sorted by the text
/// from there. A query is then the range of those that start with it: two binary searches.
#[derive(Default)]
struct Words {
    /// Each name folded and ended by a newline, document after document.
    text: String,
    /// Where each document's names start.
    docs: Vec<u32>,
    /// Where each word starts, sorted by the text from there.
    starts: Vec<u32>,
}

impl Words {
    fn new(docs: impl Iterator<Item = Vec<String>>) -> Words {
        let mut w = Words::default();
        for names in docs {
            w.docs.push(w.text.len() as u32);
            let mut done: Vec<String> = Vec::new();
            for f in names.iter().map(|n| fold(n)).filter(|f| !f.is_empty()) {
                if done.contains(&f) {
                    continue; // a title that is its file name, twice
                }
                let at = w.text.len();
                w.starts.push(at as u32);
                w.starts.extend(f.match_indices(' ').map(|(i, _)| (at + i + 1) as u32));
                w.text.push_str(&f);
                w.text.push('\n');
                done.push(f);
            }
        }
        let text = w.text.as_bytes();
        let from = |p: u32| &text[p as usize..(p as usize + WORD).min(text.len())];
        w.starts.sort_unstable_by(|&a, &b| from(a).cmp(from(b)));
        w
    }

    /// The documents with a word starting with `q` (folded), in the order of their words; one may come more than once.
    fn find<'a>(&'a self, q: &'a str) -> impl Iterator<Item = usize> + 'a {
        let text = self.text.as_bytes();
        let from = move |p: u32| &text[p as usize..(p as usize + WORD).min(text.len())];
        let first = self.starts.partition_point(|&p| from(p) < q.as_bytes());
        self.starts[first..].iter().take_while(move |&&p| from(p).starts_with(q.as_bytes())).map(move |&p| self.docs.partition_point(|&d| d <= p) - 1)
    }
}

fn key(e: &Entry) -> AlbumKey {
    let t = &e.tags;
    AlbumKey { artist: t.album_artist.as_ref().or(t.artist.as_ref()).cloned().unwrap_or_default(), album: t.album.clone().unwrap_or_default() }
}

fn write_line(out: &mut Vec<u8>, e: &Entry) {
    let t = &e.tags;
    escape(out, e.rel.as_os_str().as_bytes());
    let kind = if e.kind == Kind::Video { "v" } else { "a" };
    for f in [e.size.to_string(), e.mtime.to_string(), kind.to_string()] {
        out.push(b'\t');
        out.extend_from_slice(f.as_bytes());
    }
    for s in [&t.title, &t.artist, &t.album, &t.album_artist] {
        out.push(b'\t');
        escape(out, s.as_deref().unwrap_or("").as_bytes());
    }
    for n in [t.track.map(u64::from), t.disc.map(u64::from), t.year.map(u64::from), t.duration_ms, t.rate.map(u64::from), t.bits.map(u64::from)] {
        out.push(b'\t');
        out.extend_from_slice(n.map(|n| n.to_string()).unwrap_or_default().as_bytes());
    }
    out.push(b'\n');
}

fn parse_line(line: &[u8]) -> Option<Entry> {
    let f: Vec<&[u8]> = line.splitn(FIELDS + 1, |&b| b == b'\t').collect();
    let [rel, size, mtime, kind, title, artist, album, album_artist, track, disc, year, duration_ms, rate, bits] = f[..] else { return None };
    let rel = PathBuf::from(OsString::from_vec(unescape(rel)?));
    let plain = rel.components().all(|c| matches!(c, Component::Normal(_)));
    if rel.as_os_str().is_empty() || rel.as_os_str().as_bytes().contains(&0) || !plain {
        return None;
    }
    let kind = match kind {
        b"a" => Kind::Audio,
        b"v" => Kind::Video,
        _ => return None,
    };
    let text = |f: &[u8]| if f.is_empty() { Some(None) } else { String::from_utf8(unescape(f)?).ok().map(Some) };
    let tags = Tags {
        title: text(title)?,
        artist: text(artist)?,
        album: text(album)?,
        album_artist: text(album_artist)?,
        track: num(track)?,
        disc: num(disc)?,
        year: num(year)?,
        duration_ms: num(duration_ms)?,
        rate: num(rate)?,
        bits: num(bits)?,
    };
    Some(Entry { rel, size: num(size)??, mtime: num(mtime)??, kind, tags })
}

/// A number field: Some(None) when empty, None when it isn't one.
fn num<T: FromStr>(f: &[u8]) -> Option<Option<T>> {
    if f.is_empty() { Some(None) } else { std::str::from_utf8(f).ok()?.parse().ok().map(Some) }
}

fn escape(out: &mut Vec<u8>, bytes: &[u8]) {
    for chunk in bytes.utf8_chunks() {
        for b in chunk.valid().bytes() {
            match b {
                b'\t' => out.extend_from_slice(b"\\t"),
                b'\n' => out.extend_from_slice(b"\\n"),
                b'\r' => out.extend_from_slice(b"\\r"),
                b'\\' => out.extend_from_slice(b"\\\\"),
                _ => out.push(b),
            }
        }
        for b in chunk.invalid() {
            out.extend_from_slice(format!("\\x{b:02x}").as_bytes());
        }
    }
}

fn unescape(f: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(f.len());
    let mut it = f.iter();
    while let Some(&b) = it.next() {
        if b != b'\\' {
            out.push(b);
            continue;
        }
        out.push(match it.next()? {
            b't' => b'\t',
            b'n' => b'\n',
            b'r' => b'\r',
            b'\\' => b'\\',
            b'x' => u8::from_str_radix(std::str::from_utf8(&[*it.next()?, *it.next()?]).ok()?, 16).ok()?,
            _ => return None,
        });
    }
    Some(out)
}

/// Other volumes' indexes beside `p` (whose file is `own` bytes), kept newest first while they are at most 4 files
/// and 16 MiB in all; the rest removed. Best effort: the index itself is saved already.
fn prune(p: &Path, own: u64) {
    let dir = p.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let Ok(entries) = fs::read_dir(dir) else { return };
    let mut others: Vec<(SystemTime, u64, PathBuf)> = entries
        .flatten()
        .filter(|e| {
            let n = e.file_name();
            n.as_bytes().starts_with(b"library-") && n.as_bytes().ends_with(b".tsv") && Some(n.as_os_str()) != p.file_name()
        })
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            Some((m.modified().ok()?, m.len(), e.path()))
        })
        .collect();
    others.sort_by_key(|o| std::cmp::Reverse(o.0));
    let (mut files, mut bytes) = (1, own);
    for (_, len, path) in others {
        if files < VOLUMES && bytes + len <= BYTES as u64 {
            (files, bytes) = (files + 1, bytes + len);
        } else {
            let _ = fs::remove_file(path);
        }
    }
}
