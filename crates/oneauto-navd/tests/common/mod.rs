// SPDX-License-Identifier: GPL-3.0-or-later
//! Synthetic packs for the tests: two small grid cities (Bengaluru-ish and Mysuru-ish) with a road graph and a place
//! index each, a tiles-only pack, an unusable one, all built by the real builders from hand-made OSM elements.
#![allow(dead_code)]

use std::path::{Path, PathBuf};

use oneauto_navtypes::{Bbox, LatLon};

#[path = "../../../oneauto-mappack/src/sha256.rs"]
#[allow(dead_code)]
mod sha256;

pub const GRID: usize = 8;
const D: f64 = 0.001;
/// Grid corners (south-west) of the two cities.
pub const BLR: LatLon = LatLon::new(12.90, 77.50);
pub const MYS: LatLon = LatLon::new(12.30, 76.60);

pub fn temp(name: &str) -> PathBuf {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let d = std::env::temp_dir().join(format!("oneauto-navd-{name}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

pub fn grid_point(corner: LatLon, i: usize, j: usize) -> LatLon {
    LatLon::new(corner.lat + i as f64 * D, corner.lon + j as f64 * D)
}

/// route.oar bytes: an 8 by 8 grid of residential streets, row i named "Row i Road", column j "Column j Road".
pub fn graph_bytes(corner: LatLon) -> Vec<u8> {
    use oneauto_route::build::{BuildOptions, Element, build_bytes};
    let mut els = Vec::new();
    let id = |i: usize, j: usize| (i * GRID + j + 1) as i64;
    for i in 0..GRID {
        for j in 0..GRID {
            let p = grid_point(corner, i, j);
            els.push(Element::Node { id: id(i, j), lat: p.lat, lon: p.lon, signal: false });
        }
    }
    let mut next = 10_000;
    let mut way = |nodes: Vec<i64>, name: String| {
        next += 1;
        Element::Way { id: next, nodes, tags: vec![("highway".into(), "residential".into()), ("name".into(), name)] }
    };
    let mut ways = Vec::new();
    for i in 0..GRID {
        ways.push(way((0..GRID).map(|j| id(i, j)).collect(), format!("Row {i} Road")));
        ways.push(way((0..GRID).map(|j| id(j, i)).collect(), format!("Column {i} Road")));
    }
    els.extend(ways);
    let world = Bbox { west: -180.0, south: -90.0, east: 180.0, north: 90.0 };
    build_bytes(&mut els, world, &BuildOptions::default(), &mut |_| {}).expect("build graph").0
}

/// search.oas bytes: cafes and a suburb on the grid's corners.
pub fn index_bytes(corner: LatLon, city: &str, bbox: Bbox) -> Vec<u8> {
    use oneauto_search::build::{Element, build_from};
    let tags = |t: &[(&str, &str)]| t.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<Vec<_>>();
    let node = |id: i64, p: LatLon, t: &[(&str, &str)]| Element::Node { id, lat: p.lat, lon: p.lon, tags: tags(t) };
    let mut els = vec![
        node(1, grid_point(corner, 3, 3), &[("amenity", "cafe"), ("name", &format!("{city} Coffee House"))]),
        node(2, grid_point(corner, 5, 2), &[("amenity", "cafe"), ("name", &format!("{city} Tea Room"))]),
        node(3, grid_point(corner, 1, 6), &[("place", "suburb"), ("name", &format!("{city} Layout"))]),
        node(4, grid_point(corner, 6, 6), &[("amenity", "fuel"), ("name", "Petrol Pump")]),
    ];
    els.sort_by_key(|e| match e {
        Element::Node { id, .. } => *id,
        _ => 0,
    });
    // Unique per call: tests run in parallel and build the same city's index.
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let out = std::env::temp_dir().join(format!("oneauto-navd-idx-{}-{}-{}.oas", std::process::id(), city, N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    build_from(&mut els, &out, bbox, &mut |_| {}).expect("build index");
    let b = std::fs::read(&out).unwrap();
    let _ = std::fs::remove_file(&out);
    b
}

pub fn box_of(corner: LatLon) -> Bbox {
    Bbox { west: corner.lon - 0.02, south: corner.lat - 0.02, east: corner.lon + 0.03, north: corner.lat + 0.03 }
}

pub struct Files<'a> {
    pub tiles: &'a [u8],
    pub route: Option<&'a [u8]>,
    pub search: Option<&'a [u8]>,
}

/// A pack folder `media/<volume>/maps/<id>` with a manifest that has every checksum.
pub fn pack(media: &Path, volume: &str, id: &str, bbox: Bbox, f: Files) -> PathBuf {
    let dir = media.join(volume).join("maps").join(id);
    std::fs::create_dir_all(&dir).unwrap();
    let sum = |b: &[u8]| {
        let mut h = sha256::Sha256::default();
        h.update(b);
        h.finish()
    };
    std::fs::write(dir.join("tiles.pmtiles"), f.tiles).unwrap();
    let mut m = format!(
        "{{\"format\":1,\"id\":\"{id}\",\"name\":\"Pack {id}\",\"bbox\":[{},{},{},{}],\"created\":\"2026-12-01\",\"attribution\":\"© OpenStreetMap contributors (ODbL)\",\"tiles\":{{\"file\":\"tiles.pmtiles\",\"kind\":\"mvt\",\"minzoom\":0,\"maxzoom\":15,\"sha256\":\"{}\"}}",
        bbox.west,
        bbox.south,
        bbox.east,
        bbox.north,
        sum(f.tiles)
    );
    if let Some(r) = f.route {
        std::fs::write(dir.join("route.oar"), r).unwrap();
        m += &format!(",\"route\":{{\"file\":\"route.oar\",\"profile\":\"car\",\"sha256\":\"{}\"}}", sum(r));
    }
    if let Some(s) = f.search {
        std::fs::write(dir.join("search.oas"), s).unwrap();
        m += &format!(",\"search\":{{\"file\":\"search.oas\",\"sha256\":\"{}\"}}", sum(s));
    }
    m += "}";
    std::fs::write(dir.join("manifest.json"), m).unwrap();
    dir
}

/// Media with: `blr` (internal volume, route and search, the Bengaluru grid), `mys` (usb-1, route and search, the
/// Mysuru grid), `hills` (usb-1, tiles only, around 14.0 77.0) and `broken` (an unusable manifest).
pub fn media() -> PathBuf {
    let m = temp("media");
    let tiles = b"not read by the helper";
    pack(&m, "internal", "blr", box_of(BLR), Files { tiles, route: Some(&graph_bytes(BLR)), search: Some(&index_bytes(BLR, "Bengaluru", box_of(BLR))) });
    pack(&m, "usb-1", "mys", box_of(MYS), Files { tiles, route: Some(&graph_bytes(MYS)), search: Some(&index_bytes(MYS, "Mysuru", box_of(MYS))) });
    pack(&m, "usb-1", "hills", Bbox { west: 76.9, south: 13.9, east: 77.1, north: 14.1 }, Files { tiles, route: None, search: None });
    let bad = m.join("usb-1/maps/broken");
    std::fs::create_dir_all(&bad).unwrap();
    std::fs::write(bad.join("manifest.json"), "{ not json").unwrap();
    m
}

/// The grid of rows 0..GRID, columns c0..=c1 around `corner`, with its true box (so neighbouring strips overlap on the
/// columns they share), as the graph's bytes and the box (a little wider than the roads).
pub fn strip(corner: LatLon, c0: usize, c1: usize) -> (Vec<u8>, Bbox) {
    use oneauto_route::build::{BuildOptions, Element, build_bytes};
    let id = |i: usize, j: usize| (i * 1000 + j + 1) as i64;
    let mut els = Vec::new();
    for i in 0..GRID {
        for j in c0..=c1 {
            let p = grid_point(corner, i, j);
            els.push(Element::Node { id: id(i, j), lat: p.lat, lon: p.lon, signal: false });
        }
    }
    let tag = |n: String| vec![("highway".to_string(), "residential".to_string()), ("name".to_string(), n)];
    let mut w = 1_000_000;
    for i in 0..GRID {
        w += 1;
        els.push(Element::Way { id: w, nodes: (c0..=c1).map(|j| id(i, j)).collect(), tags: tag(format!("Row {i} Road")) });
    }
    for j in c0..=c1 {
        w += 1;
        els.push(Element::Way { id: w, nodes: (0..GRID).map(|i| id(i, j)).collect(), tags: tag(format!("Column {j} Road")) });
    }
    let (sw, ne) = (grid_point(corner, 0, c0), grid_point(corner, GRID - 1, c1));
    let bbox = Bbox { west: sw.lon - 1e-4, south: sw.lat - 1e-4, east: ne.lon + 1e-4, north: ne.lat + 1e-4 };
    (build_bytes(&mut els, bbox, &BuildOptions::default(), &mut |_| {}).expect("build strip").0, bbox)
}

/// A chain of strips of the Bengaluru grid, `(id, first column, last column)` each, written as packs of `media`.
pub fn strip_pack(media: &Path, id: &str, c0: usize, c1: usize) -> PathBuf {
    let (g, bbox) = strip(BLR, c0, c1);
    pack(media, "internal", id, bbox, Files { tiles: b"not read by the helper", route: Some(&g), search: None })
}
