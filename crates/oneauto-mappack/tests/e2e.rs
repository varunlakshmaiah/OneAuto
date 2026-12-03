// SPDX-License-Identifier: GPL-3.0-or-later
//! `oneauto-mappack build` end to end on a tiny synthetic city: a hand-written OSM PBF (a 5 by 5 grid of named streets
//! and two cafes) goes through the real builders (`with-route-search`), the pack verifies, the image's pack reader lists it
//! as usable with a road graph and a place index, and the readers answer from the files that were written.
#![cfg(feature = "with-route-search")]

use std::fs;
use std::path::PathBuf;

use oneauto_mappack::builders::Real;
use oneauto_mappack::pack::{self, BuildArgs};
use oneauto_mappack::packs::Packs;
use oneauto_mappack::pmtiles::{Entry, Header, assemble};
use oneauto_navtypes::{Bbox, LatLon};

fn varint(v: &mut Vec<u8>, mut n: u64) {
    while n >= 0x80 {
        v.push((n as u8 & 0x7f) | 0x80);
        n >>= 7;
    }
    v.push(n as u8);
}
fn zigzag(n: i64) -> u64 {
    ((n << 1) ^ (n >> 63)) as u64
}
fn field(v: &mut Vec<u8>, num: u32, bytes: &[u8]) {
    varint(v, u64::from(num) << 3 | 2);
    varint(v, bytes.len() as u64);
    v.extend_from_slice(bytes);
}
fn packed(vals: impl IntoIterator<Item = u64>) -> Vec<u8> {
    let mut b = Vec::new();
    vals.into_iter().for_each(|x| varint(&mut b, x));
    b
}
fn int_field(v: &mut Vec<u8>, num: u32, n: u64) {
    varint(v, u64::from(num) << 3);
    varint(v, n);
}

#[derive(Default)]
struct Block {
    strings: Vec<String>,
    nodes: Vec<Vec<u8>>,
    ways: Vec<Vec<u8>>,
}

impl Block {
    fn s(&mut self, s: &str) -> u64 {
        if self.strings.is_empty() {
            self.strings.push(String::new());
        }
        let i = self.strings.iter().position(|x| x == s).unwrap_or_else(|| {
            self.strings.push(s.into());
            self.strings.len() - 1
        });
        i as u64
    }
    fn tags(&mut self, t: &[(&str, &str)]) -> (Vec<u8>, Vec<u8>) {
        let k: Vec<u64> = t.iter().map(|(k, _)| self.s(k)).collect();
        let v: Vec<u64> = t.iter().map(|(_, v)| self.s(v)).collect();
        (packed(k), packed(v))
    }
    fn node(&mut self, id: i64, lat: f64, lon: f64, t: &[(&str, &str)]) {
        let (k, v) = self.tags(t);
        let mut n = Vec::new();
        int_field(&mut n, 1, zigzag(id));
        field(&mut n, 2, &k);
        field(&mut n, 3, &v);
        int_field(&mut n, 8, zigzag((lat * 1e7).round() as i64));
        int_field(&mut n, 9, zigzag((lon * 1e7).round() as i64));
        self.nodes.push(n);
    }
    fn way(&mut self, id: i64, refs: &[i64], t: &[(&str, &str)]) {
        let (k, v) = self.tags(t);
        let mut w = Vec::new();
        int_field(&mut w, 1, id as u64);
        field(&mut w, 2, &k);
        field(&mut w, 3, &v);
        let mut last = 0;
        let deltas: Vec<u64> = refs.iter().map(|r| { let d = r - last; last = *r; zigzag(d) }).collect();
        field(&mut w, 8, &packed(deltas));
        self.ways.push(w);
    }
    fn file(&mut self) -> Vec<u8> {
        let mut table = Vec::new();
        for s in &self.strings.clone() {
            field(&mut table, 1, s.as_bytes());
        }
        let (mut g1, mut g2) = (Vec::new(), Vec::new());
        self.nodes.iter().for_each(|n| field(&mut g1, 1, n));
        self.ways.iter().for_each(|w| field(&mut g2, 3, w));
        let mut block = Vec::new();
        field(&mut block, 1, &table);
        field(&mut block, 2, &g1);
        field(&mut block, 2, &g2);
        let mut head = Vec::new();
        field(&mut head, 4, b"OsmSchema-V0.6");
        let mut out = Vec::new();
        for (kind, body) in [("OSMHeader", head), ("OSMData", block)] {
            let mut blob = Vec::new();
            field(&mut blob, 1, &body);
            int_field(&mut blob, 2, body.len() as u64);
            let mut bh = Vec::new();
            field(&mut bh, 1, kind.as_bytes());
            int_field(&mut bh, 3, blob.len() as u64);
            out.extend_from_slice(&(bh.len() as u32).to_be_bytes());
            out.extend_from_slice(&bh);
            out.extend_from_slice(&blob);
        }
        out
    }
}

const LAT0: f64 = 12.90;
const LON0: f64 = 77.50;
const D: f64 = 0.001;

fn city_pbf() -> Vec<u8> {
    let mut b = Block::default();
    let id = |i: usize, j: usize| (i * 5 + j + 1) as i64;
    for i in 0..5 {
        for j in 0..5 {
            b.node(id(i, j), LAT0 + i as f64 * D, LON0 + j as f64 * D, &[]);
        }
    }
    b.node(100, LAT0 + 2.5 * D, LON0 + 2.5 * D, &[("amenity", "cafe"), ("name", "Synthetic Coffee House")]);
    b.node(101, LAT0 + 0.5 * D, LON0 + 3.5 * D, &[("place", "suburb"), ("name", "Gridlayout")]);
    for i in 0..5usize {
        let row: Vec<i64> = (0..5).map(|j| id(i, j)).collect();
        let col: Vec<i64> = (0..5).map(|j| id(j, i)).collect();
        b.way(1000 + i as i64, &row, &[("highway", "residential"), ("name", &format!("Row {i} Road"))]);
        b.way(2000 + i as i64, &col, &[("highway", "residential"), ("name", &format!("Column {i} Road"))]);
    }
    b.file()
}

#[test]
fn build_writes_a_pack_the_readers_can_use() {
    let d = std::env::temp_dir().join(format!("oneauto-mappack-e2e-{}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    let pbf = d.join("city.osm.pbf");
    fs::write(&pbf, city_pbf()).unwrap();
    let data = d.join("d.tmp");
    fs::write(&data, b"tiledata").unwrap();
    let h = Header { internal: 1, tile_type: 1, tile_comp: 2, min_zoom: 0, max_zoom: 12, clustered: true, ..Header::default() };
    let tiles: PathBuf = d.join("in.pmtiles");
    assemble(&tiles, &data, h, &[Entry { id: 0, offset: 0, length: 8, run: 1 }], b"{}", 0).unwrap();
    let args = BuildArgs {
        pbf: Some(pbf),
        tiles,
        out: d.join("maps/synthetic"),
        id: "synthetic".into(),
        name: "Synthetic city".into(),
        bbox: Bbox { west: 77.49, south: 12.89, east: 77.52, north: 12.92 },
        source: "hand-made".into(),
        created: "2026-12-03".into(),
    };
    let notes = pack::build(&args, &Real, &mut |_| {}).expect("build");
    assert!(notes.is_empty(), "{notes:?}");
    assert!(args.out.join("route.oar").is_file() && args.out.join("search.oas").is_file());
    assert!(pack::verify(&args.out, &mut |_| {}).unwrap().is_empty());

    // The image's reader lists it with both files.
    let packs = Packs::scan(&[d.join("maps")]);
    let p = &packs.list()[0];
    assert!(p.usable() && p.route.is_some() && p.search.is_some(), "{:?}", p.state);

    // The readers answer from what was written: a route across the grid, and the cafe by name.
    let g = oneauto_route::Graph::open(p.route.as_ref().unwrap()).unwrap();
    let (a, b) = (LatLon::new(LAT0, LON0), LatLon::new(LAT0 + 4.0 * D, LON0 + 3.0 * D));
    let r = g.route(a, b, &[]).unwrap();
    assert!(r.length_m > 700.0 && r.length_m < 900.0, "{}", r.length_m);
    assert!(r.maneuvers.iter().any(|m| m.street.as_deref().is_some_and(|s| s.ends_with("Road"))));
    let ix = oneauto_search::Index::open(p.search.as_ref().unwrap()).unwrap();
    let hits = ix.query("synthetic coffee", None, 5);
    assert_eq!(hits.first().map(|h| h.name.as_str()), Some("Synthetic Coffee House"), "{hits:?}");
    assert!(ix.query("gridlayout", None, 5).iter().any(|h| h.kind == "suburb"));
}
