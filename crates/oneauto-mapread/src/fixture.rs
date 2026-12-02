// SPDX-License-Identifier: GPL-3.0-or-later
//! Fixtures: a small PMTiles writer for the tests (OneAuto's, the reader's), of synthetic tiles (oneauto_maps::synth)
//! as PNGs; and the raw pieces for crafted files (a decompression bomb, a directory too large).

use std::io::Write;

use crate::pmtiles::tile_id;
use oneauto_maps::synth::tile;
use oneauto_maps::tiles::SIZE;

pub fn varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

pub fn gzip(b: &[u8]) -> Vec<u8> {
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    e.write_all(b).and_then(|_| e.finish()).unwrap_or_default()
}

/// A directory of `(id, offset, len, run)` entries, encoded as the spec says.
pub fn dir(entries: &[(u64, u64, u64, u64)]) -> Vec<u8> {
    let mut out = Vec::new();
    varint(&mut out, entries.len() as u64);
    let mut last = 0;
    for e in entries {
        varint(&mut out, e.0 - last);
        last = e.0;
    }
    entries.iter().for_each(|e| varint(&mut out, e.3));
    entries.iter().for_each(|e| varint(&mut out, e.2));
    for (i, e) in entries.iter().enumerate() {
        let next = i > 0 && e.1 == entries[i - 1].1 + entries[i - 1].2;
        varint(&mut out, if next { 0 } else { e.1 + 1 });
    }
    out
}

/// A PMTiles v3 archive of `tiles` (z, x, y, bytes) of type `kind` (2 PNG, 3 JPEG, 4 WebP), its directories gzipped;
/// with `leaf`, every entry in one leaf directory under the root (as large archives have them).
pub fn pmtiles(tiles: &[(u8, u32, u32, Vec<u8>)], kind: u8, leaf: bool, attribution: &str) -> Vec<u8> {
    let mut sorted: Vec<(u64, &Vec<u8>)> = tiles.iter().map(|t| (tile_id(t.0, t.1, t.2), &t.3)).collect();
    sorted.sort_by_key(|t| t.0);
    let (mut data, mut entries) = (Vec::new(), Vec::new());
    for (id, b) in sorted {
        entries.push((id, data.len() as u64, b.len() as u64, 1));
        data.extend_from_slice(b);
    }
    let leaf_dir = if leaf { gzip(&dir(&entries)) } else { Vec::new() };
    let root = if leaf { gzip(&dir(&[(entries[0].0, 0, leaf_dir.len() as u64, 0)])) } else { gzip(&dir(&entries)) };
    let meta = gzip(serde_json::json!({ "name": "OneAuto test map", "attribution": attribution }).to_string().as_bytes());
    let (zmin, zmax) = (tiles.iter().map(|t| t.0).min().unwrap_or(0), tiles.iter().map(|t| t.0).max().unwrap_or(0));
    archive([&root, &meta, &leaf_dir, &data], [2, 1, kind], (zmin, zmax), tiles.len() as u64)
}

/// An archive of raw sections (root, metadata, leaves, tile data, as stored), compressions (directories, tiles) and
/// tile type `ctk`, zooms and tile count: a header that says so, then the sections.
pub fn archive(sections: [&[u8]; 4], ctk: [u8; 3], (zmin, zmax): (u8, u8), n: u64) -> Vec<u8> {
    let [root, meta, leaf_dir, data] = sections;
    let root_at = 127u64;
    let meta_at = root_at + root.len() as u64;
    let leaves_at = meta_at + meta.len() as u64;
    let data_at = leaves_at + leaf_dir.len() as u64;
    let mut h = b"PMTiles\x03".to_vec();
    for v in [root_at, root.len() as u64, meta_at, meta.len() as u64, leaves_at, leaf_dir.len() as u64, data_at, data.len() as u64] {
        h.extend_from_slice(&v.to_le_bytes());
    }
    for v in [n, n, n] {
        h.extend_from_slice(&v.to_le_bytes());
    }
    h.extend_from_slice(&[1, ctk[0], ctk[1], ctk[2], zmin, zmax]);
    for d in [-180.0, -85.0, 180.0, 85.0] {
        h.extend_from_slice(&((d * 1e7) as i32).to_le_bytes());
    }
    h.push(zmin);
    h.extend_from_slice(&0i32.to_le_bytes());
    h.extend_from_slice(&0i32.to_le_bytes());
    assert_eq!(h.len(), 127);
    [&h[..], root, meta, leaf_dir, data].concat()
}

/// Every tile of zooms `zooms` as a PNG of `tile`: a few levels make a fixture of some kilobytes.
pub fn png_tiles(zooms: std::ops::RangeInclusive<u8>) -> Vec<(u8, u32, u32, Vec<u8>)> {
    let mut out = Vec::new();
    for z in zooms {
        for x in 0..1u32 << z {
            for y in 0..1u32 << z {
                let mut png = Vec::new();
                let img = image::RgbImage::from_raw(SIZE as u32, SIZE as u32, tile(z, x, y)).unwrap_or_default();
                if img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).is_ok() {
                    out.push((z, x, y, png));
                }
            }
        }
    }
    out
}
