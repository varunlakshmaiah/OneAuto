// SPDX-License-Identifier: GPL-3.0-or-later
//! PMTiles version 3 (https://github.com/protomaps/PMTiles/blob/main/spec/v3/spec.md): the header, the directories,
//! tile ids on the Hilbert curve, and the bbox extract of a remote archive by range requests. Only what the tool needs:
//! internal compression none or gzip (what Protomaps builds use), and the tiles are copied as they are (their own
//! compression, type and bytes unchanged).

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;
use std::rc::Rc;

use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use oneauto_navtypes::Bbox;

use crate::http::Http;

pub const HEADER: usize = 127;
/// A directory decompresses to at most this much (a crafted one can't fill memory).
const DIR_MAX: u64 = 256 << 20;
/// Tiles listed for one extract at most (about 400 MB of ids); a larger region needs a lower --maxzoom.
const WANTED_MAX: u64 = 50_000_000;
/// Range requests: tiles within this gap are fetched together (the gap too), a batch is at most this long.
const GAP: u64 = 512 << 10;
const BATCH: u64 = 32 << 20;

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Header {
    pub root: (u64, u64),
    pub meta: (u64, u64),
    pub leaves: (u64, u64),
    pub data: (u64, u64),
    pub addressed: u64,
    pub entries: u64,
    pub contents: u64,
    pub clustered: bool,
    pub internal: u8,
    pub tile_comp: u8,
    pub tile_type: u8,
    pub min_zoom: u8,
    pub max_zoom: u8,
    /// West, south, east, north in 1e-7 degrees.
    pub bounds: [i32; 4],
    pub center_zoom: u8,
    /// Longitude, latitude in 1e-7 degrees.
    pub center: [i32; 2],
}

fn u64_at(b: &[u8], i: usize) -> u64 {
    u64::from_le_bytes(b[i..i + 8].try_into().unwrap())
}
fn i32_at(b: &[u8], i: usize) -> i32 {
    i32::from_le_bytes(b[i..i + 4].try_into().unwrap())
}

impl Header {
    pub fn parse(b: &[u8]) -> Result<Header, String> {
        if b.len() < HEADER || &b[..7] != b"PMTiles" {
            return Err("not a PMTiles file".into());
        }
        if b[7] != 3 {
            return Err(format!("PMTiles version {} is not supported (3)", b[7]));
        }
        let h = Header {
            root: (u64_at(b, 8), u64_at(b, 16)),
            meta: (u64_at(b, 24), u64_at(b, 32)),
            leaves: (u64_at(b, 40), u64_at(b, 48)),
            data: (u64_at(b, 56), u64_at(b, 64)),
            addressed: u64_at(b, 72),
            entries: u64_at(b, 80),
            contents: u64_at(b, 88),
            clustered: b[96] == 1,
            internal: b[97],
            tile_comp: b[98],
            tile_type: b[99],
            min_zoom: b[100],
            max_zoom: b[101],
            bounds: [i32_at(b, 102), i32_at(b, 106), i32_at(b, 110), i32_at(b, 114)],
            center_zoom: b[118],
            center: [i32_at(b, 119), i32_at(b, 123)],
        };
        if h.min_zoom > h.max_zoom || h.max_zoom > 30 {
            return Err("PMTiles header has an impossible zoom range".into());
        }
        Ok(h)
    }

    pub fn to_bytes(&self) -> [u8; HEADER] {
        let mut b = [0u8; HEADER];
        b[..7].copy_from_slice(b"PMTiles");
        b[7] = 3;
        for (i, v) in [self.root.0, self.root.1, self.meta.0, self.meta.1, self.leaves.0, self.leaves.1, self.data.0, self.data.1, self.addressed, self.entries, self.contents].iter().enumerate() {
            b[8 + i * 8..16 + i * 8].copy_from_slice(&v.to_le_bytes());
        }
        (b[96], b[97], b[98], b[99], b[100], b[101]) = (self.clustered as u8, self.internal, self.tile_comp, self.tile_type, self.min_zoom, self.max_zoom);
        for (i, v) in self.bounds.iter().enumerate() {
            b[102 + i * 4..106 + i * 4].copy_from_slice(&v.to_le_bytes());
        }
        b[118] = self.center_zoom;
        b[119..123].copy_from_slice(&self.center[0].to_le_bytes());
        b[123..127].copy_from_slice(&self.center[1].to_le_bytes());
        b
    }

    /// The header's own consistency against the file's length: every section inside it, zooms sane, a known compression.
    pub fn check(&self, file_len: u64) -> Result<(), String> {
        for (what, (o, l)) in [("root directory", self.root), ("metadata", self.meta), ("leaf directories", self.leaves), ("tile data", self.data)] {
            if o.checked_add(l).is_none_or(|e| e > file_len) {
                return Err(format!("the {what} runs past the end of the file ({o}+{l} > {file_len})"));
            }
        }
        if self.root.1 == 0 || self.data.1 == 0 {
            return Err("the root directory or the tile data is empty".into());
        }
        if self.internal > 2 && self.internal != 3 && self.internal != 4 {
            return Err("unknown internal compression".into());
        }
        Ok(())
    }
}

/// One directory entry: tiles `id..id+run` share the data at `offset`, `length` bytes; run 0: a leaf directory there.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Entry {
    pub id: u64,
    pub offset: u64,
    pub length: u32,
    pub run: u32,
}

fn varint(b: &[u8], i: &mut usize) -> Result<u64, String> {
    let (mut v, mut s) = (0u64, 0);
    loop {
        let c = *b.get(*i).ok_or("directory cut short")?;
        *i += 1;
        v |= u64::from(c & 0x7f).checked_shl(s).ok_or("bad varint")?;
        if c < 0x80 {
            return Ok(v);
        }
        s += 7;
        if s > 63 {
            return Err("bad varint".into());
        }
    }
}

fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8 & 0x7f) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// The compression codes: 1 none, 2 gzip. Others (brotli, zstd) are refused.
fn unpack(b: &[u8], internal: u8) -> Result<Vec<u8>, String> {
    match internal {
        1 => Ok(b.to_vec()),
        2 => {
            let mut out = Vec::new();
            GzDecoder::new(b).take(DIR_MAX + 1).read_to_end(&mut out).map_err(|e| format!("gzip: {e}"))?;
            if out.len() as u64 > DIR_MAX { Err("a directory is absurdly large".into()) } else { Ok(out) }
        }
        c => Err(format!("internal compression {c} is not supported (none or gzip)")),
    }
}

pub fn decode_dir(raw: &[u8], internal: u8) -> Result<Vec<Entry>, String> {
    let b = unpack(raw, internal)?;
    let mut i = 0;
    let n = varint(&b, &mut i)? as usize;
    if n > b.len() {
        return Err("directory entry count is impossible".into());
    }
    let mut e = vec![Entry { id: 0, offset: 0, length: 0, run: 0 }; n];
    let mut last = 0u64;
    for x in e.iter_mut() {
        last = last.checked_add(varint(&b, &mut i)?).ok_or("tile id overflow")?;
        x.id = last;
    }
    for x in e.iter_mut() {
        x.run = u32::try_from(varint(&b, &mut i)?).map_err(|_| "run length too large")?;
    }
    for x in e.iter_mut() {
        x.length = u32::try_from(varint(&b, &mut i)?).map_err(|_| "tile length too large")?;
    }
    for k in 0..n {
        let v = varint(&b, &mut i)?;
        e[k].offset = if v == 0 && k > 0 { e[k - 1].offset.checked_add(u64::from(e[k - 1].length)).ok_or("offset overflow")? } else { v.checked_sub(1).ok_or("bad offset")? };
    }
    Ok(e)
}

pub fn encode_dir(e: &[Entry], internal: u8) -> Vec<u8> {
    let mut b = Vec::new();
    put_varint(&mut b, e.len() as u64);
    let mut last = 0;
    for x in e {
        put_varint(&mut b, x.id - last);
        last = x.id;
    }
    for x in e {
        put_varint(&mut b, u64::from(x.run));
    }
    for x in e {
        put_varint(&mut b, u64::from(x.length));
    }
    for (k, x) in e.iter().enumerate() {
        if k > 0 && x.offset == e[k - 1].offset + u64::from(e[k - 1].length) {
            put_varint(&mut b, 0);
        } else {
            put_varint(&mut b, x.offset + 1);
        }
    }
    if internal == 2 {
        let mut g = GzEncoder::new(Vec::new(), Compression::default());
        g.write_all(&b).unwrap();
        g.finish().unwrap()
    } else {
        b
    }
}

/// The tile's id along the Hilbert curve, zoom by zoom (z0 is 0, z1 is 1 to 4, ...).
pub fn tile_id(z: u8, x: u32, y: u32) -> u64 {
    let mut acc = 0u64;
    for t in 0..z {
        acc += 1u64 << (2 * t);
    }
    let n = 1i64 << z;
    let (mut x, mut y, mut d) = (i64::from(x), i64::from(y), 0i64);
    let mut s = n / 2;
    while s > 0 {
        let rx = i64::from(x & s > 0);
        let ry = i64::from(y & s > 0);
        d += s * s * ((3 * rx) ^ ry);
        if ry == 0 {
            if rx == 1 {
                x = n - 1 - x;
                y = n - 1 - y;
            }
            std::mem::swap(&mut x, &mut y);
        }
        s /= 2;
    }
    acc + d as u64
}

/// The tile x and y ranges (inclusive) covering `b` at zoom `z` (Web Mercator, latitude limited to 85.0511).
fn tile_range(b: &Bbox, z: u8) -> (u32, u32, u32, u32) {
    let n = f64::from(1u32 << z);
    let x = |lon: f64| (((lon + 180.0) / 360.0 * n).floor().max(0.0) as u32).min((1 << z) - 1);
    let y = |lat: f64| {
        let r = lat.clamp(-85.0511, 85.0511).to_radians();
        (((1.0 - (r.tan() + 1.0 / r.cos()).ln() / std::f64::consts::PI) / 2.0 * n).floor().max(0.0) as u32).min((1 << z) - 1)
    };
    (x(b.west), x(b.east), y(b.north), y(b.south))
}

/// Tile `id` at `offset` in the output: joins the last entry's run when it follows it with the same data.
fn push(entries: &mut Vec<Entry>, id: u64, offset: u64, length: u32) {
    match entries.last_mut() {
        Some(p) if p.id + u64::from(p.run) == id && p.offset == offset && p.length == length => p.run += 1,
        _ => entries.push(Entry { id, offset, length, run: 1 }),
    }
}

/// What an extract wrote.
#[derive(Debug, PartialEq)]
pub struct Stats {
    pub tiles: u64,
    pub contents: u64,
    pub bytes: u64,
    pub requests: u64,
}

type Leaves = HashMap<u64, Rc<Vec<Entry>>>;

/// The entry holding tile `id` in the archive behind `get`, walking leaf directories (`leaves` caches them).
fn find(root: &[Entry], id: u64, h: &Header, get: &mut dyn FnMut(u64, u64) -> Result<Vec<u8>, String>, leaves: &mut Leaves) -> Result<Option<Entry>, String> {
    let mut held: Option<Rc<Vec<Entry>>> = None;
    for _ in 0..4 {
        let dir: &[Entry] = held.as_deref().map_or(root, |v| v.as_slice());
        let i = dir.partition_point(|e| e.id <= id);
        if i == 0 {
            return Ok(None);
        }
        let e = dir[i - 1];
        if e.run > 0 {
            return Ok((id < e.id + u64::from(e.run)).then_some(e));
        }
        if !leaves.contains_key(&e.offset) {
            if leaves.len() > 256 {
                leaves.clear();
            }
            if e.offset.checked_add(u64::from(e.length)).is_none_or(|x| x > h.leaves.1) {
                return Err("a leaf directory lies outside the leaf section".into());
            }
            let raw = get(h.leaves.0 + e.offset, u64::from(e.length))?;
            leaves.insert(e.offset, Rc::new(decode_dir(&raw, h.internal)?));
        }
        held = Some(leaves[&e.offset].clone());
    }
    Err("directories nested too deeply".into())
}

/// Extract the tiles of `bbox` (zooms up to `max_zoom`) from the archive at `url` into the file `out`.
pub fn extract(http: &dyn Http, url: &str, bbox: Bbox, max_zoom: Option<u8>, out: &Path, progress: &mut dyn FnMut(&str)) -> Result<Stats, String> {
    let requests = std::cell::Cell::new(0u64);
    let mut get = |o: u64, l: u64| {
        requests.set(requests.get() + 1);
        http.get_range(url, o, l)
    };
    let h = Header::parse(&get(0, HEADER as u64)?)?;
    if h.internal != 1 && h.internal != 2 {
        return Err(format!("internal compression {} is not supported (none or gzip)", h.internal));
    }
    let maxz = max_zoom.map_or(h.max_zoom, |m| m.min(h.max_zoom));
    let root = decode_dir(&get(h.root.0, h.root.1)?, h.internal)?;
    let meta = if h.meta.1 == 0 { Vec::new() } else { get(h.meta.0, h.meta.1)? };

    // Every tile id in the box, in id order.
    let mut wanted: Vec<u64> = Vec::new();
    for z in h.min_zoom..=maxz {
        let (x0, x1, y0, y1) = tile_range(&bbox, z);
        if wanted.len() as u64 + u64::from(x1 - x0 + 1) * u64::from(y1 - y0 + 1) > WANTED_MAX {
            return Err(format!("zoom {z} of this region has too many tiles; choose a smaller region or --maxzoom {}", z - 1));
        }
        for x in x0..=x1 {
            for y in y0..=y1 {
                wanted.push(tile_id(z, x, y));
            }
        }
    }
    wanted.sort_unstable();
    progress(&format!("{} tile positions in the region (zoom {}..{})", wanted.len(), h.min_zoom, maxz));

    let mut leaves = Leaves::new();
    let mut found: Vec<(u64, u64, u32)> = Vec::new(); // id, source offset, length
    for (n, id) in wanted.iter().enumerate() {
        if let Some(e) = find(&root, *id, &h, &mut get, &mut leaves)? {
            found.push((*id, e.offset, e.length));
        }
        if n % 200_000 == 199_999 {
            progress(&format!("directory walk {}%, {} tiles present", (n + 1) * 100 / wanted.len(), found.len()));
        }
    }
    drop(wanted);
    if found.is_empty() {
        return Err("the source archive has no tiles in this region".into());
    }

    // The data, in id order, batches of nearby ranges; one copy of data several tiles share.
    let tmp = out.with_extension("data.tmp");
    let mut data = File::create(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
    let mut put: HashMap<(u64, u32), u64> = HashMap::new();
    let mut entries: Vec<Entry> = Vec::new();
    let (mut written, mut i) = (0u64, 0);
    while i < found.len() {
        if let Some(&at) = put.get(&(found[i].1, found[i].2)) {
            push(&mut entries, found[i].0, at, found[i].2);
            i += 1;
            continue;
        }
        // A batch from found[i]: while the next new range starts at or just after the end of the last.
        let start = found[i].1;
        let mut end = start + u64::from(found[i].2);
        let mut j = i + 1;
        while j < found.len() {
            let (_, o, l) = found[j];
            if put.contains_key(&(o, l)) {
                j += 1;
            } else if o >= end && o - end <= GAP && o + u64::from(l) - start <= BATCH {
                end = o + u64::from(l);
                j += 1;
            } else {
                break;
            }
        }
        let buf = get(h.data.0 + start, end - start)?;
        for &(id, o, l) in &found[i..j] {
            let at = if let Some(a) = put.get(&(o, l)) {
                *a
            } else {
                let s = (o - start) as usize;
                data.write_all(&buf[s..s + l as usize]).map_err(|e| e.to_string())?;
                put.insert((o, l), written);
                written += u64::from(l);
                written - u64::from(l)
            };
            push(&mut entries, id, at, l);
        }
        progress(&format!("{} of {} tiles, {} MB", j, found.len(), written >> 20));
        i = j;
    }
    drop(data);
    let (tiles, contents) = (found.len() as u64, put.len() as u64);
    let hdr = Header {
        clustered: true,
        internal: h.internal,
        tile_comp: h.tile_comp,
        tile_type: h.tile_type,
        min_zoom: h.min_zoom,
        max_zoom: maxz,
        bounds: [(bbox.west * 1e7) as i32, (bbox.south * 1e7) as i32, (bbox.east * 1e7) as i32, (bbox.north * 1e7) as i32],
        center_zoom: maxz.min(10),
        center: [((bbox.west + bbox.east) * 5e6) as i32, ((bbox.south + bbox.north) * 5e6) as i32],
        addressed: tiles,
        contents,
        ..Header::default()
    };
    assemble(out, &tmp, hdr, &entries, &meta, 0)?;
    let _ = std::fs::remove_file(&tmp);
    Ok(Stats { tiles, contents, bytes: written, requests: requests.get() })
}

/// The archive file: header, root, metadata, leaves, the data in `data_file`. `leaf_size` 0: as the root alone if it
/// fits in the first 16 KiB, else leaves of at least 4096 entries (the root then at most about 1000 pointers).
pub fn assemble(out: &Path, data_file: &Path, mut h: Header, entries: &[Entry], meta: &[u8], leaf_size: usize) -> Result<(), String> {
    let (mut root, mut leaves) = (encode_dir(entries, h.internal), Vec::new());
    let size = if leaf_size > 0 { leaf_size } else { 4096.max(entries.len() / 1000 + 1) };
    if leaf_size > 0 || root.len() > 16384 - HEADER {
        let mut ptrs = Vec::new();
        for c in entries.chunks(size) {
            let d = encode_dir(c, h.internal);
            ptrs.push(Entry { id: c[0].id, offset: leaves.len() as u64, length: d.len() as u32, run: 0 });
            leaves.extend_from_slice(&d);
        }
        root = encode_dir(&ptrs, h.internal);
    }
    let data_len = std::fs::metadata(data_file).map_err(|e| e.to_string())?.len();
    h.root = (HEADER as u64, root.len() as u64);
    h.meta = (h.root.0 + h.root.1, meta.len() as u64);
    h.leaves = (h.meta.0 + h.meta.1, leaves.len() as u64);
    h.data = (h.leaves.0 + h.leaves.1, data_len);
    h.entries = entries.len() as u64;
    let mut f = File::create(out).map_err(|e| format!("{}: {e}", out.display()))?;
    let w = |e: std::io::Error| e.to_string();
    f.write_all(&h.to_bytes()).map_err(w)?;
    f.write_all(&root).map_err(w)?;
    f.write_all(meta).map_err(w)?;
    f.write_all(&leaves).map_err(w)?;
    std::io::copy(&mut File::open(data_file).map_err(w)?, &mut f).map_err(w)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::Fake;

    #[test]
    fn hilbert_ids_match_the_spec() {
        assert_eq!(tile_id(0, 0, 0), 0);
        assert_eq!([tile_id(1, 0, 0), tile_id(1, 0, 1), tile_id(1, 1, 1), tile_id(1, 1, 0)], [1, 2, 3, 4]);
        // Every tile of a zoom has a distinct id inside that zoom's block.
        let mut ids: Vec<u64> = (0..8).flat_map(|x| (0..8).map(move |y| tile_id(3, x, y))).collect();
        ids.sort_unstable();
        assert_eq!(ids, (21..85).collect::<Vec<u64>>());
    }

    #[test]
    fn directory_round_trip() {
        let e = vec![
            Entry { id: 0, offset: 0, length: 10, run: 1 },
            Entry { id: 1, offset: 10, length: 5, run: 3 },
            Entry { id: 9, offset: 0, length: 10, run: 1 },
            Entry { id: 300, offset: 1 << 40, length: 70000, run: 0 },
        ];
        for c in [1, 2] {
            assert_eq!(decode_dir(&encode_dir(&e, c), c).unwrap(), e);
        }
        assert!(decode_dir(&[0x80], 1).is_err());
        assert!(decode_dir(&[5, 1], 1).is_err());
        assert!(decode_dir(b"x", 7).is_err());
    }

    fn header() -> Header {
        Header { internal: 2, tile_comp: 2, tile_type: 1, min_zoom: 0, max_zoom: 5, clustered: true, ..Header::default() }
    }

    /// A source archive of every tile to zoom 5 (each tile's bytes name it, every 7th shares one blob), its
    /// directories split into leaves of 50 so the walk goes through them.
    fn source(dir: &Path) -> (Vec<u8>, HashMap<u64, Vec<u8>>) {
        let mut ids: Vec<(u64, (u8, u32, u32))> = Vec::new();
        for z in 0..=5u8 {
            for x in 0..1u32 << z {
                for y in 0..1u32 << z {
                    ids.push((tile_id(z, x, y), (z, x, y)));
                }
            }
        }
        ids.sort();
        let (mut data, mut entries, mut want) = (Vec::new(), Vec::new(), HashMap::new());
        for (n, (id, (z, x, y))) in ids.iter().enumerate() {
            let blob = if n % 7 == 0 { b"shared".to_vec() } else { format!("tile {z}/{x}/{y}").into_bytes() };
            let off = if n % 7 == 0 && n > 0 { 0 } else { data.len() as u64 };
            if n % 7 != 0 || n == 0 {
                data.extend_from_slice(&blob);
            }
            // Entry 0's blob is "shared" at offset 0; later multiples of 7 point at it.
            entries.push(Entry { id: *id, offset: off, length: blob.len() as u32, run: 1 });
            want.insert(*id, blob);
        }
        let df = dir.join("src.data");
        std::fs::write(&df, &data).unwrap();
        let out = dir.join("src.pmtiles");
        assemble(&out, &df, Header { addressed: ids.len() as u64, ..header() }, &entries, b"{\"name\":\"t\"}", 50).unwrap();
        (std::fs::read(&out).unwrap(), want)
    }

    fn tmpdir(n: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("oneauto-mappack-{n}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// Tile `id` read back from archive bytes, through the same directory walk.
    fn read_tile(arc: &[u8], id: u64) -> Option<Vec<u8>> {
        let h = Header::parse(arc).unwrap();
        h.check(arc.len() as u64).unwrap();
        let root = decode_dir(&arc[h.root.0 as usize..(h.root.0 + h.root.1) as usize], h.internal).unwrap();
        let mut get = |o: u64, l: u64| Ok(arc[o as usize..(o + l) as usize].to_vec());
        find(&root, id, &h, &mut get, &mut Leaves::new()).unwrap().map(|e| arc[(h.data.0 + e.offset) as usize..(h.data.0 + e.offset) as usize + e.length as usize].to_vec())
    }

    #[test]
    fn extract_a_box_from_a_fake_archive() {
        let d = tmpdir("extract");
        let (src, want) = source(&d);
        for id in want.keys() {
            assert_eq!(read_tile(&src, *id).as_ref(), want.get(id), "source tile {id}");
        }
        let fake = Fake::new(src);
        let out = d.join("out.pmtiles");
        // The north-east quarter of the world, to zoom 4.
        let bbox = Bbox { west: 10.0, south: 10.0, east: 170.0, north: 80.0 };
        let mut log = Vec::new();
        let st = extract(&fake, "https://example.invalid/x.pmtiles", bbox, Some(4), &out, &mut |m| log.push(m.to_string())).unwrap();
        let got = std::fs::read(&out).unwrap();
        let h = Header::parse(&got).unwrap();
        assert_eq!((h.max_zoom, h.tile_type, h.internal, h.addressed), (4, 1, 2, st.tiles));
        assert_eq!(h.bounds[0], 100_000_000);
        assert!(st.tiles > 0 && st.requests > 3 && fake.requests.get() as u64 == st.requests);
        let mut inside = 0;
        for z in 0..=5u8 {
            let (x0, x1, y0, y1) = if z <= 4 { tile_range(&bbox, z) } else { (1, 0, 1, 0) };
            for x in 0..1u32 << z {
                for y in 0..1u32 << z {
                    let id = tile_id(z, x, y);
                    let is_in = z <= 4 && (x0..=x1).contains(&x) && (y0..=y1).contains(&y);
                    assert_eq!(read_tile(&got, id), is_in.then(|| want[&id].clone()), "tile {z}/{x}/{y}");
                    inside += is_in as u64;
                }
            }
        }
        assert_eq!(inside, st.tiles);
        assert!(st.contents < st.tiles, "shared blobs are stored once");
        // Metadata carried over.
        assert_eq!(&got[h.meta.0 as usize..(h.meta.0 + h.meta.1) as usize], b"{\"name\":\"t\"}");
    }

    #[test]
    fn refuses_what_it_cannot_read() {
        let fake = Fake::new(vec![0u8; 400]);
        let r = extract(&fake, "u", Bbox { west: 0.0, south: 0.0, east: 1.0, north: 1.0 }, None, Path::new("/nonexistent/x"), &mut |_| {});
        assert!(r.unwrap_err().contains("not a PMTiles"));
        let mut b = header().to_bytes();
        b[7] = 2;
        assert!(Header::parse(&b).unwrap_err().contains("version"));
        assert!(header().check(10).is_err());
    }
}
