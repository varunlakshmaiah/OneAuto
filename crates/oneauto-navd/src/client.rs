// SPDX-License-Identifier: GPL-3.0-or-later
//! `Nav`: the app's client of the route and search helper. Code against this header; use it as `oneauto::nav`.
//!
//! ```ignore
//! let nav = Nav::real(Box::new(ask_root)); // the image's helper; nothing starts until the first call below
//! let nav = Nav::demo();                   // simulated: tests and the demo drive (a fake city, no helper, no files)
//! let mut p = nav.search("cafe", Some(here), 8); // -> Pending<Vec<Hit>>; the call returns at once
//! if let Some(r) = p.try_get() { ... }           // each frame: None while waiting, Some(Ok/Err) once, then None
//! let hits = nav.search("cafe", None, 8).wait(Duration::from_secs(5))?; // or block (never on the UI thread)
//! ```
//! Every call returns a [`Pending`]. `try_get()` is non-blocking; `wait(timeout)` blocks; dropping a Pending cancels
//! the request if the helper has not started it. Requests run one at a time, in order, on one worker thread that is
//! started by the first call (tier 3: no thread, no helper process, no file read before it). A `check` has a worker of
//! its own (a second connection): the helper answers route, search and snap between the megabytes a check hashes, so a
//! long check does not hold them up.
//!
//! | call | answer type | notes |
//! |---|---|---|
//! | `packs()` | `Vec<PackInfo>` | every pack found, usable or not (`unusable` says why), size, box, route/search flags |
//! | `search(text, near, limit)` | `Vec<Hit>` | text 1..=100 bytes, limit 1..=50; best first; a typed coordinate is a Hit of kind "coordinate" |
//! | `route(from, to, via)` | `Route` | at most 8 stops; one pack must cover every point and hold a road graph |
//! | `snap(pos, heading)` | `Option<SnapInfo>` | nearest drivable road (None: none near); heading in degrees clockwise from north |
//! | `check(pack_id)` | `CheckReport` | hashes the pack's files against its manifest; `Pending::progress()` is the file and bytes done |
//!
//! Errors are [`NavError`] `{ kind, msg }`; `msg` is a sentence the screen may show. Kinds: `NoPack` (no pack covers a
//! point; the msg names it), `NoRouteFile` (the pack has no road graph), `NoSearchFiles`, `NoRoadNear`, `NoRoute`,
//! `Damaged` (a pack file does not read), `UnknownPack`, `Refused` (arguments out of bounds: nothing was sent) and
//! `Unavailable` (the helper did not answer; it is asked for again, `RESTARTS` times in a row, then not for `GIVE_UP`).
//! Types: `LatLon`, `Route`, `Maneuver`, `Turn` from `oneauto_navd::navtypes`; `Hit` from `oneauto_search`.
//! Timeouts: 12 s a reply (the helper's own watchdog is 10 s); a Check shows progress, so only a silent helper times out.

use std::io;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use oneauto_navtypes::{LatLon, Route};
use oneauto_search::Hit;

pub use crate::proto::{CheckReport, ErrKind, NavError, PackInfo, Progress, SnapInfo};
use crate::proto::{self, Reply, Request};

/// The helper stopping on a request: asked for again this many times in a row before it is given up for `GIVE_UP`.
pub const RESTARTS: u32 = 3;
pub const GIVE_UP: Duration = Duration::from_secs(30);
/// The longest a reply (or the next progress frame of a check) may take.
const REPLY: Duration = Duration::from_secs(12);
/// The longest a started helper takes to bind its socket.
const START: Duration = Duration::from_secs(3);

/// What answers requests: the helper on its socket, or a simulation.
pub trait Backend: Send {
    /// The final reply (an `Error` reply as `Err`); `progress` for the frames before it.
    fn call(&mut self, q: &Request, progress: &mut dyn FnMut(Progress)) -> Result<Reply, NavError>;
}

enum Msg {
    Progress(Progress),
    Done(Result<Reply, NavError>),
}

struct Job {
    q: Request,
    tx: Sender<Msg>,
    gone: Arc<AtomicBool>,
}

/// An answer on its way.
pub struct Pending<T> {
    rx: Receiver<Msg>,
    gone: Arc<AtomicBool>,
    conv: fn(Reply) -> Option<T>,
    progress: Option<Progress>,
    /// The final reply, arrived and not yet given out.
    result: Option<Result<Reply, NavError>>,
    given: bool,
}

impl<T> Pending<T> {
    fn failed(e: NavError) -> Pending<T> {
        let (_tx, rx) = channel();
        Pending { rx, gone: Arc::default(), conv: |_| None, progress: None, result: Some(Err(e)), given: false }
    }

    /// Takes in what has come, waiting until `end` for the final reply if there is one.
    fn pump(&mut self, end: Option<Instant>) {
        while self.result.is_none() {
            let m = match end {
                None => self.rx.try_recv().map_err(|e| matches!(e, std::sync::mpsc::TryRecvError::Disconnected)),
                Some(t) => self.rx.recv_timeout(t.saturating_duration_since(Instant::now())).map_err(|e| e == RecvTimeoutError::Disconnected),
            };
            match m {
                Ok(Msg::Progress(p)) => self.progress = Some(p),
                Ok(Msg::Done(r)) => self.result = Some(r),
                Err(true) => self.result = Some(Err(NavError::new(ErrKind::Unavailable, "the helper's thread ended"))),
                Err(false) => return,
            }
        }
    }

    fn take(&mut self) -> Option<Result<T, NavError>> {
        let r = self.result.take()?;
        self.given = true;
        Some(match r {
            Ok(r) => (self.conv)(r).ok_or_else(|| NavError::new(ErrKind::Unavailable, "the helper answered out of turn")),
            Err(e) => Err(e),
        })
    }

    /// The answer if it has come (once; then None), else None. Never blocks.
    pub fn try_get(&mut self) -> Option<Result<T, NavError>> {
        if self.given {
            return None;
        }
        self.pump(None);
        self.take()
    }

    /// The last progress of a check (None: no progress yet, or not a check).
    pub fn progress(&mut self) -> Option<Progress> {
        self.pump(None);
        self.progress.clone()
    }

    /// Blocks up to `timeout` for the answer (a timeout is `Unavailable`, and the request is cancelled if not started).
    pub fn wait(mut self, timeout: Duration) -> Result<T, NavError> {
        self.pump(Some(Instant::now() + timeout));
        self.take().unwrap_or_else(|| Err(NavError::new(ErrKind::Unavailable, "the route helper did not answer in time")))
    }
}

impl<T> Drop for Pending<T> {
    fn drop(&mut self) {
        self.gone.store(true, Ordering::Relaxed);
    }
}

type Make = Box<dyn FnOnce() -> Box<dyn Backend> + Send>;

/// One worker thread, started by its first request.
struct Lane {
    make: Mutex<Option<Make>>,
    tx: OnceLock<Sender<Job>>,
}

impl Lane {
    fn new(make: Make) -> Lane {
        Lane { make: Mutex::new(Some(make)), tx: OnceLock::new() }
    }

    fn sender(&self) -> &Sender<Job> {
        self.tx.get_or_init(|| {
            let (tx, rx) = channel::<Job>();
            let make = self.make.lock().ok().and_then(|mut m| m.take());
            if let Some(make) = make {
                let _ = std::thread::Builder::new().name("nav".into()).spawn(move || work(make(), rx));
            }
            tx
        })
    }
}

pub struct Nav {
    main: Lane,
    /// Checks run on their own worker (own connection to the helper), so a long one never holds up a route or a search:
    /// the helper answers those between the megabytes it hashes.
    check: Option<Lane>,
}

impl Nav {
    /// The image's helper at `proto::SOCKET`; `ask_root` asks root to start it (oneauto-power's `q`), called when a
    /// connection fails.
    pub fn real(ask_root: Box<dyn Fn() + Send>) -> Nav {
        Nav::real_at(PathBuf::from(proto::SOCKET), ask_root)
    }

    pub fn real_at(socket: PathBuf, ask_root: Box<dyn Fn() + Send>) -> Nav {
        Nav::real_with(socket, ask_root, START)
    }

    /// As `real_at`, with the time a started helper has to bind its socket.
    pub fn real_with(socket: PathBuf, ask_root: Box<dyn Fn() + Send>, start: Duration) -> Nav {
        let ask_root = Arc::new(Mutex::new(ask_root));
        let helper = |socket: PathBuf, ask: Arc<Mutex<Box<dyn Fn() + Send>>>| -> Make {
            let ask_root: Box<dyn Fn() + Send> = Box::new(move || {
                if let Ok(f) = ask.lock() {
                    f();
                }
            });
            Box::new(move || Box::new(Helper { socket, ask_root, start, strikes: 0, gave_up: None }))
        };
        Nav { check: Some(Lane::new(helper(socket.clone(), ask_root.clone()))), main: Lane::new(helper(socket, ask_root)) }
    }

    /// A simulated city around Bengaluru (tests, the demo drive).
    pub fn demo() -> Nav {
        Nav::fake(crate::fake::DEMO_CENTRE)
    }

    pub fn fake(centre: LatLon) -> Nav {
        Nav::with(Box::new(move || Box::new(crate::fake::Fake::new(centre))))
    }

    /// Any backend, made on the worker thread at the first call.
    pub fn with(make: Make) -> Nav {
        Nav { main: Lane::new(make), check: None }
    }

    fn ask<T>(&self, q: Request, conv: fn(Reply) -> Option<T>) -> Pending<T> {
        if let Err(e) = q.encode() {
            return Pending::failed(NavError::new(ErrKind::Refused, format!("not sent: {e}")));
        }
        let lane = match (&q, &self.check) {
            (Request::Check { .. }, Some(l)) => l,
            _ => &self.main,
        };
        let tx = lane.sender();
        let (rtx, rx) = channel();
        let gone = Arc::new(AtomicBool::new(false));
        if tx.send(Job { q, tx: rtx, gone: gone.clone() }).is_err() {
            return Pending::failed(NavError::new(ErrKind::Unavailable, "the helper's thread is not running"));
        }
        Pending { rx, gone, conv, progress: None, result: None, given: false }
    }

    pub fn packs(&self) -> Pending<Vec<PackInfo>> {
        self.ask(Request::Packs, |r| if let Reply::Packs(v) = r { Some(v) } else { None })
    }

    pub fn search(&self, text: &str, near: Option<LatLon>, limit: usize) -> Pending<Vec<Hit>> {
        self.ask(Request::Search { text: text.into(), near, limit }, |r| if let Reply::Hits(v) = r { Some(v) } else { None })
    }

    pub fn route(&self, from: LatLon, to: LatLon, via: &[LatLon]) -> Pending<Route> {
        self.ask(Request::Route { from, to, via: via.to_vec() }, |r| if let Reply::Route(v) = r { Some(v) } else { None })
    }

    pub fn snap(&self, pos: LatLon, heading: Option<f64>) -> Pending<Option<SnapInfo>> {
        self.ask(Request::Snap { pos, heading }, |r| if let Reply::Snap(v) = r { Some(v) } else { None })
    }

    pub fn check(&self, pack_id: &str) -> Pending<CheckReport> {
        self.ask(Request::Check { pack: pack_id.into() }, |r| if let Reply::Checked(v) = r { Some(v) } else { None })
    }
}

fn work(mut b: Box<dyn Backend>, rx: Receiver<Job>) {
    for job in rx {
        if job.gone.load(Ordering::Relaxed) {
            continue;
        }
        let r = b.call(&job.q, &mut |p| {
            let _ = job.tx.send(Msg::Progress(p));
        });
        let _ = job.tx.send(Msg::Done(r));
    }
}

/// The helper on its socket: connected for each request, asked of root when it is not there, asked again once when it
/// stops mid-request; a helper that stops on `RESTARTS` requests in a row is left alone for `GIVE_UP`.
struct Helper {
    socket: PathBuf,
    ask_root: Box<dyn Fn() + Send>,
    start: Duration,
    strikes: u32,
    gave_up: Option<Instant>,
}

impl Helper {
    fn connect(&self) -> io::Result<UnixStream> {
        if let Ok(s) = UnixStream::connect(&self.socket) {
            return Ok(s);
        }
        (self.ask_root)();
        let end = Instant::now() + self.start;
        loop {
            std::thread::sleep(Duration::from_millis(100));
            match UnixStream::connect(&self.socket) {
                Err(e) if Instant::now() >= end => return Err(e),
                Err(_) => {}
                ok => return ok,
            }
        }
    }

    /// One try. `Err(None)`: the helper broke off (to be asked again); `Err(Some)`: a typed answer.
    fn once(&self, q: &Request, progress: &mut dyn FnMut(Progress)) -> Result<Reply, Option<NavError>> {
        let mut s = self.connect().map_err(|_| None)?;
        let _ = s.set_read_timeout(Some(REPLY));
        let _ = s.set_write_timeout(Some(REPLY));
        proto::write_request(&mut s, q).map_err(|_| None)?;
        loop {
            match proto::read_reply(&mut s).map_err(|_| None)? {
                Reply::Progress(p) => progress(p),
                Reply::Error(e) => return Err(Some(e)),
                r => return Ok(r),
            }
        }
    }
}

impl Backend for Helper {
    fn call(&mut self, q: &Request, progress: &mut dyn FnMut(Progress)) -> Result<Reply, NavError> {
        if let Some(t) = self.gave_up {
            if t.elapsed() < GIVE_UP {
                return Err(NavError::new(ErrKind::Unavailable, "the route helper keeps stopping: not asked again for now"));
            }
            (self.gave_up, self.strikes) = (None, 0);
        }
        // Twice: a helper that stopped (a crash, its watchdog) is started again and asked again.
        for _ in 0..2 {
            match self.once(q, progress) {
                Ok(r) => {
                    self.strikes = 0;
                    return Ok(r);
                }
                Err(Some(e)) => {
                    self.strikes = 0;
                    return Err(e);
                }
                Err(None) => {}
            }
        }
        self.strikes += 1;
        if self.strikes >= RESTARTS {
            self.gave_up = Some(Instant::now());
        }
        Err(NavError::new(ErrKind::Unavailable, "the route helper did not answer"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    struct Count(Arc<AtomicU32>);
    impl Backend for Count {
        fn call(&mut self, q: &Request, progress: &mut dyn FnMut(Progress)) -> Result<Reply, NavError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            match q {
                Request::Check { .. } => {
                    progress(Progress { file: "f".into(), done: 1, total: 2 });
                    Ok(Reply::Checked(CheckReport { pack: "p".into(), files: vec![] }))
                }
                Request::Search { .. } => Err(NavError::new(ErrKind::NoSearchFiles, "none")),
                _ => Ok(Reply::Packs(vec![])),
            }
        }
    }

    #[test]
    fn nothing_starts_before_the_first_call_and_answers_come_typed() {
        let n = Arc::new(AtomicU32::new(0));
        let n2 = n.clone();
        let nav = Nav::with(Box::new(move || Box::new(Count(n2))));
        assert!(nav.main.tx.get().is_none(), "no thread yet");
        assert_eq!(nav.packs().wait(Duration::from_secs(2)).unwrap(), vec![]);
        assert!(nav.main.tx.get().is_some());
        assert_eq!(nav.search("a", None, 3).wait(Duration::from_secs(2)).unwrap_err().kind, ErrKind::NoSearchFiles);
        let mut c = nav.check("p");
        let mut got = None;
        for _ in 0..500 {
            if let Some(r) = c.try_get() {
                got = Some(r);
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(got.unwrap().unwrap().pack, "p");
        assert_eq!(c.progress(), Some(Progress { file: "f".into(), done: 1, total: 2 }));
        assert!(c.try_get().is_none(), "the answer is given once");
        // Out of bounds: refused without a call.
        let before = n.load(Ordering::SeqCst);
        assert_eq!(nav.search("", None, 3).wait(Duration::from_secs(1)).unwrap_err().kind, ErrKind::Refused);
        assert_eq!(nav.check("../x").wait(Duration::from_secs(1)).unwrap_err().kind, ErrKind::Refused);
        assert_eq!(n.load(Ordering::SeqCst), before);
    }

    #[test]
    fn a_dropped_request_that_has_not_started_is_skipped() {
        struct Slow(Arc<AtomicU32>);
        impl Backend for Slow {
            fn call(&mut self, _: &Request, _: &mut dyn FnMut(Progress)) -> Result<Reply, NavError> {
                self.0.fetch_add(1, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(150));
                Ok(Reply::Packs(vec![]))
            }
        }
        let n = Arc::new(AtomicU32::new(0));
        let n2 = n.clone();
        let nav = Nav::with(Box::new(move || Box::new(Slow(n2))));
        let first = nav.packs();
        drop(nav.packs());
        let last = nav.packs();
        assert!(first.wait(Duration::from_secs(2)).is_ok() && last.wait(Duration::from_secs(2)).is_ok());
        assert_eq!(n.load(Ordering::SeqCst), 2, "the middle one never ran");
        // A timeout is Unavailable.
        let slow = nav.packs().wait(Duration::from_millis(10));
        assert_eq!(slow.unwrap_err().kind, ErrKind::Unavailable);
    }

    /// The helper stopping: asked of root again, once a request; three requests in a row and it is left alone.
    #[test]
    fn a_helper_that_stops_is_started_again_then_given_up_for_a_while() {
        use std::os::unix::net::UnixListener;
        let d = std::env::temp_dir().join(format!("oneauto-navclient-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let sock = d.join("sock");
        let asked = Arc::new(AtomicU32::new(0));
        let a2 = asked.clone();
        let sock2 = sock.clone();
        // "Root" starts a helper that answers Packs once the first life has ended.
        let nav = Nav::real_with(sock.clone(), Box::new(move || {
            let life = a2.fetch_add(1, Ordering::SeqCst) + 1;
            let _ = std::fs::remove_file(&sock2);
            let l = UnixListener::bind(&sock2).unwrap();
            std::thread::spawn(move || {
                for c in l.incoming() {
                    let mut c = c.unwrap();
                    if proto::read_request(&mut c).is_ok() && life >= 2 {
                        proto::write_reply(&mut c, &Reply::Packs(vec![])).unwrap();
                    }
                    // life 1: the connection is dropped mid-request and the listener closed, as a crash would.
                    if life == 1 {
                        return;
                    }
                }
            });
        }), Duration::from_secs(3));
        assert_eq!(nav.packs().wait(Duration::from_secs(10)).unwrap(), vec![]);
        assert_eq!(asked.load(Ordering::SeqCst), 2, "asked again after the first stopped");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_helper_that_never_comes_is_given_up() {
        let asked = Arc::new(AtomicU32::new(0));
        let a2 = asked.clone();
        let nav = Nav::real_with(
            PathBuf::from("/nonexistent/sock"),
            Box::new(move || {
                a2.fetch_add(1, Ordering::SeqCst);
            }),
            Duration::from_millis(150),
        );
        for _ in 0..RESTARTS {
            assert_eq!(nav.packs().wait(Duration::from_secs(30)).unwrap_err().kind, ErrKind::Unavailable);
        }
        let n = asked.load(Ordering::SeqCst);
        assert_eq!(n, 2 * RESTARTS, "twice a request");
        assert!(nav.packs().wait(Duration::from_secs(2)).unwrap_err().msg.contains("not asked again"));
        assert_eq!(asked.load(Ordering::SeqCst), n, "given up: root is not asked");
    }
}
