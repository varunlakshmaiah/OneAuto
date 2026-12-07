// SPDX-License-Identifier: GPL-3.0-or-later
//! Routes across map packs that overlap (docs/design/offline-maps.md, "Routes across packs"). Each pack keeps its own
//! graph, opened as it is today; nothing is merged on disk or in memory. A route is cut at a **crossing**: a point in
//! the overlap that lies on a road in both graphs. Candidate crossings are found by snapping a sample of the overlap
//! (a grid plus points along the straight line) into both graphs; the few that cost least detour are routed for real
//! and the cheapest total wins (one dynamic-programming step per pack boundary, so three packs cost N*N routes in the
//! middle pack). The legs are then joined into one `Route` with no Depart or Arrive in the middle.

use crate::{Graph, Snap};
use oneauto_navtypes::{LatLon, Maneuver, Route, RouteError, Turn};

/// Crossings tried at each boundary (each is a real route, so the cost grows with it).
const CANDIDATES: usize = 8;
/// Candidates closer than this are one (the best of the two is not worth a second route).
const SPACING_M: f64 = 250.0;
/// A crossing must lie on a road in the next graph within this distance of the road in the first.
const SAME_ROAD_M: f64 = 4.0;
/// Two roads that lie together run within this many degrees of each other (either way).
const SAME_WAY_DEG: f64 = 25.0;
const GRID: usize = 10;
const LINE: usize = 12;

/// `s` (a snap in `g`) lies on a road of `h` too: on it within a few metres and running the same way (two roads that
/// merely cross, a bridge over a street, are not one road).
fn same_road(g: &Graph, h: &Graph, s: &Snap) -> bool {
    let Some(t) = h.snap(s.point, None).filter(|t| t.dist_m <= SAME_ROAD_M) else { return false };
    match (g.road_bearing(s), h.road_bearing(&t)) {
        (Some(a), Some(b)) => {
            let d = (a - b).rem_euclid(180.0);
            d.min(180.0 - d) <= SAME_WAY_DEG
        }
        _ => false,
    }
}

/// Candidate crossings between `g` and `h`, most direct first.
fn crossings(g: &Graph, h: &Graph, from: LatLon, to: LatLon) -> Vec<LatLon> {
    let Some(ov) = g.bbox().overlap(&h.bbox()) else { return Vec::new() };
    let at = |fx: f64, fy: f64| LatLon::new(ov.south + (ov.north - ov.south) * fy, ov.west + (ov.east - ov.west) * fx);
    let mut samples = Vec::new();
    for i in 0..GRID {
        for j in 0..GRID {
            samples.push(at((j as f64 + 0.5) / GRID as f64, (i as f64 + 0.5) / GRID as f64));
        }
    }
    for k in 0..=LINE {
        let t = k as f64 / LINE as f64;
        let p = LatLon::new(from.lat + (to.lat - from.lat) * t, from.lon + (to.lon - from.lon) * t);
        if ov.contains(p) {
            samples.push(p);
        }
    }
    let mut segs = Vec::new();
    let mut found: Vec<(f64, LatLon)> = Vec::new();
    for p in samples {
        let Some(s) = g.snap(p, None) else { continue };
        if segs.contains(&s.seg) || !ov.contains(s.point) || !same_road(g, h, &s) {
            continue;
        }
        segs.push(s.seg);
        found.push((from.distance_m(s.point) + s.point.distance_m(to), s.point));
    }
    found.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut out: Vec<LatLon> = Vec::new();
    for (_, p) in found {
        if out.len() < CANDIDATES && out.iter().all(|q| q.distance_m(p) >= SPACING_M) {
            out.push(p);
        }
    }
    out
}

/// The way a route ends: the bearing over its last 10 m or more, to offer the next graph's road in that direction.
fn last_bearing(r: &Route) -> Option<f64> {
    let end = *r.points.last()?;
    let back = r.points.iter().rev().find(|p| p.distance_m(end) >= 10.0)?;
    Some(back.bearing_to(end))
}

/// The cheapest route from `from` to `to` through `chain` (the graphs of packs that overlap in turn, the first
/// holding `from`, the last `to`). One graph: its own route. `PacksDoNotConnect` when no crossing yields a route.
pub fn route_chain(chain: &[&Graph], from: LatLon, to: LatLon) -> Result<Route, RouteError> {
    let [first, .., last] = chain else {
        return match chain {
            [g] => g.route(from, to, &[]),
            _ => Err(RouteError::PacksDoNotConnect),
        };
    };
    if first.snap(from, None).is_none() || last.snap(to, None).is_none() {
        return Err(RouteError::NoRoadNear);
    }
    // The best route so far to each crossing (the start is "crossing" zero, with no route yet).
    let mut part: Vec<(LatLon, Option<Route>)> = vec![(from, None)];
    for (i, g) in chain.iter().enumerate() {
        let goals = match chain.get(i + 1) {
            Some(h) => crossings(g, h, from, to),
            None => vec![to],
        };
        let mut next = Vec::new();
        for goal in goals {
            let Some(t) = g.snap(goal, None) else { continue };
            let mut best: Option<Route> = None;
            for (x, r) in &part {
                let Some(s) = g.snap(*x, r.as_ref().and_then(last_bearing)) else { continue };
                match g.route_snapped(&s, &t, &[]) {
                    Ok(leg) => {
                        let j = match r {
                            Some(r) => join_routes(r.clone(), leg),
                            None => leg,
                        };
                        if best.as_ref().is_none_or(|b| j.time_s < b.time_s) {
                            best = Some(j);
                        }
                    }
                    Err(e @ RouteError::NoGraph(_)) => return Err(e),
                    Err(_) => {}
                }
            }
            if let Some(b) = best {
                next.push((goal, Some(b)));
            }
        }
        part = next;
        if part.is_empty() {
            return Err(RouteError::PacksDoNotConnect);
        }
    }
    part.into_iter().filter_map(|(_, r)| r).min_by(|a, b| a.time_s.total_cmp(&b.time_s)).ok_or(RouteError::PacksDoNotConnect)
}

/// `a` then `b` as one route: `a`'s Arrive and `b`'s Depart are dropped (the car does not stop), a change of street
/// name at the join is a manoeuvre, distances are worked out again over the whole.
pub fn join_routes(mut a: Route, b: Route) -> Route {
    let dup = matches!((a.points.last(), b.points.first()), (Some(x), Some(y)) if x.distance_m(*y) < 1.0);
    let offset = a.points.len() - dup as usize;
    let street_a = a.maneuvers.iter().rev().find(|m| m.turn != Turn::Arrive).and_then(|m| m.street.clone());
    if a.maneuvers.last().is_some_and(|m| m.turn == Turn::Arrive) {
        a.maneuvers.pop();
    }
    let mut mans = b.maneuvers.into_iter();
    if let Some(first) = mans.next() {
        if first.turn == Turn::Depart {
            if first.street.is_some() && street_a.is_some() && first.street != street_a {
                a.maneuvers.push(Maneuver { turn: Turn::Straight, at: offset, distance_m: 0.0, street: first.street });
            }
        } else {
            a.maneuvers.push(Maneuver { at: first.at + offset, ..first });
        }
    }
    a.maneuvers.extend(mans.map(|m| Maneuver { at: m.at + offset, ..m }));
    a.points.extend(b.points.into_iter().skip(dup as usize));
    let mut cum = vec![0.0];
    for w in a.points.windows(2) {
        cum.push(cum[cum.len() - 1] + w[0].distance_m(w[1]));
    }
    for i in 0..a.maneuvers.len() {
        let end = a.maneuvers.get(i + 1).map_or(cum[a.maneuvers[i].at], |m| cum[m.at]);
        a.maneuvers[i].distance_m = (end - cum[a.maneuvers[i].at]).max(0.0);
    }
    a.length_m = cum[cum.len() - 1];
    a.time_s += b.time_s;
    a
}
