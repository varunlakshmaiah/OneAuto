// SPDX-License-Identifier: GPL-3.0-or-later
//! The tile store, OneAuto's side: the map files found in the `maps` folders, a thread that asks the map reader for
//! their tiles (never the UI thread), and the decoded tiles in memory within a byte budget, the least recently drawn
//! going first. The reader (`oneauto-maps`, crates/oneauto-mapread) is its own restricted process: it alone opens,
//! parses and decodes the files; this side reads its replies through crate::proto's bounds checks and nothing else.
//! The reader stopping (a crash, its watchdog, a reply out of bounds) is survived: it is started again and asked
//! again, `RESTARTS` times a session at most; then its files are given up, each named as unreadable with the reason
//! (a crafted tile that crashes it ends there), and the grid is drawn.
//! With no map file the thread makes synthetic tiles (crate::synth) and no reader is started.

use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use crate::packs::Packs;
use crate::proto::{self, LabelLang, Reply, Req, Style};

/// A tile's side in pixels, as drawn.
pub const SIZE: usize = 256;
/// One decoded tile's bytes (RGB).
pub const TILE_BYTES: usize = SIZE * SIZE * 3;
/// The default budget: about 170 tiles, four 1920×1080 screens.
pub const BUDGET: usize = 32 << 20;
/// Requests the thread keeps: the newest are done first, the oldest dropped (the view has moved on).
const QUEUE: usize = 96;
/// Map files opened at most.
pub const FILES: usize = 16;
/// The reader's restarts in a session (one list of files) before its files are given up as unreadable.
pub const RESTARTS: u32 = 3;
/// The longest the reader may take to answer (its own watchdog ends a request at 3 s).
const REPLY: Duration = Duration::from_secs(5);

pub type Key = (u8, u32, u32);
/// A tile as the cache holds it: its place and the style it was drawn in (a raster map has one look; both are cached).
type Full = (Key, Style, LabelLang);
/// A decoded tile: `SIZE`×`SIZE` RGB, rows top to bottom.
pub type Px = Arc<Vec<u8>>;
/// How the tile thread reaches the map reader: OneAuto asks root to start it and connects to its socket (ui/map.rs);
/// tests serve it from a thread. Called again each time the reader stops, `RESTARTS` times a session at most.
pub type Connect = Arc<dyn Fn() -> io::Result<UnixStream> + Send + Sync>;

/// A map file opened: what the page says about it.
#[derive(Clone, Debug, PartialEq)]
pub struct MapFile {
    pub path: PathBuf,
    pub name: String,
    pub attribution: String,
    pub min_zoom: u8,
    pub max_zoom: u8,
    /// West, south, east, north.
    pub bounds: [f64; 4],
    pub center: (u8, f64, f64),
}

/// The `maps` folder of each volume mounted under `media` (`/run/media`: Internal storage and each USB drive; never the
/// dashcam's drive, which oneauto can write: a pack is read only from a drive nothing of OneAuto's writes to).
pub fn map_dirs(media: &Path) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(media).into_iter().flatten().flatten().filter(|e| e.file_name() != "dashcam").map(|e| e.path().join("maps")).filter(|p| p.is_dir()).collect();
    dirs.sort();
    dirs
}

/// The tile files of the usable packs in `dirs` (map pack folders and loose `.pmtiles` files, best first: see
/// `packs`), at most `FILES`, with each pack's manifest attribution; names only (the reader checks and opens them).
pub fn map_files(dirs: &[PathBuf]) -> Vec<PathBuf> {
    pack_files(dirs).into_iter().map(|f| f.0).collect()
}

fn pack_files(dirs: &[PathBuf]) -> Vec<(PathBuf, String)> {
    let packs = Packs::scan(dirs);
    let mut v: Vec<(PathBuf, String)> = packs.list().iter().filter(|p| p.usable()).filter_map(|p| p.tiles.clone().map(|t| (t, p.attribution.clone()))).collect();
    v.truncate(FILES);
    v
}

/// The page to the thread.
enum Ask {
    Tile(Key, Style, LabelLang),
    /// The page shown again: the folders listed again (a drive plugged in since).
    Look,
}

/// The thread to the page.
enum Msg {
    /// A new list of files: what was known about the last one goes.
    Files(Vec<(PathBuf, String)>),
    File(MapFile),
    Refused(PathBuf, String),
    /// The files are listed and opened (or none, or given up): the view may start.
    Ready,
    /// A tile decoded (`Some(Some)`), known absent (`Some(None)`), or a request dropped (`None`).
    Tile(Full, Option<Option<Px>>),
}

/// The tile thread's side of the reader.
struct Worker {
    media: PathBuf,
    connect: Connect,
    tx: Sender<Msg>,
    /// The files found; those still read (not refused); and on this link, every file asked to open, in order (the
    /// place a `Broken` reply names).
    files: Vec<PathBuf>,
    live: Vec<PathBuf>,
    asked: Vec<PathBuf>,
    link: Option<UnixStream>,
    /// The files' descriptions went to the page (at the first link of a session).
    described: bool,
    /// The reader's stops this session, and the last one's reason.
    stops: u32,
    why: String,
}

impl Worker {
    /// The folders listed; a new list is a new session: the link closed, the files opened anew. False: the page is gone.
    fn look(&mut self, first: bool) -> bool {
        let found = pack_files(&map_dirs(&self.media));
        let files: Vec<PathBuf> = found.iter().map(|f| f.0.clone()).collect();
        if !first && files == self.files {
            return true;
        }
        (self.files, self.live, self.link, self.described, self.stops) = (files.clone(), files, None, false, 0);
        if self.tx.send(Msg::Files(found)).is_err() {
            return false;
        }
        // Opened now, so the page knows the files' zooms and centres before it draws.
        self.reader();
        self.tx.send(Msg::Ready).is_ok()
    }

    /// The link to the reader, the live files open in it: tried again after each stop, until none is live (each
    /// refused, or all given up once the reader stopped more than `RESTARTS` times).
    fn reader(&mut self) -> Option<&mut UnixStream> {
        while self.link.is_none() && !self.live.is_empty() {
            if self.stops > RESTARTS {
                let why = format!("{}; given up after {RESTARTS} restarts", self.why);
                for f in self.live.clone() {
                    self.refuse(&f, &why);
                }
                break;
            }
            self.connect();
        }
        self.link.as_mut()
    }

    /// One try: connected, each live file opened; its descriptions to the page the first time.
    fn connect(&mut self) {
        let mut s = match (self.connect)() {
            Ok(s) => s,
            Err(e) => return self.stopped(format!("the map reader didn't start ({e})")),
        };
        let _ = s.set_read_timeout(Some(REPLY));
        let _ = s.set_write_timeout(Some(REPLY));
        self.asked.clear();
        for f in self.live.clone() {
            let Some(path) = f.to_str().filter(|p| !p.contains('\n')) else {
                self.refuse(&f, "its name can't be sent to the map reader (not UTF-8)");
                continue;
            };
            self.asked.push(f.clone());
            let name = f.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned());
            match s.write_all(Req::Open(path.into()).line().as_bytes()).and_then(|()| proto::read(&mut s)) {
                Ok(Reply::File(i)) if !self.described => {
                    let m = MapFile { path: f, name: i.name, attribution: i.attribution, min_zoom: i.min_zoom, max_zoom: i.max_zoom, bounds: i.bounds, center: i.center };
                    let _ = self.tx.send(Msg::File(m));
                }
                Ok(Reply::File(_)) => {}
                Ok(Reply::Refused(why)) => self.refuse(&f, &why),
                Ok(_) => return self.stopped(format!("the map reader answered {name}'s opening out of turn")),
                Err(e) => return self.stopped(format!("the map reader stopped while opening {name} ({e})")),
            }
        }
        (self.link, self.described) = (Some(s), true);
    }

    fn stopped(&mut self, why: String) {
        (self.link, self.why) = (None, why);
        self.stops += 1;
    }

    fn refuse(&mut self, f: &Path, why: &str) {
        self.live.retain(|l| l != f);
        let _ = self.tx.send(Msg::Refused(f.to_path_buf(), why.into()));
    }

    /// Tile `k`'s pixels, None where no map has it: asked again of a new reader after each stop, the grid's once the
    /// files are given up.
    fn tile(&mut self, (k, style, lang): Full) -> Option<Px> {
        let (z, x, y) = k;
        loop {
            let Some(s) = self.reader() else { return Some(Arc::new(crate::synth::tile(z, x, y))) };
            let why = match s.write_all(match (style, lang) { (Style::Day, LabelLang::Auto) => Req::Tile(k), (_, LabelLang::Auto) => Req::Styled(k, style), _ => Req::Labeled(k, style, lang) }.line().as_bytes()).and_then(|()| proto::read(s)) {
                Ok(Reply::Tile(px)) => return Some(px),
                Ok(Reply::Absent) => return None,
                Ok(Reply::Broken(i, why)) => {
                    if let Some(f) = self.asked.get(i).cloned() {
                        self.refuse(&f, &why);
                    }
                    return None;
                }
                Ok(_) => format!("the map reader answered tile {z}/{x}/{y} out of turn"),
                Err(e) => format!("the map reader stopped while reading tile {z}/{x}/{y} ({e})"),
            };
            self.stopped(why);
        }
    }
}

/// The thread: the newest request first; `None` where no map has the tile, `None` sent back for a request dropped.
fn work(mut w: Worker, rx: Receiver<Ask>) {
    if !w.look(true) {
        return;
    }
    let mut todo: Vec<Full> = Vec::new();
    loop {
        let mut asks: Vec<Ask> = Vec::new();
        if todo.is_empty() {
            match rx.recv() {
                Ok(a) => asks.push(a),
                Err(_) => return,
            }
        }
        asks.extend(rx.try_iter());
        for a in asks {
            match a {
                Ask::Tile(k, st, l) => todo.push((k, st, l)),
                Ask::Look if !w.look(false) => return,
                Ask::Look => {}
            }
        }
        if todo.len() > QUEUE {
            for k in todo.drain(..todo.len() - QUEUE) {
                if w.tx.send(Msg::Tile(k, None)).is_err() {
                    return;
                }
            }
        }
        let Some(k) = todo.pop() else { continue };
        let px = w.tile(k);
        if w.tx.send(Msg::Tile(k, Some(px))).is_err() {
            return;
        }
    }
}

pub struct Tiles {
    pub files: Vec<MapFile>,
    /// Files found that can't be read, and why (a vector map, brotli, cut short, the reader stopping on them).
    pub refused: Vec<(PathBuf, String)>,
    ready: bool,
    tx: Sender<Ask>,
    rx: Receiver<Msg>,
    /// A tile decoded (or known absent: `None`), and when it was last drawn.
    cache: HashMap<Full, (Option<Px>, u64)>,
    pending: HashSet<Full>,
    /// The style tiles are asked and drawn in (the app's night state); part of every cache key.
    style: Style,
    /// The labels' names (`[map] label_language`); part of every cache key too.
    labels: LabelLang,
    /// The manifest attribution of each tile file found.
    credits: Vec<(PathBuf, String)>,
    bytes: usize,
    budget: usize,
    tick: u64,
}

impl Tiles {
    /// Starts the tile thread: it lists the `maps` folders under `media`, has the reader (`connect`) open the files
    /// found, and serves their tiles.
    pub fn start(media: PathBuf, budget: usize, connect: Connect) -> Tiles {
        let (tx, worker_rx) = channel();
        let (worker_tx, rx) = channel();
        let w = Worker { media, connect, tx: worker_tx, files: Vec::new(), live: Vec::new(), asked: Vec::new(), link: None, described: false, stops: 0, why: String::new() };
        let mut t = Tiles { files: Vec::new(), refused: Vec::new(), ready: false, tx, rx, cache: HashMap::new(), pending: HashSet::new(), style: Style::Day, labels: LabelLang::Auto, credits: Vec::new(), bytes: 0, budget, tick: 0 };
        if let Err(e) = std::thread::Builder::new().name("map-tiles".into()).spawn(move || work(w, worker_rx)) {
            t.refused.push((PathBuf::new(), format!("the tile thread did not start: {e}")));
            t.ready = true;
        }
        t
    }

    /// The page shown again: the folders are listed again; a new list is opened anew.
    pub fn look(&self) {
        let _ = self.tx.send(Ask::Look);
    }

    /// The files are listed and opened (or there are none): the view may start.
    pub fn ready(&self) -> bool {
        self.ready
    }

    /// No map file is open: the tiles are synthetic.
    pub fn synthetic(&self) -> bool {
        self.files.is_empty()
    }

    /// The deepest zoom any map has (tiles past it are drawn from it, enlarged), and the shallowest.
    pub fn zooms(&self) -> (u8, u8) {
        if self.files.is_empty() {
            return (0, 18);
        }
        (self.files.iter().map(|f| f.min_zoom).min().unwrap_or(0), self.files.iter().map(|f| f.max_zoom).max().unwrap_or(0))
    }

    /// Vector maps are drawn day or night: tiles are asked in this style, and cached apart from the other's.
    pub fn set_style(&mut self, s: Style) {
        self.style = s;
    }

    pub fn style(&self) -> Style {
        self.style
    }

    /// Which names the labels show: tiles are asked in this language, and cached apart from the others'.
    pub fn set_labels(&mut self, l: LabelLang) {
        self.labels = l;
    }

    pub fn labels(&self) -> LabelLang {
        self.labels
    }

    /// The map's attribution line while its files are in use: each pack's manifest line, else the file's own, else
    /// OpenStreetMap's (most raster maps are made from its data).
    pub fn attribution(&self) -> String {
        let mut a: Vec<&str> = Vec::new();
        for f in &self.files {
            let credit = self.credits.iter().find(|c| c.0 == f.path).map(|c| c.1.as_str()).filter(|c| !c.is_empty()).unwrap_or(f.attribution.as_str());
            if !credit.is_empty() && !a.contains(&credit) {
                a.push(credit);
            }
        }
        if a.is_empty() { "© OpenStreetMap contributors".into() } else { a.join(" · ") }
    }

    /// Tile `k` if decoded; else asked for (with `ask`) and `None` until it comes. A tile the maps lack is `None` too.
    pub fn get(&mut self, k: Key, ask: bool) -> Option<Px> {
        self.tick += 1;
        let full = (k, self.style, self.labels);
        if let Some(e) = self.cache.get_mut(&full) {
            e.1 = self.tick;
            return e.0.clone();
        }
        if ask && self.pending.insert(full) {
            let _ = self.tx.send(Ask::Tile(k, self.style, self.labels));
        }
        None
    }

    /// Every tile forgotten (the files changed: a tile may now come from another).
    fn forget(&mut self) {
        (self.bytes, self.cache, self.pending) = (0, HashMap::new(), HashSet::new());
    }

    /// Takes in what the thread found: true when something new can be drawn.
    pub fn poll(&mut self) -> bool {
        let mut new = false;
        while let Ok(m) = self.rx.try_recv() {
            match m {
                Msg::Files(found) => {
                    (self.files, self.refused, self.ready, self.credits) = (Vec::new(), Vec::new(), false, found);
                    self.forget();
                }
                // The most detailed file first: its centre is where the map opens.
                Msg::File(f) => {
                    let at = self.files.partition_point(|g| g.max_zoom >= f.max_zoom);
                    self.files.insert(at, f);
                }
                Msg::Refused(p, why) => {
                    self.files.retain(|f| f.path != p);
                    self.refused.push((p, why));
                    self.forget();
                }
                Msg::Ready => self.ready = true,
                Msg::Tile(k, got) => {
                    self.pending.remove(&k);
                    let Some(px) = got else { continue };
                    self.bytes += px.as_ref().map_or(64, |p| p.len());
                    self.tick += 1;
                    if let Some(old) = self.cache.insert(k, (px, self.tick)) {
                        self.bytes -= old.0.map_or(64, |p| p.len());
                    }
                }
            }
            new = true;
        }
        while self.bytes > self.budget {
            let Some((&k, _)) = self.cache.iter().min_by_key(|e| e.1.1) else { break };
            if let Some(old) = self.cache.remove(&k) {
                self.bytes -= old.0.map_or(64, |p| p.len());
            }
        }
        new
    }

    /// The files still being opened, or tiles being decoded now (the page waits a frame for them).
    pub fn waiting(&self) -> bool {
        !self.ready || !self.pending.is_empty()
    }

    pub fn cached_bytes(&self) -> usize {
        self.bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::Info;
    use std::io::{BufRead, BufReader};
    use std::sync::atomic::{AtomicU32, Ordering::SeqCst};

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("oneauto-maps-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// M4 (cameras review): the dashcam's drive is mounted under /run/media and oneauto can write to it, so no map pack is
    /// ever read from it (a pack is read from a drive nothing of OneAuto's writes to).
    #[test]
    fn the_dashcam_drive_is_never_a_map_source() {
        let m = dir("dashcam-maps");
        for v in ["usb-1", "dashcam", "internal"] {
            std::fs::create_dir_all(m.join(v).join("maps")).unwrap();
        }
        assert_eq!(map_dirs(&m), [m.join("internal/maps"), m.join("usb-1/maps")]);
        std::fs::write(m.join("dashcam/maps/x.pmtiles"), b"x").unwrap();
        let (with, without) = (crate::packs::Packs::scan_media(&m).list().len(), {
            std::fs::remove_dir_all(m.join("dashcam")).unwrap();
            crate::packs::Packs::scan_media(&m).list().len()
        });
        assert_eq!(with, without, "a pack on the dashcam's drive is not listed");
        let _ = std::fs::remove_dir_all(m);
    }

    fn never() -> Connect {
        Arc::new(|| Err(io::Error::other("no reader in this test")))
    }

    /// Until `f` holds, polling (two seconds at most).
    fn until(t: &mut Tiles, mut f: impl FnMut(&mut Tiles) -> bool) -> bool {
        for _ in 0..1000 {
            t.poll();
            if f(t) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        false
    }

    fn wait(t: &mut Tiles, k: Key) -> Option<Px> {
        let mut got = None;
        until(t, |t| {
            got = t.get(k, true);
            got.is_some() || (t.ready() && !t.waiting())
        });
        got
    }

    fn info(max_zoom: u8) -> Info {
        Info { name: "fake".into(), attribution: "© OpenStreetMap contributors".into(), min_zoom: 0, max_zoom, bounds: [-180.0, -85.0, 180.0, 85.0], center: (0, 0.0, 0.0) }
    }

    /// A fake reader on a thread (this crate parses no map file): each open file described as `info`, each tile a
    /// flat colour (its zoom), until `die` says so for a request: then the link drops mid-request, as a crash would.
    fn fake(calls: Arc<AtomicU32>, die: impl Fn(u32, &str) -> bool + Send + Sync + 'static) -> Connect {
        let die = Arc::new(die);
        Arc::new(move || {
            let n = calls.fetch_add(1, SeqCst) + 1;
            let (a, b) = UnixStream::pair()?;
            let die = die.clone();
            std::thread::spawn(move || {
                let mut w = b.try_clone().unwrap();
                for line in BufReader::new(b).lines().map_while(Result::ok) {
                    if (*die)(n, &line) {
                        return;
                    }
                    let r = match Req::parse(&line) {
                        Some(Req::Open(p)) if p.ends_with("bad.pmtiles") => Reply::Refused("a vector map".into()),
                        Some(Req::Open(_)) => Reply::File(info(4)),
                        Some(Req::Tile((z, ..))) if z > 4 => Reply::Absent,
                        Some(Req::Tile((z, ..))) => Reply::Tile(Arc::new(vec![z; TILE_BYTES])),
                        Some(Req::Styled((z, ..), Style::Night)) => Reply::Tile(Arc::new(vec![z + 100; TILE_BYTES])),
                        Some(Req::Labeled((z, ..), _, LabelLang::Local)) => Reply::Tile(Arc::new(vec![z + 200; TILE_BYTES])),
                        Some(Req::Labeled((z, ..), _, _)) => Reply::Tile(Arc::new(vec![z + 50; TILE_BYTES])),
                        Some(Req::Styled(..)) | None => return,
                    };
                    if proto::write(&mut w, &r).is_err() {
                        return;
                    }
                }
            });
            Ok(a)
        })
    }

    fn media(name: &str, files: &[&str]) -> PathBuf {
        let m = dir(name);
        std::fs::create_dir_all(m.join("usb-1/maps")).unwrap();
        for f in files {
            std::fs::write(m.join("usb-1/maps").join(f), b"x").unwrap();
        }
        m
    }

    #[test]
    fn maps_are_found_in_each_volumes_maps_folder() {
        let media = dir("media");
        for v in ["internal", "usb-1"] {
            std::fs::create_dir_all(media.join(v).join("maps")).unwrap();
        }
        std::fs::write(media.join("usb-1/maps/india.PMTiles"), b"x").unwrap();
        std::fs::write(media.join("usb-1/maps/notes.txt"), b"x").unwrap();
        std::fs::write(media.join("internal/maps/home.pmtiles"), b"x").unwrap();
        std::fs::create_dir_all(media.join("usb-2")).unwrap();
        let files = map_files(&map_dirs(&media));
        assert_eq!(files, [media.join("internal/maps/home.pmtiles"), media.join("usb-1/maps/india.PMTiles")]);
    }

    /// Files described and refused through the reader; a tile from it; no file: synthetic tiles and no reader at all.
    #[test]
    fn tiles_come_from_the_reader_or_the_grid() {
        let calls = Arc::new(AtomicU32::new(0));
        let mut t = Tiles::start(media("reader", &["a.pmtiles", "bad.pmtiles"]), BUDGET, fake(calls.clone(), |_, _| false));
        assert!(until(&mut t, |t| t.ready()));
        assert_eq!((t.files.len(), t.zooms(), t.refused.len()), (1, (0, 4), 1));
        assert_eq!(t.refused[0].1, "a vector map");
        assert_eq!(*wait(&mut t, (3, 5, 2)).unwrap(), vec![3; TILE_BYTES]);
        assert_eq!(wait(&mut t, (5, 0, 0)), None, "a tile no map has");
        let none = Arc::new(AtomicU32::new(0));
        let mut t = Tiles::start(dir("no-maps"), BUDGET, fake(none.clone(), |_, _| false));
        assert!(until(&mut t, |t| t.ready()) && t.synthetic());
        assert_eq!(*wait(&mut t, (3, 5, 2)).unwrap(), crate::synth::tile(3, 5, 2));
        assert_eq!(none.load(SeqCst), 0, "no file: no reader");
    }

    /// Packs (folders with a manifest, and a loose file) are what the page opens; their manifest attribution is the
    /// map's line while they are in use; and a tile in the night style is cached apart from the day one.
    #[test]
    fn packs_are_opened_their_attribution_shown_and_the_style_is_part_of_the_cache_key() {
        let m = media("packs", &["loose.pmtiles"]);
        let p = m.join("usb-1/maps/city");
        std::fs::create_dir_all(&p).unwrap();
        std::fs::write(p.join("tiles.pmtiles"), b"x").unwrap();
        std::fs::write(
            p.join("manifest.json"),
            r#"{"format":1,"id":"city","name":"City","bbox":[77,12,78,13],"tiles":{"file":"tiles.pmtiles","kind":"mvt"},"attribution":"© OpenStreetMap contributors (ODbL) · City pack"}"#,
        )
        .unwrap();
        std::fs::create_dir_all(m.join("usb-1/maps/.hidden.part")).unwrap();
        assert_eq!(map_files(&map_dirs(&m)), [p.join("tiles.pmtiles"), m.join("usb-1/maps/loose.pmtiles")], "the pack first, the loose file last");
        let mut t = Tiles::start(m, BUDGET, fake(Arc::new(AtomicU32::new(0)), |_, _| false));
        assert!(until(&mut t, |t| t.ready()));
        assert_eq!(t.files.len(), 2);
        assert!(t.attribution().contains("City pack"), "{}", t.attribution());
        assert_eq!(*wait(&mut t, (3, 5, 2)).unwrap(), vec![3; TILE_BYTES]);
        t.set_style(Style::Night);
        assert!(t.get((3, 5, 2), false).is_none(), "the day tile is not the night tile");
        assert_eq!(*wait(&mut t, (3, 5, 2)).unwrap(), vec![103; TILE_BYTES]);
        t.set_style(Style::Day);
        assert_eq!(*t.get((3, 5, 2), false).unwrap(), vec![3; TILE_BYTES], "both kept");
    }

    /// `[map] label_language`: the language is asked of the reader and cached apart (the auto tile is the plain request).
    #[test]
    fn the_label_language_is_part_of_the_cache_key() {
        let mut t = Tiles::start(media("labels", &["a.pmtiles"]), BUDGET, fake(Arc::new(AtomicU32::new(0)), |_, _| false));
        assert!(until(&mut t, |t| t.ready()));
        assert_eq!(*wait(&mut t, (3, 5, 2)).unwrap(), vec![3; TILE_BYTES], "auto is the unchanged request");
        t.set_labels(LabelLang::Local);
        assert!(t.get((3, 5, 2), false).is_none(), "the auto tile is not the local one");
        assert_eq!(*wait(&mut t, (3, 5, 2)).unwrap(), vec![203; TILE_BYTES]);
        t.set_labels(LabelLang::English);
        assert_eq!(*wait(&mut t, (3, 5, 2)).unwrap(), vec![53; TILE_BYTES]);
        t.set_labels(LabelLang::Auto);
        assert_eq!(*t.get((3, 5, 2), false).unwrap(), vec![3; TILE_BYTES], "all kept");
    }

    /// The reader stopping mid-request: started again and the tile asked again. A reader that always stops (a tile
    /// that crashes it) is given up after `RESTARTS` restarts, its file named with the reason: the grid, and no more
    /// tries.
    #[test]
    fn a_reader_that_stops_is_restarted_then_given_up() {
        let calls = Arc::new(AtomicU32::new(0));
        let mut t = Tiles::start(media("dies-once", &["a.pmtiles"]), BUDGET, fake(calls.clone(), |n, l| n == 1 && l.starts_with("tile")));
        assert!(until(&mut t, |t| t.ready()));
        assert_eq!(*wait(&mut t, (2, 1, 1)).unwrap(), vec![2; TILE_BYTES], "the restarted reader's");
        assert_eq!((calls.load(SeqCst), t.files.len(), t.refused.len()), (2, 1, 0));


        let calls = Arc::new(AtomicU32::new(0));
        let mut t = Tiles::start(media("dies-always", &["a.pmtiles"]), BUDGET, fake(calls.clone(), |_, l| l == "tile 2 1 1"));
        assert!(until(&mut t, |t| t.ready()));
        assert_eq!(*wait(&mut t, (2, 1, 1)).unwrap(), crate::synth::tile(2, 1, 1), "given up: the grid");
        assert!(until(&mut t, |t| !t.refused.is_empty()));
        assert!(t.synthetic(), "given up: the grid");
        assert!(t.refused[0].1.contains("stopped while reading tile") && t.refused[0].1.ends_with("given up after 3 restarts"), "{}", t.refused[0].1);
        assert_eq!(calls.load(SeqCst), RESTARTS + 1, "a definite failure ends the loop");
        assert_eq!(*wait(&mut t, (3, 7, 7)).unwrap(), crate::synth::tile(3, 7, 7));
        assert_eq!(calls.load(SeqCst), RESTARTS + 1);
    }

    /// The budget holds: the least recently drawn tiles go first.
    #[test]
    fn the_cache_keeps_to_its_budget() {
        let mut t = Tiles::start(dir("budget"), 3 * TILE_BYTES, never());
        for x in 0..6 {
            assert!(wait(&mut t, (3, x, 0)).is_some());
        }
        assert!(t.cached_bytes() <= 3 * TILE_BYTES);
        t.poll();
        assert!(t.get((3, 5, 0), false).is_some(), "the newest stays");
        assert!(t.get((3, 0, 0), false).is_none(), "the oldest went");
    }
}
