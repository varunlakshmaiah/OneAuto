// SPDX-License-Identifier: GPL-3.0-or-later
//! Builder and query tests on hand-built OSM elements (no network), hostile files, speed, and an ignored real-data run.

use oneauto_navtypes::{Bbox, LatLon};
use oneauto_search::build::{Element, MemberType, build_from, synthetic};
use oneauto_search::{Hit, Index, parse_coordinate};
use std::path::PathBuf;
use std::time::Instant;

const BLR: LatLon = LatLon::new(12.9716, 77.5946);
const MYS: LatLon = LatLon::new(12.2958, 76.6394);
const BBOX: Bbox = Bbox { west: 76.0, south: 12.0, east: 78.0, north: 14.0 };

fn tags(t: &[(&str, &str)]) -> Vec<(String, String)> {
    t.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

fn node(id: i64, lat: f64, lon: f64, t: &[(&str, &str)]) -> Element {
    Element::Node { id, lat, lon, tags: tags(t) }
}

fn dir(name: &str) -> PathBuf {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let d = std::env::temp_dir().join(format!("oneauto-search-{name}-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A small synthetic Bengaluru and Mysuru.
fn city() -> Vec<Element> {
    let mut e = vec![
        node(1, 12.9716, 77.5946, &[("place", "city"), ("name", "ಬೆಂಗಳೂರು"), ("name:en", "Bengaluru"), ("alt_name", "Bangalore")]),
        node(2, 12.9784, 77.6408, &[("place", "suburb"), ("name", "Indiranagar")]),
        node(3, 12.9352, 77.6245, &[("place", "suburb"), ("name", "Koramangala")]),
        node(4, 13.0700, 77.8000, &[("place", "village"), ("name", "Hoskote")]),
        node(5, MYS.lat, MYS.lon, &[("place", "city"), ("name", "Mysuru"), ("alt_name", "Mysore")]),
        node(6, 12.9770, 77.5710, &[("amenity", "bus_station"), ("name", "Kempegowda Bus Station"), ("alt_name", "Majestic")]),
        node(7, 13.1986, 77.7066, &[("aeroway", "aerodrome"), ("name", "Kempegowda International Airport")]),
        node(8, 12.9720, 77.5950, &[("amenity", "fuel"), ("name", "HP Petrol Pump")]),
        node(9, 12.9500, 77.6000, &[("amenity", "fuel"), ("name", "Shell")]),
        node(10, MYS.lat, MYS.lon + 0.01, &[("amenity", "fuel"), ("name", "Indian Oil")]),
        node(11, 12.9800, 77.5900, &[("amenity", "atm"), ("name", "SBI ATM")]),
        node(12, 12.9650, 77.6000, &[("amenity", "hospital"), ("name", "Manipal Hospital")]),
        node(13, 12.9700, 77.5900, &[("amenity", "restaurant"), ("name", "Café Münchën")]),
        node(14, 12.9760, 77.6000, &[("amenity", "cafe"), ("name", "Hos Cafe")]),
        node(15, 12.9730, 77.5940, &[("tourism", "hotel"), ("name", "Bengaluru Hotel")]),
        node(16, 12.9740, 77.5970, &[("amenity", "cafe"), ("name", "Third Wave Coffee")]),
        node(17, MYS.lat + 0.003, MYS.lon, &[("amenity", "cafe"), ("name", "Third Wave Coffee")]),
        // Two nodes of one restaurant 10 m apart (the builder merges), and two 220 m apart (the query merges).
        node(18, 12.9600, 77.6100, &[("amenity", "restaurant"), ("name", "Dosa Camp")]),
        node(19, 12.9600, 77.61005, &[("amenity", "restaurant"), ("name", "Dosa Camp")]),
        node(20, 12.9300, 77.5500, &[("amenity", "restaurant"), ("name", "Biryani House")]),
        node(21, 12.9320, 77.5500, &[("amenity", "restaurant"), ("name", "Biryani House")]),
        node(22, 12.9750, 77.6100, &[("addr:housenumber", "12"), ("addr:street", "Church Street"), ("addr:postcode", "560001"), ("addr:suburb", "Shivajinagar")]),
        node(23, 28.6139, 77.2090, &[("place", "city"), ("name", "Delhi Gate")]), // outside the bbox
        node(24, 13.5, 76.5, &[]),
        node(25, 12.9400, 77.5800, &[("highway", "bus_stop"), ("name", "Unnamed stop")]), // not indexed
        node(26, 12.9690, 77.5990, &[("amenity", "restaurant"), ("name:en", "Only English"), ("name", "ಕೇವಲ")]),
        node(27, 12.9710, 77.5800, &[("amenity", "restaurant"), ("name", "कब्बन ढाबा"), ("name:hi-Latn", "Kabban Dhaba")]),
    ];
    // Cubbon Park: a way, its middle node is where it is.
    e.extend((100..105).map(|i| node(i, 12.976 + (i - 100) as f64 * 0.0005, 77.592, &[])));
    e.push(Element::Way { id: 1000, nodes: (100..105).collect(), tags: tags(&[("leisure", "park"), ("name", "ಕಬ್ಬನ್ ಉದ್ಯಾನ"), ("name:en", "Cubbon Park")]) });
    // MG Road: two segments in Bengaluru and one in Mysuru.
    e.extend([
        node(110, 12.9750, 77.6050, &[]),
        node(111, 12.9752, 77.6070, &[]),
        node(112, 12.9754, 77.6090, &[]),
        node(113, 12.2960, 76.6400, &[]),
        node(114, 12.2962, 76.6410, &[]),
    ]);
    e.push(Element::Way { id: 1001, nodes: vec![110, 111], tags: tags(&[("highway", "residential"), ("name", "MG Road")]) });
    e.push(Element::Way { id: 1002, nodes: vec![111, 112], tags: tags(&[("highway", "residential"), ("name", "MG Road")]) });
    e.push(Element::Way { id: 1003, nodes: vec![113, 114], tags: tags(&[("highway", "residential"), ("name", "MG Road")]) });
    e.push(Element::Way { id: 1004, nodes: vec![110, 112], tags: tags(&[("highway", "service"), ("name", "Service Lane")]) }); // not a named road class
    // Karnataka: an administrative relation with a label node.
    e.push(Element::Relation {
        id: 2000,
        members: vec![(MemberType::Node, 24, "admin_centre".into())],
        tags: tags(&[("boundary", "administrative"), ("admin_level", "4"), ("name", "Karnataka"), ("type", "boundary")]),
    });
    e
}

fn built(name: &str, mut els: Vec<Element>) -> Index {
    let p = dir(name).join("search.oas");
    let n = build_from(&mut els, &p, BBOX, &mut |_| {}).unwrap();
    let idx = Index::open(&p).unwrap();
    assert_eq!(idx.len(), n);
    idx.verify().unwrap();
    idx
}

fn index() -> Index {
    built("city", city())
}

fn names(h: &[Hit]) -> Vec<&str> {
    h.iter().map(|h| h.name.as_str()).collect()
}

#[test]
fn kind_table_matches_builder_constants() {
    // build_from checks ROAD and ADDRESS itself; a build succeeding is the test.
    index();
}

#[test]
fn prefix_word_and_ranking() {
    let i = index();
    let h = i.query("indira", None, 5);
    assert_eq!(h[0].name, "Indiranagar");
    assert_eq!(h[0].kind, "suburb");
    assert!(h[0].detail.is_none());
    // Exact beats prefix even where the prefix match is the more important kind.
    let h = i.query("hos", None, 5);
    assert_eq!(h[0].name, "Hos Cafe", "{h:?}");
    assert!(names(&h).contains(&"Hoskote"));
    // Multi-word AND, last word a prefix.
    let h = i.query("kempegowda int", None, 5);
    assert_eq!(names(&h), ["Kempegowda International Airport"]);
    // Kind importance: the city before the hotel of the same name.
    let h = i.query("bengaluru", None, 5);
    assert_eq!((h[0].kind.as_str(), h[1].kind.as_str()), ("city", "hotel"), "{h:?}");
    assert!(i.query("zzzzqq", None, 5).is_empty());
    assert!(i.query("", None, 5).is_empty());
    assert!(i.query("hos", None, 0).is_empty());
}

#[test]
fn aliases_accents_and_scripts() {
    let i = index();
    // alt_name, name:en and the native name all find the city; its display name is the native one.
    for q in ["bangalore", "bengaluru", "ಬೆಂಗಳೂರು", "ಬೆಂಗ"] {
        let h = i.query(q, None, 3);
        assert_eq!(h[0].name, "ಬೆಂಗಳೂರು", "{q}: {h:?}");
    }
    assert_eq!(i.query("mysore", None, 3)[0].name, "Mysuru");
    // Accents fold both ways.
    for q in ["cafe munchen", "CAFÉ MÜNCHËN", "Cafe\u{301} Munchen"] {
        assert_eq!(i.query(q, None, 3)[0].name, "Café Münchën", "{q}");
    }
    // Kannada and Devanagari tokens are opaque words; a transliteration finds them for a Latin query.
    assert_eq!(i.query("ಕಬ್ಬನ್", None, 3)[0].kind, "park");
    assert_eq!(i.query("cubbon", None, 3)[0].name, "ಕಬ್ಬನ್ ಉದ್ಯಾನ");
    assert_eq!(i.query("कब्बन", None, 3)[0].name, "कब्बन ढाबा");
    assert_eq!(i.query("kabban dhaba", None, 3)[0].name, "कब्बन ढाबा");
    // A place named in Kannada with an English name is found by it and shows its own name.
    assert_eq!(i.query("only eng", None, 3)[0].name, "ಕೇವಲ");
}

#[test]
fn typos() {
    let i = index();
    assert_eq!(i.query("indranagar", None, 3)[0].name, "Indiranagar");
    assert_eq!(i.query("karnatka", None, 3)[0].name, "Karnataka");
    assert_eq!(i.query("mysru", None, 3)[0].name, "Mysuru");
    // Four letters: no typo tolerance.
    assert!(i.query("cubn", None, 3).is_empty());
}

#[test]
fn near_ranking() {
    let i = index();
    let a = i.query("third wave", Some(BLR), 5);
    let b = i.query("third wave", Some(MYS), 5);
    assert_eq!(a.len(), 2);
    assert!(a[0].pos.distance_m(BLR) < 5_000.0, "{a:?}");
    assert!(b[0].pos.distance_m(MYS) < 5_000.0, "{b:?}");
    // The distance never beats a much better match: an exact city far away over a prefix POI near.
    let h = i.query("mysuru", Some(BLR), 3);
    assert_eq!(h[0].kind, "city");
}

#[test]
fn categories() {
    let i = index();
    for q in ["petrol", "Petrol pumps", "fuel", "gas station", "diesel"] {
        let h = i.query(q, Some(BLR), 5);
        assert!(h.len() >= 3 && h[..3].iter().all(|h| h.kind == "fuel"), "{q}: {h:?}");
        assert_eq!(h[0].name, "HP Petrol Pump", "{q}");
        let d: Vec<f64> = h.iter().filter(|h| h.kind == "fuel").map(|h| h.pos.distance_m(BLR)).collect();
        assert!(d.windows(2).all(|w| w[0] <= w[1]), "{q} not nearest first: {d:?}");
    }
    assert_eq!(i.query("petrol", Some(MYS), 1)[0].name, "Indian Oil");
    assert_eq!(i.query("atm", Some(BLR), 3)[0].name, "SBI ATM");
    assert_eq!(i.query("hospital", Some(BLR), 3)[0].name, "Manipal Hospital");
    assert_eq!(i.query("park", None, 3)[0].kind, "park");
    // Without a position, the category still lists its kind.
    assert!(i.query("petrol", None, 5).iter().take(3).all(|h| h.kind == "fuel"));
}

#[test]
fn coordinates() {
    let i = index();
    for (q, lat, lon) in [
        ("12.9716, 77.5946", 12.9716, 77.5946),
        ("12.9716 77.5946", 12.9716, 77.5946),
        ("N12.97 E77.59", 12.97, 77.59),
        ("12.97N 77.59E", 12.97, 77.59),
        ("12.97° N, 77.59° E", 12.97, 77.59),
        ("E77.59 N12.97", 12.97, 77.59),
        ("S12.5 W77.5", -12.5, -77.5),
        ("-12.5, 77.5", -12.5, 77.5),
    ] {
        let h = i.query(q, None, 5);
        assert_eq!(h.len(), 1, "{q}");
        assert_eq!(h[0].kind, "coordinate");
        assert!((h[0].pos.lat - lat).abs() < 1e-9 && (h[0].pos.lon - lon).abs() < 1e-9, "{q}: {:?}", h[0]);
    }
    for q in ["91, 77", "12.9 200.5", "100 200", "12 77", "N12.9 N77.5", "12.9, abc", "1.2.3, 4.5"] {
        assert!(parse_coordinate(q).is_none(), "{q}");
    }
}

#[test]
fn roads_addresses_admin_bbox() {
    let i = index();
    // One MG Road per locality, however many segments.
    let h = i.query("mg road", None, 5);
    assert_eq!(h.len(), 2, "{h:?}");
    assert!(h.iter().all(|h| h.kind == "road"));
    let blr = h.iter().find(|h| h.pos.distance_m(BLR) < 10_000.0).unwrap();
    assert_eq!(blr.detail.as_deref(), Some("ಬೆಂಗಳೂರು"));
    // The locality in the query is checked against the detail.
    let h = i.query("mg road mysuru", None, 5);
    assert_eq!(h.len(), 1);
    assert_eq!(h[0].detail.as_deref(), Some("Mysuru"));
    assert!(i.query("service lane", None, 5).is_empty());
    // Address only (no name): "12 Church Street", with its suburb and postcode.
    let h = i.query("12 church", None, 5);
    assert_eq!(h[0].kind, "address");
    assert_eq!(h[0].name, "12 Church Street");
    assert_eq!(h[0].detail.as_deref(), Some("Shivajinagar, 560001"));
    // An admin relation at its label node.
    let h = i.query("karnataka", None, 5);
    assert_eq!((h[0].kind.as_str(), h[0].pos), ("state", LatLon::new(13.5, 76.5)));
    // Outside the box, untagged and bus stops: not in.
    assert!(i.query("delhi", None, 5).is_empty());
    assert!(i.query("unnamed", None, 5).is_empty());
    assert_eq!(i.bbox(), BBOX);
}

#[test]
fn dedup() {
    let i = index();
    // 10 m apart: one entry in the file.
    assert_eq!(i.query("dosa camp", None, 5).len(), 1);
    // 220 m apart: two entries in the file, one hit.
    assert_eq!(i.query("biryani house", None, 5).len(), 1);
    // Third Wave Coffee in two cities stays two.
    assert_eq!(i.query("third wave coffee", None, 5).len(), 2);
}

#[test]
fn pois_kinds_are_the_documented_strings() {
    let i = index();
    for (q, kind) in [("majestic", "bus_station"), ("kempegowda airport", "airport"), ("manipal", "hospital"), ("shell", "fuel")] {
        assert_eq!(i.query(q, None, 3)[0].kind, kind, "{q}");
    }
}

#[test]
fn from_bytes_matches_file() {
    let p = dir("bytes").join("a.oas");
    build_from(&mut city(), &p, BBOX, &mut |_| {}).unwrap();
    let a = Index::open(&p).unwrap();
    let b = Index::from_bytes(std::fs::read(&p).unwrap()).unwrap();
    assert_eq!(a.query("indira", None, 3), b.query("indira", None, 3));
}

// ---- hostile files ----

fn valid_bytes() -> Vec<u8> {
    let p = dir("hostile").join("a.oas");
    build_from(&mut city(), &p, BBOX, &mut |_| {}).unwrap();
    std::fs::read(p).unwrap()
}

fn exercise(b: Vec<u8>) {
    if let Ok(i) = Index::from_bytes(b) {
        for q in ["indira", "petrol", "mg road", "ಬೆಂಗ", "12.9, 77.5", "karnatka", "a", "third wave"] {
            let _ = i.query(q, Some(BLR), 10);
            let _ = i.query(q, None, 10);
        }
        let _ = i.verify();
    }
}

#[test]
fn hostile_truncations() {
    let b = valid_bytes();
    for n in (0..b.len()).step_by(7).chain(b.len() - 4..b.len()) {
        exercise(b[..n].to_vec());
    }
    assert!(Index::from_bytes(b[..b.len() - 1].to_vec()).is_err());
    assert!(Index::from_bytes(Vec::new()).is_err());
}

#[test]
fn hostile_bit_flips() {
    let b = valid_bytes();
    let mut s: u64 = 0x1234_5678_9ABC_DEF1;
    let mut rnd = || {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        s
    };
    for round in 0..4000 {
        let mut c = b.clone();
        // Half the rounds damage the header and tables, half anywhere.
        let span = if round % 2 == 0 { 260.min(c.len()) } else { c.len() };
        for _ in 0..1 + rnd() % 4 {
            let at = (rnd() as usize) % span;
            c[at] = if rnd() % 3 == 0 { 0xFF } else { rnd() as u8 };
        }
        exercise(c);
    }
}

#[test]
fn hostile_header_fields() {
    let b = valid_bytes();
    let put = |off: usize, v: &[u8]| {
        let mut c = b.clone();
        c[off..off + v.len()].copy_from_slice(v);
        c
    };
    for bad in [
        put(0, b"XXXXXXXX"),
        put(8, &2u32.to_le_bytes()),
        put(12, &1u32.to_le_bytes()),
        put(32, &u64::MAX.to_le_bytes()),
        put(32, &0u64.to_le_bytes()),
        put(40, &u32::MAX.to_le_bytes()),
        put(40, &3u32.to_le_bytes()),
        put(48 + 8, &u64::MAX.to_le_bytes()), // first section's offset
        put(48 + 16, &u64::MAX.to_le_bytes()), // first section's length
        put(48 + 24, &1u32.to_le_bytes()), // a repeated section id
        put(16, &i32::MAX.to_le_bytes()),
    ] {
        assert!(Index::from_bytes(bad.clone()).is_err());
        exercise(bad);
    }
}

#[test]
fn hostile_inside_sections() {
    // Valid header and tables, nonsense in the sections: queries return fewer hits, never panic or allocate wildly.
    let b = valid_bytes();
    let mut s: u64 = 99;
    for _ in 0..300 {
        let mut c = b.clone();
        for x in c[260..].iter_mut().step_by(3) {
            s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            if s >> 60 == 0 {
                *x = (s >> 33) as u8;
            }
        }
        exercise(c);
    }
    let mut c = b.clone();
    c[260..].fill(0xFF);
    exercise(c);
}

// ---- speed ----

fn perf(n: usize) {
    let bbox = Bbox { west: 77.3, south: 12.7, east: 77.9, north: 13.2 };
    let p = dir(&format!("perf{n}")).join("search.oas");
    let t = Instant::now();
    synthetic(n, bbox, &p).unwrap();
    let built = t.elapsed();
    let size = std::fs::metadata(&p).unwrap().len();
    let i = Index::open(&p).unwrap();
    println!("perf: {n} entries ({} after dedup): built in {built:.1?}, file {:.1} MB = {:.1} MB per 1M entries", i.len(), size as f64 / 1e6, size as f64 / 1e6 / n as f64 * 1e6);
    let near = Some(LatLon::new(12.97, 77.59));
    let t = Instant::now();
    let mut worst = 0.0f64;
    for q in ["kaman", "ka", "kaman pur", "mara road", "restaurant", "petrol", "atm", "kaman nag", "kamn", "zz", "road", "ra ma"] {
        let t = Instant::now();
        let h = i.query(q, near, 10);
        let ms = t.elapsed().as_secs_f64() * 1e3;
        worst = worst.max(ms);
        println!("perf: {q:12} {:3} hits {ms:7.2} ms", h.len());
    }
    println!("perf: 12 queries in {:.1?}, worst {worst:.1} ms", t.elapsed());
}

#[test]
fn perf_100k() {
    perf(100_000);
}

#[test]
#[ignore = "about a minute unoptimised: cargo test --release -p oneauto-search --test search perf_1m -- --ignored --nocapture"]
fn perf_1m() {
    perf(1_000_000);
}

// ---- real data ----

#[test]
#[ignore = "needs ONEAUTO_TEST_PBF, a BBBike Bangalore extract (.osm.pbf)"]
fn real_bengaluru() {
    let Ok(pbf) = std::env::var("ONEAUTO_TEST_PBF") else { panic!("set ONEAUTO_TEST_PBF") };
    let bbox = Bbox { west: 77.3, south: 12.7, east: 77.9, north: 13.2 };
    let out = dir("real").join("search.oas");
    let t = Instant::now();
    let n = oneauto_search::build(std::path::Path::new(&pbf), &out, bbox, &mut |m| println!("build: {m}")).unwrap();
    println!("real: {n} entries in {:.1?}, {:.1} MB", t.elapsed(), std::fs::metadata(&out).unwrap().len() as f64 / 1e6);
    let i = Index::open(&out).unwrap();
    i.verify().unwrap();
    for (q, max_km) in [("Cubbon Park", 15.0), ("Majestic", 15.0), ("Kempegowda", 45.0), ("MG Road", 15.0), ("petrol", 3.0), ("Indiranagar", 15.0)] {
        let t = Instant::now();
        let h = i.query(q, Some(BLR), 5);
        println!("real: {q:12} {:.1?}", t.elapsed());
        for x in &h {
            println!("        {} [{}] {:?} {:.1} km", x.name, x.kind, x.detail, x.pos.distance_m(BLR) / 1000.0);
        }
        assert!(h.iter().any(|x| x.pos.distance_m(BLR) < max_km * 1000.0), "{q}: {h:?}");
    }
}
