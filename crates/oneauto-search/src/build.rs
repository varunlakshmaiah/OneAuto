// SPDX-License-Identifier: GPL-3.0-or-later
//! The host-side builder (cargo feature `build`, never in the image): OSM elements -> `search.oas`.
//!
//! Bounded memory: three streaming passes over the source (relations; ways; nodes), so only what is wanted is kept: the
//! ids of the nodes some wanted way or relation needs (one per way: its middle node), the entries as 36-byte records over
//! one interned string table, and (token, entry) pairs of 8 bytes. Roughly 150 bytes of RAM per entry in all: a 2 million
//! entry state needs about 300 MB, a whole country should be built from per-state extracts (the `bbox` cuts any extract).
//! Nothing but the source's own reader decodes OSM; the tests feed hand-built [`Element`]s through the same code.

use crate::format::*;
use crate::kinds::{self, KINDS, tag};
use crate::text;
use oneauto_navtypes::{Bbox, LatLon};
use std::collections::{HashMap, HashSet};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

pub type Tags = Vec<(String, String)>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemberType {
    Node,
    Way,
    Relation,
}

/// What the builder needs of an OSM element. Order in a source: nodes, ways, relations (the PBF order), but each pass
/// asks for one kind only.
#[derive(Clone, Debug)]
pub enum Element {
    Node { id: i64, lat: f64, lon: f64, tags: Tags },
    Way { id: i64, nodes: Vec<i64>, tags: Tags },
    Relation { id: i64, members: Vec<(MemberType, i64, String)>, tags: Tags },
}

/// Which kinds of element a pass wants.
#[derive(Clone, Copy)]
pub struct Want {
    pub nodes: bool,
    pub ways: bool,
    pub relations: bool,
}

/// Something that can be read through more than once.
pub trait Source {
    fn pass(&mut self, want: Want, f: &mut dyn FnMut(Element)) -> Result<(), String>;
}

impl Source for Vec<Element> {
    fn pass(&mut self, want: Want, f: &mut dyn FnMut(Element)) -> Result<(), String> {
        for e in self.iter() {
            let wanted = match e {
                Element::Node { .. } => want.nodes,
                Element::Way { .. } => want.ways,
                Element::Relation { .. } => want.relations,
            };
            if wanted {
                f(e.clone());
            }
        }
        Ok(())
    }
}

/// An OSM PBF file read with the `osmpbf` crate.
pub struct PbfSource(pub PathBuf);

impl Source for PbfSource {
    fn pass(&mut self, want: Want, f: &mut dyn FnMut(Element)) -> Result<(), String> {
        use osmpbf::{Element as E, RelMemberType};
        fn tags<'a>(it: impl Iterator<Item = (&'a str, &'a str)>) -> Tags {
            it.map(|(k, v)| (k.to_string(), v.to_string())).collect()
        }
        let reader = osmpbf::ElementReader::from_path(&self.0).map_err(|e| format!("{}: {e}", self.0.display()))?;
        reader
            .for_each(|el| match el {
                E::Node(n) if want.nodes => f(Element::Node { id: n.id(), lat: n.lat(), lon: n.lon(), tags: tags(n.tags()) }),
                E::DenseNode(n) if want.nodes => f(Element::Node { id: n.id(), lat: n.lat(), lon: n.lon(), tags: tags(n.tags()) }),
                E::Way(w) if want.ways => f(Element::Way { id: w.id(), nodes: w.refs().collect(), tags: tags(w.tags()) }),
                E::Relation(r) if want.relations => {
                    let members = r
                        .members()
                        .map(|m| {
                            let t = match m.member_type {
                                RelMemberType::Node => MemberType::Node,
                                RelMemberType::Way => MemberType::Way,
                                RelMemberType::Relation => MemberType::Relation,
                            };
                            (t, m.member_id, m.role().unwrap_or("").to_string())
                        })
                        .collect();
                    f(Element::Relation { id: r.id(), members, tags: tags(r.tags()) })
                }
                _ => {}
            })
            .map_err(|e| e.to_string())
    }
}

/// `oneauto_search::build`: an OSM PBF extract to `out`. Returns the number of entries.
pub fn build(pbf: &Path, out: &Path, bbox: Bbox, progress: &mut dyn FnMut(&str)) -> Result<usize, String> {
    build_from(&mut PbfSource(pbf.to_path_buf()), out, bbox, progress)
}

const NO: u32 = NONE;
const ROAD: u8 = 26; // index of "road" in KINDS (checked by a test)
const ADDRESS: u8 = 27;
const MAX_NAME: usize = 200;
const MAX_ALIAS: usize = 400;

#[derive(Clone, Copy)]
struct Raw {
    kind: u8,
    name: u32,
    alias: u32,
    street: u32,
    loc: u32,
    post: u32,
    lat: i32,
    lon: i32,
}

/// An entry found on a way or relation, its position still to come from node `node`.
struct Pending {
    node: i64,
    r: Raw,
}

struct Strings {
    buf: Vec<u8>,
    map: HashMap<String, u32>,
}

impl Strings {
    fn new() -> Self {
        Strings { buf: vec![0, 0], map: HashMap::new() }
    }

    fn intern(&mut self, s: &str, max: usize) -> u32 {
        let mut s = s.trim();
        if s.is_empty() {
            return NO;
        }
        if s.len() > max {
            let mut n = max;
            while !s.is_char_boundary(n) {
                n -= 1;
            }
            s = &s[..n];
        }
        if let Some(&o) = self.map.get(s) {
            return o;
        }
        let o = self.buf.len() as u32;
        self.buf.extend_from_slice(&(s.len() as u16).to_le_bytes());
        self.buf.extend_from_slice(s.as_bytes());
        self.map.insert(s.to_string(), o);
        o
    }

    fn get(&self, off: u32) -> &str {
        if off == NO {
            return "";
        }
        let o = off as usize;
        let l = u16::from_le_bytes([self.buf[o], self.buf[o + 1]]) as usize;
        std::str::from_utf8(&self.buf[o + 2..o + 2 + l]).unwrap_or("")
    }
}

/// The display name and the other searchable names of an element.
fn names(tags: &[(String, String)]) -> Option<(String, String)> {
    let display = tag(tags, "name").or_else(|| tag(tags, "name:en")).or_else(|| tag(tags, "int_name"))?.trim().to_string();
    let mut alias: Vec<String> = Vec::new();
    for (k, v) in tags {
        let keep = matches!(k.as_str(), "name" | "name:en" | "int_name" | "alt_name" | "old_name" | "official_name" | "alt_name:en" | "loc_name" | "short_name")
            || (k.starts_with("name:") && k.ends_with("-Latn"));
        if keep {
            for part in v.split(';') {
                let p = part.trim();
                if !p.is_empty() && p != display && !alias.iter().any(|a| a == p) {
                    alias.push(p.to_string());
                }
            }
        }
    }
    Some((display, alias.join(" ; ")))
}

struct Builder {
    strings: Strings,
    bbox: Bbox,
    raws: Vec<Raw>,
}

impl Builder {
    /// Classifies tags into an entry (without position). `way`: roads are only taken from ways.
    fn item(&mut self, tags: &[(String, String)], way: bool) -> Option<Raw> {
        let get = |k: &'static str| tag(tags, k);
        let hn = get("addr:housenumber");
        let street = get("addr:street");
        let (loc_tag, post) = (
            get("addr:suburb").or_else(|| get("addr:neighbourhood")).or_else(|| get("addr:city")).or_else(|| get("addr:place")).or_else(|| get("addr:district")),
            get("addr:postcode"),
        );
        let mut r = Raw { kind: 0, name: NO, alias: NO, street: NO, loc: NO, post: NO, lat: 0, lon: 0 };
        let named = names(tags);
        let admin = (get("boundary") == Some("administrative")).then(|| get("admin_level").and_then(kinds::admin_kind)).flatten();
        let kind = kinds::poi_kind(tags).or(admin).and_then(kinds::code_of).or_else(|| {
            (way && get("highway").is_some_and(kinds::is_named_road) && named.is_some()).then_some(ROAD)
        });
        match (kind, named) {
            (Some(k), Some((n, a))) => {
                r.kind = k;
                r.name = self.strings.intern(&n, MAX_NAME);
                r.alias = self.strings.intern(&a, MAX_ALIAS);
            }
            _ => {
                let (hn, st) = (hn?, street?);
                r.kind = ADDRESS;
                r.name = self.strings.intern(&format!("{} {}", hn.trim(), st.trim()), MAX_NAME);
            }
        }
        if r.name == NO {
            return None;
        }
        if r.kind == ADDRESS || (r.kind != ROAD && street.is_some()) {
            r.street = if r.kind == ADDRESS { NO } else { self.strings.intern(street.unwrap_or(""), MAX_NAME) };
            r.loc = self.strings.intern(loc_tag.unwrap_or(""), MAX_NAME);
            r.post = self.strings.intern(post.unwrap_or(""), 16);
        } else if r.kind != ROAD {
            r.loc = self.strings.intern(loc_tag.unwrap_or(""), MAX_NAME);
        }
        Some(r)
    }

    fn put(&mut self, mut r: Raw, lat: f64, lon: f64) {
        if self.bbox.contains(LatLon::new(lat, lon)) {
            r.lat = to_fp(lat);
            r.lon = to_fp(lon);
            self.raws.push(r);
        }
    }
}

struct RelWant {
    r: Raw,
    label: Option<i64>,
    ways: Vec<i64>,
}

/// Builds the index from `src` into `out`; the number of entries.
pub fn build_from(src: &mut dyn Source, out: &Path, bbox: Bbox, progress: &mut dyn FnMut(&str)) -> Result<usize, String> {
    if ROAD as usize >= KINDS.len() || KINDS[ROAD as usize].0 != "road" || KINDS[ADDRESS as usize].0 != "address" {
        return Err("kind table mismatch".into());
    }
    let mut b = Builder { strings: Strings::new(), bbox, raws: Vec::new() };
    let mut count = 0u64;

    // Pass 1: relations (admin boundaries and multipolygon places): what they need from ways and nodes.
    progress("pass 1/3: relations");
    let mut rels: Vec<RelWant> = Vec::new();
    let mut want_ways: HashSet<i64> = HashSet::new();
    let mut want_nodes: Vec<i64> = Vec::new();
    src.pass(Want { nodes: false, ways: false, relations: true }, &mut |e| {
        let Element::Relation { members, tags, .. } = e else { return };
        let admin = tag(&tags, "boundary") == Some("administrative");
        if !admin && tag(&tags, "type") != Some("multipolygon") {
            return;
        }
        let Some(mut r) = b.item(&tags, false) else { return };
        if admin {
            match tag(&tags, "admin_level").and_then(kinds::admin_kind).and_then(kinds::code_of) {
                Some(k) => r.kind = k,
                None => return,
            }
        } else if r.kind == ADDRESS {
            return;
        }
        let label = members.iter().find(|m| m.0 == MemberType::Node && matches!(m.2.as_str(), "admin_centre" | "label")).map(|m| m.1);
        let ways: Vec<i64> = members.iter().filter(|m| m.0 == MemberType::Way && matches!(m.2.as_str(), "outer" | "")).take(64).map(|m| m.1).collect();
        want_ways.extend(&ways);
        want_nodes.extend(label);
        rels.push(RelWant { r, label, ways });
    })?;

    // Pass 2: ways: places, points of interest, roads and addresses (each needs one node), and the ways relations use.
    progress("pass 2/3: ways");
    let mut pend: Vec<Pending> = Vec::new();
    let mut way_mid: HashMap<i64, i64> = HashMap::new();
    src.pass(Want { nodes: false, ways: true, relations: false }, &mut |e| {
        let Element::Way { id, nodes, tags } = e else { return };
        if nodes.is_empty() {
            return;
        }
        let mid = nodes[nodes.len() / 2];
        if want_ways.contains(&id) {
            way_mid.insert(id, mid);
            want_nodes.push(mid);
        }
        if let Some(r) = b.item(&tags, true) {
            want_nodes.push(mid);
            pend.push(Pending { node: mid, r });
        }
        count += 1;
        if count.is_multiple_of(2_000_000) {
            progress(&format!("pass 2/3: {count} ways"));
        }
    })?;
    want_nodes.extend(way_mid.values());
    want_nodes.sort_unstable();
    want_nodes.dedup();
    let mut pos: Vec<(i32, i32)> = vec![(i32::MIN, 0); want_nodes.len()];

    // Pass 3: nodes: positions of the wanted ones, and the tagged ones as entries of their own.
    progress(&format!("pass 3/3: nodes ({} positions wanted)", want_nodes.len()));
    count = 0;
    src.pass(Want { nodes: true, ways: false, relations: false }, &mut |e| {
        let Element::Node { id, lat, lon, tags } = e else { return };
        if want_nodes.binary_search(&id).map(|i| pos[i] = (to_fp(lat), to_fp(lon))).is_err() && tags.is_empty() {
            return;
        }
        if !tags.is_empty()
            && let Some(r) = b.item(&tags, false)
        {
            b.put(r, lat, lon);
        }
        count += 1;
        if count.is_multiple_of(20_000_000) {
            progress(&format!("pass 3/3: {count} nodes"));
        }
    })?;
    let at = |id: i64| want_nodes.binary_search(&id).ok().map(|i| pos[i]).filter(|p| p.0 != i32::MIN);
    for p in pend {
        if let Some((la, lo)) = at(p.node) {
            b.put(p.r, from_fp(la), from_fp(lo));
        }
    }
    for rw in rels {
        let c = rw.label.and_then(at).or_else(|| {
            let ps: Vec<(i32, i32)> = rw.ways.iter().filter_map(|w| way_mid.get(w)).filter_map(|&n| at(n)).collect();
            (!ps.is_empty()).then(|| {
                let n = ps.len() as i64;
                ((ps.iter().map(|p| p.0 as i64).sum::<i64>() / n) as i32, (ps.iter().map(|p| p.1 as i64).sum::<i64>() / n) as i32)
            })
        });
        if let Some((la, lo)) = c {
            b.put(rw.r, from_fp(la), from_fp(lo));
        }
    }
    drop((pos, want_nodes, way_mid));
    progress(&format!("{} raw entries; finishing", b.raws.len()));
    finish(b, out, progress)
}

fn finish(b: Builder, out: &Path, progress: &mut dyn FnMut(&str)) -> Result<usize, String> {
    let Builder { mut strings, bbox, raws } = b;
    // Localities: the nearest place-like entry names a road, a point of interest or an address.
    let is_place = |k: u8| matches!(KINDS[k as usize].0, "city" | "town" | "suburb" | "village" | "neighbourhood");
    let mut grid: HashMap<(i32, i32), Vec<u32>> = HashMap::new();
    for (i, r) in raws.iter().enumerate() {
        if is_place(r.kind) {
            grid.entry((r.lat.div_euclid(500_000), r.lon.div_euclid(500_000))).or_default().push(i as u32);
        }
    }
    let locality = |lat: i32, lon: i32| -> Option<u32> {
        let (cy, cx) = (lat.div_euclid(500_000), lon.div_euclid(500_000));
        let k = (from_fp(lat).to_radians().cos().abs()).max(0.1);
        let mut best: Option<(f64, u32)> = None;
        for y in cy - 2..=cy + 2 {
            for x in cx - 2..=cx + 2 {
                for &i in grid.get(&(y, x)).map(|v| v.as_slice()).unwrap_or(&[]) {
                    let p = &raws[i as usize];
                    let d = (p.lat as f64 - lat as f64).powi(2) + ((p.lon as f64 - lon as f64) * k).powi(2);
                    if best.is_none_or(|b| d < b.0) {
                        best = Some((d, i));
                    }
                }
            }
        }
        best.map(|b| raws[b.1 as usize].name)
    };
    progress("localities and roads");
    // Roads: one entry per (name, locality), at the segment nearest the mean of its segments.
    let mut segs: Vec<(u32, u32, u32, i32, i32, u32)> = Vec::new(); // name, locality, alias, lat, lon, _
    let mut entries: Vec<Raw> = Vec::with_capacity(raws.len());
    let mut details: Vec<u32> = Vec::new();
    for r in &raws {
        if r.kind == ROAD {
            segs.push((r.name, locality(r.lat, r.lon).unwrap_or(NO), r.alias, r.lat, r.lon, 0));
            continue;
        }
        let loc = if r.loc != NO { r.loc } else if is_place(r.kind) || KINDS[r.kind as usize].1 > 0.65 { NO } else { locality(r.lat, r.lon).unwrap_or(NO) };
        let mut parts: Vec<&str> = Vec::new();
        for s in [r.street, loc, r.post] {
            let s = strings.get(s);
            if !s.is_empty() && s != strings.get(r.name) {
                parts.push(s);
            }
        }
        let d = parts.join(", ");
        details.push(strings.intern(&d, MAX_NAME));
        entries.push(*r);
    }
    for (e, d) in entries.iter_mut().zip(&details) {
        e.loc = *d; // from here `loc` holds the finished detail string
    }
    segs.sort_unstable_by_key(|s| (s.0, s.1, s.3, s.4));
    let mut i = 0;
    while i < segs.len() {
        let j = segs[i..].iter().position(|s| (s.0, s.1) != (segs[i].0, segs[i].1)).map_or(segs.len(), |n| i + n);
        let g = &segs[i..j];
        let n = g.len() as i64;
        let (ml, mo) = (g.iter().map(|s| s.3 as i64).sum::<i64>() / n, g.iter().map(|s| s.4 as i64).sum::<i64>() / n);
        let rep = g.iter().min_by_key(|s| (s.3 as i64 - ml).pow(2) + (s.4 as i64 - mo).pow(2)).unwrap();
        let alias = g.iter().map(|s| s.2).find(|&a| a != NO).unwrap_or(NO);
        entries.push(Raw { kind: ROAD, name: rep.0, alias, street: NO, loc: rep.1, post: NO, lat: rep.3, lon: rep.4 });
        i = j;
    }
    drop(raws);

    // Duplicates (a node and the way around it, two mappers): same kind and name within about 100 m.
    progress(&format!("{} entries; deduplicating and sorting", entries.len()));
    entries.sort_unstable_by_key(|e| (e.kind, e.name, e.lat, e.lon));
    let mut kept: Vec<Raw> = Vec::with_capacity(entries.len());
    let mut group_start = 0;
    for e in entries {
        if kept.last().is_none_or(|l| (l.kind, l.name) != (e.kind, e.name)) {
            group_start = kept.len();
        }
        if kept[group_start..].iter().rev().take_while(|k| (e.lat - k.lat).abs() < 10_000).any(|k| (e.lon - k.lon).abs() < 15_000) {
            continue;
        }
        kept.push(e);
    }
    let mut entries = kept;
    entries.sort_unstable_by_key(|e| (e.kind, cell_key(e.lat, e.lon), e.lat, e.lon, e.name));
    if entries.len() as u64 >= NONE as u64 || strings.buf.len() as u64 >= NONE as u64 {
        return Err("too many entries or strings for one index; build a smaller region".into());
    }

    // Tokens: (token rank, entry) pairs.
    progress("tokens");
    let mut ids: HashMap<String, u32> = HashMap::new();
    let mut words: Vec<String> = Vec::new();
    let mut pairs: Vec<(u32, u32)> = Vec::new();
    for (id, e) in entries.iter().enumerate() {
        let mut ts = text::tokens(&format!("{} {}", strings.get(e.name), strings.get(e.alias)));
        ts.sort_unstable();
        ts.dedup();
        for t in ts {
            let n = ids.len() as u32;
            let tid = *ids.entry(t.clone()).or_insert_with(|| {
                words.push(t);
                n
            });
            pairs.push((tid, id as u32));
        }
    }
    drop(ids);
    let mut order: Vec<u32> = (0..words.len() as u32).collect();
    order.sort_unstable_by(|&a, &b| words[a as usize].cmp(&words[b as usize]));
    let mut rank = vec![0u32; words.len()];
    for (r, &w) in order.iter().enumerate() {
        rank[w as usize] = r as u32;
    }
    for p in pairs.iter_mut() {
        p.0 = rank[p.0 as usize];
    }
    pairs.sort_unstable();
    let (mut tokens, mut tokstr, mut postings) = (Vec::with_capacity(words.len() * 16), Vec::new(), Vec::new());
    let mut i = 0;
    for (r, &w) in order.iter().enumerate() {
        let j = pairs[i..].iter().position(|p| p.0 != r as u32).map_or(pairs.len(), |n| i + n);
        let s = words[w as usize].as_bytes();
        tokens.extend_from_slice(&(tokstr.len() as u32).to_le_bytes());
        tokens.extend_from_slice(&(postings.len() as u32).to_le_bytes());
        tokens.extend_from_slice(&((j - i) as u32).to_le_bytes());
        tokens.extend_from_slice(&(s.len() as u16).to_le_bytes());
        tokens.extend_from_slice(&[0, 0]);
        tokstr.extend_from_slice(s);
        let mut prev = 0;
        for p in &pairs[i..j] {
            put_varint(&mut postings, p.1 - prev);
            prev = p.1;
        }
        i = j;
    }
    if tokstr.len() as u64 >= NONE as u64 || postings.len() as u64 >= NONE as u64 {
        return Err("too many tokens for one index; build a smaller region".into());
    }
    drop((pairs, words));

    // Write: header last (the section offsets are known once the rest is out).
    progress("writing");
    let mut kinds_tab = vec![0u8; KINDS.len() * KIND_REC as usize];
    let mut start = 0u32;
    for k in 0..KINDS.len() {
        let c = entries.iter().filter(|e| e.kind as usize == k).count() as u32;
        kinds_tab[k * 8..k * 8 + 4].copy_from_slice(&start.to_le_bytes());
        kinds_tab[k * 8 + 4..k * 8 + 8].copy_from_slice(&c.to_le_bytes());
        start += c;
    }
    let mut ebytes = Vec::with_capacity(entries.len() * ENTRY_SIZE as usize);
    for e in &entries {
        for v in [e.name, e.alias, e.loc, e.lat as u32, e.lon as u32] {
            ebytes.extend_from_slice(&v.to_le_bytes());
        }
        ebytes.extend_from_slice(&[e.kind, 0, 0, 0]);
    }
    let secs: [(u32, &[u8]); 6] =
        [(SEC_STRINGS, &strings.buf), (SEC_ENTRIES, &ebytes), (SEC_KINDS, &kinds_tab), (SEC_TOKENS, &tokens), (SEC_TOKSTR, &tokstr), (SEC_POSTINGS, &postings)];
    let hdr = HEADER_FIXED + secs.len() * SECTION_REC;
    let mut h = Vec::with_capacity(hdr);
    h.extend_from_slice(MAGIC);
    h.extend_from_slice(&VERSION.to_le_bytes());
    h.extend_from_slice(&0u32.to_le_bytes());
    for d in [bbox.west, bbox.south, bbox.east, bbox.north] {
        h.extend_from_slice(&to_fp(d).to_le_bytes());
    }
    h.extend_from_slice(&(entries.len() as u64).to_le_bytes());
    h.extend_from_slice(&(secs.len() as u32).to_le_bytes());
    h.extend_from_slice(&0u32.to_le_bytes());
    let mut off = hdr as u64;
    for (id, d) in &secs {
        h.extend_from_slice(&id.to_le_bytes());
        h.extend_from_slice(&0u32.to_le_bytes());
        h.extend_from_slice(&off.to_le_bytes());
        h.extend_from_slice(&(d.len() as u64).to_le_bytes());
        off += d.len() as u64;
    }
    let f = std::fs::File::create(out).map_err(|e| format!("{}: {e}", out.display()))?;
    let mut w = BufWriter::new(f);
    let io = |e: std::io::Error| format!("{}: {e}", out.display());
    w.write_all(&h).map_err(io)?;
    for (_, d) in &secs {
        w.write_all(d).map_err(io)?;
    }
    w.flush().map_err(io)?;
    Ok(entries.len())
}

/// A synthetic index of `n` entries for tests and timing: names from a small syllable set, positions spread over
/// `bbox`, kinds by a fixed mix. Deterministic.
pub fn synthetic(n: usize, bbox: Bbox, out: &Path) -> Result<usize, String> {
    const SYL: [&str; 24] = [
        "ka", "ra", "ma", "na", "ti", "lo", "su", "ve", "ga", "pur", "nag", "halli", "pet", "road", "cir", "bha", "dha", "nil", "ay", "pal", "ku", "man", "hos", "ur",
    ];
    let mut s: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut rnd = move || {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        s
    };
    let mut els: Vec<Element> = Vec::with_capacity(n);
    let tagsets: [&[(&str, &str)]; 8] = [
        &[("amenity", "restaurant")],
        &[("amenity", "fuel")],
        &[("amenity", "atm")],
        &[("shop", "supermarket")],
        &[("amenity", "cafe")],
        &[("amenity", "bank")], // (places are few in real data; the locality search is quadratic in their density)
        &[("amenity", "pharmacy")],
        &[("tourism", "hotel")],
    ];
    for i in 0..n {
        let r = rnd();
        let name: String = (0..2 + (r % 3)).map(|k| SYL[((r >> (8 + k * 5)) % 24) as usize]).collect::<Vec<_>>().join("");
        let name = format!("{}{} {}", name[..1].to_uppercase(), &name[1..], SYL[((r >> 40) % 24) as usize]);
        let lat = bbox.south + (bbox.north - bbox.south) * ((rnd() % 1_000_000) as f64 / 1e6);
        let lon = bbox.west + (bbox.east - bbox.west) * ((rnd() % 1_000_000) as f64 / 1e6);
        let mut tags: Tags = tagsets[(r >> 50) as usize % 8].iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        tags.push(("name".into(), name));
        els.push(Element::Node { id: i as i64 + 1, lat, lon, tags });
    }
    build_from(&mut els, out, bbox, &mut |_| {})
}
