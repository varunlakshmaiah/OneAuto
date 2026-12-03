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
    pmtiles_c(tiles, 1, kind, leaf, attribution)
}

/// `pmtiles` with the tiles' compression (1 none, 2 gzip) said: the tiles are stored as given, so gzip them first.
pub fn pmtiles_c(tiles: &[(u8, u32, u32, Vec<u8>)], comp: u8, kind: u8, leaf: bool, attribution: &str) -> Vec<u8> {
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
    archive([&root, &meta, &leaf_dir, &data], [2, comp, kind], (zmin, zmax), tiles.len() as u64)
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

/// 256×256 RGB pixels as a PNG (for a human to look at: the tests' and the render example's previews).
pub fn png(rgb: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    if let Some(img) = image::RgbImage::from_raw(SIZE as u32, SIZE as u32, rgb.to_vec()) {
        let _ = img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png);
    }
    out
}

fn field(out: &mut Vec<u8>, n: u64, body: &[u8]) {
    varint(out, n << 3 | 2);
    varint(out, body.len() as u64);
    out.extend_from_slice(body);
}

fn zz(v: i32) -> u64 {
    u64::from(((v << 1) ^ (v >> 31)) as u32)
}

/// Geometry commands for a feature of `parts` of points: `polygon` closes each (MVT commands), a line does not.
fn commands(parts: &[&[(i32, i32)]], polygon: bool) -> Vec<u8> {
    let (mut out, mut at) = (Vec::new(), (0, 0));
    for p in parts {
        varint(&mut out, 1 | 1 << 3);
        varint(&mut out, zz(p[0].0 - at.0));
        varint(&mut out, zz(p[0].1 - at.1));
        if p.len() > 1 {
            varint(&mut out, 2 | (p.len() as u64 - 1) << 3);
        }
        for w in p.windows(2) {
            varint(&mut out, zz(w[1].0 - w[0].0));
            varint(&mut out, zz(w[1].1 - w[0].1));
        }
        at = p[p.len() - 1];
        if polygon {
            varint(&mut out, 7 | 1 << 3);
        }
    }
    out
}

/// One MVT feature: `kind` 1 point, 2 line, 3 polygon; tags as key and value indexes; geometry commands.
pub fn mvt_feature(kind: u8, tags: &[u64], geometry: &[u8]) -> Vec<u8> {
    let mut f = Vec::new();
    let mut t = Vec::new();
    tags.iter().for_each(|&v| varint(&mut t, v));
    field(&mut f, 2, &t);
    varint(&mut f, 3 << 3);
    varint(&mut f, u64::from(kind));
    field(&mut f, 4, geometry);
    f
}

/// A feature to write: kind (1 point, 2 line, 3 polygon), its text tags, its parts.
pub type Feat<'a> = (u8, &'a [(&'a str, &'a str)], Vec<Vec<(i32, i32)>>);

/// One MVT layer: `feats` are (kind, tags as (key, value) text, parts) and the keys and values are shared.
pub fn mvt_layer(name: &str, extent: u64, feats: &[Feat]) -> Vec<u8> {
    let (mut keys, mut vals): (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());
    let mut body = Vec::new();
    field(&mut body, 1, name.as_bytes());
    let mut encoded = Vec::new();
    for (kind, tags, parts) in feats {
        let mut t = Vec::new();
        for (k, v) in *tags {
            let ki = keys.iter().position(|x| x == k).unwrap_or_else(|| (keys.push((*k).into()), keys.len() - 1).1);
            let vi = vals.iter().position(|x| x == v).unwrap_or_else(|| (vals.push((*v).into()), vals.len() - 1).1);
            t.extend([ki as u64, vi as u64]);
        }
        let refs: Vec<&[(i32, i32)]> = parts.iter().map(Vec::as_slice).collect();
        encoded.push(mvt_feature(*kind, &t, &commands(&refs, *kind == 3)));
    }
    encoded.iter().for_each(|f| field(&mut body, 2, f));
    keys.iter().for_each(|k| field(&mut body, 3, k.as_bytes()));
    for v in &vals {
        let mut b = Vec::new();
        field(&mut b, 1, v.as_bytes());
        field(&mut body, 4, &b);
    }
    varint(&mut body, 5 << 3);
    varint(&mut body, extent);
    body
}

fn rect(x0: i32, y0: i32, x1: i32, y1: i32) -> Vec<(i32, i32)> {
    vec![(x0, y0), (x1, y0), (x1, y1), (x0, y1)]
}

/// A hand-made tile in the Protomaps basemap schema v4's layers and kinds, on the 4096 grid: earth; a park with a
/// pond cut out; a lake and a river; four buildings; a highway, a major and a medium road, minor streets, a path, a
/// railway; a regional boundary; named roads, two places (one with a Kannada name) and a POI. It exercises each style rule; it is not any real place.
pub fn vector_tile() -> Vec<u8> {
    let mut t = Vec::new();
    let mut layer = |l: Vec<u8>| field(&mut t, 3, &l);
    layer(mvt_layer("earth", 4096, &[(3, &[("kind", "earth")], vec![rect(-100, -100, 4200, 4200)])]));
    // The pond is the park's hole (the inner ring runs the other way, as the spec has it).
    let mut pond = rect(500, 500, 900, 800);
    pond.reverse();
    layer(mvt_layer("landuse", 4096, &[(3, &[("kind", "park")], vec![rect(200, 200, 1500, 1200), pond]), (3, &[("kind", "industrial")], vec![rect(3000, 200, 3800, 900)])]));
    layer(mvt_layer(
        "water",
        4096,
        &[(3, &[("kind", "lake")], vec![vec![(2500, 2600), (3300, 2400), (3900, 2900), (3700, 3600), (2900, 3800), (2400, 3300)]]), (2, &[("kind", "river")], vec![vec![(0, 3700), (900, 3500), (1500, 3900), (2400, 3300)]])],
    ));
    layer(mvt_layer(
        "buildings",
        4096,
        &[(3, &[("kind", "building")], vec![rect(2100, 500, 2400, 800)]), (3, &[("kind", "building")], vec![rect(2500, 500, 2800, 800)]), (3, &[("kind", "building")], vec![rect(2100, 900, 2400, 1200)]), (3, &[("kind", "building")], vec![rect(2500, 900, 2800, 1200)])],
    ));
    layer(mvt_layer(
        "roads",
        4096,
        &[
            (2, &[("kind", "highway"), ("kind_detail", "motorway"), ("name", "NH 44")], vec![vec![(-100, 4000), (1200, 2700), (2300, 2000), (4200, 1900)]]),
            (2, &[("kind", "major_road"), ("name", "MG Road")], vec![vec![(-100, 1500), (4200, 1500)]]),
            (2, &[("kind", "medium_road"), ("name", "Church Street")], vec![vec![(1800, -100), (1800, 4200)]]),
            (2, &[("kind", "minor_road"), ("name", "Temple Lane")], vec![vec![(-100, 2400), (1700, 2400)], vec![(2800, -100), (2800, 1450)], vec![(3400, 1550), (3400, 2300), (3900, 2300)]]),
            (2, &[("kind", "path")], vec![vec![(400, 1300), (800, 1000), (1200, 1300)]]),
            (2, &[("kind", "rail")], vec![vec![(-100, 3000), (1000, 3050), (2000, 3300), (4200, 3950)]]),
        ],
    ));
    layer(mvt_layer("boundaries", 4096, &[(2, &[("kind", "region")], vec![vec![(0, 60), (2000, 100), (4096, 40)]])]));
    layer(mvt_layer(
        "places",
        4096,
        &[
            (1, &[("kind", "locality"), ("name", "Testville")], vec![vec![(2048, 1100)]]),
            // A Kannada local name (drawn shaped, in Noto Sans Kannada), with the English one beside it.
            (1, &[("kind", "locality"), ("kind_detail", "village"), ("name", "ಬೆಂಗಳೂರು"), ("name:en", "Bengaluru")], vec![vec![(700, 2000)]]),
        ],
    ));
    layer(mvt_layer("pois", 4096, &[(1, &[("kind", "cafe"), ("name", "Test Cafe")], vec![vec![(3300, 1000)]])]));
    t
}

/// An archive of `vector_tile` at z14 (tile type 1, MVT), its tile gzipped when `gz`.
pub fn vector_pmtiles(gz: bool) -> Vec<u8> {
    let tile = vector_tile();
    pmtiles_c(&[(14, 0, 0, if gz { gzip(&tile) } else { tile })], if gz { 2 } else { 1 }, 1, false, "© OpenStreetMap contributors")
}
