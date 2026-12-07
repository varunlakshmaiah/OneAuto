// SPDX-License-Identifier: GPL-3.0-or-later
//! PMTiles v3, read only (github.com/protomaps/PMTiles, spec/v3/spec.md): the 127-byte header, the directories (the
//! root, then leaves), a tile's bytes. One file, no SQLite. The file is untrusted input (a USB drive): every offset and
//! length is checked against the file and the section it points into, every size is capped (a directory stored and
//! decompressed, its entries, the leaves' depth, a tile), the directories kept parsed are bounded in bytes for all the
//! files together, and anything malformed is an `InvalidData` error with the reason, never a panic (the random-bytes,
//! truncation and decompression-bomb tests).

use std::fs::File;
use std::io::{Error, ErrorKind, Read, Result};
use std::os::unix::fs::FileExt;

use oneauto_maps::proto::Info;

pub const HEADER: usize = 127;
/// A directory as stored (the spec keeps the header and the root in the first 16 KiB; leaves are larger).
const DIR_MAX: u64 = 1 << 20;
/// A directory or the metadata once decompressed.
const PLAIN_MAX: u64 = 8 << 20;
/// One raster tile's bytes.
pub const TILE_MAX: u64 = 2 << 20;
/// The root and its leaves: the spec discourages more than one level of leaves; the reference readers go three deep.
const DEPTH: usize = 4;
/// Entries in one directory at most: 8 MiB parsed (security review L1: a crafted 8 MiB directory was 2 million
/// entries, 64 MiB). Real archives' leaves hold some thousands.
pub const ENTRIES: u64 = 1 << 18;
/// Leaf directories kept parsed, all files together: at most this many, and `LEAF_BYTES` (a pan stays in one or two).
const LEAVES: usize = 64;
pub const LEAF_BYTES: usize = 24 << 20;
/// Zoom levels past this are refused (4^z must fit the tile id).
pub const MAX_ZOOM: u8 = oneauto_maps::proto::MAX_ZOOM;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Png,
    Jpeg,
    Webp,
    /// Mapbox Vector Tiles (Protomaps basemap schema v4), drawn by crate::render.
    Mvt,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Header {
    /// Each section's offset from the start of the file and its length.
    pub root: (u64, u64),
    pub meta: (u64, u64),
    pub leaves: (u64, u64),
    pub data: (u64, u64),
    /// Compression of the directories and metadata, and of the tiles: 1 none, 2 gzip (0, unknown, read as none).
    pub internal: u8,
    pub tiles: u8,
    pub kind: Kind,
    pub min_zoom: u8,
    pub max_zoom: u8,
    /// West, south, east, north, in degrees.
    pub bounds: [f64; 4],
    /// Zoom, longitude, latitude: where the map opens.
    pub center: (u8, f64, f64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    pub id: u64,
    pub offset: u64,
    pub len: u64,
    /// Tiles from `id` sharing these bytes; 0: a leaf directory.
    pub run: u64,
}

pub fn bad(why: impl Into<String>) -> Error {
    Error::new(ErrorKind::InvalidData, why.into())
}

impl Header {
    pub fn parse(b: &[u8], file_len: u64) -> Result<Header> {
        if b.len() < HEADER || &b[..7] != b"PMTiles" {
            return Err(bad("not a PMTiles file"));
        }
        if b[7] != 3 {
            return Err(bad(format!("PMTiles version {}: only version 3 is read", b[7])));
        }
        let u = |i: usize| u64::from_le_bytes(b[i..i + 8].try_into().unwrap_or_default());
        let deg = |i: usize| f64::from(i32::from_le_bytes(b[i..i + 4].try_into().unwrap_or_default())) / 1e7;
        let section = |i: usize| -> Result<(u64, u64)> {
            let (off, len) = (u(i), u(i + 8));
            match off.checked_add(len) {
                Some(end) if end <= file_len => Ok((off, len)),
                _ => Err(bad("a section runs past the end of the file (cut short?)")),
            }
        };
        let kind = match b[99] {
            2 => Kind::Png,
            3 => Kind::Jpeg,
            4 => Kind::Webp,
            1 => Kind::Mvt,
            6 => return Err(bad("MapLibre tiles (MLT): OneAuto draws Mapbox vector tiles (MVT), PNG, JPEG or WebP")),
            t => return Err(bad(format!("tile type {t}: OneAuto draws MVT, PNG, JPEG or WebP tiles"))),
        };
        let (internal, tiles) = (b[97], b[98]);
        if internal > 2 || tiles > 2 {
            return Err(bad("brotli or zstd compression: OneAuto reads gzip or none (make the file with gzip)"));
        }
        let (min_zoom, max_zoom) = (b[100], b[101]);
        if min_zoom > max_zoom || max_zoom > MAX_ZOOM {
            return Err(bad(format!("zoom levels {min_zoom} to {max_zoom}: not a range OneAuto reads")));
        }
        let h = Header {
            root: section(8)?,
            meta: section(24)?,
            leaves: section(40)?,
            data: section(56)?,
            internal,
            tiles,
            kind,
            min_zoom,
            max_zoom,
            bounds: [deg(102), deg(106), deg(110), deg(114)],
            center: (b[118], deg(119), deg(123)),
        };
        if h.root.1 == 0 || h.root.1 > DIR_MAX {
            return Err(bad("no root directory"));
        }
        Ok(h)
    }
}

/// `b` decompressed as `comp` says, at most `max` bytes.
pub fn plain(b: Vec<u8>, comp: u8, max: u64) -> Result<Vec<u8>> {
    match comp {
        0 | 1 => Ok(b),
        2 => {
            let mut out = Vec::new();
            flate2::read::GzDecoder::new(&b[..]).take(max + 1).read_to_end(&mut out)?;
            if out.len() as u64 > max {
                return Err(bad("too large once decompressed"));
            }
            Ok(out)
        }
        _ => Err(bad("unknown compression")),
    }
}

/// A protobuf varint at `b[*i..]`.
fn varint(b: &[u8], i: &mut usize) -> Result<u64> {
    let mut v = 0u64;
    for shift in (0..64).step_by(7) {
        let byte = *b.get(*i).ok_or_else(|| bad("a directory is cut short"))?;
        *i += 1;
        v |= u64::from(byte & 0x7f).checked_shl(shift).filter(|_| shift < 63 || byte < 2).ok_or_else(|| bad("a number too large"))?;
        if byte & 0x80 == 0 {
            return Ok(v);
        }
    }
    Err(bad("a number too large"))
}

/// A directory once decompressed: the count, then the tile ids (each the step from the one before), run lengths,
/// lengths, and offsets (0: right after the entry before; else the offset plus one).
pub fn parse_dir(b: &[u8]) -> Result<Vec<Entry>> {
    let mut i = 0;
    let n = varint(b, &mut i)?;
    // Four numbers an entry, a byte each at least.
    if n == 0 || n.saturating_mul(4) > b.len() as u64 {
        return Err(bad("a directory's count is wrong"));
    }
    if n > ENTRIES {
        return Err(bad(format!("a directory of {n} entries: more than {ENTRIES}")));
    }
    let mut e = vec![Entry { id: 0, offset: 0, len: 0, run: 0 }; n as usize];
    let mut id = 0u64;
    for x in e.iter_mut() {
        id = id.checked_add(varint(b, &mut i)?).ok_or_else(|| bad("a tile id too large"))?;
        x.id = id;
    }
    for x in e.iter_mut() {
        x.run = varint(b, &mut i)?;
    }
    for x in e.iter_mut() {
        x.len = varint(b, &mut i)?;
        if x.len == 0 {
            return Err(bad("an empty entry"));
        }
    }
    for k in 0..e.len() {
        e[k].offset = match varint(b, &mut i)? {
            0 if k > 0 => e[k - 1].offset.checked_add(e[k - 1].len).ok_or_else(|| bad("an offset too large"))?,
            0 => return Err(bad("the first entry has no offset")),
            v => v - 1,
        };
    }
    Ok(e)
}

/// The entry for `id`: the last one starting at or before it.
fn find(dir: &[Entry], id: u64) -> Option<Entry> {
    dir.partition_point(|e| e.id <= id).checked_sub(1).map(|i| dir[i])
}

/// z/x/y as a tile id: the tiles of every zoom before `z`, then the position on zoom `z`'s Hilbert curve.
pub fn tile_id(z: u8, x: u32, y: u32) -> u64 {
    let n = 1u64 << z;
    let (mut x, mut y, mut d) = (u64::from(x), u64::from(y), 0);
    let mut s = n / 2;
    while s > 0 {
        let (rx, ry) = (u64::from(x & s > 0), u64::from(y & s > 0));
        d += s * s * ((3 * rx) ^ ry);
        if ry == 0 {
            if rx == 1 {
                (x, y) = (n - 1 - x, n - 1 - y);
            }
            (x, y) = (y, x);
        }
        s /= 2;
    }
    ((1u64 << (2 * u32::from(z))) - 1) / 3 + d
}

/// The leaf directories read, every open file's together, the least recently used going first past `LEAVES` or
/// `LEAF_BYTES`; keyed by the file's id and the leaf's offset.
#[derive(Default)]
pub struct Leaves {
    list: Vec<((usize, u64), Vec<Entry>)>,
    bytes: usize,
}

fn dir_bytes(d: &[Entry]) -> usize {
    std::mem::size_of_val(d)
}

impl Leaves {
    fn get(&mut self, key: (usize, u64), load: impl FnOnce() -> Result<Vec<Entry>>) -> Result<&[Entry]> {
        let i = match self.list.iter().position(|l| l.0 == key) {
            Some(i) => i,
            None => {
                let dir = load()?;
                while !self.list.is_empty() && (self.list.len() >= LEAVES || self.bytes + dir_bytes(&dir) > LEAF_BYTES) {
                    self.bytes -= dir_bytes(&self.list.remove(0).1);
                }
                self.bytes += dir_bytes(&dir);
                self.list.push((key, dir));
                self.list.len() - 1
            }
        };
        // The most recently used last.
        let l = self.list.remove(i);
        self.list.push(l);
        Ok(&self.list[self.list.len() - 1].1)
    }

    /// File `id`'s leaves gone (the file closed).
    pub fn forget(&mut self, id: usize) {
        self.list.retain(|l| l.0.0 != id);
        self.bytes = self.list.iter().map(|l| dir_bytes(&l.1)).sum();
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }
}

/// An open archive: its header, its root directory, its name and attribution from the metadata.
pub struct Archive {
    file: File,
    len: u64,
    /// Its key among the leaves (the server's: the place of its `open`).
    pub id: usize,
    pub header: Header,
    root: Vec<Entry>,
    pub name: String,
    pub attribution: String,
}

impl Archive {
    /// The archive in `file` (opened by the caller: the server checks where it is and that it is a regular file).
    pub fn new(file: File) -> Result<Archive> {
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(bad("not a file"));
        }
        let len = meta.len();
        let mut head = [0u8; HEADER];
        file.read_exact_at(&mut head, 0).map_err(|_| bad("too short for a PMTiles file"))?;
        let header = Header::parse(&head, len)?;
        let mut a = Archive { file, len, id: 0, root: Vec::new(), name: String::new(), attribution: String::new(), header };
        a.root = parse_dir(&a.section(a.header.root, 0, a.header.root.1, DIR_MAX)?)?;
        // The metadata is optional to OneAuto: a bad one leaves the name and attribution empty, the map still draws.
        if let Ok(json) = a.section(a.header.meta, 0, a.header.meta.1, DIR_MAX).and_then(|m| serde_json::from_slice::<serde_json::Value>(&m).map_err(|_| bad("metadata"))) {
            let text = |k: &str| json.get(k).and_then(|v| v.as_str()).map(strip_tags).unwrap_or_default();
            (a.name, a.attribution) = (text("name"), text("attribution"));
        }
        Ok(a)
    }

    /// `len` bytes at `off` inside `section` (offset, length), decompressed as the directories are, at most `max` stored.
    fn section(&self, section: (u64, u64), off: u64, len: u64, max: u64) -> Result<Vec<u8>> {
        let raw = self.read(section, off, len, max)?;
        plain(raw, self.header.internal, PLAIN_MAX)
    }

    fn read(&self, (base, size): (u64, u64), off: u64, len: u64, max: u64) -> Result<Vec<u8>> {
        if len > max {
            return Err(bad("an entry too large"));
        }
        match off.checked_add(len) {
            Some(end) if end <= size && base.saturating_add(end) <= self.len => {}
            _ => return Err(bad("an entry points outside its section")),
        }
        let mut b = vec![0u8; len as usize];
        self.file.read_exact_at(&mut b, base + off)?;
        Ok(b)
    }

    /// The root directory's parsed bytes (the server bounds all files' together).
    pub fn root_bytes(&self) -> usize {
        dir_bytes(&self.root)
    }

    /// What OneAuto is told about it, in range whatever the header says.
    pub fn info(&self) -> Info {
        let h = &self.header;
        let (lon, lat) = (|v: f64| v.clamp(-180.0, 180.0), |v: f64| v.clamp(-90.0, 90.0));
        let [w, s, e, n] = h.bounds;
        Info {
            name: self.name.clone(),
            attribution: self.attribution.clone(),
            min_zoom: h.min_zoom,
            max_zoom: h.max_zoom,
            bounds: [lon(w), lat(s), lon(e), lat(n)],
            center: (h.center.0.min(h.max_zoom), lon(h.center.1), lat(h.center.2)),
        }
    }

    /// Tile z/x/y's bytes as stored (a PNG, JPEG or WebP), or `None` where the archive has none; leaves read through
    /// `leaves`.
    pub fn tile(&mut self, leaves: &mut Leaves, z: u8, x: u32, y: u32) -> Result<Option<Vec<u8>>> {
        let h = &self.header;
        if z < h.min_zoom || z > h.max_zoom || u64::from(x) >= 1 << z || u64::from(y) >= 1 << z {
            return Ok(None);
        }
        let id = tile_id(z, x, y);
        let mut at = find(&self.root, id);
        for _ in 0..DEPTH {
            let Some(e) = at else { return Ok(None) };
            if e.run > 0 {
                if id >= e.id.saturating_add(e.run) {
                    return Ok(None);
                }
                let raw = self.read(self.header.data, e.offset, e.len, TILE_MAX)?;
                return plain(raw, self.header.tiles, TILE_MAX).map(Some);
            }
            at = find(leaves.get((self.id, e.offset), || parse_dir(&self.section(self.header.leaves, e.offset, e.len, DIR_MAX)?))?, id);
        }
        Err(bad("directories nested too deep"))
    }
}

/// Text without its HTML tags (an attribution is often a link), at most 200 characters.
fn strip_tags(s: &str) -> String {
    let mut out = String::new();
    let mut tag = false;
    for c in s.chars() {
        match c {
            '<' => tag = true,
            '>' => tag = false,
            c if !tag && !c.is_control() => out.push(c),
            _ => {}
        }
    }
    out.replace("&copy;", "©").replace("&amp;", "&").trim().chars().take(200).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Directory and header parsers on their own: random bytes, varints of every length, counts of 2^63, headers with
    /// every byte changed: an answer each time, and a directory's size follows its bytes, never its claimed count.
    #[test]
    fn directory_and_header_parsers_survive_hostile_bytes() {
        let mut s: u64 = 0xD6E8_FEB8_6659_FD93;
        let mut rnd = || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            s
        };
        for _ in 0..20_000 {
            let n = (rnd() % 64) as usize;
            let b: Vec<u8> = (0..n).map(|_| if rnd() % 3 == 0 { 0x80 | rnd() as u8 } else { rnd() as u8 }).collect();
            if let Ok(d) = parse_dir(&b) {
                assert!(d.len() <= b.len());
            }
        }
        for count in [1u64 << 63, u64::MAX, 1 << 40, ENTRIES + 1] {
            let mut b = Vec::new();
            let mut v = count;
            while v >= 0x80 {
                b.push(v as u8 | 0x80);
                v >>= 7;
            }
            b.push(v as u8);
            b.resize(b.len() + 64, 1);
            assert!(parse_dir(&b).is_err(), "{count}");
        }
        let mut h = vec![0u8; HEADER];
        h[..7].copy_from_slice(b"PMTiles");
        h[7] = 3;
        for _ in 0..20_000 {
            let mut c = h.clone();
            for _ in 0..1 + rnd() % 6 {
                let i = (rnd() as usize) % c.len();
                c[i] = if rnd() % 2 == 0 { 0xFF } else { rnd() as u8 };
            }
            let _ = Header::parse(&c, rnd() % (1 << 40));
            let _ = Header::parse(&c[..(rnd() as usize) % c.len()], 1 << 30);
        }
    }

    /// The spec's own examples.
    #[test]
    fn tile_ids_follow_the_spec() {
        for (z, x, y, id) in [(0, 0, 0, 0), (1, 0, 0, 1), (1, 0, 1, 2), (1, 1, 1, 3), (1, 1, 0, 4), (2, 0, 0, 5), (12, 3423, 1763, 19_078_479)] {
            assert_eq!(tile_id(z, x, y), id, "{z}/{x}/{y}");
        }
    }

    #[test]
    fn varints_and_their_limits() {
        let mut i = 0;
        assert_eq!(varint(&[0xac, 0x02], &mut i).unwrap(), 300);
        let mut i = 0;
        let max = [0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01];
        assert_eq!(varint(&max, &mut i).unwrap(), u64::MAX);
        for b in [&[0xff; 11][..], &[0x80][..], &[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x02][..]] {
            assert!(varint(b, &mut 0).is_err(), "{b:?}");
        }
    }

    /// The leaves kept stay within their count and bytes, however many are read; a closed file's go.
    #[test]
    fn the_leaves_kept_are_bounded() {
        let mut l = Leaves::default();
        let dir = vec![Entry { id: 0, offset: 0, len: 1, run: 1 }; 100_000];
        for i in 0..100usize {
            l.get((i % 3, i as u64), || Ok(dir.clone())).unwrap();
            assert!(l.bytes() <= LEAF_BYTES && l.list.len() <= LEAVES, "{i}");
        }
        for i in 0..100usize {
            l.get((i % 3, 1000 + i as u64), || Ok(vec![Entry { id: 0, offset: 0, len: 1, run: 1 }])).unwrap();
        }
        assert_eq!(l.list.len(), LEAVES);
        l.forget(0);
        assert!(l.list.iter().all(|x| x.0.0 != 0) && l.bytes() == dir_bytes(&[Entry { id: 0, offset: 0, len: 1, run: 1 }]) * l.list.len());
    }

    #[test]
    fn tags_go_from_an_attribution() {
        assert_eq!(strip_tags("<a href=\"https://www.openstreetmap.org/copyright\">&copy; OpenStreetMap contributors</a>"), "© OpenStreetMap contributors");
    }
}
