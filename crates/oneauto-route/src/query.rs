// SPDX-License-Identifier: GPL-3.0-or-later
//! The router: bidirectional contraction-hierarchy query over directed edges, path unpacking, legs between snapped
//! points, geometry, time and the manoeuvre list.

use crate::format::*;
use crate::reader::{Bad, Graph, R, Snap};
use oneauto_navtypes::{LatLon, LimitSpan, Maneuver, Route, RouteError, Turn};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};

const MAX_SETTLED: usize = 5_000_000;
const MAX_UNPACK: u32 = 4_000_000;

/// A stretch of one directed edge, as fractions of its length in the travel direction.
#[derive(Clone, Copy, Debug)]
struct Trav {
    edge: u32,
    a: f64,
    b: f64,
}

impl Graph {
    fn arcs(&self, up: bool, node: u32) -> R<Vec<(u32, u32, u32)>> {
        if node >= self.edge_count() {
            return Err(Bad);
        }
        let (off, data, n) = if up { (S_UP_OFF, S_UP, self.n_up) } else { (S_DOWN_OFF, S_DOWN, self.n_down) };
        let (a, b) = (self.u32_at(off, node as u64)? as u64, self.u32_at(off, node as u64 + 1)? as u64);
        if a > b || b > n || b - a > 1 << 20 {
            return Err(Bad);
        }
        let mut v = Vec::with_capacity((b - a) as usize);
        for k in a..b {
            // three words per arc: other node, weight, middle node
            let i = k * 3;
            v.push((self.u32_at(data, i)?, self.u32_at(data, i + 1)?, self.u32_at(data, i + 2)?));
        }
        if v.iter().any(|&(o, _, m)| o >= self.edge_count() || (m != NONE && m >= self.edge_count())) {
            return Err(Bad);
        }
        Ok(v)
    }

    fn find_arc(&self, a: u32, b: u32) -> R<(u32, u32)> {
        let (ra, rb) = (self.u32_at(S_RANK, a as u64)?, self.u32_at(S_RANK, b as u64)?);
        let list = if ra < rb { self.arcs(true, a)? } else { self.arcs(false, b)? };
        let other = if ra < rb { b } else { a };
        list.iter().find(|x| x.0 == other).map(|x| (x.1, x.2)).ok_or(Bad)
    }

    /// Appends the base edges of the hierarchy arc a to b (excluding `a`, including `b`) to `out`.
    fn unpack(&self, a: u32, b: u32, out: &mut Vec<u32>, budget: &mut u32) -> R<()> {
        let mut stack = vec![(a, b)];
        while let Some((a, b)) = stack.pop() {
            *budget = budget.checked_sub(1).ok_or(Bad)?;
            let (_, mid) = self.find_arc(a, b)?;
            if mid == NONE {
                out.push(b);
            } else {
                stack.push((mid, b));
                stack.push((a, mid));
            }
        }
        Ok(())
    }

    /// Shortest cost from any of `sources` (node, initial cost) to any of `targets` (node, final cost) in the
    /// hierarchy: the cost and the node path (base edges) from the chosen source to the chosen target.
    fn ch_query(&self, sources: &[(u32, u32)], targets: &[(u32, u32)]) -> R<Option<(u64, Vec<u32>)>> {
        let mut fwd: HashMap<u32, (u64, u32)> = HashMap::new();
        let mut heap = BinaryHeap::new();
        for &(n, c) in sources {
            if fwd.get(&n).is_none_or(|x| (c as u64) < x.0) {
                fwd.insert(n, (c as u64, NONE));
                heap.push(Reverse((c as u64, n)));
            }
        }
        while let Some(Reverse((d, n))) = heap.pop() {
            if fwd.get(&n).is_some_and(|x| x.0 < d) {
                continue;
            }
            if fwd.len() > MAX_SETTLED {
                return Err(Bad);
            }
            for (to, w, _) in self.arcs(true, n)? {
                let nd = d + w as u64;
                if fwd.get(&to).is_none_or(|x| nd < x.0) {
                    fwd.insert(to, (nd, n));
                    heap.push(Reverse((nd, to)));
                }
            }
        }
        let mut bwd: HashMap<u32, (u64, u32)> = HashMap::new();
        for &(n, c) in targets {
            if bwd.get(&n).is_none_or(|x| (c as u64) < x.0) {
                bwd.insert(n, (c as u64, NONE));
                heap.push(Reverse((c as u64, n)));
            }
        }
        let mut best: Option<(u64, u32)> = None;
        while let Some(Reverse((d, n))) = heap.pop() {
            if bwd.get(&n).is_some_and(|x| x.0 < d) {
                continue;
            }
            if best.is_some_and(|b| d >= b.0) {
                break;
            }
            if bwd.len() > MAX_SETTLED {
                return Err(Bad);
            }
            if let Some(f) = fwd.get(&n)
                && best.is_none_or(|b| f.0 + d < b.0) {
                    best = Some((f.0 + d, n));
                }
            for (from, w, _) in self.arcs(false, n)? {
                let nd = d + w as u64;
                if bwd.get(&from).is_none_or(|x| nd < x.0) {
                    bwd.insert(from, (nd, n));
                    heap.push(Reverse((nd, from)));
                }
            }
        }
        let Some((cost, m)) = best else { return Ok(None) };
        let mut nodes = vec![m];
        let mut cur = m;
        while let Some(&(_, p)) = fwd.get(&cur) {
            if p == NONE || nodes.len() > MAX_SETTLED {
                break;
            }
            nodes.push(p);
            cur = p;
        }
        nodes.reverse();
        cur = m;
        while let Some(&(_, p)) = bwd.get(&cur) {
            if p == NONE || nodes.len() > MAX_SETTLED {
                break;
            }
            nodes.push(p);
            cur = p;
        }
        let mut path = vec![nodes[0]];
        let mut budget = MAX_UNPACK;
        for w in nodes.windows(2) {
            self.unpack(w[0], w[1], &mut path, &mut budget)?;
        }
        Ok(Some((cost, path)))
    }

    /// Cheapest way on from edge `e` to edge `f`: the cost counted from the end of `e` to the end of `f` (the turn
    /// penalties and every edge entered, `f` whole), and the edges entered in order, ending with `f`.
    fn edge_path(&self, e: u32, f: u32) -> R<Option<(u64, Vec<u32>)>> {
        let (Some((_, _, he)), Some((_, tf, _))) = (self.edge(e)?, self.edge(f)?) else { return Ok(None) };
        let mut best = self.trans(e, f)?.map(|c| (c as u64, vec![f]));
        let mut src = Vec::new();
        for g in self.adj(he)? {
            if let Some(c) = self.trans(e, g)? {
                src.push((g, c));
            }
        }
        let mut dst = Vec::new();
        for o in self.adj(tf)? {
            let p = o ^ 1;
            if let Some(c) = self.trans(p, f)? {
                dst.push((p, c));
            }
        }
        if !src.is_empty() && !dst.is_empty()
            && let Some((c, mut path)) = self.ch_query(&src, &dst)?
                && best.as_ref().is_none_or(|b| c < b.0) {
                    path.push(f);
                    best = Some((c, path));
                }
        Ok(best)
    }

    /// The hierarchy's answer for two directed edges (cost as `edge_path`), for tests and tools.
    #[doc(hidden)]
    pub fn edge_distance_cs(&self, e: u32, f: u32) -> Option<(u64, Vec<u32>)> {
        self.edge_path(e, f).ok().flatten()
    }

    fn leg(&self, from: &Snap, to: &Snap, only_start: Option<u32>) -> R<Option<(f64, Vec<Trav>)>> {
        let mut best: Option<(f64, Vec<Trav>)> = None;
        for de in 0..2u32 {
            if !(if de == 0 { from.fwd } else { from.bwd }) {
                continue;
            }
            let e = from.seg * 2 + de;
            if only_start.is_some_and(|x| x != e) {
                continue;
            }
            let Some((se, _, _)) = self.edge(e)? else { continue };
            let s = if de == 0 { from.frac } else { 1.0 - from.frac };
            let te = se.time_cs() as f64;
            for df in 0..2u32 {
                if !(if df == 0 { to.fwd } else { to.bwd }) {
                    continue;
                }
                let f = to.seg * 2 + df;
                let Some((sf, _, _)) = self.edge(f)? else { continue };
                let t = if df == 0 { to.frac } else { 1.0 - to.frac };
                let tfull = sf.time_cs() as f64;
                let cand = if e == f && t >= s {
                    Some(((t - s) * te, vec![Trav { edge: e, a: s, b: t }]))
                } else {
                    self.edge_path(e, f)?.map(|(c, path)| {
                        let cost = (1.0 - s) * te + c as f64 - (1.0 - t) * tfull;
                        let mut v = vec![Trav { edge: e, a: s, b: 1.0 }];
                        v.extend(path.iter().map(|&x| Trav { edge: x, a: 0.0, b: 1.0 }));
                        if let Some(l) = v.last_mut() {
                            l.b = t;
                        }
                        (cost, v)
                    })
                };
                if let Some(c) = cand
                    && best.as_ref().is_none_or(|b| c.0 < b.0) {
                        best = Some(c);
                    }
            }
        }
        Ok(best)
    }

    /// The route between snapped positions through snapped via points.
    pub fn route_snapped(&self, from: &Snap, to: &Snap, via: &[Snap]) -> Result<Route, RouteError> {
        let damaged = |_: Bad| RouteError::NoGraph("route.oar is damaged".into());
        let mut stops: Vec<&Snap> = vec![from];
        stops.extend(via.iter());
        stops.push(to);
        let mut travs: Vec<Trav> = Vec::new();
        let mut cost = 0.0;
        let mut only: Option<u32> = None;
        for w in stops.windows(2) {
            let mut r = self.leg(w[0], w[1], only).map_err(damaged)?;
            if r.is_none() && only.is_some() {
                r = self.leg(w[0], w[1], None).map_err(damaged)?;
            }
            let (c, mut t) = r.ok_or(RouteError::NoRoute)?;
            cost += c;
            only = t.last().map(|x| x.edge);
            if let (Some(l), Some(f)) = (travs.last_mut(), t.first())
                && l.edge == f.edge && (l.b - f.a).abs() < 1e-9 {
                    l.b = f.b;
                    t.remove(0);
                }
            travs.extend(t);
        }
        self.assemble(&travs, cost, from, to).map_err(damaged)
    }

    /// `snap` both ends and the via points, then `route_snapped`.
    pub fn route(&self, from: LatLon, to: LatLon, via: &[LatLon]) -> Result<Route, RouteError> {
        let snap = |p: LatLon| self.snap(p, None).ok_or(RouteError::NoRoadNear);
        let f = snap(from)?;
        let t = snap(to)?;
        let v = via.iter().map(|&p| snap(p)).collect::<Result<Vec<_>, _>>()?;
        self.route_snapped(&f, &t, &v)
    }

    fn assemble(&self, travs: &[Trav], cost_cs: f64, from: &Snap, to: &Snap) -> R<Route> {
        let mut points: Vec<LatLon> = Vec::new();
        let mut start_idx: Vec<usize> = Vec::new();
        let mut used: Vec<Trav> = Vec::new();
        for t in travs {
            let poly: Vec<LatLon> =
                self.edge_polyline(t.edge)?.iter().map(|&(a, o)| LatLon::new(a as f64 * 1e-7, o as f64 * 1e-7)).collect();
            let pts = cut(&poly, t.a, t.b);
            if pts.len() < 2 && !points.is_empty() {
                continue;
            }
            let dup = points.last().is_some_and(|l| l.distance_m(pts[0]) < 0.05);
            start_idx.push(if dup { points.len() - 1 } else { points.len() });
            points.extend(pts.iter().skip(dup as usize));
            used.push(*t);
        }
        if points.len() < 2 {
            points = vec![from.point, to.point];
        }
        let mut cum = vec![0.0];
        for w in points.windows(2) {
            cum.push(cum[cum.len() - 1] + w[0].distance_m(w[1]));
        }
        let length_m = *cum.last().unwrap_or(&0.0);
        let mut mans = Vec::new();
        if let Some(first) = used.first() {
            let (s, _, _) = self.edge(first.edge)?.ok_or(Bad)?;
            mans.push(Maneuver { turn: Turn::Depart, at: 0, distance_m: 0.0, street: self.name(s.name)? });
        }
        let mut limits: Vec<LimitSpan> = Vec::new();
        for (t, &at) in used.iter().zip(&start_idx) {
            let kmh = self.edge(t.edge)?.and_then(|(s, _, _)| (s.limit > 0).then_some(s.limit as u16));
            if limits.last().map_or(kmh.is_some(), |l| l.kmh != kmh) {
                limits.push(LimitSpan { at, kmh });
            }
        }
        let mut rb: Option<(usize, u32)> = None;
        for i in 1..used.len() {
            let (e, f) = (used[i - 1], used[i]);
            let (se, _, he) = self.edge(e.edge)?.ok_or(Bad)?;
            let (sf, tf, _) = self.edge(f.edge)?.ok_or(Bad)?;
            let at = start_idx[i];
            let junction = he == tf && e.b > 1.0 - 1e-9 && f.a < 1e-9;
            let (rb_e, rb_f) = (se.flags & F_ROUNDABOUT != 0, sf.flags & F_ROUNDABOUT != 0);
            let exits_here = |node: u32| -> R<u32> {
                let mut n = 0;
                for o in self.adj(node)? {
                    if let Some((so, _, _)) = self.edge(o)?
                        && so.flags & F_ROUNDABOUT == 0 {
                            n += 1;
                        }
                }
                Ok(n)
            };
            if junction && rb_e && rb_f {
                if let Some(r) = rb.as_mut() {
                    r.1 += exits_here(he)?;
                }
                continue;
            }
            if junction && !rb_e && rb_f {
                rb = Some((at, 0));
                continue;
            }
            if junction && rb_e && !rb_f {
                let (entry, passed) = rb.take().unwrap_or((0, 0));
                mans.push(Maneuver { turn: Turn::Roundabout((passed + 1).min(255) as u8), at: entry, distance_m: 0.0, street: self.name(sf.name)? });
                continue;
            }
            let delta = turn_at(&points, at);
            let alt = if junction {
                let mut n = 0;
                for o in self.adj(he)? {
                    if o != f.edge && o != e.edge ^ 1 && self.edge(o)?.is_some() {
                        n += 1;
                    }
                }
                n
            } else {
                0
            };
            let name_changed = se.name != sf.name && sf.name != 0;
            let reverse = f.edge == e.edge ^ 1;
            let turn = if reverse || delta.abs() > 170.0 {
                Turn::UTurn
            } else if se.flags & F_LINK != 0 && sf.flags & F_LINK == 0 && delta.abs() < 45.0 {
                Turn::Merge
            } else {
                classify(delta)
            };
            let emit = matches!(turn, Turn::UTurn | Turn::Merge) || (alt > 0 && turn != Turn::Straight) || name_changed;
            if emit {
                mans.push(Maneuver { turn, at, distance_m: 0.0, street: self.name(sf.name)? });
            }
        }
        let last_street = match used.last() {
            Some(l) => self.edge(l.edge)?.map(|(s, _, _)| s.name).map(|n| self.name(n)).transpose()?.flatten(),
            None => None,
        };
        mans.push(Maneuver { turn: Turn::Arrive, at: points.len() - 1, distance_m: 0.0, street: last_street });
        mans.sort_by_key(|m| m.at);
        for i in 0..mans.len() {
            let next = mans.get(i + 1).map(|m| cum[m.at]).unwrap_or(cum[mans[i].at]);
            mans[i].distance_m = (next - cum[mans[i].at]).max(0.0);
        }
        Ok(Route { points, length_m, time_s: cost_cs / 100.0, maneuvers: mans, limits })
    }
}

fn classify(d: f64) -> Turn {
    let m = d.abs();
    let right = d > 0.0;
    if m < 15.0 {
        Turn::Straight
    } else if m < 45.0 {
        if right { Turn::SlightRight } else { Turn::SlightLeft }
    } else if m < 120.0 {
        if right { Turn::Right } else { Turn::Left }
    } else if m < 170.0 {
        if right { Turn::SharpRight } else { Turn::SharpLeft }
    } else {
        Turn::UTurn
    }
}

/// Signed turn (degrees, right positive) at `points[i]` from the road about 15 m before to the road about 15 m after.
fn turn_at(points: &[LatLon], i: usize) -> f64 {
    if i == 0 || i + 1 >= points.len() {
        return 0.0;
    }
    let mut k = i - 1;
    while k > 0 && points[k].distance_m(points[i]) < 15.0 {
        k -= 1;
    }
    let mut j = i + 1;
    while j + 1 < points.len() && points[j].distance_m(points[i]) < 15.0 {
        j += 1;
    }
    let mut d = points[i].bearing_to(points[j]) - points[k].bearing_to(points[i]);
    while d > 180.0 {
        d -= 360.0;
    }
    while d <= -180.0 {
        d += 360.0;
    }
    d
}

/// The part of a polyline from fraction `a` to fraction `b` of its length, both ends interpolated.
fn cut(poly: &[LatLon], a: f64, b: f64) -> Vec<LatLon> {
    let mut cum = vec![0.0];
    for w in poly.windows(2) {
        cum.push(cum[cum.len() - 1] + w[0].distance_m(w[1]));
    }
    let total = cum[cum.len() - 1];
    let at = |d: f64| -> LatLon {
        let i = cum.partition_point(|&c| c <= d).clamp(1, poly.len() - 1);
        let span = cum[i] - cum[i - 1];
        let t = if span > 0.0 { ((d - cum[i - 1]) / span).clamp(0.0, 1.0) } else { 0.0 };
        LatLon::new(poly[i - 1].lat + (poly[i].lat - poly[i - 1].lat) * t, poly[i - 1].lon + (poly[i].lon - poly[i - 1].lon) * t)
    };
    let (da, db) = (a.clamp(0.0, 1.0) * total, b.clamp(0.0, 1.0) * total);
    let mut v = vec![at(da)];
    for (i, &c) in cum.iter().enumerate() {
        if c > da && c < db {
            v.push(poly[i]);
        }
    }
    v.push(at(db));
    v
}
