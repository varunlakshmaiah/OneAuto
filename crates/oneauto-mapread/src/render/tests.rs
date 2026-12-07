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
    // The path is hidden below zoom 16; the names are drawn over the shapes (see the label tests).
    assert_ne!(px(&rgb, 50, 71), DAY.road[0].fill);
    assert_eq!(hash(&rgb), GOLDEN_DAY_Z14, "the day tile changed: look at it (ONEAUTO_RENDER_DIR) and update the hash if it is better");
}

const GOLDEN_DAY_Z14: u64 = 8785403259659550479;
const GOLDEN_NIGHT_Z14: u64 = 17124269792070905690;
const GOLDEN_DAY_Z16_OVER: u64 = 280307206701373633;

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
    assert_eq!(px(&rgb, 40, 119), DAY.road[4].fill);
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
    assert_eq!(l.len(), 2);
    assert_eq!(l[0], Label { text: "Testville".into(), kind: "locality".into(), x: 128.0, y: 68.75 });
}

fn dense_tile(named: bool) -> Vec<u8> {
    dense_tile_named(named, |i| format!("Street number {i}"))
}

fn dense_tile_named(named: bool, name: fn(i32) -> String) -> Vec<u8> {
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
    let names: Vec<String> = (0..41).map(name).collect();
    let all_tags: Vec<[(&str, &str); 2]> = (0..41)
        .map(|i| {
            let k = match i % 8 {
                0 => "major_road",
                4 => "medium_road",
                _ => "minor_road",
            };
            [("kind", k), ("name", names[i as usize].as_str())]
        })
        .collect();
    for i in 0..41 {
        let tags = &all_tags[i as usize];
        let kind: &[(&str, &str)] = if named { tags } else { &tags[..1] };
        let wobble = |k: i32| (k * 97 + i * 13) % 40 - 20;
        roads.push((2, kind, vec![(0..60).map(|k| (i * 100 + wobble(k), k * 70)).collect()]));
        roads.push((2, kind, vec![(0..60).map(|k| (k * 70, i * 100 + wobble(k + 5))).collect()]));
    }
    let roads = mvt_layer("roads", 4096, &roads);
    let ring = |cx: i32, cy: i32| (0..200).map(|a| { let t = f64::from(a) * std::f64::consts::TAU / 200.0; (cx + (t.cos() * 600.0) as i32, cy + (t.sin() * 400.0) as i32) }).collect::<Vec<_>>();
    let water = mvt_layer("water", 4096, &[(3, &[("kind", "lake")], vec![ring(1000, 1000)]), (3, &[("kind", "lake")], vec![ring(3000, 3000)])]);
    let park = mvt_layer("landuse", 4096, &[(3, &[("kind", "park")], vec![ring(3000, 1000), ring(3000, 1000).into_iter().rev().map(|(x, y)| ((x + 3000) / 2, (y + 1000) / 2)).collect()])]);
    let towns = mvt_layer("places", 4096, &(0..40).map(|i| (1, &[("kind", "locality"), ("name", "Townsville")][..], vec![vec![((i % 8) * 500 + 150, (i / 8) * 800 + 250)]])).collect::<Vec<fixture::Feat>>());
    let mut t = Vec::new();
    for l in [park, water, buildings, roads].into_iter().chain(named.then_some(towns)) {
        fixture_push(&mut t, &l);
    }
    t
}

/// A dense tile (1600 buildings, 82 road lines of 60 points, lakes, a park) decodes and draws in a few milliseconds
/// in a release build; the bound is generous (a Pi 4 is several times slower than a laptop: see the docs).
#[test]
fn a_dense_tile_renders_fast() {
    let bytes = dense_tile(false);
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

// ---- labels ----

fn near(p: Rgb, c: Rgb) -> bool {
    p.iter().zip(c).all(|(a, b)| a.abs_diff(b) < 24)
}

/// Pixels of `rgb` in the box (x0, y0, x1, y1) that are `col` (within 24 per channel).
fn count(rgb: &[u8], col: Rgb, (x0, y0, x1, y1): (usize, usize, usize, usize)) -> usize {
    (y0..y1).flat_map(|y| (x0..x1).map(move |x| (x, y))).filter(|&(x, y)| near(px(rgb, x, y), col)).count()
}

/// Pixels exactly `col` (a halo's colour is near the ground's, so only the exact value tells it apart).
fn count_exact(rgb: &[u8], col: Rgb, (x0, y0, x1, y1): (usize, usize, usize, usize)) -> usize {
    (y0..y1).flat_map(|y| (x0..x1).map(move |x| (x, y))).filter(|&(x, y)| px(rgb, x, y) == col).count()
}

fn lum(c: Rgb) -> i32 {
    (299 * i32::from(c[0]) + 587 * i32::from(c[1]) + 114 * i32::from(c[2])) / 1000
}

fn one(layer: &str, feats: &[fixture::Feat]) -> mvt::Tile {
    let mut t = Vec::new();
    fixture_push(&mut t, &mvt_layer(layer, 4096, feats));
    mvt::decode(&t).unwrap()
}

fn draw(layer: &str, feats: &[fixture::Feat]) -> Vec<u8> {
    render(&one(layer, feats), &DAY, 14, View::WHOLE)
}

const ALL: (usize, usize, usize, usize) = (0, 0, SIZE, SIZE);

#[test]
fn names_are_drawn_where_they_belong_with_a_halo() {
    let rgb = day(14);
    // "Testville" (place, anchor 128, 69), "MG Road" along the major road at y 94, "Church Street" up the medium road at x 112.
    assert!(count(&rgb, DAY.text, (95, 58, 162, 80)) > 60, "the place's name");
    assert!(count_exact(&rgb, DAY.halo, (95, 58, 162, 80)) > 100, "its halo");
    assert!(count(&rgb, DAY.text, (110, 87, 150, 101)) > 30, "the road's name sits on the road");
    assert!(count(&rgb, DAY.text, (104, 150, 120, 230)) > 30, "a vertical road's name runs up the road");
    // POIs only from zoom 16; the Kannada village is drawn by its English name.
    assert_eq!(count(&day(15), DAY.text, (190, 55, 225, 70)), 0);
    assert!(count(&day(17), DAY.text, (185, 50, 230, 75)) > 20);
    assert!(count(&rgb, DAY.text, (10, 115, 80, 135)) > 30, "Bengaluru");
}

#[test]
fn night_text_is_light_on_a_dark_halo_and_day_the_reverse() {
    let night = render(&mvt::decode(&vector_tile()).unwrap(), &NIGHT, 14, View::WHOLE);
    for (pal, rgb) in [(&DAY, day(14)), (&NIGHT, night)] {
        assert!((lum(pal.text) - lum(pal.halo)).abs() > 180, "text against its halo");
        let place = (95, 58, 162, 80);
        assert!(count(&rgb, pal.text, place) > 60 && count_exact(&rgb, pal.halo, place) > 100);
    }
    assert!(lum(NIGHT.text) > lum(NIGHT.halo) && lum(DAY.text) < lum(DAY.halo));
}

#[test]
fn colliding_labels_are_dropped_by_priority() {
    // The same stretch under two names: only the higher class is written, so the picture equals the one road's... except
    // for the minor road's own line, which is not drawn over a major road of the same course.
    let alone = draw("roads", &[(2, &[("kind", "major_road"), ("name", "Alpha")], vec![vec![(1900, 2048), (2460, 2048)]])]);
    let both = draw("roads", &[(2, &[("kind", "minor_road"), ("name", "Zed")], vec![vec![(1900, 2048), (2460, 2048)]]), (2, &[("kind", "major_road"), ("name", "Alpha")], vec![vec![(1900, 2048), (2460, 2048)]])]);
    assert_eq!(hash(&alone), hash(&both));
    // Two places on one spot: the bigger wins and the smaller is dropped.
    let city = draw("places", &[(1, &[("kind", "locality"), ("kind_detail", "city"), ("name", "Bigcity")], vec![vec![(2048, 2048)]])]);
    let pair = draw(
        "places",
        &[(1, &[("kind", "locality"), ("kind_detail", "hamlet"), ("name", "Smallville")], vec![vec![(2048, 2048)]]), (1, &[("kind", "locality"), ("kind_detail", "city"), ("name", "Bigcity")], vec![vec![(2048, 2048)]])],
    );
    assert_eq!(hash(&city), hash(&pair));
    // One that does not collide is kept.
    let apart = draw(
        "places",
        &[(1, &[("kind", "locality"), ("kind_detail", "city"), ("name", "Bigcity")], vec![vec![(2048, 2048)]]), (1, &[("kind", "locality"), ("name", "Elsewhere")], vec![vec![(2048, 300)]])],
    );
    assert_ne!(hash(&city), hash(&apart));
}

const KN: &str = "ಬೆಂಗಳೂರು ವಿಧಾನಸೌಧ";
const HI: &str = "नई दिल्ली रेलवे स्टेशन";
const TA: &str = "சென்னை சென்ட்ரல்";
const TE: &str = "హైదరాబాద్ చార్మినార్";
const BN: &str = "কলকাতা হাওড়া";

#[test]
fn glyphs_no_face_has_are_skipped_not_boxed() {
    use super::text::width;
    assert!(width("Ab \u{200b}ಬ", 20.0) > width("Ab ", 20.0), "Kannada has a face now; the zero-width space takes no room");
    assert_eq!(width("ગુજરાત", 20.0), 0.0, "Gujarati has none: nothing of it is drawable, and no box");
    assert!(width("Zürich", 20.0) > 0.0 && width("Zürich", 20.0) < 1.2 * width("Zurich", 20.0), "Latin-1 letters are in the font");
    // A name no face can draw and no English one beside it draws nothing at all.
    let empty = draw("places", &[]);
    assert_eq!(hash(&empty), hash(&draw("places", &[(1, &[("kind", "locality"), ("name", "ગુજરાત")], vec![vec![(2048, 2048)]])])));
}

/// Shaped clusters, not one glyph per character: a conjunct is one glyph, a vowel sign is placed, not drawn apart; and
/// every script has a face that covers its sample names.
#[test]
fn indian_scripts_are_shaped() {
    use super::text::{glyph_count, width};
    assert_eq!(glyph_count("क्ष"), 1, "Devanagari ksha: three characters, one conjunct glyph");
    assert!(glyph_count("क्ष") < "क्ष".chars().count());
    for (name, text) in [("kn", KN), ("hi", HI), ("ta", TA), ("te", TE), ("bn", BN)] {
        let w = width(text, 20.0);
        assert!(w > 20.0 * text.chars().count() as f32 * 0.25, "{name}: {w}");
        let rgb = draw("places", &[(1, &[("kind", "locality"), ("name", text)], vec![vec![(2048, 2048)]])]);
        assert!(count(&rgb, DAY.text, ALL) > 80, "{name}: drawn");
        preview(&format!("labels-{name}.png"), &rgb);
    }
    // Mixed scripts on one line: Latin from Barlow, the rest shaped.
    assert!(width("MG Road ಬೆಂಗಳೂರು", 20.0) > width("MG Road ", 20.0) + width("ಬೆಂಗಳೂರು", 20.0) * 0.99);
}

/// `[map] label_language`: auto and local draw the local name, english the English one; where only one exists it is drawn
/// in every mode; the regional names (`name:kn`) are used when `name` is missing.
#[test]
fn the_label_language_chooses_the_name() {
    let place = |tags: &[(&str, &str)], lang| {
        let mut t = vec![("kind", "locality")];
        t.extend_from_slice(tags);
        render_in(&one("places", &[(1, &t, vec![vec![(2048, 2048)]])]), &DAY, 14, View::WHOLE, lang)
    };
    let both = [("name", "ಬೆಂಗಳೂರು"), ("name:en", "Bengaluru")];
    let (auto, local, english) = (place(&both, LabelLang::Auto), place(&both, LabelLang::Local), place(&both, LabelLang::English));
    assert_eq!(hash(&auto), hash(&local));
    assert_ne!(hash(&local), hash(&english));
    assert_eq!(hash(&english), hash(&place(&[("name", "Bengaluru")], LabelLang::Auto)), "english draws name:en as the plain name would be");
    assert_eq!(hash(&place(&[("name", "ಬೆಂಗಳೂರು")], LabelLang::English)), hash(&local), "no English name: the local one");
    assert_eq!(hash(&place(&[("name:kn", "ಬೆಂಗಳೂರು")], LabelLang::Local)), hash(&local), "a regional name stands in for `name`");
    assert_eq!(hash(&place(&[("name", "ગુજરાત"), ("name:en", "Gujarat")], LabelLang::Auto)), hash(&place(&[("name", "Gujarat")], LabelLang::Auto)), "undrawable local: English");
    preview("labels-kn-local.png", &local);
    preview("labels-kn-english.png", &english);
}

#[test]
fn no_label_is_cut_at_a_tile_edge() {
    // A place on the left edge is slid in; a road whose visible part is too short for its name gets none.
    let rgb = draw("places", &[(1, &[("kind", "locality"), ("name", "Edgeburg")], vec![vec![(10, 2048)]])]);
    assert!(count(&rgb, DAY.text, ALL) > 30);
    assert_eq!(count(&rgb, DAY.text, (0, 0, 2, SIZE)), 0, "nothing touches the edge");
    let rgb = draw("roads", &[(2, &[("kind", "major_road"), ("name", "Longname Boulevard")], vec![vec![(3400, 2048), (4300, 2048)]])]);
    assert_eq!(count(&rgb, DAY.text, ALL), 0, "no whole word fits in the 40 visible px, so none is drawn");
}

#[test]
fn labels_cost_little() {
    let tile = mvt::decode(&dense_tile(true)).unwrap();
    let bare = mvt::decode(&dense_tile(false)).unwrap();
    let time = |t: &mvt::Tile| {
        let t0 = std::time::Instant::now();
        for _ in 0..10 {
            std::hint::black_box(render(t, &DAY, 15, View::WHOLE));
        }
        t0.elapsed() / 10
    };
    let _ = time(&tile); // warms the glyph cache
    let (with, without) = (time(&tile), time(&bare));
    let rgb = render(&tile, &DAY, 15, View::WHOLE);
    preview("vector-dense-named-z15.png", &rgb);
    println!("dense tile, 41 named roads and 40 places: {with:?} with labels, {without:?} without (release: {})", !cfg!(debug_assertions));
    assert!(count(&rgb, DAY.text, ALL) > 200);
    if !cfg!(debug_assertions) {
        assert!(with < without + std::time::Duration::from_millis(8), "{with:?} vs {without:?}");
    }
}

/// A hostile tile of 20000 place names at distinct spots (a 2 MiB tile can hold that many) must not stall the helper.
#[test]
fn twenty_thousand_labels_render_in_bounded_time() {
    let names: Vec<String> = (0..20_000).map(|i| format!("Place{i}")).collect();
    let tags: Vec<[(&str, &str); 3]> = names.iter().map(|n| [("kind", "locality"), ("kind_detail", "city"), ("name", n.as_str())]).collect();
    let feats: Vec<fixture::Feat> = tags.iter().enumerate().map(|(i, t)| (1, &t[..], vec![vec![((i as i32 * 37) % 4096, (i as i32 * 91) % 4096)]])).collect();
    let tile = one("places", &feats);
    let t0 = std::time::Instant::now();
    let rgb = render(&tile, &DAY, 14, View::WHOLE);
    let took = t0.elapsed();
    println!("20000 place labels: {took:?} (release: {})", !cfg!(debug_assertions));
    assert_eq!(rgb.len(), SIZE * SIZE * 3);
    assert!(took < std::time::Duration::from_secs(if cfg!(debug_assertions) { 60 } else { 2 }), "{took:?}");
}

/// The cost of shaping: the dense tile with every street and place named in an Indian script (the five in turn) against
/// the same tile with English names. Shaping is once per label (the glyph outlines are cached by face and glyph), and the
/// bound is the same one the Latin test has, plus the first use's table reading (warmed up first, as the helper's first
/// tile would pay it once).
#[test]
fn indian_labels_cost_little() {
    fn indic(i: i32) -> String {
        [KN, HI, TA, TE, BN][i as usize % 5].to_string()
    }
    let tile = mvt::decode(&dense_tile_named(true, indic)).unwrap();
    let bare = mvt::decode(&dense_tile(false)).unwrap();
    let first = std::time::Instant::now();
    std::hint::black_box(render(&tile, &DAY, 15, View::WHOLE));
    let cold = first.elapsed();
    let time = |t: &mvt::Tile| {
        let t0 = std::time::Instant::now();
        for _ in 0..10 {
            std::hint::black_box(render(t, &DAY, 15, View::WHOLE));
        }
        t0.elapsed() / 10
    };
    let (with, without) = (time(&tile), time(&bare));
    let rgb = render(&tile, &DAY, 15, View::WHOLE);
    preview("vector-dense-indic-z15.png", &rgb);
    println!("dense tile, 41 streets named in five Indian scripts: first {cold:?}, then {with:?} with labels, {without:?} without (release: {})", !cfg!(debug_assertions));
    assert!(count(&rgb, DAY.text, ALL) > 200);
    if !cfg!(debug_assertions) {
        assert!(with < without + std::time::Duration::from_millis(12), "{with:?} vs {without:?}");
    }
}

/// Two partly drawable names (Gujarati letters the fonts lack): the one that draws the most wins, not the first.
#[test]
fn the_partial_name_that_draws_most_wins() {
    let place = |tags: &[(&str, &str)]| {
        let mut t = vec![("kind", "locality")];
        t.extend_from_slice(tags);
        render_in(&one("places", &[(1, &t, vec![vec![(2048, 2048)]])]), &DAY, 14, View::WHOLE, LabelLang::Auto)
    };
    let (few, many) = ("ગુજરાત A", "ગુ Bengaluru");
    assert_eq!(hash(&place(&[("name", few), ("name:en", many)])), hash(&place(&[("name:en", many)])));
}

/// The same hostile tile as above with Kannada names (each shaped): the helper's time budget still holds.
#[test]
fn twenty_thousand_shaped_labels_render_in_bounded_time() {
    let names: Vec<String> = (0..20_000).map(|i| format!("{KN} {i}")).collect();
    let tags: Vec<[(&str, &str); 3]> = names.iter().map(|n| [("kind", "locality"), ("kind_detail", "city"), ("name", n.as_str())]).collect();
    let feats: Vec<fixture::Feat> = tags.iter().enumerate().map(|(i, t)| (1, &t[..], vec![vec![((i as i32 * 37) % 4096, (i as i32 * 91) % 4096)]])).collect();
    let tile = one("places", &feats);
    let t0 = std::time::Instant::now();
    let rgb = render(&tile, &DAY, 14, View::WHOLE);
    let took = t0.elapsed();
    println!("20000 Kannada place labels: {took:?} (release: {})", !cfg!(debug_assertions));
    assert_eq!(rgb.len(), SIZE * SIZE * 3);
    assert!(took < std::time::Duration::from_secs(if cfg!(debug_assertions) { 60 } else { 2 }), "{took:?}");
}
