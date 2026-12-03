// SPDX-License-Identifier: GPL-3.0-or-later
//! The helper's side: one request read, answered from the packs under the media directory. Packs are scanned again for
//! every request (a drive plugged in or pulled out is seen at once; a scan is a few manifests of at most 16 KiB), the
//! road graphs and place indexes opened lazily at their first use and kept (a few, until the file changes). A pack that
//! is damaged or missing a file answers with a typed error; it never stops the helper or the other packs.
//!
//! Which pack answers: a route or snap uses the first pack, in the order of `oneauto_maps::packs` (the smaller area
//! first, then the newer), whose box covers every point and that has a `route.oar`; a search asks every pack with a
//! `search.oas`, those covering `near` first, and merges what they find (the same place in two packs once).

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::SystemTime;

use oneauto_maps::packs::{Pack, Packs};
use oneauto_navtypes::{LatLon, RouteError};
use oneauto_route::Graph;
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

pub struct Server {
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
        Server { media, graphs: Vec::new(), indexes: Vec::new() }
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
            Request::Check { pack } => return self.check(&packs, &pack, out, tick),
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

    /// The pack that answers for `pts` (each with the words the error uses), or the typed reason there is none.
    fn route_pack<'a>(packs: &'a Packs, pts: &[(LatLon, String)]) -> Result<&'a Pack, NavError> {
        let usable = || packs.list().iter().filter(|p| p.usable() && p.bbox.is_some());
        for (at, what) in pts {
            if !usable().any(|p| covers(p, *at)) {
                return Err(NavError::new(ErrKind::NoPack, format!("no map pack covers {what}")));
            }
        }
        let all = |p: &&Pack| pts.iter().all(|(at, _)| covers(p, *at));
        if let Some(p) = usable().filter(all).find(|p| p.route.is_some()) {
            return Ok(p);
        }
        match usable().find(all) {
            Some(p) => Err(NavError::new(ErrKind::NoRouteFile, format!("the map {} has no road graph (route.oar): routing needs a pack built with OSM data", p.name))),
            None => Err(NavError::new(ErrKind::NoPack, "no single map pack covers every point of the route")),
        }
    }

    fn graph_for(&mut self, packs: &Packs, pts: &[(LatLon, String)]) -> Result<Rc<Graph>, NavError> {
        let p = Server::route_pack(packs, pts)?;
        let file = p.route.clone().ok_or_else(|| NavError::new(ErrKind::NoRouteFile, "no road graph"))?;
        self.graph(&file).map_err(|e| NavError::new(ErrKind::Damaged, format!("the road graph of {} is damaged ({e})", p.name)))
    }

    fn route(&mut self, packs: &Packs, from: LatLon, to: LatLon, via: &[LatLon]) -> Reply {
        let mut pts = vec![(from, "the start".to_string()), (to, "the destination".to_string())];
        pts.extend(via.iter().enumerate().map(|(i, p)| (*p, format!("stop {}", i + 1))));
        let g = match self.graph_for(packs, &pts) {
            Ok(g) => g,
            Err(e) => return Reply::Error(e),
        };
        match g.route(from, to, via) {
            Ok(r) if r.points.len() > proto::MAX_POINTS || r.maneuvers.len() > proto::MAX_MANEUVERS => err(ErrKind::NoRoute, "the route is too long to send"),
            Ok(r) => Reply::Route(r),
            Err(RouteError::NoGraph(e)) => err(ErrKind::Damaged, format!("the road graph is damaged ({e})")),
            Err(RouteError::NoRoadNear) => err(ErrKind::NoRoadNear, "no road near the start or the destination"),
            Err(RouteError::NoRoute) => err(ErrKind::NoRoute, "no road connects the start and the destination"),
        }
    }

    fn snap(&mut self, packs: &Packs, pos: LatLon, heading: Option<f64>) -> Reply {
        let g = match self.graph_for(packs, &[(pos, "the position".into())]) {
            Ok(g) => g,
            Err(e) => return Reply::Error(e),
        };
        Reply::Snap(g.snap(pos, heading).map(|s| SnapInfo { point: s.point, dist_m: s.dist_m, street: s.street, speed_limit_kmh: s.limit_kmh }))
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
                Some(w) => match hash(path, total, &name, out, tick)? {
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

/// The file's SHA-256, its progress sent; the inner `Err` is the file being unreadable, the outer one the client gone.
fn hash(path: &Path, total: u64, name: &str, out: &mut dyn FnMut(Reply) -> io::Result<()>, tick: &mut dyn FnMut()) -> io::Result<Result<String, String>> {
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
        if done - said >= STEP {
            said = done;
            out(Reply::Progress(Progress { file: name.into(), done, total: total.max(done) }))?;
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
