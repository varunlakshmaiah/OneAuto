// SPDX-License-Identifier: GPL-3.0-or-later
//! The builder (host only, feature `build`): OSM elements to `route.oar`. See the crate docs for the format and the
//! phases and memory notes.

use crate::ch;
use crate::format::*;
use crate::reader::Graph;
use oneauto_navtypes::{Bbox, LatLon};
use std::collections::HashMap;
use std::path::Path;

// ---- the abstract input ----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemberKind {
    Node,
    Way,
    Relation,
}

#[derive(Clone, Debug)]
pub struct Member {
    pub kind: MemberKind,
    pub id: i64,
    pub role: String,
}

pub type Tags = Vec<(String, String)>;

/// What the builder reads. Nodes need only a position and whether they are traffic signals; ways only matter with a
/// `highway` tag and relations only as `type=restriction`, so a reader may drop the rest early.
#[derive(Clone, Debug)]
pub enum Element {
    Node { id: i64, lat: f64, lon: f64, signal: bool },
    Way { id: i64, nodes: Vec<i64>, tags: Tags },
    Relation { id: i64, members: Vec<Member>, tags: Tags },
}

/// A repeatable stream of elements (the builder reads it twice: ways and relations, then the nodes they use).
pub trait Source {
    fn scan(&mut self, f: &mut dyn FnMut(Element)) -> Result<(), String>;
}

impl Source for Vec<Element> {
    fn scan(&mut self, f: &mut dyn FnMut(Element)) -> Result<(), String> {
        self.iter().cloned().for_each(f);
        Ok(())
    }
}

pub struct PbfSource(pub std::path::PathBuf);

impl Source for PbfSource {
    fn scan(&mut self, f: &mut dyn FnMut(Element)) -> Result<(), String> {
        use osmpbf::{Element as E, ElementReader, RelMemberType};
        let reader = ElementReader::from_path(&self.0).map_err(|e| format!("{}: {e}", self.0.display()))?;
        let tags_of = |it: osmpbf::TagIter| -> Tags { it.map(|(k, v)| (k.to_string(), v.to_string())).collect() };
        reader
            .for_each(|el| match el {
                E::Node(n) => f(Element::Node { id: n.id(), lat: n.lat(), lon: n.lon(), signal: n.tags().any(|(k, v)| k == "highway" && v == "traffic_signals") }),
                E::DenseNode(n) => f(Element::Node { id: n.id(), lat: n.lat(), lon: n.lon(), signal: n.tags().any(|(k, v)| k == "highway" && v == "traffic_signals") }),
                E::Way(w) => {
                    if w.tags().any(|(k, _)| k == "highway") {
                        f(Element::Way { id: w.id(), nodes: w.refs().collect(), tags: tags_of(w.tags()) });
                    }
                }
                E::Relation(r) => {
                    if r.tags().any(|(k, v)| k == "type" && v == "restriction") {
                        let members = r
                            .members()
                            .map(|m| Member {
                                kind: match m.member_type {
                                    RelMemberType::Node => MemberKind::Node,
                                    RelMemberType::Way => MemberKind::Way,
                                    RelMemberType::Relation => MemberKind::Relation,
                                },
                                id: m.member_id,
                                role: m.role().unwrap_or("").to_string(),
                            })
                            .collect();
                        f(Element::Relation { id: r.id(), members, tags: tags_of(r.tags()) });
                    }
                }
            })
            .map_err(|e| format!("{}: {e}", self.0.display()))
    }
}

// ---- the car profile ----

pub const CLASS_NAMES: [&str; 9] = ["motorway", "trunk", "primary", "secondary", "tertiary", "unclassified", "residential", "service", "living_street"];

fn tag<'a>(tags: &'a [(String, String)], k: &str) -> Option<&'a str> {
    tags.iter().find(|(a, _)| a == k).map(|(_, v)| v.as_str())
}

/// Default speed in km/h by class (India), links slower.
fn default_speed(class: u8, link: bool) -> u8 {
    let s = [80, 70, 60, 50, 40, 35, 30, 20, 15][class as usize];
    if link { (s as f64 * 0.6) as u8 } else { s }
}

/// `maxspeed` to km/h: "50", "50 km/h", "30 mph", "IN:urban", "walk", lists with ';' (the lowest).
pub fn parse_maxspeed(s: &str) -> Option<u8> {
    let mut best: Option<f64> = None;
    for part in s.split(';') {
        let p = part.trim().to_ascii_lowercase();
        let v = if p == "walk" {
            Some(7.0)
        } else if let Some((_, kind)) = p.split_once(':') {
            match kind {
                "urban" => Some(40.0),
                "motorway" => Some(80.0),
                _ => None,
            }
        } else {
            let end = p.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(p.len());
            let n: f64 = p[..end].parse().ok()?;
            let unit = p[end..].trim();
            let kmh = match unit {
                "" | "km/h" | "kmh" | "kph" => n,
                "mph" => n * 1.609_344,
                "knots" => n * 1.852,
                _ => return None,
            };
            Some(kmh)
        };
        if let Some(v) = v {
            best = Some(best.map_or(v, |b: f64| b.min(v)));
        }
    }
    best.filter(|v| (5.0..=140.0).contains(v)).map(|v| v.round() as u8)
}

/// The posted limit in km/h: like `parse_maxspeed` but country defaults ("IN:urban") and "none" give nothing.
pub fn parse_limit(s: &str) -> Option<u8> {
    let kept: Vec<&str> = s.split(';').filter(|p| !p.contains(':')).collect();
    parse_maxspeed(&kept.join(";"))
}

pub struct WayInfo {
    /// Posted `maxspeed` in km/h, 0 when none is posted.
    pub limit: u8,
    pub class: u8,
    pub speed: u8,
    pub flags: u8,
    /// Reverse the node list (oneway=-1) so the way is one-way forward.
    pub reverse: bool,
    pub name: String,
}

/// Which ways a car may use, how fast and in which directions; `None` for everything else.
pub fn way_info(tags: &[(String, String)]) -> Option<WayInfo> {
    let hw = tag(tags, "highway")?;
    let (base, link) = match hw.strip_suffix("_link") {
        Some(b) => (b, true),
        None => (hw, false),
    };
    let class = CLASS_NAMES.iter().position(|c| *c == base)? as u8;
    if link && class > 4 {
        return None; // only motorway..tertiary have links
    }
    if tag(tags, "area") == Some("yes") {
        return None;
    }
    for key in ["motorcar", "motor_vehicle", "vehicle", "access"] {
        match tag(tags, key) {
            Some("no" | "private" | "agricultural" | "forestry" | "military") => return None,
            Some(_) => break,
            None => {}
        }
    }
    if hw == "service" && matches!(tag(tags, "service"), Some("driveway" | "emergency_access")) {
        return None;
    }
    let rb = matches!(tag(tags, "junction"), Some("roundabout" | "circular"));
    let implicit = rb || class == 0;
    let (mut flags, mut reverse) = (F_FWD | F_BWD, false);
    match tag(tags, "oneway") {
        Some("yes" | "true" | "1") => flags = F_FWD,
        Some("-1" | "reverse") => {
            flags = F_FWD;
            reverse = true;
        }
        Some("no" | "false" | "0") => {}
        Some("reversible" | "alternating") => return None,
        _ if implicit => flags = F_FWD,
        _ => {}
    }
    if rb {
        flags |= F_ROUNDABOUT;
    }
    if matches!(tag(tags, "toll"), Some("yes")) {
        flags |= F_TOLL;
    }
    if link {
        flags |= F_LINK;
    }
    if matches!(tag(tags, "bridge"), Some(b) if b != "no") {
        flags |= F_BRIDGE;
    }
    let default = default_speed(class, link);
    let speed = match tag(tags, "maxspeed").and_then(parse_maxspeed) {
        Some(s) => s,
        None => {
            // built-up: lit roads or roads with a footway beside them run slower than the open-road default
            let urban = (2..=4).contains(&class)
                && (tag(tags, "lit") == Some("yes") || matches!(tag(tags, "sidewalk"), Some("both" | "left" | "right" | "yes")));
            if urban { ((default as f64 * 0.75) as u8).max(20) } else { default }
        }
    };
    let mut name = tag(tags, "name").or_else(|| tag(tags, "ref")).unwrap_or("").to_string();
    if name.len() > 200 {
        let mut n = 200;
        while !name.is_char_boundary(n) {
            n -= 1;
        }
        name.truncate(n);
    }
    let limit = tag(tags, "maxspeed").and_then(parse_limit).unwrap_or(0);
    Some(WayInfo { limit, class, speed, flags, reverse, name })
}

// ---- the build ----

#[derive(Clone, Debug)]
pub struct BuildOptions {
    /// Drive on the left (India). Stored in the file; decides which turns cross the oncoming traffic.
    pub left_hand_traffic: bool,
}

impl Default for BuildOptions {
    fn default() -> Self {
        BuildOptions { left_hand_traffic: true }
    }
}

#[derive(Clone, Debug, Default)]
pub struct BuildStats {
    pub ways: usize,
    pub junctions: usize,
    pub segments: usize,
    pub restrictions: usize,
    pub hierarchy_arcs: usize,
    pub bytes: u64,
}

struct WayRec {
    id: i64,
    class: u8,
    speed: u8,
    limit: u8,
    flags: u8,
    name: u32,
    start: usize,
    len: usize,
}

struct RawRestr {
    from: i64,
    via: i64,
    to: i64,
    only: bool,
}

struct SegB {
    a: u32,
    b: u32,
    len_dm: u32,
    name: u32,
    geom: usize, // start in the pool
    geom_n: usize,
    speed: u8,
    limit: u8,
    class: u8,
    flags: u8,
    way: i64,
}

fn e7(x: f64) -> i32 {
    (x * 1e7).round() as i32
}

fn ll(p: (i32, i32)) -> LatLon {
    LatLon::new(p.0 as f64 * 1e-7, p.1 as f64 * 1e-7)
}

fn find(uf: &mut [u32], mut x: u32) -> u32 {
    while uf[x as usize] != x {
        uf[x as usize] = uf[uf[x as usize] as usize];
        x = uf[x as usize];
    }
    x
}

pub struct Header {
    pub flags: u32,
    pub bbox: (i32, i32, i32, i32),
    pub n_nodes: u32,
    pub n_segs: u32,
    pub cols: u32,
    pub rows: u32,
    pub cell: u32,
}

fn words(v: impl IntoIterator<Item = u32>) -> Vec<u8> {
    v.into_iter().flat_map(|x| x.to_le_bytes()).collect()
}

/// The file: header, section table, sections in id order, each hashed.
fn assemble(h: &Header, secs: &[Vec<u8>]) -> Vec<u8> {
    let n_sec = N_SECTIONS - 1;
    let data_start = HEADER_LEN + n_sec * SEC_ENTRY_LEN;
    let total = data_start + secs.iter().map(|s| s.len()).sum::<usize>();
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&VERSION.to_le_bytes());
    out.extend_from_slice(&h.flags.to_le_bytes());
    for v in [h.bbox.0, h.bbox.1, h.bbox.2, h.bbox.3] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    for v in [h.n_nodes, h.n_segs, h.cols, h.rows, h.cell, n_sec as u32] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out.extend_from_slice(&(total as u64).to_le_bytes());
    out.resize(88, 0);
    let hh = fnv64(&out, FNV_START);
    out.extend_from_slice(&hh.to_le_bytes());
    let mut off = data_start as u64;
    for (i, s) in secs.iter().enumerate() {
        out.extend_from_slice(&(i as u32 + 1).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&off.to_le_bytes());
        out.extend_from_slice(&(s.len() as u64).to_le_bytes());
        out.extend_from_slice(&fnv64(s, FNV_START).to_le_bytes());
        off += s.len() as u64;
    }
    for s in secs {
        out.extend_from_slice(s);
    }
    out
}

/// OSM PBF to `route.oar` on disk. `bbox` clips the data (nodes outside it are dropped and ways cut there).
pub fn build(pbf: &Path, out: &Path, bbox: Bbox, progress: &mut dyn FnMut(&str)) -> Result<BuildStats, String> {
    let (bytes, mut stats) = build_bytes(&mut PbfSource(pbf.to_path_buf()), bbox, &BuildOptions::default(), progress)?;
    stats.bytes = bytes.len() as u64;
    let tmp = out.with_extension("oar.tmp");
    std::fs::write(&tmp, &bytes).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, out).map_err(|e| format!("{}: {e}", out.display()))?;
    progress(&format!("wrote {} ({} MB)", out.display(), bytes.len() >> 20));
    Ok(stats)
}

/// Any source to the bytes of a `route.oar`.
pub fn build_bytes(src: &mut dyn Source, bbox: Bbox, opts: &BuildOptions, progress: &mut dyn FnMut(&str)) -> Result<(Vec<u8>, BuildStats), String> {
    let mut stats = BuildStats::default();
    // ---- pass 1: the drivable ways and the turn restrictions ----
    progress("pass 1: ways and restrictions");
    let mut names: Vec<String> = vec![String::new()];
    let mut name_ix: HashMap<String, u32> = HashMap::new();
    let mut ways: Vec<WayRec> = Vec::new();
    let mut wnodes: Vec<i64> = Vec::new();
    let mut raw: Vec<RawRestr> = Vec::new();
    src.scan(&mut |el| match el {
        Element::Way { id, mut nodes, tags } => {
            let Some(info) = way_info(&tags) else { return };
            if nodes.len() < 2 || wnodes.len() + nodes.len() >= u32::MAX as usize {
                return;
            }
            if info.reverse {
                nodes.reverse();
            }
            let name = if info.name.is_empty() {
                0
            } else {
                *name_ix.entry(info.name.clone()).or_insert_with(|| {
                    names.push(info.name.clone());
                    names.len() as u32 - 1
                })
            };
            ways.push(WayRec { id, class: info.class, speed: info.speed, limit: info.limit, flags: info.flags, name, start: wnodes.len(), len: nodes.len() });
            wnodes.extend(nodes);
        }
        Element::Relation { members, tags, .. } => {
            if tag(&tags, "type") != Some("restriction") {
                return;
            }
            let Some(r) = tag(&tags, "restriction").or_else(|| tag(&tags, "restriction:motorcar")) else { return };
            if let Some(ex) = tag(&tags, "except")
                && ex.split(';').any(|x| matches!(x.trim(), "motorcar" | "motor_vehicle" | "vehicle")) {
                    return;
                }
            let only = r.starts_with("only_");
            if !only && !r.starts_with("no_") {
                return;
            }
            let get = |role: &str, kind: MemberKind| -> Vec<i64> { members.iter().filter(|m| m.role == role && m.kind == kind).map(|m| m.id).collect() };
            let (from, via, to) = (get("from", MemberKind::Way), get("via", MemberKind::Node), get("to", MemberKind::Way));
            if from.len() == 1 && via.len() == 1 && to.len() == 1 && get("via", MemberKind::Way).is_empty() {
                raw.push(RawRestr { from: from[0], via: via[0], to: to[0], only });
            }
        }
        Element::Node { .. } => {}
    })?;
    drop(name_ix);
    stats.ways = ways.len();
    stats.restrictions = raw.len();
    if ways.is_empty() {
        return Err("no drivable roads in the data".into());
    }
    // the distinct nodes the ways use, sorted, with how many ways reference each
    progress(&format!("{} ways, {} node references", ways.len(), wnodes.len()));
    let mut ids = wnodes.clone();
    ids.sort_unstable();
    let mut uniq: Vec<i64> = Vec::new();
    let mut cnt: Vec<u8> = Vec::new();
    for &i in &ids {
        if uniq.last() == Some(&i) {
            if let Some(c) = cnt.last_mut() {
                *c = c.saturating_add(1);
            }
        } else {
            uniq.push(i);
            cnt.push(1);
        }
    }
    drop(ids);
    let widx: Vec<u32> = wnodes.iter().map(|id| uniq.binary_search(id).unwrap_or(0) as u32).collect();
    drop(wnodes);
    let mut nfl = vec![0u8; uniq.len()]; // 1 signal, 2 way end
    for w in &ways {
        nfl[widx[w.start] as usize] |= 2;
        nfl[widx[w.start + w.len - 1] as usize] |= 2;
    }
    // ---- pass 2: the positions of those nodes ----
    progress(&format!("pass 2: positions of {} nodes", uniq.len()));
    let mut pos: Vec<(i32, i32)> = vec![(i32::MIN, 0); uniq.len()];
    src.scan(&mut |el| {
        if let Element::Node { id, lat, lon, signal } = el
            && let Ok(i) = uniq.binary_search(&id)
                && bbox.contains(LatLon::new(lat, lon)) {
                    pos[i] = (e7(lat), e7(lon));
                    if signal {
                        nfl[i] |= 1;
                    }
                }
    })?;
    // ---- segments: ways cut at junctions, signals, ends and where the data leaves the box ----
    progress("cutting ways into segments");
    let valid = |i: u32| pos[i as usize].0 != i32::MIN;
    let cut = |i: u32| cnt[i as usize] >= 2 || nfl[i as usize] != 0;
    let mut jid: Vec<u32> = vec![u32::MAX; uniq.len()];
    let mut jnodes: Vec<u32> = Vec::new();
    let mut segs: Vec<SegB> = Vec::new();
    let mut pool: Vec<(i32, i32)> = Vec::new();
    for w in &ways {
        let idx = &widx[w.start..w.start + w.len];
        let mut s0: Option<usize> = None;
        for k in 0..idx.len() {
            if !valid(idx[k]) {
                s0 = None;
                continue;
            }
            let Some(st) = s0 else {
                s0 = Some(k);
                continue;
            };
            let last = k + 1 == idx.len() || !valid(idx[k + 1]);
            if !(cut(idx[k]) || last) {
                continue;
            }
            let (ia, ib) = (idx[st], idx[k]);
            if ia == ib && k - st < 2 {
                s0 = Some(k);
                continue;
            }
            let mut len_m = 0.0;
            for j in st..k {
                len_m += ll(pos[idx[j] as usize]).distance_m(ll(pos[idx[j + 1] as usize]));
            }
            let mut jn = |i: u32| {
                if jid[i as usize] == u32::MAX {
                    jid[i as usize] = jnodes.len() as u32;
                    jnodes.push(i);
                }
                jid[i as usize]
            };
            let (a, b) = (jn(ia), jn(ib));
            let g0 = pool.len();
            pool.extend(idx[st + 1..k].iter().map(|&i| pos[i as usize]));
            segs.push(SegB {
                a,
                b,
                len_dm: ((len_m * 10.0).round() as u64).clamp(1, u32::MAX as u64) as u32,
                name: w.name,
                geom: g0,
                geom_n: pool.len() - g0,
                speed: w.speed,
                limit: w.limit,
                class: w.class,
                flags: w.flags,
                way: w.id,
            });
            s0 = Some(k);
        }
    }
    if segs.is_empty() {
        return Err("no drivable roads inside the box".into());
    }
    // ---- the largest connected component ----
    let mut uf: Vec<u32> = (0..jnodes.len() as u32).collect();
    for s in &segs {
        let (x, y) = (find(&mut uf, s.a), find(&mut uf, s.b));
        uf[x as usize] = y;
    }
    let mut size: HashMap<u32, u32> = HashMap::new();
    for j in 0..jnodes.len() as u32 {
        *size.entry(find(&mut uf, j)).or_insert(0) += 1;
    }
    let root = size.iter().max_by_key(|(r, n)| (**n, std::cmp::Reverse(**r))).map(|(r, _)| *r).unwrap_or(0);
    let mut renum = vec![u32::MAX; jnodes.len()];
    let mut nodes: Vec<(i32, i32)> = Vec::new();
    let mut nflags: Vec<u8> = Vec::new();
    for j in 0..jnodes.len() as u32 {
        if find(&mut uf, j) == root {
            renum[j as usize] = nodes.len() as u32;
            let u = jnodes[j as usize] as usize;
            nodes.push(pos[u]);
            nflags.push(nfl[u] & 1);
        }
    }
    let dropped = segs.len();
    segs.retain(|s| renum[s.a as usize] != u32::MAX);
    progress(&format!("largest component: {} junctions, {} of {} segments kept", nodes.len(), segs.len(), dropped));
    let (mut geom, mut seg_bytes) = (Vec::<u8>::new(), Vec::<u8>::with_capacity(segs.len() * 24));
    let mut n_geom = 0u32;
    for s in &segs {
        for p in &pool[s.geom..s.geom + s.geom_n] {
            geom.extend_from_slice(&p.0.to_le_bytes());
            geom.extend_from_slice(&p.1.to_le_bytes());
        }
        for v in [renum[s.a as usize], renum[s.b as usize], s.len_dm, s.name, n_geom] {
            seg_bytes.extend_from_slice(&v.to_le_bytes());
        }
        seg_bytes.extend_from_slice(&[s.speed, s.class, s.flags, s.limit]);
        n_geom += s.geom_n as u32;
    }
    drop(pool);
    let n_nodes = nodes.len();
    let n_segs = segs.len();
    stats.junctions = n_nodes;
    stats.segments = n_segs;
    // adjacency: directed edge 2*seg+dir leaves a (dir 0) or b (dir 1)
    let tail = |e: usize| {
        let s = &segs[e >> 1];
        renum[if e & 1 == 0 { s.a } else { s.b } as usize] as usize
    };
    let mut adj_off = vec![0u32; n_nodes + 1];
    for e in 0..n_segs * 2 {
        adj_off[tail(e) + 1] += 1;
    }
    for i in 0..n_nodes {
        adj_off[i + 1] += adj_off[i];
    }
    let mut fill = adj_off.clone();
    let mut adj = vec![0u32; n_segs * 2];
    for e in 0..n_segs * 2 {
        let t = tail(e);
        adj[fill[t] as usize] = e as u32;
        fill[t] += 1;
    }
    drop(fill);
    // ---- restrictions as forbidden (edge in, edge out) pairs ----
    let mut forbid: Vec<(u32, u32)> = Vec::new();
    for r in &raw {
        let Ok(vi) = uniq.binary_search(&r.via) else { continue };
        let j = jid[vi];
        if j == u32::MAX || renum[j as usize] == u32::MAX {
            continue;
        }
        let v = renum[j as usize] as usize;
        let outs = &adj[adj_off[v] as usize..adj_off[v + 1] as usize];
        let way_of = |e: u32| segs[(e >> 1) as usize].way;
        for &o in outs {
            let ei = o ^ 1; // enters v
            if way_of(ei) != r.from {
                continue;
            }
            for &eo in outs {
                let hit = way_of(eo) == r.to;
                if r.only {
                    if !hit {
                        forbid.push((ei, eo));
                    }
                } else if hit && (r.from != r.to || eo == ei ^ 1) {
                    forbid.push((ei, eo));
                }
            }
        }
    }
    forbid.sort_unstable();
    forbid.dedup();
    // ---- names ----
    let mut name_off = vec![0u32];
    let mut name_bytes = Vec::new();
    for n in &names {
        name_bytes.extend_from_slice(n.as_bytes());
        name_off.push(name_bytes.len() as u32);
    }
    // ---- spatial grid ----
    let (mut w, mut s, mut e, mut n) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
    for p in &nodes {
        s = s.min(p.0);
        n = n.max(p.0);
        w = w.min(p.1);
        e = e.max(p.1);
    }
    let pad = 1000;
    let bb = (w - pad, s - pad, e + pad, n + pad);
    let mut cell = 20_000i64; // 0.002 degrees, about 220 m
    let dims = |cell: i64| (((bb.2 as i64 - bb.0 as i64) / cell + 1), ((bb.3 as i64 - bb.1 as i64) / cell + 1));
    while dims(cell).0 * dims(cell).1 > 1 << 24 {
        cell *= 2;
    }
    let (cols, rows) = dims(cell);
    let mut pairs: Vec<(u32, u32)> = Vec::new();
    {
        let at = |p: (i64, i64)| -> u32 { (((p.0 - bb.1 as i64) / cell) * cols + (p.1 - bb.0 as i64) / cell) as u32 };
        for (si, sg) in segs.iter().enumerate() {
            let mut pts: Vec<(i64, i64)> = vec![(nodes[renum[sg.a as usize] as usize].0 as i64, nodes[renum[sg.a as usize] as usize].1 as i64)];
            pts.extend(pool_slice(&geom, &seg_bytes, si, n_geom as usize).into_iter().map(|p| (p.0 as i64, p.1 as i64)));
            let q = nodes[renum[sg.b as usize] as usize];
            pts.push((q.0 as i64, q.1 as i64));
            for w in pts.windows(2) {
                let d = (w[1].0 - w[0].0).abs().max((w[1].1 - w[0].1).abs());
                let steps = (d * 4 / cell).max(1);
                for k in 0..=steps {
                    let p = (w[0].0 + (w[1].0 - w[0].0) * k / steps, w[0].1 + (w[1].1 - w[0].1) * k / steps);
                    pairs.push((at(p), si as u32));
                }
            }
        }
    }
    pairs.sort_unstable();
    pairs.dedup();
    let cells = (cols * rows) as usize;
    let mut grid_off = vec![0u32; cells + 1];
    for p in &pairs {
        grid_off[p.0 as usize + 1] += 1;
    }
    for i in 0..cells {
        grid_off[i + 1] += grid_off[i];
    }
    let grid_items = words(pairs.iter().map(|p| p.1));
    drop(pairs);
    // ---- the file without a hierarchy, then the hierarchy over the reader's own transition costs ----
    let ne = n_segs * 2;
    let hdr = Header {
        flags: if opts.left_hand_traffic { H_LEFT_HAND } else { 0 },
        bbox: bb,
        n_nodes: n_nodes as u32,
        n_segs: n_segs as u32,
        cols: cols as u32,
        rows: rows as u32,
        cell: cell as u32,
    };
    let mut secs: Vec<Vec<u8>> = vec![Vec::new(); N_SECTIONS - 1];
    let mut set = |id: u32, v: Vec<u8>| secs[id as usize - 1] = v;
    set(S_NODES, nodes.iter().flat_map(|p| p.0.to_le_bytes().into_iter().chain(p.1.to_le_bytes())).collect());
    set(S_NODE_FLAGS, nflags);
    set(S_ADJ_OFF, words(adj_off));
    set(S_ADJ, words(adj));
    set(S_SEGS, seg_bytes);
    set(S_GEOM, geom);
    set(S_NAME_OFF, words(name_off));
    set(S_NAME_BYTES, name_bytes);
    set(S_RESTR, words(forbid.iter().flat_map(|p| [p.0, p.1])));
    set(S_UP_OFF, vec![0; (ne + 1) * 4]);
    set(S_DOWN_OFF, vec![0; (ne + 1) * 4]);
    set(S_RANK, vec![0; ne * 4]);
    set(S_GRID_OFF, words(grid_off));
    set(S_GRID_ITEMS, grid_items);
    drop(set);
    drop((nodes, segs, uniq, jid, jnodes, renum, nfl, pos, widx, cnt, ways, names));
    let pre = Graph::from_bytes(assemble(&hdr, &secs))?;
    progress("collecting transitions");
    let mut arcs: Vec<(u32, u32, u32)> = Vec::new();
    for e in 0..ne as u32 {
        for (f, c) in pre.successors(e) {
            arcs.push((e, f, c));
        }
    }
    progress(&format!("{} edges, {} transitions", ne, arcs.len()));
    drop(pre);
    let h = ch::contract(ne, &arcs, progress);
    drop(arcs);
    stats.hierarchy_arcs = h.up.len();
    let arcs_bytes = |v: &[[u32; 3]]| words(v.iter().flatten().copied());
    secs[S_UP_OFF as usize - 1] = words(h.up_off);
    secs[S_DOWN_OFF as usize - 1] = words(h.down_off);
    secs[S_UP as usize - 1] = arcs_bytes(&h.up);
    secs[S_DOWN as usize - 1] = arcs_bytes(&h.down);
    secs[S_RANK as usize - 1] = words(h.rank);
    let bytes = assemble(&hdr, &secs);
    stats.bytes = bytes.len() as u64;
    progress(&format!("{} junctions, {} segments, {} hierarchy arcs up, {} MB", stats.junctions, stats.segments, stats.hierarchy_arcs, bytes.len() >> 20));
    Ok((bytes, stats))
}

/// The shape points of segment `si` from the packed geometry and segment records.
fn pool_slice(geom: &[u8], segs: &[u8], si: usize, n_geom: usize) -> Vec<(i32, i32)> {
    let rd = |o: usize| u32::from_le_bytes([segs[o], segs[o + 1], segs[o + 2], segs[o + 3]]) as usize;
    let start = rd(si * 24 + 16);
    let end = if (si + 1) * 24 < segs.len() { rd((si + 1) * 24 + 16) } else { n_geom };
    (start..end)
        .map(|i| {
            let b = &geom[i * 8..i * 8 + 8];
            (i32::from_le_bytes([b[0], b[1], b[2], b[3]]), i32::from_le_bytes([b[4], b[5], b[6], b[7]]))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(kv: &[(&str, &str)]) -> Tags {
        kv.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn limit_forms() {
        assert_eq!(parse_limit("50"), Some(50));
        assert_eq!(parse_limit("30 mph"), Some(48));
        assert_eq!(parse_limit("IN:urban"), None);
        assert_eq!(parse_limit("none"), None);
        assert_eq!(parse_limit("60;IN:urban"), Some(60));
        assert_eq!(parse_limit("40;60"), Some(40));
        assert_eq!(way_info(&t(&[("highway", "primary"), ("maxspeed", "60")])).unwrap().limit, 60);
        assert_eq!(way_info(&t(&[("highway", "primary"), ("maxspeed", "IN:urban")])).unwrap().limit, 0);
    }

    #[test]
    fn maxspeed_forms() {
        assert_eq!(parse_maxspeed("50"), Some(50));
        assert_eq!(parse_maxspeed("60 km/h"), Some(60));
        assert_eq!(parse_maxspeed("30 mph"), Some(48));
        assert_eq!(parse_maxspeed("IN:urban"), Some(40));
        assert_eq!(parse_maxspeed("walk"), Some(7));
        assert_eq!(parse_maxspeed("40;60"), Some(40));
        assert_eq!(parse_maxspeed("none"), None);
        assert_eq!(parse_maxspeed("signals"), None);
        assert_eq!(parse_maxspeed("500"), None);
        assert_eq!(parse_maxspeed("IN:rural"), None);
    }

    #[test]
    fn profile() {
        let w = way_info(&t(&[("highway", "primary")])).unwrap();
        assert_eq!((w.speed, w.flags & (F_FWD | F_BWD)), (60, F_FWD | F_BWD));
        let urban = way_info(&t(&[("highway", "primary"), ("lit", "yes")])).unwrap();
        assert!(urban.speed < 60);
        assert_eq!(way_info(&t(&[("highway", "motorway")])).unwrap().flags & (F_FWD | F_BWD), F_FWD);
        let rev = way_info(&t(&[("highway", "residential"), ("oneway", "-1")])).unwrap();
        assert!(rev.reverse && rev.flags & F_BWD == 0);
        let rb = way_info(&t(&[("highway", "tertiary"), ("junction", "roundabout")])).unwrap();
        assert_eq!(rb.flags & (F_FWD | F_BWD | F_ROUNDABOUT), F_FWD | F_ROUNDABOUT);
        assert!(way_info(&t(&[("highway", "track")])).is_none());
        assert!(way_info(&t(&[("highway", "footway")])).is_none());
        assert!(way_info(&t(&[("highway", "service"), ("service", "driveway")])).is_none());
        assert!(way_info(&t(&[("highway", "residential"), ("access", "private")])).is_none());
        assert!(way_info(&t(&[("highway", "residential"), ("access", "private"), ("motor_vehicle", "yes")])).is_some());
        assert!(way_info(&t(&[("highway", "residential"), ("oneway", "reversible")])).is_none());
        assert!(way_info(&t(&[("highway", "residential"), ("area", "yes")])).is_none());
        assert_eq!(way_info(&t(&[("highway", "residential"), ("maxspeed", "20")])).unwrap().speed, 20);
    }
}
