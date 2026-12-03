// SPDX-License-Identifier: GPL-3.0-or-later
//! The reader and query engine over `search.oas` (layout in format.rs). Std only. Every read is bounds-checked and
//! bounded in size; a damaged or hostile file gives errors from `open` or fewer hits, never a panic or a huge allocation.

use crate::format::*;
use crate::kinds::{self, COORDINATE, KIND_COUNT, KINDS};
use crate::text;
use oneauto_navtypes::{Bbox, LatLon};
use std::path::Path;

/// One search result.
#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    pub name: String,
    /// One of the strings in [`kinds::KINDS`], or "coordinate" for typed coordinates.
    pub kind: String,
    pub pos: LatLon,
    pub detail: Option<String>,
    /// Higher is better; only meaningful within one result list.
    pub score: f32,
}

#[derive(Clone, Copy, Default)]
struct Sec {
    off: u64,
    len: u64,
}

#[derive(Clone, Copy)]
struct Entry {
    name: u32,
    alias: u32,
    detail: u32,
    lat: i32,
    lon: i32,
    kind: u8,
}

#[derive(Clone, Copy)]
struct Tok {
    str_off: u32,
    post_off: u32,
    count: u32,
    len: u16,
}

pub struct Index {
    src: Source,
    bbox: Bbox,
    count: u64,
    sec: [Sec; 6],
    kinds: [(u32, u32); KIND_COUNT],
    ntok: u64,
}

// Query bounds: what one query may read, whatever the file holds.
const PREFIX_SCAN: u64 = 4096; // dictionary records looked at for one prefix word
const TYPO_SCAN: u64 = 20_000; // dictionary records looked at for one typo word
const POSTING_CAP: usize = 30_000; // posting ids decoded for the driving word
const VERIFY_CAP: usize = 5_000; // candidates whose names are read
const SMALL_SLICE: u32 = 4_000; // a kind this small is read whole for nearest-first
const BOX_SCAN: usize = 20_000; // entries read per box of cells
const MAX_LIMIT: usize = 200;

impl Index {
    pub fn open(path: &Path) -> Result<Index, String> {
        let f = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        Index::from_source(Source::File(f))
    }

    /// An index over bytes in memory (tests, tiny packs).
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Index, String> {
        Index::from_source(Source::Mem(bytes))
    }

    fn from_source(src: Source) -> Result<Index, String> {
        let flen = src.len().map_err(|e| e.to_string())?;
        if flen < HEADER_FIXED as u64 {
            return Err("search index: file shorter than its header".into());
        }
        let mut h = [0u8; HEADER_FIXED];
        if !src.read_at(0, &mut h) {
            return Err("search index: unreadable header".into());
        }
        if &h[0..8] != MAGIC {
            return Err("search index: bad magic".into());
        }
        let version = u32_at(&h, 8);
        if version != VERSION {
            return Err(format!("search index: version {version} (this build reads {VERSION})"));
        }
        if u32_at(&h, 12) != 0 || u32_at(&h, 44) != 0 {
            return Err("search index: unknown flags".into());
        }
        let bb = |o: usize| from_fp(i32_at(&h, o));
        let bbox = Bbox { west: bb(16), south: bb(20), east: bb(24), north: bb(28) };
        if !(bbox.south >= -90.0 && bbox.north <= 90.0 && bbox.west >= -180.0 && bbox.east <= 180.0 && bbox.west <= bbox.east && bbox.south <= bbox.north) {
            return Err("search index: bad bounding box".into());
        }
        let count = u64_at(&h, 32);
        if count >= NONE as u64 {
            return Err("search index: too many entries".into());
        }
        let nsec = u32_at(&h, 40);
        if !(SECTION_IDS.len() as u32..=MAX_SECTIONS).contains(&nsec) {
            return Err("search index: bad section count".into());
        }
        let mut table = vec![0u8; nsec as usize * SECTION_REC];
        if !src.read_at(HEADER_FIXED as u64, &mut table) {
            return Err("search index: truncated section table".into());
        }
        let mut sec = [Sec::default(); 6];
        let mut seen = [false; 6];
        for i in 0..nsec as usize {
            let r = &table[i * SECTION_REC..];
            let (id, rsv, off, len) = (u32_at(r, 0), u32_at(r, 4), u64_at(r, 8), u64_at(r, 16));
            let slot = SECTION_IDS.iter().position(|&s| s == id).ok_or_else(|| format!("search index: unknown section {id}"))?;
            if rsv != 0 || seen[slot] {
                return Err("search index: bad or repeated section".into());
            }
            let end = off.checked_add(len).ok_or("search index: section overflows")?;
            if end > flen || off < HEADER_FIXED as u64 + table.len() as u64 {
                return Err(format!("search index: section {id} outside the file"));
            }
            seen[slot] = true;
            sec[slot] = Sec { off, len };
        }
        if seen.iter().any(|s| !s) {
            return Err("search index: a section is missing".into());
        }
        let [strings, entries, kinds_sec, tokens, tokstr, postings] = sec;
        if entries.len != count * ENTRY_SIZE {
            return Err("search index: entries section does not match the count".into());
        }
        if kinds_sec.len != KIND_COUNT as u64 * KIND_REC || tokens.len % TOKEN_SIZE != 0 {
            return Err("search index: bad kind or token table size".into());
        }
        if [strings.len, tokstr.len, postings.len].iter().any(|&l| l > NONE as u64) || tokens.len / TOKEN_SIZE > NONE as u64 {
            return Err("search index: a section is beyond 4 GiB".into());
        }
        let mut kb = vec![0u8; KIND_COUNT * KIND_REC as usize];
        if !src.read_at(kinds_sec.off, &mut kb) {
            return Err("search index: unreadable kind table".into());
        }
        let mut kinds = [(0u32, 0u32); KIND_COUNT];
        let mut next = 0u64;
        for (k, slot) in kinds.iter_mut().enumerate() {
            let (s, c) = (u32_at(&kb, k * 8), u32_at(&kb, k * 8 + 4));
            if s as u64 != next {
                return Err("search index: kind slices are not contiguous".into());
            }
            next += c as u64;
            *slot = (s, c);
        }
        if next != count {
            return Err("search index: kind slices do not cover the entries".into());
        }
        Ok(Index { src, bbox, count, sec, kinds, ntok: tokens.len / TOKEN_SIZE })
    }

    pub fn bbox(&self) -> Bbox {
        self.bbox
    }

    pub fn len(&self) -> usize {
        self.count as usize
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    // ---- bounded reads ----

    fn entry(&self, id: u64) -> Option<Entry> {
        if id >= self.count {
            return None;
        }
        let mut b = [0u8; ENTRY_SIZE as usize];
        if !self.src.read_at(self.sec[1].off + id * ENTRY_SIZE, &mut b) {
            return None;
        }
        Some(Entry { name: u32_at(&b, 0), alias: u32_at(&b, 4), detail: u32_at(&b, 8), lat: i32_at(&b, 12), lon: i32_at(&b, 16), kind: b[20] })
    }

    fn string(&self, off: u32) -> Option<String> {
        if off == NONE {
            return None;
        }
        let s = self.sec[0];
        let off = off as u64;
        if off + 2 > s.len {
            return None;
        }
        let avail = (s.len - off).min(2 + MAX_STRING as u64) as usize;
        let mut buf = [0u8; 258];
        let n = avail.min(buf.len());
        if !self.src.read_at(s.off + off, &mut buf[..n]) {
            return None;
        }
        let l = u16_at(&buf, 0) as usize;
        if l > MAX_STRING || 2 + l > avail {
            return None;
        }
        if 2 + l <= n {
            return String::from_utf8(buf[2..2 + l].to_vec()).ok();
        }
        let mut v = vec![0u8; l];
        if !self.src.read_at(s.off + off + 2, &mut v) {
            return None;
        }
        String::from_utf8(v).ok()
    }

    fn tok(&self, i: u64) -> Option<Tok> {
        if i >= self.ntok {
            return None;
        }
        let mut b = [0u8; TOKEN_SIZE as usize];
        if !self.src.read_at(self.sec[3].off + i * TOKEN_SIZE, &mut b) {
            return None;
        }
        let t = Tok { str_off: u32_at(&b, 0), post_off: u32_at(&b, 4), count: u32_at(&b, 8), len: u16_at(&b, 12) };
        (t.len as usize <= text::MAX_TOKEN && t.str_off as u64 + t.len as u64 <= self.sec[4].len).then_some(t)
    }

    fn tok_bytes<'b>(&self, t: &Tok, buf: &'b mut [u8; text::MAX_TOKEN]) -> Option<&'b [u8]> {
        let b = &mut buf[..t.len as usize];
        self.src.read_at(self.sec[4].off + t.str_off as u64, b).then_some(&*b)
    }

    /// Index of the first token not below `w`.
    fn lower_bound(&self, w: &[u8]) -> u64 {
        let (mut lo, mut hi) = (0, self.ntok);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let mut buf = [0u8; text::MAX_TOKEN];
            let below = self.tok(mid).and_then(|t| self.tok_bytes(&t, &mut buf).map(|b| b < w)).unwrap_or(false);
            if below {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    }

    /// Up to `max` entry ids of a token's posting list.
    fn postings(&self, t: &Tok, max: usize, out: &mut Vec<(u32, f32)>, q: f32) {
        let p = self.sec[5];
        let want = (t.count as usize).min(max);
        let avail = p.len.saturating_sub(t.post_off as u64);
        let n = (want as u64 * 5).min(avail) as usize;
        let mut b = vec![0u8; n];
        if !self.src.read_at(p.off + t.post_off as u64, &mut b) {
            return;
        }
        let (mut pos, mut id) = (0usize, 0u64);
        for _ in 0..want {
            let Some(d) = get_varint(&b, &mut pos) else { break };
            id += d as u64;
            if id < self.count {
                out.push((id as u32, q));
            }
        }
    }

    // ---- full validation, for tools (reads the whole file) ----

    /// Walks every entry, string, token and posting list; the first inconsistency is the error.
    pub fn verify(&self) -> Result<(), String> {
        let mut last = (0u8, 0u32);
        for k in 0..KIND_COUNT {
            let (s, c) = self.kinds[k];
            for id in s as u64..s as u64 + c as u64 {
                let e = self.entry(id).ok_or("entry unreadable")?;
                if e.kind as usize != k {
                    return Err(format!("entry {id}: kind {} in the slice of kind {k}", e.kind));
                }
                let key = cell_key(e.lat, e.lon);
                if (e.kind, key) < last {
                    return Err(format!("entry {id}: out of order"));
                }
                last = (e.kind, key);
                if e.name == NONE || self.string(e.name).is_none() || (e.alias != NONE && self.string(e.alias).is_none()) || (e.detail != NONE && self.string(e.detail).is_none()) {
                    return Err(format!("entry {id}: bad string"));
                }
            }
        }
        let mut prev: Option<Vec<u8>> = None;
        let mut sink = Vec::new();
        for i in 0..self.ntok {
            let t = self.tok(i).ok_or_else(|| format!("token {i}: bad record"))?;
            let mut buf = [0u8; text::MAX_TOKEN];
            let s = self.tok_bytes(&t, &mut buf).ok_or("token string unreadable")?.to_vec();
            if prev.as_ref().is_some_and(|p| *p >= s) {
                return Err(format!("token {i}: not sorted"));
            }
            prev = Some(s);
            sink.clear();
            self.postings(&t, t.count as usize, &mut sink, 0.0);
            if sink.len() != t.count as usize {
                return Err(format!("token {i}: damaged posting list"));
            }
        }
        Ok(())
    }

    // ---- queries ----

    /// Places matching `text`: coordinates, a category (petrol, atm, hospital, ...) nearest first, or words (all must
    /// match, the last as a prefix, one typo allowed in words of 5+ letters), best first.
    pub fn query(&self, text: &str, near: Option<LatLon>, limit: usize) -> Vec<Hit> {
        let limit = limit.min(MAX_LIMIT);
        if limit == 0 {
            return Vec::new();
        }
        if let Some(c) = parse_coordinate(text) {
            return vec![c];
        }
        let words = text::tokens(text);
        if words.is_empty() {
            return Vec::new();
        }
        let mut hits = Vec::new();
        if let Some(codes) = kinds::category(&words) {
            for c in codes {
                hits.extend(self.nearest(c, near, limit));
            }
            if near.is_some() {
                hits.sort_by(|a, b| b.score.total_cmp(&a.score));
            }
        }
        if hits.len() < limit {
            hits.extend(self.text_search(&words, near, limit));
        }
        dedup(hits, limit)
    }

    fn resolve(&self, w: &str, last: bool) -> Word {
        let nchars = w.chars().count();
        let mut word = Word { text: w.to_string(), prefix: last && nchars >= 2, typo: false, toks: Vec::new() };
        let lb = self.lower_bound(w.as_bytes());
        let mut buf = [0u8; text::MAX_TOKEN];
        let mut i = lb;
        while i < self.ntok && i - lb < if word.prefix { PREFIX_SCAN } else { 1 } {
            let Some(t) = self.tok(i) else { break };
            let Some(b) = self.tok_bytes(&t, &mut buf) else { break };
            if !b.starts_with(w.as_bytes()) {
                break;
            }
            word.toks.push((t, if b.len() == w.len() { 1.0 } else { 0.7 }));
            i += 1;
        }
        // The most common tokens first, as many as the posting budget covers.
        word.toks.sort_by_key(|t| std::cmp::Reverse(t.0.count));
        let mut sum = 0usize;
        word.toks.retain(|(t, _)| {
            let keep = sum < POSTING_CAP;
            sum += t.count as usize;
            keep
        });
        if word.toks.is_empty() && nchars >= 5 {
            // One edit: tokens that start like the word (a typo in the first two letters is not found).
            word.typo = true;
            let head: String = w.chars().take(2).collect();
            let start = self.lower_bound(head.as_bytes());
            let mut i = start;
            while i < self.ntok && i - start < TYPO_SCAN {
                let Some(t) = self.tok(i) else { break };
                let Some(b) = self.tok_bytes(&t, &mut buf) else { break };
                if !b.starts_with(head.as_bytes()) {
                    break;
                }
                if b.len().abs_diff(w.len()) <= 2 && std::str::from_utf8(b).is_ok_and(|s| text::within_one_edit(s, w)) {
                    word.toks.push((t, 0.4));
                }
                i += 1;
            }
        }
        word
    }

    fn text_search(&self, words: &[String], near: Option<LatLon>, limit: usize) -> Vec<Hit> {
        let rs: Vec<Word> = words.iter().enumerate().map(|(i, w)| self.resolve(w, i + 1 == words.len())).collect();
        // The rarest word that is in the dictionary drives; the others are checked on the entries it finds. A word that
        // is not in the dictionary at all (a locality named only in the detail) can only be checked. When the rarest
        // finds nothing (its entry is the locality, say) the next rarest is tried, at most three.
        let mut drivers: Vec<&Word> = rs.iter().filter(|w| !w.toks.is_empty()).collect();
        drivers.sort_by_key(|w| w.toks.iter().map(|t| t.0.count as u64).sum::<u64>());
        for driver in drivers.into_iter().take(3) {
            let out = self.drive(driver, &rs, near, limit);
            if !out.is_empty() {
                return out;
            }
        }
        Vec::new()
    }

    fn drive(&self, driver: &Word, rs: &[Word], near: Option<LatLon>, limit: usize) -> Vec<Hit> {
        let words = rs.len();
        let mut cand: Vec<(u32, f32)> = Vec::new();
        for (t, q) in &driver.toks {
            if cand.len() >= POSTING_CAP {
                break;
            }
            self.postings(t, POSTING_CAP - cand.len(), &mut cand, *q);
        }
        cand.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.total_cmp(&a.1)));
        cand.dedup_by_key(|c| c.0);
        // Cheap order first (match of the driving word, kind, distance), then names are read in that order.
        let mut ranked: Vec<(f32, u32, Entry)> = cand
            .iter()
            .filter_map(|&(id, q)| {
                let e = self.entry(id as u64)?;
                if e.kind as usize >= KIND_COUNT {
                    return None;
                }
                Some((q * 3.0 + importance(e.kind) * 2.0 + near_term(near, &e), id, e))
            })
            .collect();
        ranked.sort_by(|a, b| b.0.total_cmp(&a.0));
        let want = (limit * 4).max(40);
        let mut out = Vec::new();
        for (_, _, e) in ranked.iter().take(VERIFY_CAP) {
            if out.len() >= want {
                break;
            }
            let Some(name) = self.string(e.name) else { continue };
            let alias = self.string(e.alias);
            let detail = self.string(e.detail);
            let nt = text::tokens(&format!("{name} {}", alias.as_deref().unwrap_or("")));
            let dt = detail.as_deref().map(text::tokens).unwrap_or_default();
            let mut total = 0.0;
            let mut full = nt.len() >= words;
            let mut ok = true;
            for w in rs {
                let (qn, qd) = (best(w, &nt), best(w, &dt) * 0.5);
                let q = qn.max(qd);
                if q <= 0.0 {
                    ok = false;
                    break;
                }
                full &= qn >= 1.0;
                total += q;
            }
            if !ok {
                continue;
            }
            let m = total / words as f32;
            let bonus = if full && nt.len() == words { 1.0 } else { 0.0 };
            let score = m * 3.0 + bonus + importance(e.kind) * 2.0 + near_term(near, e);
            out.push(self.hit(e, name, detail, score));
        }
        out.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.name.cmp(&b.name)));
        out
    }

    fn hit(&self, e: &Entry, name: String, detail: Option<String>, score: f32) -> Hit {
        Hit {
            name,
            kind: KINDS.get(e.kind as usize).map_or("unknown", |k| k.0).to_string(),
            pos: LatLon::new(from_fp(e.lat), from_fp(e.lon)),
            detail,
            score,
        }
    }

    /// Entries of one kind, nearest first when `near` is given (else the file's order).
    fn nearest(&self, code: u8, near: Option<LatLon>, limit: usize) -> Vec<Hit> {
        let Some(&(start, count)) = self.kinds.get(code as usize) else { return Vec::new() };
        let make = |e: Entry, d: Option<f64>| -> Option<Hit> {
            if e.kind != code {
                return None;
            }
            let name = self.string(e.name)?;
            let score = 10.0 + d.map_or(0.0, |d| 1.0 / (1.0 + d as f32 / 1000.0));
            Some(self.hit(&e, name, self.string(e.detail), score))
        };
        let Some(near) = near else {
            return (0..(count as u64).min(limit as u64)).filter_map(|i| make(self.entry(start as u64 + i)?, None)).collect();
        };
        let dist = |e: &Entry| near.distance_m(LatLon::new(from_fp(e.lat), from_fp(e.lon)));
        let mut found: Vec<(f64, Entry)> = Vec::new();
        if count <= SMALL_SLICE {
            found = (0..count as u64).filter_map(|i| self.entry(start as u64 + i)).map(|e| (dist(&e), e)).collect();
        } else {
            let (cy0, cx0) = cell_of(to_fp(near.lat), to_fp(near.lon));
            let mut r = 1u32;
            loop {
                found.clear();
                let reach = r as f64 * (CELL as f64 / 1e7) * 111_195.0 * near.lat.to_radians().cos().abs().max(0.2);
                for cy in cy0.saturating_sub(r)..=(cy0 + r).min(65_535) {
                    let lo = (cy << 16) | cx0.saturating_sub(r);
                    let hi = (cy << 16) | (cx0 + r).min(65_535);
                    let mut i = self.first_cell_at_or_after(start, count, lo);
                    while i < count as u64 && found.len() < BOX_SCAN {
                        let Some(e) = self.entry(start as u64 + i) else { break };
                        if cell_key(e.lat, e.lon) > hi {
                            break;
                        }
                        found.push((dist(&e), e));
                        i += 1;
                    }
                }
                found.sort_by(|a, b| a.0.total_cmp(&b.0));
                let inside = found.iter().take_while(|f| f.0 <= reach).count();
                if inside >= limit || r >= 64 {
                    break;
                }
                r *= 2;
            }
        }
        found.sort_by(|a, b| a.0.total_cmp(&b.0));
        found.into_iter().take(limit).filter_map(|(d, e)| make(e, Some(d))).collect()
    }

    /// First position within a kind's slice whose cell key is at least `key`.
    fn first_cell_at_or_after(&self, start: u32, count: u32, key: u32) -> u64 {
        let (mut lo, mut hi) = (0u64, count as u64);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let below = self.entry(start as u64 + mid).is_some_and(|e| cell_key(e.lat, e.lon) < key);
            if below {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    }
}

struct Word {
    text: String,
    prefix: bool,
    typo: bool,
    toks: Vec<(Tok, f32)>,
}

/// How well `w` matches the best of `tokens`: 1 exact, 0.7 prefix (last word), 0.4 one typo, 0 none.
fn best(w: &Word, tokens: &[String]) -> f32 {
    let mut q = 0.0f32;
    for t in tokens {
        let m = if *t == w.text {
            1.0
        } else if w.prefix && t.starts_with(&w.text) {
            0.7
        } else if w.typo && t.len().abs_diff(w.text.len()) <= 2 && text::within_one_edit(t, &w.text) {
            0.4
        } else {
            0.0
        };
        q = q.max(m);
    }
    q
}

fn importance(kind: u8) -> f32 {
    KINDS.get(kind as usize).map_or(0.0, |k| k.1)
}

fn near_term(near: Option<LatLon>, e: &Entry) -> f32 {
    near.map_or(0.0, |n| {
        let km = n.distance_m(LatLon::new(from_fp(e.lat), from_fp(e.lon))) / 1000.0;
        2.0 / (1.0 + km as f32 / 10.0)
    })
}

/// Drops a hit with the same normalised name and kind as a better one within 300 m (5 km for places and roads).
fn dedup(hits: Vec<Hit>, limit: usize) -> Vec<Hit> {
    let mut out: Vec<(Hit, String)> = Vec::new();
    for h in hits {
        let key = text::tokens(&h.name).join(" ");
        let reach = if matches!(h.kind.as_str(), "road" | "city" | "town" | "village" | "suburb" | "neighbourhood" | "state" | "district") { 5000.0 } else { 300.0 };
        if out.iter().any(|(o, k)| *k == key && o.kind == h.kind && o.pos.distance_m(h.pos) < reach) {
            continue;
        }
        out.push((h, key));
        if out.len() >= limit {
            break;
        }
    }
    out.into_iter().map(|(h, _)| h).collect()
}

/// "12.9716, 77.5946", "12.9716 77.5946", "N12.97 E77.59", "12.97N 77.59E", with or without degree signs.
pub fn parse_coordinate(s: &str) -> Option<Hit> {
    #[derive(Clone, Copy)]
    enum P {
        L(char),
        N(f64),
    }
    let cs: Vec<char> = s.trim().chars().collect();
    if cs.is_empty() || cs.len() > 64 {
        return None;
    }
    let mut parts = Vec::new();
    let mut i = 0;
    while i < cs.len() {
        let c = cs[i];
        if c.is_ascii_digit() || ((c == '-' || c == '+' || c == '.') && cs.get(i + 1).is_some_and(|d| d.is_ascii_digit() || *d == '.')) {
            let st = i;
            i += 1;
            while i < cs.len() && (cs[i].is_ascii_digit() || cs[i] == '.') {
                i += 1;
            }
            parts.push(P::N(cs[st..i].iter().collect::<String>().parse().ok()?));
        } else if matches!(c.to_ascii_uppercase(), 'N' | 'S' | 'E' | 'W') {
            parts.push(P::L(c.to_ascii_uppercase()));
            i += 1;
        } else if c == ',' || c == '°' || c == ' ' || c == '\u{2019}' || c == ';' {
            i += 1;
        } else {
            return None;
        }
    }
    let decimal = s.contains('.');
    let (a, b, la, lb) = match parts.as_slice() {
        [P::N(a), P::N(b)] if decimal => (*a, *b, None, None),
        [P::L(x), P::N(a), P::L(y), P::N(b)] => (*a, *b, Some(*x), Some(*y)),
        [P::N(a), P::L(x), P::N(b), P::L(y)] => (*a, *b, Some(*x), Some(*y)),
        _ => return None,
    };
    let signed = |v: f64, l: Option<char>| if matches!(l, Some('S' | 'W')) { -v.abs() } else { v };
    let (mut lat, mut lon) = (signed(a, la), signed(b, lb));
    if matches!(la, Some('E' | 'W')) && matches!(lb, Some('N' | 'S')) {
        std::mem::swap(&mut lat, &mut lon);
    } else if la.is_some() && (matches!(la, Some('E' | 'W')) == matches!(lb, Some('E' | 'W'))) {
        return None;
    }
    if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
        return None;
    }
    Some(Hit { name: format!("{lat:.4}, {lon:.4}"), kind: COORDINATE.into(), pos: LatLon::new(lat, lon), detail: None, score: 100.0 })
}
