// SPDX-License-Identifier: GPL-3.0-or-later
//! Tests of the builder, the reader and the router on synthetic cities (no network), against plain Dijkstra over the
//! same transitions, plus hostile files, a performance run and an ignored real-data test.
//! Real data: `ONEAUTO_TEST_PBF=/path/bengaluru.osm.pbf tools/ci.sh -p oneauto-route --features build --test route -- --ignored --nocapture`
//! (a BBBike extract of Bangalore from download.bbbike.org; ONEAUTO_TEST_BBOX="w,s,e,n" overrides the box).

#![allow(clippy::type_complexity, clippy::needless_range_loop)] // test grids index by (row, column); a newer clippy than CI flags the old code
use oneauto_navtypes::{Bbox, LatLon, Route, RouteError, Turn};
use oneauto_route::build::{build_bytes, BuildOptions, Element, Member, MemberKind};
use oneauto_route::{fnv64, Graph, FNV_START};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};

const LAT0: f64 = 12.90;
const LON0: f64 = 77.50;
const D: f64 = 0.001; // about 110 m

struct City {
    els: Vec<Element>,
    next: i64,
}

impl City {
    fn new() -> City {
        City { els: Vec::new(), next: 1 }
    }
    fn node(&mut self, lat: f64, lon: f64) -> i64 {
        let id = self.next;
        self.next += 1;
        self.els.push(Element::Node { id, lat, lon, signal: false });
        id
    }
    fn way(&mut self, nodes: &[i64], tags: &[(&str, &str)]) -> i64 {
        let id = self.next;
        self.next += 1;
        let tags = tags.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        self.els.push(Element::Way { id, nodes: nodes.to_vec(), tags });
        id
    }
    fn restriction(&mut self, kind: &str, from: i64, via: i64, to: i64) {
        let id = self.next;
        self.next += 1;
        let m = |kind, id, role: &str| Member { kind, id, role: role.to_string() };
        self.els.push(Element::Relation {
            id,
            members: vec![m(MemberKind::Way, from, "from"), m(MemberKind::Node, via, "via"), m(MemberKind::Way, to, "to")],
            tags: vec![("type".into(), "restriction".into()), ("restriction".into(), kind.into())],
        });
    }
    fn build(&mut self) -> Graph {
        // nodes first, as in a PBF
        self.els.sort_by_key(|e| match e {
            Element::Node { .. } => 0,
            Element::Way { .. } => 1,
            Element::Relation { .. } => 2,
        });
        let world = Bbox { west: -180.0, south: -90.0, east: 180.0, north: 90.0 };
        let (bytes, _) = build_bytes(&mut self.els, world, &BuildOptions::default(), &mut |_| {}).expect("build");
        Graph::from_bytes(bytes).expect("open")
    }
}

/// A grid of n rows by m columns, one way per grid edge with tags from `props(a, b)`; returns the node ids and way ids.
type Cell = (usize, usize);
type Tags = Vec<(&'static str, &'static str)>;
type Props<'a> = &'a mut dyn FnMut(Cell, Cell) -> Tags;
type Ways = HashMap<(Cell, Cell), i64>;
fn grid(c: &mut City, n: usize, m: usize, props: Props) -> (Vec<Vec<i64>>, Ways) {
    let ids: Vec<Vec<i64>> = (0..n).map(|i| (0..m).map(|j| c.node(LAT0 + i as f64 * D, LON0 + j as f64 * D)).collect()).collect();
    let mut ways = HashMap::new();
    for i in 0..n {
        for j in 0..m {
            for (di, dj) in [(0, 1), (1, 0)] {
                let (i2, j2) = (i + di, j + dj);
                if i2 < n && j2 < m {
                    let tags = props((i, j), (i2, j2));
                    ways.insert(((i, j), (i2, j2)), c.way(&[ids[i][j], ids[i2][j2]], &tags));
                }
            }
        }
    }
    (ids, ways)
}

fn plain() -> impl FnMut(Cell, Cell) -> Tags {
    |_, _| vec![("highway", "residential")]
}

fn at(i: f64, j: f64) -> LatLon {
    LatLon::new(LAT0 + i * D, LON0 + j * D)
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

fn dijkstra(g: &Graph, e: u32) -> HashMap<u32, u64> {
    let mut dist: HashMap<u32, u64> = HashMap::new();
    let mut heap = BinaryHeap::new();
    for (f, c) in g.successors(e) {
        if dist.get(&f).is_none_or(|&d| (c as u64) < d) {
            dist.insert(f, c as u64);
            heap.push(Reverse((c as u64, f)));
        }
    }
    while let Some(Reverse((d, x))) = heap.pop() {
        if dist[&x] < d {
            continue;
        }
        for (f, c) in g.successors(x) {
            let nd = d + c as u64;
            if dist.get(&f).is_none_or(|&o| nd < o) {
                dist.insert(f, nd);
                heap.push(Reverse((nd, f)));
            }
        }
    }
    dist
}

fn check_edges_against_dijkstra(g: &Graph, rng: &mut Rng, sources: usize, targets: usize) -> usize {
    let drivable: Vec<u32> = (0..g.edge_count()).filter(|&e| g.edge_drivable(e)).collect();
    let mut checked = 0;
    let mut reachable = 0;
    for _ in 0..sources {
        let e = drivable[rng.below(drivable.len())];
        let truth = dijkstra(g, e);
        for _ in 0..targets {
            let f = drivable[rng.below(drivable.len())];
            let got = g.edge_distance_cs(e, f);
            assert_eq!(got.as_ref().map(|x| x.0), truth.get(&f).copied(), "edge {e} to {f}");
            if let Some((cost, path)) = got {
                // the unpacked path is a chain of allowed transitions that adds up
                let mut at = e;
                let mut sum = 0u64;
                for &x in &path {
                    let c = g.successors(at).iter().find(|s| s.0 == x).map(|s| s.1);
                    sum += c.unwrap_or_else(|| panic!("path step {at} to {x} is not a transition")) as u64;
                    at = x;
                }
                assert_eq!((at, sum), (f, cost));
                reachable += 1;
            }
            checked += 1;
        }
    }
    assert!(reachable > checked / 2, "{reachable} of {checked} reachable");
    checked
}

#[test]
fn hierarchy_equals_dijkstra_on_a_random_city() {
    let mut rng = Rng(0x9e3779b97f4a7c15);
    let mut c = City::new();
    let mut r2 = Rng(77);
    let (ids, ways) = grid(&mut c, 13, 13, &mut |_, _| {
        let class = ["residential", "tertiary", "secondary", "primary"][r2.below(4)];
        let mut t = vec![("highway", class)];
        match r2.below(8) {
            0 => t.push(("oneway", "yes")),
            1 => t.push(("oneway", "-1")),
            2 => t.push(("maxspeed", "20")),
            3 => t.push(("maxspeed", "40 mph")),
            _ => {}
        }
        t
    });
    // some turn restrictions between random neighbouring edges
    for _ in 0..25 {
        let (i, j) = (1 + rng.below(11), 1 + rng.below(11));
        let kinds = ["no_left_turn", "no_right_turn", "no_straight_on", "no_u_turn", "only_straight_on"];
        let from = ways[&((i, j - 1), (i, j))];
        let to = if rng.below(2) == 0 { ways[&((i, j), (i, j + 1))] } else { ways[&((i, j), (i + 1, j))] };
        c.restriction(kinds[rng.below(kinds.len())], from, ids[i][j], to);
    }
    let g = c.build();
    g.verify().expect("a built file verifies");
    assert_eq!(g.node_count(), 169);
    let n = check_edges_against_dijkstra(&g, &mut rng, 40, 60);
    println!("checked {n} edge pairs");
}

#[test]
fn hierarchy_equals_dijkstra_with_signals_and_loops() {
    // a ring road with spokes: closed ways, a signal, a dead end
    let mut c = City::new();
    let mut rng = Rng(5);
    let centre = c.node(13.0, 77.6);
    let ring: Vec<i64> = (0..12).map(|k| {
        let a = k as f64 * std::f64::consts::PI / 6.0;
        c.node(13.0 + 0.004 * a.sin(), 77.6 + 0.004 * a.cos())
    }).collect();
    let mut closed = ring.clone();
    closed.push(ring[0]);
    c.way(&closed, &[("highway", "secondary")]);
    for k in (0..12).step_by(3) {
        c.way(&[centre, ring[k]], &[("highway", "residential")]);
    }
    let dead = c.node(13.01, 77.6);
    c.way(&[ring[3], dead], &[("highway", "service")]);
    if let Some(Element::Node { signal, .. }) = c.els.iter_mut().find(|e| matches!(e, Element::Node { id, .. } if *id == ring[6])) {
        *signal = true;
    }
    let g = c.build();
    check_edges_against_dijkstra(&g, &mut rng, 30, 40);
    // a U-turn is possible only at the dead end
    let route = g.route(LatLon::new(13.0098, 77.6), LatLon::new(13.0098, 77.6), &[]);
    assert!(route.is_ok());
}

fn turns(r: &Route) -> Vec<Turn> {
    r.maneuvers.iter().map(|m| m.turn).collect()
}

#[test]
fn simple_route_has_one_turn_and_sane_numbers() {
    let mut c = City::new();
    grid(&mut c, 10, 10, &mut plain());
    let g = c.build();
    let r = g.route(at(2.0, 2.5), at(6.0, 7.5), &[]).unwrap();
    let t = turns(&r);
    assert_eq!(t.len(), 4, "{t:?}");
    assert_eq!((t[0], t[3]), (Turn::Depart, Turn::Arrive));
    assert!(t[1..3].iter().all(|x| matches!(x, Turn::Left | Turn::Right)), "{t:?}");
    let want = at(2.0, 2.5).distance_m(at(6.0, 2.5)) + at(6.0, 2.5).distance_m(at(6.0, 7.5));
    assert!((r.length_m - want).abs() < 15.0, "{} vs {want}", r.length_m);
    // 30 km/h plus one turn
    let drive = want / (30.0 / 3.6);
    assert!(r.time_s > drive && r.time_s < drive + 15.0, "{} s for {drive}", r.time_s);
    let sum: f64 = r.maneuvers.iter().map(|m| m.distance_m).sum();
    assert!((sum - r.length_m).abs() < 1.0);
    assert_eq!(r.maneuvers.last().unwrap().at, r.points.len() - 1);
    // the same route back is as long
    let back = g.route(at(6.0, 7.5), at(2.0, 2.5), &[]).unwrap();
    assert!((back.length_m - r.length_m).abs() < 1.0);
}

#[test]
fn via_points_are_visited() {
    let mut c = City::new();
    grid(&mut c, 10, 10, &mut plain());
    let g = c.build();
    let direct = g.route(at(0.0, 0.0), at(0.0, 9.0), &[]).unwrap();
    let via = g.route(at(0.0, 0.0), at(0.0, 9.0), &[at(8.0, 4.0)]).unwrap();
    assert!(via.length_m > direct.length_m + 1500.0, "{} {}", via.length_m, direct.length_m);
    assert!(via.points.iter().any(|p| p.distance_m(at(8.0, 4.0)) < 5.0));
}

#[test]
fn one_way_forces_a_detour() {
    let mut c = City::new();
    grid(&mut c, 5, 5, &mut |a, b| {
        if (a, b) == ((2, 2), (2, 3)) { vec![("highway", "residential"), ("oneway", "yes")] } else { vec![("highway", "residential")] }
    });
    let g = c.build();
    let with = g.route(at(2.0, 2.0), at(2.0, 3.0), &[]).unwrap();
    let against = g.route(at(2.0, 3.0), at(2.0, 2.0), &[]).unwrap();
    assert!(with.length_m < 130.0, "{}", with.length_m);
    assert!(against.length_m > 300.0, "{}", against.length_m);
}

#[test]
fn turn_restrictions_force_detours() {
    let build = |kind: Option<&str>| {
        let mut c = City::new();
        let (ids, ways) = grid(&mut c, 5, 5, &mut plain());
        if let Some(k) = kind {
            c.restriction(k, ways[&((2, 1), (2, 2))], ids[2][2], ways[&((2, 2), (2, 3))]);
        }
        c.build()
    };
    let free = build(None).route(at(2.0, 0.5), at(2.0, 3.5), &[]).unwrap();
    assert_eq!(turns(&free), vec![Turn::Depart, Turn::Arrive], "straight merges into one leg");
    {
        let kind = "no_straight_on";
        let r = build(Some(kind)).route(at(2.0, 0.5), at(2.0, 3.5), &[]).unwrap();
        assert!(r.length_m > free.length_m + 150.0, "{kind}: {} vs {}", r.length_m, free.length_m);
        assert!(!r.points.iter().any(|p| p.distance_m(at(2.0, 2.0)) < 5.0) || r.length_m > free.length_m + 150.0);
        assert!(r.maneuvers.len() > 2, "{kind}");
    }
    // only_straight_on from the west: no turn at the junction, so from the middle of the west edge to the south one
    // the route goes round
    let mut c = City::new();
    let (ids, ways) = grid(&mut c, 5, 5, &mut plain());
    c.restriction("only_straight_on", ways[&((2, 1), (2, 2))], ids[2][2], ways[&((2, 2), (2, 3))]);
    let g = c.build();
    let from = g.snap(at(2.0, 1.5), Some(90.0)).unwrap();
    assert!(from.fwd && !from.bwd);
    let to = g.snap(at(1.5, 2.0), None).unwrap();
    let r = g.route_snapped(&from, &to, &[]).unwrap();
    assert!(r.length_m > 300.0, "{}", r.length_m);
}

#[test]
fn roundabout_exits_are_counted() {
    let mut c = City::new();
    let (clat, clon, rad, arm) = (12.95, 77.55, 0.0005, 0.004);
    let rb: Vec<i64> = [(1.0, 0.0), (0.0, 1.0), (-1.0, 0.0), (0.0, -1.0)].iter().map(|(a, b)| c.node(clat + rad * a, clon + rad * b)).collect();
    // N, E, S, W clockwise (left-hand traffic); closed way
    let ring = [rb[0], rb[1], rb[2], rb[3], rb[0]];
    c.way(&ring, &[("highway", "tertiary"), ("junction", "roundabout")]);
    let names = ["North Road", "East Road", "South Road", "West Road"];
    let mut far = Vec::new();
    for (k, (a, b)) in [(1.0, 0.0), (0.0, 1.0), (-1.0, 0.0), (0.0, -1.0)].iter().enumerate() {
        let f = c.node(clat + arm * a, clon + arm * b);
        c.way(&[rb[k], f], &[("highway", "secondary"), ("name", names[k])]);
        far.push(f);
    }
    let g = c.build();
    let p = |k: usize| match k {
        0 => LatLon::new(clat + arm * 0.9, clon),
        1 => LatLon::new(clat, clon + arm * 0.9),
        2 => LatLon::new(clat - arm * 0.9, clon),
        _ => LatLon::new(clat, clon - arm * 0.9),
    };
    // from the west arm: north is the 1st exit, east the 2nd, south the 3rd (clockwise)
    for (to, exit) in [(0, 1u8), (1, 2), (2, 3)] {
        let r = g.route(p(3), p(to), &[]).unwrap();
        let t = turns(&r);
        assert_eq!(t, vec![Turn::Depart, Turn::Roundabout(exit), Turn::Arrive], "to {}", names[to]);
        assert_eq!(r.maneuvers[1].street.as_deref(), Some(names[to]));
        assert_eq!(r.maneuvers[0].street.as_deref(), Some("West Road"));
    }
}

#[test]
fn ramp_merge_and_street_names() {
    let mut c = City::new();
    let m: Vec<i64> = (0..5).map(|k| c.node(12.95, 77.50 + k as f64 * 0.01)).collect();
    c.way(&m, &[("highway", "motorway"), ("name", "Outer Ring Road")]);
    let s0 = c.node(12.9485, 77.505);
    c.way(&[s0, m[1]], &[("highway", "motorway_link")]);
    let g = c.build();
    let r = g.route(LatLon::new(12.9488, 77.5057), LatLon::new(12.95, 77.54), &[]).unwrap();
    let t = turns(&r);
    assert_eq!(t, vec![Turn::Depart, Turn::Merge, Turn::Arrive], "{:?}", r.maneuvers);
    assert_eq!(r.maneuvers[1].street.as_deref(), Some("Outer Ring Road"));
    // against the motorway's one-way direction there is no route
    assert!(matches!(g.route(LatLon::new(12.95, 77.54), LatLon::new(12.95, 77.51), &[]), Err(RouteError::NoRoute)));
}

#[test]
fn straights_merge_and_a_name_change_is_noted() {
    let mut c = City::new();
    let row: Vec<i64> = (0..9).map(|k| c.node(12.95, 77.50 + k as f64 * D)).collect();
    c.way(&row[..5], &[("highway", "primary"), ("name", "A Road")]);
    c.way(&row[4..], &[("highway", "primary"), ("name", "B Road")]);
    // side streets so the junctions are real
    for k in [2, 6] {
        let s = c.node(12.951, 77.50 + k as f64 * D);
        c.way(&[row[k], s], &[("highway", "residential")]);
    }
    let g = c.build();
    let r = g.route(LatLon::new(12.95, 77.5001), LatLon::new(12.95, 77.5079), &[]).unwrap();
    assert_eq!(turns(&r), vec![Turn::Depart, Turn::Straight, Turn::Arrive], "{:?}", r.maneuvers);
    assert_eq!(r.maneuvers[0].street.as_deref(), Some("A Road"));
    assert_eq!(r.maneuvers[1].street.as_deref(), Some("B Road"));
    let (d0, d1) = (r.maneuvers[0].distance_m, r.maneuvers[1].distance_m);
    assert!((d0 - 423.0).abs() < 25.0 && (d1 - 423.0).abs() < 25.0, "{d0} {d1}");
}

#[test]
fn island_is_pruned_and_the_bridge_connects() {
    let mut c = City::new();
    let (ids, _) = grid(&mut c, 5, 3, &mut plain());
    // a second bank joined by a bridge only
    let far: Vec<Vec<i64>> = (0..5).map(|i| (0..3).map(|j| c.node(LAT0 + i as f64 * D, LON0 + (6 + j) as f64 * D)).collect()).collect();
    for f in &far {
        c.way(f, &[("highway", "residential")]);
    }
    c.way(&[far[0][0], far[1][0], far[2][0], far[3][0], far[4][0]], &[("highway", "residential")]);
    c.way(&[ids[2][2], far[2][0]], &[("highway", "secondary"), ("bridge", "yes"), ("name", "River Bridge")]);
    // an island far from both
    let (a, b, d) = (c.node(12.914, 77.515), c.node(12.914, 77.516), c.node(12.915, 77.516));
    c.way(&[a, b, d], &[("highway", "residential")]);
    let g = c.build();
    assert_eq!(g.node_count(), 15 + 10, "the island's three junctions are gone");
    assert!(g.snap(LatLon::new(12.914, 77.5155), None).unwrap().dist_m > 1000.0);
    let r = g.route(at(0.0, 0.0), at(4.0, 8.0), &[]).unwrap();
    assert!(r.length_m > 600.0);
    assert!(r.maneuvers.iter().any(|m| m.street.as_deref() == Some("River Bridge")));
}

#[test]
fn snapping_respects_heading_and_one_ways() {
    let mut c = City::new();
    let a = c.node(12.95, 77.50);
    let b = c.node(12.95, 77.51);
    let d = c.node(12.96, 77.51);
    c.way(&[a, b], &[("highway", "residential"), ("oneway", "yes")]);
    c.way(&[b, d], &[("highway", "residential")]);
    let g = c.build();
    let p = LatLon::new(12.9501, 77.505);
    let s = g.snap(p, None).unwrap();
    assert!(s.fwd && !s.bwd);
    assert!((s.frac - 0.5).abs() < 0.01 && s.dist_m > 10.0 && s.dist_m < 12.0, "{s:?}");
    assert!(g.snap(p, Some(90.0)).unwrap().fwd);
    // heading west on a one-way east: the road is not offered, the cross street (2 km away at most) is
    let w = g.snap(p, Some(270.0));
    assert!(w.as_ref().is_none_or(|s| s.seg != 0), "{w:?}");
    assert!(g.snap(LatLon::new(0.0, 0.0), None).is_none());
    assert!(g.snap(LatLon::new(f64::NAN, 1.0), None).is_none());
    assert!(matches!(g.route(LatLon::new(0.0, 0.0), p, &[]), Err(RouteError::NoRoadNear)));
}

// ---- hostile files ----

fn small_file() -> Vec<u8> {
    let mut c = City::new();
    grid(&mut c, 4, 4, &mut plain());
    c.els.sort_by_key(|e| matches!(e, Element::Way { .. }));
    let world = Bbox { west: -180.0, south: -90.0, east: 180.0, north: 90.0 };
    build_bytes(&mut c.els, world, &BuildOptions::default(), &mut |_| {}).unwrap().0
}

fn poke_u32(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}
fn rehash(b: &mut [u8]) {
    let h = fnv64(&b[..88], FNV_START);
    b[88..96].copy_from_slice(&h.to_le_bytes());
}

fn exercise(g: &Graph) {
    let _ = g.verify();
    for k in 0..6 {
        let a = LatLon::new(LAT0 + k as f64 * 0.0004, LON0 + 0.0003 * k as f64);
        let _ = g.snap(a, Some(k as f64 * 60.0));
        let _ = g.route(a, at(3.0, 3.0), &[at(1.0, 2.0)]);
    }
    for e in 0..g.edge_count().min(40) {
        let _ = g.successors(e);
        let _ = g.edge_distance_cs(e, (e * 7 + 3) % g.edge_count().max(1));
    }
}

#[test]
fn truncated_files_are_rejected() {
    let f = small_file();
    for n in (0..400).chain((400..f.len()).step_by(37)) {
        assert!(Graph::from_bytes(f[..n].to_vec()).is_err(), "length {n}");
    }
    let mut longer = f.clone();
    longer.push(0);
    assert!(Graph::from_bytes(longer).is_err());
    assert!(Graph::from_bytes(f).is_ok());
}

/// Hostile route.oar: a valid file with bytes changed anywhere (half the rounds in the header and section tables), or
/// with its sections filled with 0x00 or 0xFF, is refused or queried without a panic, a hang or a wild allocation.
#[test]
fn bit_flipped_files_never_panic() {
    let f = small_file();
    let mut s: u64 = 0xA076_1D64_78BD_642F;
    let mut rnd = || {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        s
    };
    let (mut opened, mut refused) = (0, 0);
    for round in 0..3000 {
        let mut c = f.clone();
        let span = if round % 2 == 0 { (96 + 16 * 32).min(c.len()) } else { c.len() };
        for _ in 0..1 + rnd() % 4 {
            let at = (rnd() as usize) % span;
            c[at] = if rnd() % 3 == 0 { 0xFF } else { rnd() as u8 };
        }
        match Graph::from_bytes(c) {
            Ok(g) => {
                opened += 1;
                exercise(&g);
            }
            Err(_) => refused += 1,
        }
    }
    println!("bit_flipped_files: {opened} opened (damage in unchecked data), {refused} refused");
    assert!(refused > 100, "the checks refuse damage: {refused}");
    for fill in [0x00u8, 0xFF] {
        let mut c = f.clone();
        c[96 + 16 * 32..].fill(fill);
        if let Ok(g) = Graph::from_bytes(c) {
            exercise(&g);
        }
    }
}

#[test]
fn damaged_headers_and_tables_are_rejected() {
    let f = small_file();
    // absurd counts with a valid header checksum
    for (at, v) in [(32usize, u32::MAX), (36, u32::MAX), (36, 1 << 29), (32, 1 << 30), (40, u32::MAX), (44, u32::MAX), (48, 0), (52, 1000), (52, 3), (8, 3), (8, 0)] {
        let mut b = f.clone();
        poke_u32(&mut b, at, v);
        rehash(&mut b);
        assert!(Graph::from_bytes(b).is_err(), "header {at} = {v}");
    }
    // wrong offsets and lengths in the section table (not covered by the header checksum)
    for sec in 0..16usize {
        let base = 96 + sec * 32;
        for field in [8usize, 16] {
            for bad in [u32::MAX, 0x7fff_ffff, 5] {
                let mut b = f.clone();
                poke_u32(&mut b, base + field, bad);
                poke_u32(&mut b, base + field + 4, if bad == 5 { 0 } else { bad });
                assert!(Graph::from_bytes(b).is_err(), "section {sec} field {field} = {bad}");
            }
        }
    }
    let mut garbage = vec![0x5au8; 10_000];
    garbage[..8].copy_from_slice(b"ONEAUTOR");
    assert!(Graph::from_bytes(garbage).is_err());
}

#[test]
fn flipped_bytes_never_panic() {
    let f = small_file();
    let mut rng = Rng(1234567);
    let mut opened = 0;
    for round in 0..400 {
        let mut b = f.clone();
        for _ in 0..1 + round % 4 {
            let i = if round % 3 == 0 { rng.below(96 + 16 * 32) } else { rng.below(b.len()) };
            b[i] ^= 1 << rng.below(8);
        }
        if let Ok(g) = Graph::from_bytes(b) {
            opened += 1;
            exercise(&g);
        }
    }
    println!("{opened} of 400 damaged files still opened (damage inside sections); none panicked");
}

#[test]
fn damaged_sections_are_found_by_verify_and_do_not_hang() {
    let f = small_file();
    let g = Graph::from_bytes(f.clone()).unwrap();
    assert!(g.verify().is_ok());
    // overwrite the hierarchy's arcs and ranks with 0xff and 0x00: queries end (NoGraph or NoRoute), verify says no
    for sec in [10usize, 11, 12, 13, 14, 15, 5, 4] {
        for fill in [0xffu8, 0x00, 0x01] {
            let base = 96 + (sec - 1) * 32;
            let off = u64::from_le_bytes(f[base + 8..base + 16].try_into().unwrap()) as usize;
            let len = u64::from_le_bytes(f[base + 16..base + 24].try_into().unwrap()) as usize;
            let mut b = f.clone();
            // keep the first and last words (the offset tables' ends) so open succeeds
            for x in b[off + 8..off + len.saturating_sub(8)].iter_mut() {
                *x = fill;
            }
            if let Ok(g) = Graph::from_bytes(b) {
                exercise(&g);
                if len > 24 {
                    assert!(g.verify().is_err(), "section {sec} fill {fill}");
                }
            }
        }
    }
}

#[test]
fn file_source_matches_memory() {
    let mut c = City::new();
    grid(&mut c, 8, 8, &mut plain());
    c.els.sort_by_key(|e| matches!(e, Element::Way { .. }));
    let world = Bbox { west: -180.0, south: -90.0, east: 180.0, north: 90.0 };
    let (bytes, _) = build_bytes(&mut c.els, world, &BuildOptions::default(), &mut |_| {}).unwrap();
    let path = std::env::temp_dir().join(format!("oneauto-route-test-{}.oar", std::process::id()));
    std::fs::write(&path, &bytes).unwrap();
    let a = Graph::open(&path).unwrap();
    let b = Graph::from_bytes(bytes).unwrap();
    let (ra, rb) = (a.route(at(0.3, 0.2), at(6.6, 7.0), &[]).unwrap(), b.route(at(0.3, 0.2), at(6.6, 7.0), &[]).unwrap());
    assert_eq!(ra, rb);
    a.verify().unwrap();
    std::fs::remove_file(&path).ok();
    assert!(Graph::open(&path).is_err());
}

// ---- performance ----

fn rss_mb() -> String {
    let s = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let get = |k: &str| s.lines().find(|l| l.starts_with(k)).map(|l| l.split_whitespace().nth(1).unwrap_or("?").parse::<u64>().unwrap_or(0) / 1024);
    format!("peak {} MB, now {} MB", get("VmHWM:").unwrap_or(0), get("VmRSS:").unwrap_or(0))
}

/// A big city: n x n junctions, a primary road every 8th row and column, the rest residential with some one-ways.
#[test]
fn performance_on_a_generated_city() {
    let n: usize = std::env::var("ONEAUTO_PERF_N").ok().and_then(|s| s.parse().ok()).unwrap_or(150);
    let mut c = City::new();
    let mut rng = Rng(99);
    let ids: Vec<Vec<i64>> = (0..n).map(|i| (0..n).map(|j| c.node(LAT0 + i as f64 * 0.0007, LON0 + j as f64 * 0.0007)).collect()).collect();
    for (i, row) in ids.iter().enumerate() {
        let t: &[(&str, &str)] = if i % 8 == 0 { &[("highway", "primary")] } else if rng.below(5) == 0 { &[("highway", "residential"), ("oneway", "yes")] } else { &[("highway", "residential")] };
        c.way(row, t);
    }
    for j in 0..n {
        let col: Vec<i64> = ids.iter().map(|row| row[j]).collect();
        let t: &[(&str, &str)] = if j % 8 == 0 { &[("highway", "primary")] } else if rng.below(5) == 0 { &[("highway", "tertiary"), ("oneway", "-1")] } else { &[("highway", "tertiary")] };
        c.way(&col, t);
    }
    let t0 = std::time::Instant::now();
    c.els.sort_by_key(|e| matches!(e, Element::Way { .. }));
    let world = Bbox { west: -180.0, south: -90.0, east: 180.0, north: 90.0 };
    let (bytes, st) = build_bytes(&mut c.els, world, &BuildOptions::default(), &mut |m| println!("[{:.1}s] {m}", t0.elapsed().as_secs_f64())).unwrap();
    let build_s = t0.elapsed().as_secs_f64();
    println!("perf n={n}: {} junctions, {} segments, {} directed edges, {} hierarchy arcs (up), file {:.1} MB, build {:.1} s, {}", st.junctions, st.segments, st.segments * 2, st.hierarchy_arcs, bytes.len() as f64 / 1e6, build_s, rss_mb());
    let g = Graph::from_bytes(bytes).unwrap();
    let span = (n - 1) as f64 * 0.0007;
    let mut times = Vec::new();
    let mut total_len = 0.0;
    for _ in 0..200 {
        let a = LatLon::new(LAT0 + rng.below(1000) as f64 / 1000.0 * span, LON0 + rng.below(1000) as f64 / 1000.0 * span);
        let b = LatLon::new(LAT0 + rng.below(1000) as f64 / 1000.0 * span, LON0 + rng.below(1000) as f64 / 1000.0 * span);
        let t = std::time::Instant::now();
        if let Ok(r) = g.route(a, b, &[]) {
            total_len += r.length_m;
        }
        times.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    times.sort_by(|a, b| a.total_cmp(b));
    let avg = times.iter().sum::<f64>() / times.len() as f64;
    println!("perf: 200 routes, mean {avg:.2} ms, median {:.2} ms, worst {:.2} ms, mean length {:.1} km, {}", times[100], times[199], total_len / 200.0 / 1000.0, rss_mb());
    assert!(avg < 100.0, "mean {avg} ms");
}

// ---- real data ----

#[test]
#[ignore = "needs ONEAUTO_TEST_PBF (a BBBike Bangalore extract), see the header of this file"]
fn real_extract_bengaluru() {
    let Ok(pbf) = std::env::var("ONEAUTO_TEST_PBF") else { return };
    let b: Vec<f64> = std::env::var("ONEAUTO_TEST_BBOX").unwrap_or("77.3,12.7,77.9,13.3".into()).split(',').map(|x| x.trim().parse().unwrap()).collect();
    let bbox = Bbox { west: b[0], south: b[1], east: b[2], north: b[3] };
    let out = std::env::temp_dir().join("oneauto-route-real.oar");
    let t = std::time::Instant::now();
    let st = oneauto_route::build(std::path::Path::new(&pbf), &out, bbox, &mut |m| println!("  {m}")).unwrap();
    println!("built in {:.1} s: {st:?}, {}", t.elapsed().as_secs_f64(), rss_mb());
    let g = Graph::open(&out).unwrap();
    g.verify().unwrap();
    let cases = [
        ("Majestic to the airport", LatLon::new(12.9774, 77.5726), LatLon::new(13.1986, 77.7066), 30_000.0, 60_000.0, 25.0, 90.0),
        ("MG Road to Electronic City", LatLon::new(12.9756, 77.6066), LatLon::new(12.8452, 77.6602), 15_000.0, 30_000.0, 20.0, 80.0),
        ("Indiranagar to Koramangala", LatLon::new(12.9784, 77.6408), LatLon::new(12.9352, 77.6245), 4_000.0, 9_000.0, 8.0, 40.0),
    ];
    for (name, a, z, lmin, lmax, tmin, tmax) in cases {
        let t = std::time::Instant::now();
        let r = g.route(a, z, &[]).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        println!("{name}: {:.1} km, {:.0} min, {} manoeuvres, {:.1} ms", r.length_m / 1000.0, r.time_s / 60.0, r.maneuvers.len(), t.elapsed().as_secs_f64() * 1000.0);
        for m in r.maneuvers.iter().take(8) {
            println!("    {:?} at {} for {:.0} m onto {:?}", m.turn, m.at, m.distance_m, m.street);
        }
        assert!(r.length_m > lmin && r.length_m < lmax, "{name}: {} m", r.length_m);
        assert!(r.time_s / 60.0 > tmin && r.time_s / 60.0 < tmax, "{name}: {} min", r.time_s / 60.0);
    }
}

// ---- speed limits (format version 2) ----

#[test]
fn posted_limits_reach_the_snap_and_the_route_and_version_1_still_opens() {
    let mut c = City::new();
    let mut props = |a: (usize, usize), _b: (usize, usize)| {
        if a.1 < 3 { vec![("highway", "residential"), ("maxspeed", "40")] } else { vec![("highway", "residential"), ("maxspeed", "IN:urban")] }
    };
    grid(&mut c, 1, 6, &mut props);
    let g = c.build();
    assert_eq!(g.snap(at(0.0, 0.5), None).unwrap().limit_kmh, Some(40));
    assert_eq!(g.snap(at(0.0, 4.5), None).unwrap().limit_kmh, None);
    let r = g.route(at(0.0, 0.0), at(0.0, 5.0), &[]).unwrap();
    assert_eq!(r.limits.first().map(|l| (l.at, l.kmh)), Some((0, Some(40))));
    assert_eq!(r.limits.last().map(|l| l.kmh), Some(None));
    assert_eq!(r.limits.len(), 2, "{:?}", r.limits);
    assert_eq!(r.limit_at(1), Some(40));
    assert_eq!(r.limit_at(r.points.len() - 1), None);
    // a version 1 file (the limit byte was always 0 there) opens
    let mut f = small_file();
    poke_u32(&mut f, 8, 1);
    rehash(&mut f);
    let g1 = Graph::from_bytes(f).expect("v1");
    assert_eq!(g1.snap(at(0.5, 0.5), None).unwrap().limit_kmh, None);
}
