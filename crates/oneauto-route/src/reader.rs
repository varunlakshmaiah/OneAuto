// SPDX-License-Identifier: GPL-3.0-or-later
//! `Graph::open`: bounded, validated random reads of a `route.oar`, the transition costs and the snapper.
//! Nothing here allocates by a count read from the file (a polyline or a degree beyond a fixed cap is "damaged").

use crate::format::*;
use oneauto_navtypes::{Bbox, LatLon};
use std::collections::HashSet;
use std::fs::File;
use std::io;
use std::path::Path;
use std::sync::Mutex;

/// A read hit damaged data (out of range index, short read). Never a panic.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Bad;
pub(crate) type R<T> = Result<T, Bad>;

/// Where the bytes come from: a memory slice (also a memory-mapped one: any `AsRef<[u8]>`) or a file read with pread.
type Slot = Option<(u64, Box<[u8]>)>;

#[allow(clippy::len_without_is_empty)] // a source is never asked whether it is empty
pub trait ByteSource: Send + Sync {
    fn len(&self) -> u64;
    fn read_at(&self, off: u64, buf: &mut [u8]) -> io::Result<()>;
}

impl<T: AsRef<[u8]> + Send + Sync> ByteSource for T {
    fn len(&self) -> u64 {
        self.as_ref().len() as u64
    }
    fn read_at(&self, off: u64, buf: &mut [u8]) -> io::Result<()> {
        let s = self.as_ref();
        let end = off.checked_add(buf.len()).filter(|&e| e <= s.len() as u64);
        let end = end.ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof))?;
        buf.copy_from_slice(&s[off as usize..end as usize]);
        Ok(())
    }
}

const PAGE: u64 = 4096;

/// A file read with `pread` through a direct-mapped cache of 4 KiB pages (bounded: `pages` x 4 KiB).
pub struct FileSource {
    file: File,
    len: u64,
    cache: Mutex<Vec<Slot>>,
}

impl FileSource {
    pub fn open(path: &Path, pages: usize) -> io::Result<FileSource> {
        let file = File::open(path)?;
        let len = file.metadata()?.len();
        Ok(FileSource { file, len, cache: Mutex::new(vec![None; pages.clamp(16, 1 << 20)]) })
    }
}

impl ByteSource for FileSource {
    fn len(&self) -> u64 {
        self.len
    }
    fn read_at(&self, off: u64, buf: &mut [u8]) -> io::Result<()> {
        use std::os::unix::fs::FileExt;
        let end = off.checked_add(buf.len()).filter(|&e| e <= self.len);
        let end = end.ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof))?;
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        let slots = cache.len() as u64;
        let mut pos = off;
        while pos < end {
            let page = pos / PAGE;
            let slot = (page.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 32) % slots;
            let hit = matches!(&cache[slot as usize], Some((p, _)) if *p == page);
            if !hit {
                let n = (self.len - page * PAGE).min(PAGE) as usize;
                let mut b = vec![0u8; n].into_boxed_slice();
                self.file.read_exact_at(&mut b, page * PAGE)?;
                cache[slot as usize] = Some((page, b));
            }
            let Some((_, data)) = &cache[slot as usize] else { return Err(io::ErrorKind::Other.into()) };
            let data: &[u8] = data;
            let from = (pos - page * PAGE) as usize;
            let take = ((end - pos) as usize).min(data.len() - from);
            let dst = (pos - off) as usize;
            buf[dst..dst + take].copy_from_slice(&data[from..from + take]);
            pos += take as u64;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Seg {
    pub a: u32,
    pub b: u32,
    pub len_dm: u32,
    pub name: u32,
    pub geom: u32,
    pub speed: u8,
    /// Posted limit km/h, 0 unknown.
    pub limit: u8,
    #[allow(dead_code)] // in the format (docs), for tools; the router does not need it
    pub class: u8,
    pub flags: u8,
}

impl Seg {
    pub fn usable(&self, dir: u32) -> bool {
        self.flags & if dir == 0 { F_FWD } else { F_BWD } != 0
    }
    pub fn time_cs(&self) -> u32 {
        edge_time_cs(self.len_dm, self.speed)
    }
}

/// A snapped position on a road segment.
#[derive(Clone, Debug)]
pub struct Snap {
    pub point: LatLon,
    /// The road segment (a stretch between two junctions) and the position along its stored a-to-b polyline, 0..1.
    pub seg: u32,
    pub frac: f64,
    pub dist_m: f64,
    /// Which directions of the segment may be used from here (the heading filter applied).
    pub fwd: bool,
    pub bwd: bool,
    pub street: Option<String>,
    /// The posted speed limit of the road here, km/h.
    pub limit_kmh: Option<u16>,
}

/// An open `route.oar`.
pub struct Graph {
    pub(crate) src: Box<dyn ByteSource>,
    sec: [(u64, u64); N_SECTIONS],
    hash: [u64; N_SECTIONS],
    pub(crate) flags: u32,
    bbox: Bbox,
    pub(crate) n_nodes: u32,
    pub(crate) n_segs: u32,
    grid_cols: u32,
    grid_rows: u32,
    cell_e7: u32,
    n_geom: u64,
    n_names: u32,
    n_restr: u64,
    n_adj: u64,
    pub(crate) n_up: u64,
    pub(crate) n_down: u64,
}

const MAX_POLY: u64 = 100_000;
const MAX_DEGREE: u64 = 4096;
pub const MAX_SNAP_M: f64 = 2000.0;

fn le32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}
fn le64(b: &[u8], o: usize) -> u64 {
    let mut x = [0u8; 8];
    x.copy_from_slice(&b[o..o + 8]);
    u64::from_le_bytes(x)
}

impl Graph {
    pub fn open(path: &Path) -> Result<Graph, String> {
        let s = FileSource::open(path, 2048).map_err(|e| format!("{}: {e}", path.display()))?;
        Graph::from_source(Box::new(s))
    }

    pub fn from_bytes(bytes: Vec<u8>) -> Result<Graph, String> {
        Graph::from_source(Box::new(bytes))
    }

    /// Validates the header, the section table and every section's size against the counts; reads O(1) bytes per
    /// section, never the data. Values inside sections are checked as they are used (`verify` checks them all).
    pub fn from_source(src: Box<dyn ByteSource>) -> Result<Graph, String> {
        let file_len = src.len();
        if file_len < HEADER_LEN as u64 {
            return Err("too short for a route.oar header".into());
        }
        let mut h = [0u8; HEADER_LEN];
        src.read_at(0, &mut h).map_err(|e| e.to_string())?;
        if &h[0..8] != MAGIC {
            return Err("not a route.oar (bad magic)".into());
        }
        if !(MIN_VERSION..=VERSION).contains(&le32(&h, 8)) {
            return Err(format!("unsupported route.oar version {}", le32(&h, 8)));
        }
        if le64(&h, 88) != fnv64(&h[..88], FNV_START) {
            return Err("damaged header (checksum)".into());
        }
        if le64(&h, 56) != file_len {
            return Err("file length differs from the header (truncated or extended)".into());
        }
        let flags = le32(&h, 12);
        let ix = |o: usize| le32(&h, o) as i32;
        let bbox_e7 = (ix(16), ix(20), ix(24), ix(28));
        let (w, s, e, n) = bbox_e7;
        if !(w < e && s < n && w >= -1_800_000_000 && e <= 1_800_000_000 && s >= -900_000_000 && n <= 900_000_000) {
            return Err("bad bounding box".into());
        }
        let (n_nodes, n_segs) = (le32(&h, 32), le32(&h, 36));
        let (cols, rows, cell) = (le32(&h, 40), le32(&h, 44), le32(&h, 48));
        let n_sec = le32(&h, 52);
        if n_nodes >= 1 << 31 || n_segs >= 1 << 30 || n_sec > MAX_SECTIONS || cell == 0 {
            return Err("implausible counts in the header".into());
        }
        let table_end = HEADER_LEN as u64 + n_sec as u64 * SEC_ENTRY_LEN as u64;
        if table_end > file_len {
            return Err("section table beyond the file".into());
        }
        let mut sec = [(0u64, 0u64); N_SECTIONS];
        let mut hash = [0u64; N_SECTIONS];
        let mut seen = [false; N_SECTIONS];
        for i in 0..n_sec as u64 {
            let mut t = [0u8; SEC_ENTRY_LEN];
            src.read_at(HEADER_LEN as u64 + i * SEC_ENTRY_LEN as u64, &mut t).map_err(|e| e.to_string())?;
            let id = le32(&t, 0) as usize;
            let (off, len) = (le64(&t, 8), le64(&t, 16));
            if id == 0 || id >= N_SECTIONS || seen[id] {
                return Err(format!("bad or repeated section id {id}"));
            }
            let end = off.checked_add(len).ok_or("section offset overflow")?;
            if off < table_end || end > file_len {
                return Err(format!("section {id} outside the file"));
            }
            seen[id] = true;
            sec[id] = (off, len);
            hash[id] = le64(&t, 24);
        }
        if let Some(missing) = (1..N_SECTIONS).find(|&i| !seen[i]) {
            return Err(format!("section {missing} missing"));
        }
        let cells = (cols as u64).checked_mul(rows as u64).filter(|&c| c <= 1 << 28).ok_or("grid too large")?;
        let nn = n_nodes as u64;
        let ne = n_segs as u64 * 2;
        let l = |id: u32| sec[id as usize].1;
        let mut bad = Vec::new();
        let mut chk = |ok: bool, what: &str| {
            if !ok {
                bad.push(what.to_string())
            }
        };
        chk(l(S_NODES) == nn * 8, "nodes size");
        chk(l(S_NODE_FLAGS) == nn, "node flags size");
        chk(l(S_ADJ_OFF) == (nn + 1) * 4, "adjacency offsets size");
        chk(l(S_ADJ) % 4 == 0, "adjacency size");
        chk(l(S_SEGS) == n_segs as u64 * SEG_LEN, "segments size");
        chk(l(S_GEOM) % 8 == 0, "geometry size");
        chk(l(S_NAME_OFF) >= 4 && l(S_NAME_OFF) % 4 == 0, "name offsets size");
        chk(l(S_RESTR) % 8 == 0, "restrictions size");
        chk(l(S_UP_OFF) == (ne + 1) * 4 && l(S_DOWN_OFF) == (ne + 1) * 4, "hierarchy offsets size");
        chk(l(S_UP) % ARC_LEN == 0 && l(S_DOWN) % ARC_LEN == 0, "hierarchy arcs size");
        chk(l(S_RANK) == ne * 4, "rank size");
        chk(l(S_GRID_OFF) == (cells + 1) * 4, "grid offsets size");
        chk(l(S_GRID_ITEMS) % 4 == 0, "grid items size");
        if !bad.is_empty() {
            return Err(format!("section sizes disagree with the header: {}", bad.join(", ")));
        }
        let g = Graph {
            src,
            sec,
            hash,
            flags,
            bbox: Bbox { west: w as f64 * 1e-7, south: s as f64 * 1e-7, east: e as f64 * 1e-7, north: n as f64 * 1e-7 },
            n_nodes,
            n_segs,
            grid_cols: cols,
            grid_rows: rows,
            cell_e7: cell,
            n_geom: l(S_GEOM) / 8,
            n_names: (l(S_NAME_OFF) / 4 - 1) as u32,
            n_restr: l(S_RESTR) / 8,
            n_adj: l(S_ADJ) / 4,
            n_up: l(S_UP) / ARC_LEN,
            n_down: l(S_DOWN) / ARC_LEN,
        };
        // Each offset table starts at 0 and ends at the length of what it indexes.
        let ends = |id: u32, count_idx: u64, total: u64| -> R<bool> {
            Ok(g.u32_at(id, 0)? == 0 && g.u32_at(id, count_idx)? as u64 == total)
        };
        let ok = ends(S_ADJ_OFF, nn, g.n_adj).map_err(|_| "read error")?
            && ends(S_UP_OFF, ne, g.n_up).map_err(|_| "read error")?
            && ends(S_DOWN_OFF, ne, g.n_down).map_err(|_| "read error")?
            && ends(S_GRID_OFF, cells, l(S_GRID_ITEMS) / 4).map_err(|_| "read error")?
            && ends(S_NAME_OFF, g.n_names as u64, l(S_NAME_BYTES)).map_err(|_| "read error")?;
        if !ok {
            return Err("an offset table does not span its data".into());
        }
        Ok(g)
    }

    pub fn bbox(&self) -> Bbox {
        self.bbox
    }
    pub fn node_count(&self) -> u32 {
        self.n_nodes
    }
    pub fn segment_count(&self) -> u32 {
        self.n_segs
    }
    /// Number of directed edges (two per segment, some not drivable): the node set of the hierarchy.
    #[doc(hidden)]
    pub fn edge_count(&self) -> u32 {
        self.n_segs * 2
    }
    pub fn left_hand_traffic(&self) -> bool {
        self.flags & H_LEFT_HAND != 0
    }

    // ---- raw reads ----

    fn rd<const N: usize>(&self, id: u32, off: u64) -> R<[u8; N]> {
        let (so, sl) = self.sec[id as usize];
        let end = off.checked_add(N as u64).ok_or(Bad)?;
        if end > sl {
            return Err(Bad);
        }
        let mut b = [0u8; N];
        self.src.read_at(so + off, &mut b).map_err(|_| Bad)?;
        Ok(b)
    }
    pub(crate) fn u32_at(&self, id: u32, i: u64) -> R<u32> {
        Ok(u32::from_le_bytes(self.rd::<4>(id, i.checked_mul(4).ok_or(Bad)?)?))
    }
    fn pt_at(&self, id: u32, i: u64) -> R<(i32, i32)> {
        let b = self.rd::<8>(id, i.checked_mul(8).ok_or(Bad)?)?;
        Ok((i32::from_le_bytes([b[0], b[1], b[2], b[3]]), i32::from_le_bytes([b[4], b[5], b[6], b[7]])))
    }
    fn read_vec(&self, id: u32, off: u64, len: u64) -> R<Vec<u8>> {
        let (so, sl) = self.sec[id as usize];
        if off.checked_add(len).ok_or(Bad)? > sl || len > 1 << 24 {
            return Err(Bad);
        }
        let mut v = vec![0u8; len as usize];
        self.src.read_at(so + off, &mut v).map_err(|_| Bad)?;
        Ok(v)
    }

    pub(crate) fn node_pt(&self, n: u32) -> R<(i32, i32)> {
        if n >= self.n_nodes {
            return Err(Bad);
        }
        self.pt_at(S_NODES, n as u64)
    }
    pub(crate) fn node_flags(&self, n: u32) -> R<u8> {
        if n >= self.n_nodes {
            return Err(Bad);
        }
        Ok(self.rd::<1>(S_NODE_FLAGS, n as u64)?[0])
    }

    pub(crate) fn seg(&self, i: u32) -> R<Seg> {
        if i >= self.n_segs {
            return Err(Bad);
        }
        let b = self.rd::<24>(S_SEGS, i as u64 * SEG_LEN)?;
        let s = Seg {
            a: le32(&b, 0),
            b: le32(&b, 4),
            len_dm: le32(&b, 8),
            name: le32(&b, 12),
            geom: le32(&b, 16),
            speed: b[20],
            class: b[21],
            flags: b[22],
            limit: b[23],
        };
        if s.a >= self.n_nodes || s.b >= self.n_nodes {
            return Err(Bad);
        }
        Ok(s)
    }

    /// The polyline a to b: the two junctions and the shape points between.
    pub(crate) fn polyline(&self, i: u32, s: &Seg) -> R<Vec<(i32, i32)>> {
        let start = s.geom as u64;
        let end = if i + 1 < self.n_segs { self.seg(i + 1)?.geom as u64 } else { self.n_geom };
        if start > end || end > self.n_geom || end - start > MAX_POLY {
            return Err(Bad);
        }
        let mut v = Vec::with_capacity((end - start) as usize + 2);
        v.push(self.node_pt(s.a)?);
        let raw = self.read_vec(S_GEOM, start * 8, (end - start) * 8)?;
        for c in raw.as_chunks::<8>().0 {
            v.push((le32(c, 0) as i32, le32(c, 4) as i32));
        }
        v.push(self.node_pt(s.b)?);
        Ok(v)
    }

    /// The polyline in the travel direction of directed edge `e` (2 * segment + direction).
    pub(crate) fn edge_polyline(&self, e: u32) -> R<Vec<(i32, i32)>> {
        let i = e >> 1;
        let s = self.seg(i)?;
        let mut v = self.polyline(i, &s)?;
        if e & 1 == 1 {
            v.reverse();
        }
        Ok(v)
    }

    pub(crate) fn name(&self, id: u32) -> R<Option<String>> {
        if id == 0 {
            return Ok(None);
        }
        if id >= self.n_names {
            return Err(Bad);
        }
        let (a, b) = (self.u32_at(S_NAME_OFF, id as u64)? as u64, self.u32_at(S_NAME_OFF, id as u64 + 1)? as u64);
        if a > b || b - a > 1024 {
            return Err(Bad);
        }
        let v = self.read_vec(S_NAME_BYTES, a, b - a)?;
        Ok(Some(String::from_utf8_lossy(&v).into_owned()))
    }

    /// Edge `e` as (segment, tail node, head node); `None` when it cannot be driven.
    pub(crate) fn edge(&self, e: u32) -> R<Option<(Seg, u32, u32)>> {
        if e >= self.edge_count() {
            return Err(Bad);
        }
        let s = self.seg(e >> 1)?;
        let dir = e & 1;
        if !s.usable(dir) {
            return Ok(None);
        }
        Ok(Some(if dir == 0 { (s, s.a, s.b) } else { (s, s.b, s.a) }))
    }

    /// Directed edges leaving `node`, drivable or not.
    pub(crate) fn adj(&self, node: u32) -> R<Vec<u32>> {
        if node >= self.n_nodes {
            return Err(Bad);
        }
        let (a, b) = (self.u32_at(S_ADJ_OFF, node as u64)? as u64, self.u32_at(S_ADJ_OFF, node as u64 + 1)? as u64);
        if a > b || b > self.n_adj || b - a > MAX_DEGREE {
            return Err(Bad);
        }
        let raw = self.read_vec(S_ADJ, a * 4, (b - a) * 4)?;
        let v: Vec<u32> = raw.as_chunks::<4>().0.iter().map(|c| le32(c, 0)).collect();
        if v.iter().any(|&e| e >= self.edge_count()) {
            return Err(Bad);
        }
        Ok(v)
    }

    fn restricted(&self, e: u32, f: u32) -> R<bool> {
        let (mut lo, mut hi) = (0u64, self.n_restr);
        while lo < hi {
            let mid = (lo + hi) / 2;
            let k = (self.u32_at(S_RESTR, mid * 2)?, self.u32_at(S_RESTR, mid * 2 + 1)?);
            match k.cmp(&(e, f)) {
                std::cmp::Ordering::Equal => return Ok(true),
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
            }
        }
        Ok(false)
    }

    /// Cost in centiseconds of driving on from `e` into `f` at their shared junction (the turn penalty plus the whole
    /// of `f`), or `None` when it is not allowed (not adjacent, not drivable, restricted, a U-turn off a dead end).
    pub(crate) fn trans(&self, e: u32, f: u32) -> R<Option<u32>> {
        let (Some((_, _, he)), Some((sf, tf, _))) = (self.edge(e)?, self.edge(f)?) else { return Ok(None) };
        if he != tf || e == f {
            return Ok(None);
        }
        let uturn = f == e ^ 1;
        let degree = {
            let (a, b) = (self.u32_at(S_ADJ_OFF, he as u64)?, self.u32_at(S_ADJ_OFF, he as u64 + 1)?);
            b.checked_sub(a).ok_or(Bad)?
        };
        if uturn && degree != 1 {
            return Ok(None);
        }
        if self.restricted(e, f)? {
            return Ok(None);
        }
        let (se, _, _) = self.edge(e)?.ok_or(Bad)?;
        let (pe, pf) = (self.edge_polyline(e)?, self.edge_polyline(f)?);
        let at = *pe.last().ok_or(Bad)?;
        let ctx = TurnCtx {
            degree,
            signal: self.node_flags(he)? & N_SIGNAL != 0,
            left_hand: self.left_hand_traffic(),
            rb_in: se.flags & F_ROUNDABOUT != 0,
            rb_out: sf.flags & F_ROUNDABOUT != 0,
            uturn,
        };
        let p_in = pe[pe.len().saturating_sub(2)];
        let p_out = *pf.get(1).ok_or(Bad)?;
        let cs = turn_cost_cs(p_in, at, p_out, &ctx) as u64 + sf.time_cs() as u64;
        Ok(Some(cs.min(INF - 1) as u32))
    }

    /// The edges you can drive on to from `e` with their costs (the base graph, no hierarchy). For tests and tools.
    #[doc(hidden)]
    pub fn successors(&self, e: u32) -> Vec<(u32, u32)> {
        let go = || -> R<Vec<(u32, u32)>> {
            let Some((_, _, he)) = self.edge(e)? else { return Ok(vec![]) };
            let mut out = Vec::new();
            for f in self.adj(he)? {
                if let Some(c) = self.trans(e, f)? {
                    out.push((f, c));
                }
            }
            Ok(out)
        };
        go().unwrap_or_default()
    }

    #[doc(hidden)]
    pub fn edge_drivable(&self, e: u32) -> bool {
        matches!(self.edge(e), Ok(Some(_)))
    }

    #[doc(hidden)]
    pub fn edge_time_cs(&self, e: u32) -> u32 {
        self.edge(e).ok().flatten().map(|(s, _, _)| s.time_cs()).unwrap_or(0)
    }

    // ---- snapping ----

    /// The nearest drivable road within 2 km, preferring (when `heading` is given, degrees from north) directions
    /// that agree with it: a direction more than 100 degrees off is not offered, and disagreement costs up to 60 m.
    pub fn snap(&self, p: LatLon, heading: Option<f64>) -> Option<Snap> {
        self.snap_inner(p, heading).ok().flatten()
    }

    fn snap_inner(&self, p: LatLon, heading: Option<f64>) -> R<Option<Snap>> {
        if !p.lat.is_finite() || !p.lon.is_finite() {
            return Ok(None);
        }
        let margin = MAX_SNAP_M / 111_000.0 * 1.5;
        let bb = self.bbox;
        if p.lat < bb.south - margin || p.lat > bb.north + margin || p.lon < bb.west - margin || p.lon > bb.east + margin {
            return Ok(None);
        }
        let cell = self.cell_e7 as f64 * 1e-7;
        let cx = (((p.lon - bb.west) / cell).floor().clamp(-1e9, 1e9)) as i64;
        let cy = (((p.lat - bb.south) / cell).floor().clamp(-1e9, 1e9)) as i64;
        let ring_m = (cell * 111_000.0 * p.lat.to_radians().cos().abs().max(0.2)).max(1.0);
        let max_r = ((MAX_SNAP_M / ring_m).ceil() as i64 + 1).min(self.grid_cols.max(self.grid_rows) as i64 + 1);
        let (kx, ky) = (6_371_000.0 * p.lat.to_radians().cos() * std::f64::consts::PI / 180.0, 6_371_000.0 * std::f64::consts::PI / 180.0);
        let mut seen: HashSet<u32> = HashSet::new();
        let mut best: Option<(f64, Snap)> = None;
        for r in 0..=max_r {
            for dy in -r..=r {
                for dx in -r..=r {
                    if dx.abs().max(dy.abs()) != r {
                        continue;
                    }
                    let (x, y) = (cx + dx, cy + dy);
                    if x < 0 || y < 0 || x >= self.grid_cols as i64 || y >= self.grid_rows as i64 {
                        continue;
                    }
                    let c = y as u64 * self.grid_cols as u64 + x as u64;
                    let (a, b) = (self.u32_at(S_GRID_OFF, c)? as u64, self.u32_at(S_GRID_OFF, c + 1)? as u64);
                    if a > b || b > self.sec[S_GRID_ITEMS as usize].1 / 4 || b - a > 1 << 20 {
                        return Err(Bad);
                    }
                    for k in a..b {
                        let si = self.u32_at(S_GRID_ITEMS, k)?;
                        if !seen.insert(si) {
                            continue;
                        }
                        if let Some((score, snap)) = self.eval_seg(si, p, heading, kx, ky)?
                            && best.as_ref().is_none_or(|(s, _)| score < *s) {
                                best = Some((score, snap));
                            }
                    }
                }
            }
            if let Some((s, _)) = &best
                && *s <= r as f64 * ring_m {
                    break;
                }
        }
        Ok(best.filter(|(_, s)| s.dist_m <= MAX_SNAP_M).map(|(_, s)| s))
    }

    /// The direction (degrees from north, a to b) of the road a snap lies on, at the snapped point; None if unreadable.
    pub fn road_bearing(&self, s: &Snap) -> Option<f64> {
        let seg = self.seg(s.seg).ok()?;
        let pts: Vec<LatLon> = self.polyline(s.seg, &seg).ok()?.iter().map(|&(a, o)| LatLon::new(a as f64 * 1e-7, o as f64 * 1e-7)).collect();
        pts.windows(2).min_by(|x, y| dist_to(x, s.point).total_cmp(&dist_to(y, s.point))).map(|w| w[0].bearing_to(w[1]))
    }

    fn eval_seg(&self, si: u32, p: LatLon, heading: Option<f64>, kx: f64, ky: f64) -> R<Option<(f64, Snap)>> {
        let s = self.seg(si)?;
        let poly = self.polyline(si, &s)?;
        let pts: Vec<LatLon> = poly.iter().map(|&(la, lo)| LatLon::new(la as f64 * 1e-7, lo as f64 * 1e-7)).collect();
        let mut cum = Vec::with_capacity(pts.len());
        let mut acc = 0.0;
        cum.push(0.0);
        for w in pts.windows(2) {
            acc += w[0].distance_m(w[1]);
            cum.push(acc);
        }
        let total = acc.max(0.01);
        // nearest point of the polyline
        let mut best: Option<(f64, usize, f64)> = None; // distance, sub-segment, t
        for (i, w) in pts.windows(2).enumerate() {
            let (ax, ay) = ((w[0].lon - p.lon) * kx, (w[0].lat - p.lat) * ky);
            let (bx, by) = ((w[1].lon - p.lon) * kx, (w[1].lat - p.lat) * ky);
            let (dx, dy) = (bx - ax, by - ay);
            let l2 = dx * dx + dy * dy;
            let t = if l2 > 0.0 { (-(ax * dx + ay * dy) / l2).clamp(0.0, 1.0) } else { 0.0 };
            let d = (ax + t * dx).hypot(ay + t * dy);
            if best.is_none_or(|(bd, _, _)| d < bd) {
                best = Some((d, i, t));
            }
        }
        let Some((d, i, t)) = best else { return Ok(None) };
        let (a, b) = (pts[i], pts[i + 1]);
        let point = LatLon::new(a.lat + (b.lat - a.lat) * t, a.lon + (b.lon - a.lon) * t);
        let frac = ((cum[i] + (cum[i + 1] - cum[i]) * t) / total).clamp(0.0, 1.0);
        let (mut fwd, mut bwd) = (s.usable(0), s.usable(1));
        let mut score = d;
        if let Some(h) = heading.filter(|h| h.is_finite()) {
            let brg = a.bearing_to(b);
            let diff = |x: f64| {
                let d = (x - h).rem_euclid(360.0);
                if d > 180.0 { 360.0 - d } else { d }
            };
            let (d0, d1) = (diff(brg), diff(brg + 180.0));
            fwd = fwd && d0 <= 100.0;
            bwd = bwd && d1 <= 100.0;
            if !fwd && !bwd {
                return Ok(None);
            }
            let pen = match (fwd, bwd) {
                (true, true) => d0.min(d1),
                (true, false) => d0,
                _ => d1,
            };
            score += pen / 180.0 * 60.0;
        }
        let street = self.name(s.name)?;
        Ok(Some((score, Snap { point, seg: si, frac, dist_m: d, fwd, bwd, street, limit_kmh: (s.limit > 0).then_some(s.limit as u16) })))
    }

    // ---- verification ----

    /// Reads the whole file: every section's checksum and every index and offset in range. For `oneauto-mappack
    /// verify` and the tests, never at boot.
    pub fn verify(&self) -> Result<(), String> {
        for id in 1..N_SECTIONS as u32 {
            let (off, len) = self.sec[id as usize];
            let mut h = FNV_START;
            let mut pos = 0u64;
            let mut buf = vec![0u8; 1 << 16];
            while pos < len {
                let n = ((len - pos) as usize).min(buf.len());
                self.src.read_at(off + pos, &mut buf[..n]).map_err(|e| e.to_string())?;
                h = fnv64(&buf[..n], h);
                pos += n as u64;
            }
            if h != self.hash[id as usize] {
                return Err(format!("section {id}: checksum differs"));
            }
        }
        self.verify_values().map_err(|_| "a stored index or offset is out of range".to_string())
    }

    fn scan_u32(&self, id: u32, f: &mut dyn FnMut(u64, u32) -> bool) -> R<()> {
        let n = self.sec[id as usize].1 / 4;
        let mut i = 0u64;
        while i < n {
            let c = (n - i).min(16384);
            let raw = self.read_vec(id, i * 4, c * 4)?;
            for (k, w) in raw.as_chunks::<4>().0.iter().enumerate() {
                if !f(i + k as u64, le32(w, 0)) {
                    return Err(Bad);
                }
            }
            i += c;
        }
        Ok(())
    }

    fn verify_values(&self) -> R<()> {
        let ne = self.edge_count() as u64;
        let mono = |id: u32| -> R<()> {
            let mut last = 0u32;
            self.scan_u32(id, &mut |_, v| {
                let ok = v >= last;
                last = v;
                ok
            })
        };
        for id in [S_ADJ_OFF, S_UP_OFF, S_DOWN_OFF, S_GRID_OFF, S_NAME_OFF] {
            mono(id)?;
        }
        self.scan_u32(S_ADJ, &mut |_, v| (v as u64) < ne)?;
        self.scan_u32(S_RANK, &mut |_, v| (v as u64) < ne)?;
        self.scan_u32(S_GRID_ITEMS, &mut |_, v| v < self.n_segs)?;
        for id in [S_UP, S_DOWN] {
            // arcs are (other, weight, mid)
            self.scan_u32(id, &mut |i, v| match i % 3 {
                0 => (v as u64) < ne,
                2 => v == NONE || (v as u64) < ne,
                _ => true,
            })?;
        }
        let mut last = 0u32;
        for i in 0..self.n_segs {
            let s = self.seg(i)?;
            if s.geom < last || s.geom as u64 > self.n_geom || s.name >= self.n_names || s.flags & (F_FWD | F_BWD) == 0 {
                return Err(Bad);
            }
            last = s.geom;
        }
        let mut prev = (0u32, 0u32);
        for i in 0..self.n_restr {
            let k = (self.u32_at(S_RESTR, i * 2)?, self.u32_at(S_RESTR, i * 2 + 1)?);
            if (i > 0 && k <= prev) || k.0 as u64 >= ne || k.1 as u64 >= ne {
                return Err(Bad);
            }
            prev = k;
        }
        Ok(())
    }
}

/// Rough distance (metres) from `p` to the straight piece `w`, by its end points and middle.
fn dist_to(w: &[LatLon], p: LatLon) -> f64 {
    let mid = LatLon::new((w[0].lat + w[1].lat) / 2.0, (w[0].lon + w[1].lon) / 2.0);
    p.distance_m(w[0]).min(p.distance_m(w[1])).min(p.distance_m(mid))
}
