// SPDX-License-Identifier: GPL-3.0-or-later
//! The helper's side: one request read, answered from the packs under the media directory. Packs are scanned again for
//! every request (a drive plugged in or pulled out is seen at once; a scan is a few manifests of at most 16 KiB), the
//! road graphs and place indexes opened lazily at their first use and kept (a few, until the file changes). A pack that
//! is damaged or missing a file answers with a typed error; it never stops the helper or the other packs.
//!
//! Which pack answers: a route or snap uses the first pack, in the order of `oneauto_maps::packs` (the smaller area
//! first, then the newer), whose box covers every point and that has a `route.oar`; a search asks every pack with a
//! `search.oas`, those covering `near` first, and merges what they find (the same place in two packs once). When no one
//! pack covers every point, the route is cut at a crossing in the overlap of neighbouring packs (`oneauto_route::route_chain`);
//! a pack whose road graph does not open is left out and named in the error if that leaves no route.
//!
//! A Check hashes megabyte by megabyte; between megabytes the server takes one waiting connection from its `side` hook
//! and answers it in full (route, search, snap, packs; a second Check is refused), so a long Check stalls nothing for more
//! than one chunk and no thread is needed (the helper may not create one).

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::SystemTime;

use oneauto_maps::packs::{Pack, Packs};
use oneauto_navtypes::{LatLon, Route, RouteError};
use oneauto_route::{Graph, join_routes, route_chain};
use oneauto_search::{Hit, Index};

use crate::proto::{self, CheckReport, ErrKind, NavError, PackInfo, Progress, Reply, Request, SnapInfo};
use crate::sha256::Sha256;

/// Road graphs and place indexes kept open (descriptors: the helper's limit is 64).
const GRAPHS: usize = 3;
const INDEXES: usize = 16;
/// Bytes hashed between a Check's progress frames.
const STEP: u64 = 4 << 20;

type Stamp = (u64, Option<SystemTime>);

fn stamp(p: &Path) -> Stamp {
    std::fs::metadata(p).map_or((0, None), |m| (m.len(), m.modified().ok()))
}

/// A connection the server can answer.
pub trait Conn: Read + Write {}
impl<T: Read + Write> Conn for T {}

/// Hands out the next waiting connection, if one is waiting (never blocks).
pub type Side = Box<dyn FnMut() -> Option<Box<dyn Conn>>>;

pub struct Server {
    side: Option<Side>,
    checking: bool,
    media: PathBuf,
    graphs: Vec<(PathBuf, Stamp, Rc<Graph>)>,
    indexes: Vec<(PathBuf, Stamp, Rc<Index>)>,
}

fn err(kind: ErrKind, msg: impl Into<String>) -> Reply {
    Reply::Error(NavError::new(kind, msg))
}

fn covers(p: &Pack, at: LatLon) -> bool {
    p.bbox.is_some_and(|b| b.contains(at))
}

impl Server {
    pub fn new(media: PathBuf) -> Server {
        Server { side: None, checking: false, media, graphs: Vec::new(), indexes: Vec::new() }
    }

    /// Requests that arrive during a Check are taken from `side` between its chunks.
    pub fn with_side(mut self, side: Side) -> Server {
        self.side = Some(side);
        self
    }

    /// At most one waiting connection, answered completely (its watchdog re-armed first).
    fn serve_side(&mut self, tick: &mut dyn FnMut()) {
        let Some(mut side) = self.side.take() else { return };
        if let Some(mut c) = side() {
            tick();
            let _ = self.serve(&mut c, &mut || {});
        }
        self.side = Some(side);
    }

    /// Serves one connection: one request read within its bounds, its replies written. A request that is not well
    /// formed gets an `Error(Refused)` when it can be answered at all and then `Err`; `Err` is otherwise a broken
    /// connection. `tick` is called as long as a long request (a Check) makes progress: the watchdog is re-armed there.
    pub fn serve(&mut self, conn: &mut (impl Read + Write), tick: &mut dyn FnMut()) -> io::Result<()> {
        let q = match proto::read_request(conn) {
            Ok(q) => q,
            Err(e) => {
                let _ = proto::write_reply(conn, &err(ErrKind::Refused, "the request was out of bounds"));
                return Err(e);
            }
        };
        let mut out = |r: Reply| match proto::write_reply(conn, &r) {
            // A reply too large to send is an error the client can show, not a dropped connection.
            Err(e) if e.kind() == io::ErrorKind::InvalidData => proto::write_reply(conn, &err(ErrKind::NoRoute, "the answer is too large to send")),
            other => other,
        };
        self.handle(q, &mut out, tick)
    }

    pub fn handle(&mut self, q: Request, out: &mut dyn FnMut(Reply) -> io::Result<()>, tick: &mut dyn FnMut()) -> io::Result<()> {
        let packs = Packs::scan_media(&self.media);
        let r = match q {
            Request::Packs => Reply::Packs(packs.list().iter().take(proto::MAX_PACKS).map(info).collect()),
            Request::Search { text, near, limit } => self.search(&packs, &text, near, limit),
            Request::Route { from, to, via } => self.route(&packs, from, to, &via),
            Request::Snap { pos, heading } => self.snap(&packs, pos, heading),
            Request::Check { .. } if self.checking => err(ErrKind::Refused, "a check is already running"),
            Request::Check { pack } => {
                self.checking = true;
                let r = self.check(&packs, &pack, out, tick);
                self.checking = false;
                return r;
            }
        };
        out(r)
    }

    fn graph(&mut self, p: &Path) -> Result<Rc<Graph>, String> {
        let st = stamp(p);
        if let Some(i) = self.graphs.iter().position(|g| g.0 == p) {
            if self.graphs[i].1 == st {
                return Ok(self.graphs[i].2.clone());
            }
            self.graphs.remove(i);
        }
        let g = Rc::new(Graph::open(p)?);
        if self.graphs.len() >= GRAPHS {
            self.graphs.remove(0);
        }
        self.graphs.push((p.to_path_buf(), st, g.clone()));
        Ok(g)
    }

    fn index(&mut self, p: &Path) -> Result<Rc<Index>, String> {
        let st = stamp(p);
        if let Some(i) = self.indexes.iter().position(|g| g.0 == p) {
            if self.indexes[i].1 == st {
                return Ok(self.indexes[i].2.clone());
            }
            self.indexes.remove(i);
        }
        let x = Rc::new(Index::open(p)?);
        if self.indexes.len() >= INDEXES {
            self.indexes.remove(0);
        }
        self.indexes.push((p.to_path_buf(), st, x.clone()));
        Ok(x)
    }

    fn search(&mut self, packs: &Packs, text: &str, near: Option<LatLon>, limit: usize) -> Reply {
        let mut with: Vec<&Pack> = packs.list().iter().filter(|p| p.usable() && p.search.is_some()).collect();
        if with.is_empty() {
            return err(ErrKind::NoSearchFiles, "no map pack has a place index: build the pack with a region's OSM data");
        }
        if let Some(n) = near {
            // Stable: the packs that cover the position first, each group in the packs' own order.
            with.sort_by_key(|p| !covers(p, n));
        }
        let (mut hits, mut damaged): (Vec<Hit>, Vec<String>) = (Vec::new(), Vec::new());
        for p in with {
            let Some(file) = &p.search else { continue };
            match self.index(file) {
                Ok(ix) => {
                    for h in ix.query(text, near, limit) {
                        // The same place in two overlapping packs once (the first, the better placed pack's).
                        if !hits.iter().any(|g| g.name == h.name && g.pos.distance_m(h.pos) < 150.0) {
                            hits.push(h);
                        }
                    }
                }
                Err(e) => damaged.push(format!("{}: {e}", p.name)),
            }
        }
        if hits.is_empty() && !damaged.is_empty() {
            return err(ErrKind::Damaged, format!("the place index is damaged ({})", damaged.join("; ")));
        }
        hits.truncate(limit);
        Reply::Hits(hits)
    }

    /// Opens the graphs of `chain`; the first that does not open is named (`Err`) so the caller leaves it out.
    fn open_chain(&mut self, chain: &[&Pack]) -> Result<Vec<Rc<Graph>>, (String, String)> {
        let mut v = Vec::new();
        for p in chain {
            let Some(file) = &p.route else { return Err((p.id.clone(), format!("{}: has no road graph", p.name))) };
            v.push(self.graph(file).map_err(|e| (p.id.clone(), format!("{}: {e}", p.name)))?);
        }
        Ok(v)
    }

    fn route(&mut self, packs: &Packs, from: LatLon, to: LatLon, via: &[LatLon]) -> Reply {
        let mut pts = vec![(from, "the start".to_string())];
        pts.extend(via.iter().enumerate().map(|(i, p)| (*p, format!("stop {}", i + 1))));
        pts.push((to, "the destination".to_string()));
        let usable = || packs.list().iter().filter(|p| p.usable() && p.bbox.is_some());
        for (at, what) in &pts {
            if !usable().any(|p| covers(p, *at)) {
                return err(ErrKind::NoPack, format!("no map pack covers {what}"));
            }
        }
        // Each try leaves out the packs whose graph did not open (named at the end if nothing else answers).
        let mut skipped: Vec<(String, String)> = Vec::new();
        for _ in 0..=proto::MAX_PACKS {
            let skip: Vec<String> = skipped.iter().map(|s| s.0.clone()).collect();
            let all = |p: &&Pack| p.route.is_some() && !skip.contains(&p.id) && pts.iter().all(|(at, _)| covers(p, *at));
            if let Some(p) = usable().find(all) {
                // One pack holds every stop: its graph routes through the via points as one.
                match self.open_chain(&[p]) {
                    Ok(g) => return Self::finish(g[0].route(from, to, via)),
                    Err(bad) => {
                        skipped.push(bad);
                        continue;
                    }
                }
            }
            // No one pack: each leg through the chain of overlapping packs that takes it from one stop to the next.
            let mut whole: Option<Route> = None;
            let mut retry = false;
            for w in pts.windows(2) {
                let (a, b) = (w[0].0, w[1].0);
                let Some(chain) = packs.route_chain(a, b, &skip) else {
                    return self.no_route(packs, &pts, &skipped);
                };
                let graphs = match self.open_chain(&chain) {
                    Ok(g) => g,
                    Err(bad) => {
                        skipped.push(bad);
                        retry = true;
                        break;
                    }
                };
                let refs: Vec<&Graph> = graphs.iter().map(|g| &**g).collect();
                match route_chain(&refs, a, b) {
                    Ok(leg) => {
                        whole = Some(match whole {
                            Some(w) => join_routes(w, leg),
                            None => leg,
                        })
                    }
                    Err(RouteError::PacksDoNotConnect) => return self.no_route(packs, &pts, &skipped),
                    Err(e) => return Self::finish(Err(e)),
                }
            }
            if retry {
                continue;
            }
            if let Some(w) = whole {
                return Self::finish(Ok(w));
            }
        }
        self.no_route(packs, &pts, &skipped)
    }

    /// The typed reason there is no route from the packs found: a damaged graph that was left out, a covering pack with
    /// no road graph, or packs that do not connect.
    fn no_route(&self, packs: &Packs, pts: &[(LatLon, String)], skipped: &[(String, String)]) -> Reply {
        if !skipped.is_empty() {
            let who: Vec<&str> = skipped.iter().map(|s| s.1.as_str()).collect();
            return err(ErrKind::Damaged, format!("the road graph of a pack is damaged and was left out, and no other pack connects ({})", who.join("; ")));
        }
        let covering = packs.list().iter().find(|p| p.usable() && p.bbox.is_some() && pts.iter().all(|(at, _)| covers(p, *at)));
        match covering {
            Some(p) => err(ErrKind::NoRouteFile, format!("the map {} has no road graph (route.oar): routing needs a pack built with OSM data", p.name)),
            None => err(ErrKind::NoRoute, "the map packs do not connect here: the start and the destination are in different packs and no road crosses where they overlap (build the packs with --margin so they overlap)"),
        }
    }

    fn finish(r: Result<Route, RouteError>) -> Reply {
        match r {
            Ok(r) if r.points.len() > proto::MAX_POINTS || r.maneuvers.len() > proto::MAX_MANEUVERS => err(ErrKind::NoRoute, "the route is too long to send"),
            Ok(r) => Reply::Route(r),
            Err(RouteError::NoGraph(e)) => err(ErrKind::Damaged, format!("the road graph is damaged ({e})")),
            Err(RouteError::NoRoadNear) => err(ErrKind::NoRoadNear, "no road near the start or the destination"),
            Err(RouteError::NoRoute) => err(ErrKind::NoRoute, "no road connects the start and the destination"),
            Err(RouteError::PacksDoNotConnect) => err(ErrKind::NoRoute, "the map packs do not connect here"),
        }
    }

    fn snap(&mut self, packs: &Packs, pos: LatLon, heading: Option<f64>) -> Reply {
        let g = match self.snap_graph(packs, pos) {
            Ok(g) => g,
            Err(e) => return Reply::Error(e),
        };
        Reply::Snap(g.snap(pos, heading).map(|s| SnapInfo { point: s.point, dist_m: s.dist_m, street: s.street, speed_limit_kmh: s.limit_kmh }))
    }

    /// The graph of the first usable pack with a road graph that covers `pos`.
    fn snap_graph(&mut self, packs: &Packs, pos: LatLon) -> Result<Rc<Graph>, NavError> {
        let usable = || packs.list().iter().filter(|p| p.usable() && p.bbox.is_some() && covers(p, pos));
        let Some(first) = usable().next() else { return Err(NavError::new(ErrKind::NoPack, "no map pack covers the position")) };
        let mut bad = None;
        for p in usable() {
            let Some(file) = &p.route else { continue };
            match self.graph(file) {
                Ok(g) => return Ok(g),
                Err(e) => bad = bad.or(Some(format!("the road graph of {} is damaged ({e})", p.name))),
            }
        }
        match bad {
            Some(m) => Err(NavError::new(ErrKind::Damaged, m)),
            None => Err(NavError::new(ErrKind::NoRouteFile, format!("the map {} has no road graph (route.oar): routing needs a pack built with OSM data", first.name))),
        }
    }

    /// Hashes each file of the pack against its manifest; a progress frame each `STEP` bytes; the report last. A client
    /// that went away (a failed write) ends it at once.
    fn check(&mut self, packs: &Packs, id: &str, out: &mut dyn FnMut(Reply) -> io::Result<()>, tick: &mut dyn FnMut()) -> io::Result<()> {
        let Some(p) = packs.list().iter().find(|p| p.id == id) else {
            return out(err(ErrKind::UnknownPack, format!("no map pack {id} found")));
        };
        if let oneauto_maps::packs::PackState::Unusable(why) = &p.state {
            return out(err(ErrKind::Damaged, format!("the pack can't be read: {why}")));
        }
        let mut files = Vec::new();
        for ((what, path), want) in [("tiles", &p.tiles), ("route", &p.route), ("search", &p.search)].into_iter().zip(&p.sha256) {
            let Some(path) = path else { continue };
            let name = path.file_name().map_or(what.to_string(), |n| n.to_string_lossy().into_owned());
            let total = std::fs::metadata(path).map_or(0, |m| m.len());
            let problem = match want {
                None => Some("the manifest has no checksum for it".to_string()),
                Some(w) => match self.hash(path, total, &name, out, tick)? {
                    Err(e) => Some(format!("can't be read: {e}")),
                    Ok(got) if !got.eq_ignore_ascii_case(w) => Some("differs from the manifest: damaged or changed".to_string()),
                    Ok(_) => match what {
                        "route" => Graph::open(path).err().map(|e| format!("does not open: {e}")),
                        "search" => Index::open(path).err().map(|e| format!("does not open: {e}")),
                        _ => None,
                    },
                },
            };
            files.push((name, problem));
        }
        out(Reply::Checked(CheckReport { pack: p.id.clone(), files }))
    }
}

impl Server {
/// The file's SHA-256, its progress sent; the inner `Err` is the file being unreadable, the outer one the client gone.
fn hash(&mut self, path: &Path, total: u64, name: &str, out: &mut dyn FnMut(Reply) -> io::Result<()>, tick: &mut dyn FnMut()) -> io::Result<Result<String, String>> {
    let mut f = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) => return Ok(Err(e.to_string())),
    };
    let (mut h, mut buf, mut done, mut said) = (Sha256::default(), vec![0u8; 1 << 20], 0u64, 0u64);
    out(Reply::Progress(Progress { file: name.into(), done: 0, total }))?;
    loop {
        let n = match f.read(&mut buf) {
            Ok(n) => n,
            Err(e) => return Ok(Err(e.to_string())),
        };
        if n == 0 {
            out(Reply::Progress(Progress { file: name.into(), done, total: total.max(done) }))?;
            return Ok(Ok(h.finish()));
        }
        h.update(&buf[..n]);
        done += n as u64;
        tick();
        self.serve_side(tick);
        if done - said >= STEP {
            said = done;
            out(Reply::Progress(Progress { file: name.into(), done, total: total.max(done) }))?;
        }
    }
}
}

fn info(p: &Pack) -> PackInfo {
    use oneauto_maps::packs::{PackState, TileKind};
    // /run/media/<volume>/maps/<id> (a loose file: /run/media/<volume>/maps).
    let maps = if p.loose { Some(p.dir.as_path()) } else { p.dir.parent() };
    let volume = maps.and_then(Path::parent).and_then(Path::file_name).map_or(String::new(), |n| n.to_string_lossy().into_owned());
    let usable = p.usable();
    let size = if !usable {
        0
    } else if p.loose {
        p.tiles.as_deref().map_or(0, |t| std::fs::metadata(t).map_or(0, |m| m.len()))
    } else {
        // The manifest and the data files, each looked at once (the entries are bounded at 3 files).
        let manifest = p.dir.join("manifest.json");
        [p.tiles.as_deref(), p.route.as_deref(), p.search.as_deref(), Some(manifest.as_path())].into_iter().flatten().map(|f| std::fs::metadata(f).map_or(0, |m| m.len())).sum()
    };
    PackInfo {
        id: p.id.clone(),
        name: p.name.clone(),
        volume,
        attribution: p.attribution.clone(),
        created: p.created.clone(),
        bbox: p.bbox.map(|b| [b.west, b.south, b.east, b.north]),
        vector: p.kind == TileKind::Mvt,
        min_zoom: p.min_zoom,
        max_zoom: p.max_zoom,
        loose: p.loose,
        has_route: p.route.is_some(),
        has_search: p.search.is_some(),
        size,
        unusable: match &p.state {
            PackState::Usable => None,
            PackState::Unusable(why) => Some(why.clone()),
        },
    }
}
