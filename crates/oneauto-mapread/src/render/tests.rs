// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::fixture::{self, mvt_layer, png, vector_tile};
use crate::mvt;
use crate::style::{DAY, NIGHT};

fn px(rgb: &[u8], x: usize, y: usize) -> Rgb {
    let i = (y * SIZE + x) * 3;
    [rgb[i], rgb[i + 1], rgb[i + 2]]
}

/// FNV-1a: the golden is this hash of the pixels (a PNG of them is written for a human to look at, see `preview`).
fn hash(b: &[u8]) -> u64 {
    b.iter().fold(0xcbf2_9ce4_8422_2325, |h, &c| (h ^ u64::from(c)).wrapping_mul(0x0100_0000_01b3))
}

/// With ONEAUTO_RENDER_DIR set, the render is written there as a PNG.
fn preview(name: &str, rgb: &[u8]) {
    if let Some(d) = std::env::var_os("ONEAUTO_RENDER_DIR") {
        let _ = std::fs::create_dir_all(&d);
        let _ = std::fs::write(std::path::Path::new(&d).join(name), png(rgb));
    }
}

fn day(z: u8) -> Vec<u8> {
    render(&mvt::decode(&vector_tile()).unwrap(), &DAY, z, View::WHOLE)
}

#[test]
fn the_fixture_looks_like_a_map_in_day_colours() {
    let rgb = day(14);
    preview("vector-day-z14.png", &rgb);
    assert_eq!(rgb.len(), SIZE * SIZE * 3);
    // 1/16 px per unit: park, its pond (earth), the industrial land (not green), the lake, a building, the highway,
    // the major road, the empty corner.
    assert_eq!(px(&rgb, 20, 20), DAY.park);
    assert_eq!(px(&rgb, 43, 40), DAY.earth, "the pond is a hole");
    assert_eq!(px(&rgb, 210, 30), DAY.earth, "industrial land is not drawn");
    assert_eq!(px(&rgb, 200, 200), DAY.water);
    assert_eq!(px(&rgb, 141, 41), DAY.building);
    assert_eq!(px(&rgb, 75, 169), DAY.road[5].fill);
    assert_eq!(px(&rgb, 60, 94), DAY.road[4].fill);
    assert_eq!(px(&rgb, 240, 100), DAY.earth);
    // The casing shows beside the highway's fill, and the minor road's fill is white.
    assert!((0..SIZE).any(|y| px(&rgb, 75, y).iter().zip(DAY.road[5].casing).all(|(a, b)| a.abs_diff(b) < 40)), "no casing: {:?}", (160..180).map(|y| px(&rgb, 75, y)).collect::<Vec<_>>());
    assert_eq!(px(&rgb, 40, 150), DAY.road[2].fill);
    // The path is hidden below zoom 16; the town's name is not drawn yet.
    assert_ne!(px(&rgb, 50, 71), DAY.road[0].fill);
    assert_eq!(hash(&rgb), GOLDEN_DAY_Z14, "the day tile changed: look at it (ONEAUTO_RENDER_DIR) and update the hash if it is better");
}

const GOLDEN_DAY_Z14: u64 = 16359449774869371017;
const GOLDEN_NIGHT_Z14: u64 = 3482969235916988456;
const GOLDEN_DAY_Z16_OVER: u64 = 12651655875674943610;

#[test]
fn night_has_its_own_palette_and_golden() {
    let t = mvt::decode(&vector_tile()).unwrap();
    let rgb = render(&t, &NIGHT, 14, View::WHOLE);
    preview("vector-night-z14.png", &rgb);
    assert_eq!(px(&rgb, 20, 20), NIGHT.park);
    assert_eq!(px(&rgb, 200, 200), NIGHT.water);
    assert_eq!(px(&rgb, 75, 169), NIGHT.road[5].fill);
    assert_eq!(hash(&rgb), GOLDEN_NIGHT_Z14, "the night tile changed");
    assert_ne!(rgb, day(14));
}

#[test]
fn zoom_decides_what_shows() {
    let (low, high) = (day(9), day(17));
    preview("vector-day-z9.png", &low);
    preview("vector-day-z17.png", &high);
    // At z9 no buildings, no minor roads; at z17 the buildings and the path are there.
    assert_ne!(px(&low, 141, 41), DAY.building);
    assert_eq!(px(&high, 141, 41), DAY.building);
    assert_ne!(px(&low, 40, 150), DAY.road[2].fill);
}

#[test]
fn overzoom_draws_the_child_of_a_parent_tile() {
    let t = mvt::decode(&vector_tile()).unwrap();
    // z16 tile (1, 1) of the z14 tile: the unit square 1024..2048 at 4x: the park's pond edge and the major road at 1500.
    let rgb = render(&t, &DAY, 16, View::child(16, 1, 1, 14));
    preview("vector-day-z16-over.png", &rgb);
    // Parent unit (1024..2048)² scaled by 4 into 256 px: unit 1500 is at (1500-1024)/4 = 119 px.
    assert_eq!(px(&rgb, 128, 119), DAY.road[4].fill);
    assert_eq!(hash(&rgb), GOLDEN_DAY_Z16_OVER);
    assert_eq!(View::child(14, 5, 6, 14), View { dz: 0, tx: 0, ty: 0 });
    assert_eq!(View::child(17, 5, 6, 14), View { dz: 3, tx: 5, ty: 6 });
}

/// Antialiasing: a diagonal edge has in-between pixels, a horizontal pixel-aligned one has none; a square's area is exact.
#[test]
fn edges_are_antialiased_and_areas_exact() {
    let mut c = Canvas::new([0, 0, 0]);
    c.fill(&[vec![(10.0, 10.0), (20.0, 10.0), (20.0, 20.0), (10.0, 20.0)]]);
    let area: f32 = c.mask.iter().sum();
    assert!((area - 100.0).abs() < 0.01, "{area}");
    c.flush([255, 255, 255]);
    let mut c = Canvas::new([0, 0, 0]);
    c.fill(&[vec![(10.5, 10.5), (30.5, 10.5), (10.5, 30.5)]]);
    c.flush([255, 255, 255]);
    let grey = c.rgb.chunks(3).filter(|p| p[0] > 10 && p[0] < 245).count();
    assert!(grey >= 20, "{grey} edge pixels");
    // A hole: a square with a smaller one cut out.
    let mut c = Canvas::new([0, 0, 0]);
    c.fill(&[vec![(0.0, 0.0), (40.0, 0.0), (40.0, 40.0), (0.0, 40.0)], vec![(10.0, 10.0), (10.0, 30.0), (30.0, 30.0), (30.0, 10.0)]]);
    assert!((c.mask.iter().sum::<f32>() - (1600.0 - 400.0)).abs() < 0.01);
    // A butt-capped horizontal line of width 4 from x=10 to 30 covers 80 px; a round-capped one a bit more.
    let mut c = Canvas::new([0, 0, 0]);
    c.stroke(&[(10.0, 20.0), (30.0, 20.0)], 2.0, false);
    assert!((c.mask.iter().sum::<f32>() - 80.0).abs() < 1.0, "{}", c.mask.iter().sum::<f32>());
    let mut c = Canvas::new([0, 0, 0]);
    c.stroke(&[(10.0, 20.0), (30.0, 20.0)], 2.0, true);
    assert!(c.mask.iter().sum::<f32>() > 88.0);
}

/// Shapes far outside the tile, huge coordinates and degenerate ones draw without a panic and leave the tile alone.
#[test]
fn hostile_geometry_draws_safely() {
    let big = i32::MAX / 2;
    let feats: Vec<fixture::Feat> = vec![
        (3, &[("kind", "water")], vec![vec![(-big, -big), (big, -big), (big, big), (-big, big)]]),
        (3, &[("kind", "water")], vec![vec![(5, 5), (5, 5), (5, 5)]]),
        (2, &[("kind", "highway")], vec![vec![(-big, 0), (big, 4000), (-big, big)], vec![(7, 7), (7, 7)]]),
        (2, &[("kind", "minor_road")], vec![vec![(big, big), (big - 1, big)]]),
    ];
    let mut t = Vec::new();
    for name in ["water", "roads"] {
        let l = mvt_layer(name, 4096, &feats);
        fixture_push(&mut t, &l);
    }
    let tile = mvt::decode(&t).unwrap();
    for z in [0, 8, 14, 22] {
        let rgb = render(&tile, &DAY, z, View::WHOLE);
        assert_eq!(rgb.len(), SIZE * SIZE * 3);
        let _ = render(&tile, &DAY, z, View::child(z.max(14), 3, 3, 8));
    }
    // The world-sized water polygon floods the tile.
    assert_eq!(px(&render(&tile, &DAY, 3, View::WHOLE), 128, 128), DAY.water);
}

fn fixture_push(t: &mut Vec<u8>, layer: &[u8]) {
    fixture::varint(t, 3 << 3 | 2);
    fixture::varint(t, layer.len() as u64);
    t.extend_from_slice(layer);
}

#[test]
fn places_are_collected_for_labels() {
    let t = mvt::decode(&vector_tile()).unwrap();
    let l = labels(&t, View::WHOLE);
    assert_eq!(l, [Label { text: "Testville".into(), kind: "locality".into(), x: 128.0, y: 68.75 }]);
}

fn dense_tile() -> Vec<u8> {
    // 40×40 blocks of buildings, a street grid of 3 classes with bendy lines, two water bodies, parks: a busy city tile.
    let mut feats: Vec<fixture::Feat> = Vec::new();
    for i in 0..40 {
        for j in 0..40 {
            let (x, y) = (i * 100 + 20, j * 100 + 20);
            feats.push((3, &[("kind", "building")], vec![vec![(x, y), (x + 60, y), (x + 70, y + 40), (x + 30, y + 60), (x, y + 50)]]));
        }
    }
    let buildings = mvt_layer("buildings", 4096, &feats);
    let mut roads: Vec<fixture::Feat> = Vec::new();
    for i in 0..41 {
        let kind: &[(&str, &str)] = match i % 8 {
            0 => &[("kind", "major_road")],
            4 => &[("kind", "medium_road")],
            _ => &[("kind", "minor_road")],
        };
        let wobble = |k: i32| (k * 97 + i * 13) % 40 - 20;
        roads.push((2, kind, vec![(0..60).map(|k| (i * 100 + wobble(k), k * 70)).collect()]));
        roads.push((2, kind, vec![(0..60).map(|k| (k * 70, i * 100 + wobble(k + 5))).collect()]));
    }
    let roads = mvt_layer("roads", 4096, &roads);
    let ring = |cx: i32, cy: i32| (0..200).map(|a| { let t = f64::from(a) * std::f64::consts::TAU / 200.0; (cx + (t.cos() * 600.0) as i32, cy + (t.sin() * 400.0) as i32) }).collect::<Vec<_>>();
    let water = mvt_layer("water", 4096, &[(3, &[("kind", "lake")], vec![ring(1000, 1000)]), (3, &[("kind", "lake")], vec![ring(3000, 3000)])]);
    let park = mvt_layer("landuse", 4096, &[(3, &[("kind", "park")], vec![ring(3000, 1000), ring(3000, 1000).into_iter().rev().map(|(x, y)| ((x + 3000) / 2, (y + 1000) / 2)).collect()])]);
    let mut t = Vec::new();
    for l in [park, water, buildings, roads] {
        fixture_push(&mut t, &l);
    }
    t
}

/// A dense tile (1600 buildings, 82 road lines of 60 points, lakes, a park) decodes and draws in a few milliseconds
/// in a release build; the bound is generous (a Pi 4 is several times slower than a laptop: see the docs).
#[test]
fn a_dense_tile_renders_fast() {
    let bytes = dense_tile();
    let t0 = std::time::Instant::now();
    let tile = mvt::decode(&bytes).unwrap();
    let t1 = t0.elapsed();
    let mut rgb = Vec::new();
    let n = 10;
    let t2 = std::time::Instant::now();
    for _ in 0..n {
        rgb = render(&tile, &DAY, 15, View::WHOLE);
    }
    let draw = t2.elapsed() / n;
    preview("vector-dense-z15.png", &rgb);
    println!("dense tile: {} bytes, {} features, decode {t1:?}, render {draw:?} (release: {})", bytes.len(), tile.layers.iter().map(|l| l.feats.len()).sum::<usize>(), !cfg!(debug_assertions));
    if !cfg!(debug_assertions) {
        assert!(t1 + draw < std::time::Duration::from_millis(60), "decode {t1:?} + render {draw:?}");
    }
}
