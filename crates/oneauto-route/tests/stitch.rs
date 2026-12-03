// SPDX-License-Identifier: GPL-3.0-or-later
//! Routes across overlapping packs on synthetic grids: two and three packs in a chain, packs that overlap without a
//! shared road, the join's manoeuvres and street names, and timings.

use oneauto_navtypes::{Bbox, LatLon, Route, RouteError, Turn};
use oneauto_route::build::{build_bytes, BuildOptions, Element};
use oneauto_route::{route_chain, Graph};
use std::time::Instant;

const LAT0: f64 = 12.90;
const LON0: f64 = 77.50;
const D: f64 = 0.001; // about 110 m

/// Rows 0..rows, columns c0..=c1 of one big grid (the same coordinates in every pack), shifted north and east by `shift`.
fn pack(rows: usize, c0: usize, c1: usize, shift: f64) -> Graph {
    let id = |i: usize, j: usize| (i * 1000 + j + 1) as i64;
    let at = |i: usize, j: usize| (LAT0 + shift + i as f64 * D, LON0 + shift + j as f64 * D);
    let mut els = Vec::new();
    for i in 0..rows {
        for j in c0..=c1 {
            let (lat, lon) = at(i, j);
            els.push(Element::Node { id: id(i, j), lat, lon, signal: false });
        }
    }
    let tag = |n: String| vec![("highway".to_string(), "residential".to_string()), ("name".to_string(), n)];
    let mut w = 1_000_000;
    for i in 0..rows {
        w += 1;
        els.push(Element::Way { id: w, nodes: (c0..=c1).map(|j| id(i, j)).collect(), tags: tag(format!("Row {i} Road")) });
    }
    for j in c0..=c1 {
        w += 1;
        els.push(Element::Way { id: w, nodes: (0..rows).map(|i| id(i, j)).collect(), tags: tag(format!("Column {j} Road")) });
    }
    let (s, wst) = at(0, c0);
    let (n, e) = at(rows - 1, c1);
    let bbox = Bbox { west: wst - 1e-4, south: s - 1e-4, east: e + 1e-4, north: n + 1e-4 };
    let (bytes, _) = build_bytes(&mut els, bbox, &BuildOptions::default(), &mut |_| {}).expect("build");
    Graph::from_bytes(bytes).expect("open")
}

fn p(i: usize, j: usize) -> LatLon {
    LatLon::new(LAT0 + i as f64 * D, LON0 + j as f64 * D)
}

fn turns(r: &Route) -> Vec<Turn> {
    r.maneuvers.iter().map(|m| m.turn).collect()
}

/// One Depart first, one Arrive last, nothing of either in between; indices rise; the distances add up.
fn assert_continuous(r: &Route) {
    let t = turns(r);
    assert_eq!((t.first(), t.last()), (Some(&Turn::Depart), Some(&Turn::Arrive)), "{t:?}");
    assert_eq!(t.iter().filter(|x| matches!(x, Turn::Depart | Turn::Arrive)).count(), 2, "no Depart or Arrive mid-route: {:?}", r.maneuvers);
    assert!(r.maneuvers.windows(2).all(|w| w[0].at <= w[1].at) && r.maneuvers.iter().all(|m| m.at < r.points.len()));
    let sum: f64 = r.maneuvers.iter().map(|m| m.distance_m).sum();
    assert!((sum - r.length_m).abs() < 1.0, "{sum} vs {}", r.length_m);
    assert!(r.points.windows(2).all(|w| w[0].distance_m(w[1]) < 400.0), "no gap in the line");
}

#[test]
fn two_packs_join_into_one_route_like_a_single_graph() {
    let (a, b) = (pack(8, 0, 12, 0.0), pack(8, 8, 20, 0.0));
    let whole = pack(8, 0, 20, 0.0);
    // Straight along a row, and with a turn.
    for (from, to, turn) in [(p(3, 1), p(3, 19), false), (p(1, 1), p(6, 19), true)] {
        let t0 = Instant::now();
        let r = route_chain(&[&a, &b], from, to).expect("route");
        let ms = t0.elapsed().as_secs_f64() * 1e3;
        let one = whole.route(from, to, &[]).unwrap();
        println!("two packs: {ms:.1} ms, {:.0} m (one graph {:.0} m, {:.0} s vs {:.0} s)", r.length_m, one.length_m, r.time_s, one.time_s);
        assert_continuous(&r);
        assert!(r.time_s <= one.time_s * 1.05 + 1.0 && r.time_s >= one.time_s - 1.0, "{} vs {}", r.time_s, one.time_s);
        assert!(from.distance_m(r.points[0]) < 30.0 && to.distance_m(*r.points.last().unwrap()) < 30.0);
        assert_eq!(turns(&r).iter().any(|t| !matches!(t, Turn::Depart | Turn::Arrive)), turn, "{:?}", r.maneuvers);
    }
    // Along one street the name is the same from start to end: nothing is announced at the join.
    let r = route_chain(&[&a, &b], p(3, 1), p(3, 19)).unwrap();
    assert!(r.maneuvers.iter().all(|m| m.street.as_deref() == Some("Row 3 Road")), "{:?}", r.maneuvers);
    assert_eq!(r.maneuvers.len(), 2);
}

#[test]
fn three_packs_in_a_chain() {
    let (a, b, c) = (pack(8, 0, 12, 0.0), pack(8, 9, 24, 0.0), pack(8, 21, 32, 0.0));
    let whole = pack(8, 0, 32, 0.0);
    let (from, to) = (p(1, 1), p(6, 31));
    let t0 = Instant::now();
    let r = route_chain(&[&a, &b, &c], from, to).expect("route");
    println!("three packs: {:.1} ms, {:.0} m", t0.elapsed().as_secs_f64() * 1e3, r.length_m);
    assert_continuous(&r);
    let one = whole.route(from, to, &[]).unwrap();
    assert!(r.time_s <= one.time_s * 1.05 + 1.0, "{} vs {}", r.time_s, one.time_s);
    // The ends of the chain do not touch: the first and last pack alone can't join.
    assert_eq!(route_chain(&[&a, &c], from, to).unwrap_err(), RouteError::PacksDoNotConnect);
}

#[test]
fn packs_that_overlap_without_a_shared_road_do_not_connect() {
    // The second grid is shifted half a block north and east: its roads cross the first's but share no point.
    let (a, b) = (pack(8, 0, 12, 0.0), pack(8, 8, 20, D / 2.0));
    assert_eq!(route_chain(&[&a, &b], p(3, 1), LatLon::new(LAT0 + 3.5 * D, LON0 + 19.5 * D)).unwrap_err(), RouteError::PacksDoNotConnect);
    // Boxes that do not meet at all.
    let (a, far) = (pack(8, 0, 8, 0.0), pack(8, 14, 20, 0.0));
    assert_eq!(route_chain(&[&a, &far], p(3, 1), p(3, 19)).unwrap_err(), RouteError::PacksDoNotConnect);
    // No road near the end: the usual error.
    let c = pack(8, 8, 16, 0.0);
    assert_eq!(route_chain(&[&a, &c], LatLon::new(0.0, 0.0), p(3, 15)).unwrap_err(), RouteError::NoRoadNear);
}

#[test]
fn a_turn_near_the_join_keeps_street_names_in_order() {
    let (a, b) = (pack(8, 0, 12, 0.0), pack(8, 8, 20, 0.0));
    let r = route_chain(&[&a, &b], p(2, 1), p(6, 19)).unwrap();
    assert_continuous(&r);
    let named: Vec<_> = r.maneuvers.iter().filter(|m| m.turn != Turn::Arrive).filter_map(|m| m.street.clone()).collect();
    assert!(named.windows(2).all(|w| w[0] != w[1]), "no repeated name: {named:?}");
}
