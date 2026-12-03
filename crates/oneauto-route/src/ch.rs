// SPDX-License-Identifier: GPL-3.0-or-later
//! Contraction hierarchy builder (host only). Nodes are the directed edges of the road graph (so turn costs and
//! restrictions are part of the arcs). Order by edge difference + contracted neighbours + level with lazy
//! re-evaluation; witness searches bounded by settled nodes (a missed witness only adds a shortcut, never a wrong
//! answer).

use crate::format::INF;
use std::cmp::Reverse;
use std::collections::BinaryHeap;

#[derive(Clone, Copy)]
struct A {
    to: u32,
    w: u32,
    mid: u32,
}

pub struct Hierarchy {
    pub rank: Vec<u32>,
    pub up_off: Vec<u32>,
    pub up: Vec<[u32; 3]>,
    pub down_off: Vec<u32>,
    pub down: Vec<[u32; 3]>,
}

const SIM_SETTLE: usize = 40;
const REAL_SETTLE: usize = 250;

struct Ctx {
    out: Vec<Vec<A>>,
    inn: Vec<Vec<A>>,
    dist: Vec<u32>,
    stamp: Vec<u32>,
    cur: u32,
    heap: BinaryHeap<Reverse<(u32, u32)>>,
}

impl Ctx {
    /// Dijkstra from `u` avoiding `skip`, stopping beyond `limit` or after `max` settled nodes.
    fn witness(&mut self, u: u32, skip: u32, limit: u32, max: usize) {
        self.cur += 1;
        self.heap.clear();
        self.stamp[u as usize] = self.cur;
        self.dist[u as usize] = 0;
        self.heap.push(Reverse((0, u)));
        let mut settled = 0;
        while let Some(Reverse((d, x))) = self.heap.pop() {
            if d > self.dist[x as usize] {
                continue;
            }
            settled += 1;
            if d > limit || settled > max {
                break;
            }
            for i in 0..self.out[x as usize].len() {
                let a = self.out[x as usize][i];
                if a.to == skip {
                    continue;
                }
                let nd = d.saturating_add(a.w);
                let t = a.to as usize;
                if self.stamp[t] != self.cur || nd < self.dist[t] {
                    self.stamp[t] = self.cur;
                    self.dist[t] = nd;
                    self.heap.push(Reverse((nd, a.to)));
                }
            }
        }
    }

    /// The shortcuts contracting `v` needs, as (from, to, weight).
    fn shortcuts(&mut self, v: u32, max: usize, found: &mut Vec<(u32, u32, u32)>) {
        found.clear();
        let ins = std::mem::take(&mut self.inn[v as usize]);
        let outs = std::mem::take(&mut self.out[v as usize]);
        for i in &ins {
            if i.to == v {
                continue;
            }
            let limit = outs.iter().filter(|o| o.to != i.to).map(|o| i.w as u64 + o.w as u64).max().unwrap_or(0).min(INF - 1) as u32;
            if outs.iter().all(|o| o.to == i.to) {
                continue;
            }
            self.witness(i.to, v, limit, max);
            for o in &outs {
                if o.to == i.to || o.to == v {
                    continue;
                }
                let cand = i.w as u64 + o.w as u64;
                if cand >= INF {
                    continue;
                }
                let d = if self.stamp[o.to as usize] == self.cur { self.dist[o.to as usize] as u64 } else { INF };
                if d > cand {
                    found.push((i.to, o.to, cand as u32));
                }
            }
        }
        self.inn[v as usize] = ins;
        self.out[v as usize] = outs;
    }
}

/// `arcs` are (from, to, weight) between `n` nodes.
pub fn contract(n: usize, arcs: &[(u32, u32, u32)], progress: &mut dyn FnMut(&str)) -> Hierarchy {
    let mut c = Ctx { out: vec![Vec::new(); n], inn: vec![Vec::new(); n], dist: vec![0; n], stamp: vec![0; n], cur: 0, heap: BinaryHeap::new() };
    let mut deg_out = vec![0u32; n];
    let mut deg_in = vec![0u32; n];
    for &(u, v, _) in arcs {
        deg_out[u as usize] += 1;
        deg_in[v as usize] += 1;
    }
    for i in 0..n {
        c.out[i].reserve_exact(deg_out[i] as usize);
        c.inn[i].reserve_exact(deg_in[i] as usize);
    }
    for &(u, v, w) in arcs {
        c.out[u as usize].push(A { to: v, w, mid: u32::MAX });
        c.inn[v as usize].push(A { to: u, w, mid: u32::MAX });
    }
    drop((deg_out, deg_in));
    let mut rank = vec![0u32; n];
    let mut next_rank = 0u32;
    let mut level = vec![0u32; n];
    let mut deleted = vec![0u32; n];
    let mut done = vec![false; n];
    let mut prio = vec![0i64; n];
    let mut found = Vec::new();
    let mut heap: BinaryHeap<Reverse<(i64, u32)>> = BinaryHeap::new();
    let mut active = 0usize;
    for v in 0..n {
        if c.out[v].is_empty() && c.inn[v].is_empty() {
            done[v] = true;
            rank[v] = next_rank;
            next_rank += 1;
        } else {
            active += 1;
        }
    }
    let priority = |c: &mut Ctx, v: u32, level: &[u32], deleted: &[u32], found: &mut Vec<(u32, u32, u32)>| -> i64 {
        c.shortcuts(v, SIM_SETTLE, found);
        let ed = found.len() as i64 - (c.inn[v as usize].len() + c.out[v as usize].len()) as i64;
        4 * ed + 2 * deleted[v as usize] as i64 + level[v as usize] as i64
    };
    for v in 0..n as u32 {
        if !done[v as usize] {
            prio[v as usize] = priority(&mut c, v, &level, &deleted, &mut found);
            heap.push(Reverse((prio[v as usize], v)));
        }
    }
    progress(&format!("hierarchy: {active} nodes with arcs, initial order made"));
    // per node: (start, len) of its up and down arcs in the flat vectors, in contraction order
    let mut up_flat: Vec<[u32; 3]> = Vec::new();
    let mut down_flat: Vec<[u32; 3]> = Vec::new();
    let mut up_at = vec![(0u32, 0u32); n];
    let mut down_at = vec![(0u32, 0u32); n];
    let mut contracted = 0usize;
    let mut next_report = active / 20;
    while let Some(Reverse((p, v))) = heap.pop() {
        let vi = v as usize;
        if done[vi] || p != prio[vi] {
            continue;
        }
        let np = priority(&mut c, v, &level, &deleted, &mut found);
        if heap.peek().is_some_and(|Reverse((top, _))| np > *top) {
            prio[vi] = np;
            heap.push(Reverse((np, v)));
            continue;
        }
        c.shortcuts(v, REAL_SETTLE, &mut found);
        let (ins, outs) = (std::mem::take(&mut c.inn[vi]), std::mem::take(&mut c.out[vi]));
        up_at[vi] = (up_flat.len() as u32, outs.len() as u32);
        up_flat.extend(outs.iter().map(|a| [a.to, a.w, a.mid]));
        down_at[vi] = (down_flat.len() as u32, ins.len() as u32);
        down_flat.extend(ins.iter().map(|a| [a.to, a.w, a.mid]));
        for a in &ins {
            c.out[a.to as usize].retain(|x| x.to != v);
        }
        for a in &outs {
            c.inn[a.to as usize].retain(|x| x.to != v);
        }
        for &(u, w, wt) in &found {
            match c.out[u as usize].iter_mut().find(|x| x.to == w) {
                Some(x) if wt < x.w => {
                    x.w = wt;
                    x.mid = v;
                    if let Some(y) = c.inn[w as usize].iter_mut().find(|y| y.to == u) {
                        y.w = wt;
                        y.mid = v;
                    }
                }
                Some(_) => {}
                None => {
                    c.out[u as usize].push(A { to: w, w: wt, mid: v });
                    c.inn[w as usize].push(A { to: u, w: wt, mid: v });
                }
            }
        }
        done[vi] = true;
        rank[vi] = next_rank;
        next_rank += 1;
        contracted += 1;
        let mut neigh: Vec<u32> = ins.iter().chain(outs.iter()).map(|a| a.to).filter(|&x| x != v).collect();
        neigh.sort_unstable();
        neigh.dedup();
        for &x in &neigh {
            let xi = x as usize;
            deleted[xi] += 1;
            level[xi] = level[xi].max(level[vi] + 1);
        }
        for &x in &neigh {
            let xi = x as usize;
            if c.out[xi].is_empty() && c.inn[xi].is_empty() {
                // lost its last arc: nothing left to route through it
                done[xi] = true;
                rank[xi] = next_rank;
                next_rank += 1;
                contracted += 1;
                continue;
            }
            prio[xi] = priority(&mut c, x, &level, &deleted, &mut found);
            heap.push(Reverse((prio[xi], x)));
        }
        if contracted >= next_report && active > 0 {
            progress(&format!("hierarchy: {} of {active} contracted ({}%)", contracted, contracted * 100 / active));
            next_report += (active / 20).max(1);
        }
    }
    let csr = |at: &[(u32, u32)], flat: &[[u32; 3]]| -> (Vec<u32>, Vec<[u32; 3]>) {
        let mut off = Vec::with_capacity(n + 1);
        let mut data = Vec::with_capacity(flat.len());
        for &(s, l) in at {
            off.push(data.len() as u32);
            data.extend_from_slice(&flat[s as usize..(s + l) as usize]);
        }
        off.push(data.len() as u32);
        (off, data)
    };
    let (up_off, up) = csr(&up_at, &up_flat);
    let (down_off, down) = csr(&down_at, &down_flat);
    Hierarchy { rank, up_off, up, down_off, down }
}
