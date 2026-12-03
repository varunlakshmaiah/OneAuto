// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::fixture::{mvt_layer, varint, vector_tile};

fn rnd(seed: &mut u64) -> u64 {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 7;
    *seed ^= *seed << 17;
    *seed
}

fn layer_of(body: &[u8]) -> Vec<u8> {
    let mut t = Vec::new();
    varint(&mut t, 3 << 3 | 2);
    varint(&mut t, body.len() as u64);
    t.extend_from_slice(body);
    t
}

#[test]
fn the_fixture_decodes_with_its_kinds_and_shapes() {
    let t = decode(&vector_tile()).unwrap();
    let names: Vec<&str> = t.layers.iter().map(|l| l.name.as_str()).collect();
    assert_eq!(names, ["earth", "landuse", "water", "buildings", "roads", "boundaries", "places", "pois"]);
    let roads = &t.layers[4];
    let k = roads.key("kind");
    let kinds: Vec<_> = roads.feats.iter().map(|f| roads.str(f, k).unwrap()).collect();
    assert_eq!(kinds, ["highway", "major_road", "medium_road", "minor_road", "path", "rail"]);
    assert_eq!(roads.feats[0].parts[0], [[-100, 4000], [1200, 2700], [2300, 2000], [4200, 1900]]);
    assert_eq!(roads.feats[3].parts.len(), 3);
    let park = &t.layers[1].feats[0];
    assert_eq!((park.geom, park.parts.len(), park.parts[0].len()), (Geom::Poly, 2, 4), "a park with its pond");
    assert_eq!(t.layers[6].feats[0].parts[0], [[2048, 1100]]);
}

/// Hostile input: a real tile cut at every length and with bytes changed, random bytes: an answer each time, no panic.
#[test]
fn cut_flipped_and_random_tiles_never_panic() {
    let good = vector_tile();
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    for n in 0..good.len() {
        let _ = decode(&good[..n]);
    }
    for _ in 0..3000 {
        let mut b = good.clone();
        for _ in 0..1 + rnd(&mut seed) % 4 {
            let i = rnd(&mut seed) as usize % b.len();
            b[i] = rnd(&mut seed) as u8;
        }
        let _ = decode(&b);
    }
    for _ in 0..500 {
        let n = rnd(&mut seed) as usize % 600;
        let b: Vec<u8> = (0..n).map(|_| rnd(&mut seed) as u8).collect();
        let _ = decode(&b);
    }
    assert!(decode(&[]).unwrap().layers.is_empty(), "an empty tile is an empty map");
}

#[test]
fn crafted_tiles_are_refused_within_bounds() {
    let refused = |b: &[u8], why: &str| {
        let e = decode(b).expect_err(why);
        assert!(e.contains("not a vector tile"), "{why}: {e}");
    };
    refused(&[0x80; 11], "a varint without an end");
    refused(&[0x1a, 0xff, 0xff, 0xff, 0xff, 0x0f], "a length of 4 GiB in a few bytes");
    refused(&[0x1b], "an unknown wire type");
    refused(&[0x19, 1, 2], "a fixed64 cut short");
    let empty_layer = layer_of(&[]);
    refused(&empty_layer.repeat(MAX_LAYERS + 1), "too many layers");
    assert!(decode(&empty_layer.repeat(MAX_LAYERS)).is_ok());
    let mut zero = Vec::new();
    varint(&mut zero, 5 << 3);
    varint(&mut zero, 0);
    refused(&layer_of(&zero), "extent 0");
    let mut huge = Vec::new();
    varint(&mut huge, 5 << 3);
    varint(&mut huge, u64::from(MAX_EXTENT) + 1);
    refused(&layer_of(&huge), "extent past the cap");
    let mut long = Vec::new();
    varint(&mut long, 1 << 3 | 2);
    varint(&mut long, MAX_STR as u64 + 1);
    long.resize(long.len() + MAX_STR + 1, b'a');
    refused(&layer_of(&long), "a name too long");
    // A feature with tags past the keys, an odd tag count, a bad geometry, or 2^28 points in a handful of bytes.
    let feat = |kind: u8, tags: &[u8], geo: &[u8]| {
        let mut f = Vec::new();
        varint(&mut f, 2 << 3 | 2);
        varint(&mut f, tags.len() as u64);
        f.extend_from_slice(tags);
        f.extend_from_slice(&[3 << 3, kind, 4 << 3 | 2, geo.len() as u8]);
        f.extend_from_slice(geo);
        let mut l = Vec::new();
        varint(&mut l, 2 << 3 | 2);
        varint(&mut l, f.len() as u64);
        l.extend_from_slice(&f);
        layer_of(&l)
    };
    refused(&feat(2, &[0, 0], &[9, 2, 2]), "a tag with no key");
    refused(&feat(2, &[0], &[9, 2, 2]), "an odd tag count");
    refused(&feat(2, &[], &[2 | 1 << 3, 2, 2]), "LineTo before MoveTo");
    refused(&feat(2, &[], &[0x0b, 2, 2]), "an unknown command 3");
    refused(&feat(3, &[], &[9, 2, 2, 7 | 2 << 3]), "ClosePath of 2");
    refused(&feat(9, &[], &[9, 2, 2]), "an unknown geometry type");
    refused(&feat(2, &[], &[9, 2, 2, 0x82, 0x80, 0x80, 0x80, 0x08, 2, 2]), "2^28 points");
    refused(&feat(2, &[], &[0x09, 2]), "a point with its y missing");
    // A ring of two points is dropped, not drawn.
    let l = decode(&feat(3, &[], &[9, 2, 2, 10, 2, 2, 7 | 1 << 3])).unwrap();
    assert!(l.layers[0].feats[0].parts.is_empty());
}

/// The point cap: a tile past 4 million points is refused.
#[test]
fn the_point_budget_holds() {
    let line = (0..1000).map(|i| (i, i)).collect::<Vec<_>>();
    let feats: Vec<crate::fixture::Feat> = (0..MAX_POINTS / 1000 + 1).map(|_| (2u8, &[][..], vec![line.clone()])).collect();
    let l = mvt_layer("roads", 4096, &feats);
    assert!(decode(&layer_of(&l)).unwrap_err().contains("too many points"));
}
