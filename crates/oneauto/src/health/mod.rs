// SPDX-License-Identifier: GPL-3.0-or-later
//! OneAuto's reliability layer. Tier 2: it starts after the first frame (or `SPLASH_WAIT` without a display), from
//! the ui-up thread, before the radios. Before that, the only part that runs is the loops' heartbeats (one relaxed
//! atomic add a pass) and the event counters below (one more, on an error path).
//! - The crash and restart accounting on the data partition (store.rs), and the crash-loop guard: `store::CRASH_LOOP` crashes within
//!   its window start OneAuto in safe mode: no wireless, no resume (seam(m6 media): its resume asks `safe_mode`),
//!   and a line on Home.
//! - The hardware watchdog, fed while the session, display and audio loops come round (watchdog.rs).
//! - The health screen's model (`Health`), shown on the Diagnostics page today (seam(ui-shell): a screen of its own).

pub mod store;
pub mod watchdog;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::screen::{FirstCommit, SPLASH_WAIT};
use store::{CRASH_LOOP, Counts, Facts, Store};
pub use watchdog::{AUDIO, DISPLAY, SESSION};

/// This process's events since it started; the store adds them to the totals it loaded. Bumped where they happen.
pub static DECODER_RESTARTS: AtomicU64 = AtomicU64::new(0);
pub static SESSION_ERRORS: AtomicU64 = AtomicU64::new(0);
pub static AUDIO_UNDERRUNS: AtomicU64 = AtomicU64::new(0);

/// How often the counts go to the data partition: a power cut loses at most this much of them.
const FLUSH: Duration = Duration::from_secs(60);

/// Each feature's load tier (WAVE2 rules), as the health screen lists them. seam(each module): its own rows.
pub const TIERS: [(&str, u8); 12] = [
    ("display", 0),
    ("splash", 0),
    ("settings", 0),
    ("USB phone", 1),
    ("Android Auto", 1),
    ("audio", 1),
    ("mic", 1),
    ("input", 1),
    ("watchdog", 2),
    ("health", 2),
    ("wireless", 2),
    ("diagnostics", 3),
];

/// Where everything is; tests point it at a temporary directory.
#[derive(Debug, Clone)]
pub struct Config {
    pub store: PathBuf,
    /// Left by inittab's shutdown lines: the reset that follows is a deliberate reboot.
    pub clean: PathBuf,
    /// The launcher's "COUNT STATUS" of OneAuto's exits this boot (oneauto-run).
    pub exits: PathBuf,
    /// PM_RSTS at boot, from the bootloader: `chosen/bootloader/rsts`, or `chosen/pm_rsts` from older firmware.
    pub rsts: Vec<PathBuf>,
    pub boot_id: PathBuf,
    pub uptime: PathBuf,
    pub device: PathBuf,
    /// False: the dev image's switch, `ONEAUTO_WATCHDOG=off` (oneauto-run.dev); the watchdog is stopped, not fed.
    pub watchdog: bool,
}

impl Config {
    pub fn on_the_pi() -> Self {
        let dt = Path::new("/proc/device-tree/chosen");
        Self {
            store: "/var/lib/oneauto/health.toml".into(),
            clean: "/var/lib/oneauto/clean-shutdown".into(),
            exits: "/run/oneauto-exits".into(),
            rsts: vec![dt.join("bootloader/rsts"), dt.join("pm_rsts")],
            boot_id: "/proc/sys/kernel/random/boot_id".into(),
            uptime: "/proc/uptime".into(),
            device: watchdog::DEVICE.into(),
            watchdog: std::env::var("ONEAUTO_WATCHDOG").as_deref() != Ok("off"),
        }
    }
}

#[derive(Default)]
struct State {
    store: Store,
    /// The totals as this process's start left them; the counters above go on top.
    base: Counts,
    safe: bool,
    watchdog: String,
}

/// `None` until tier 2, unless an error came first.
static STATE: Mutex<Option<State>> = Mutex::new(None);
/// One write at a time: the flusher's and the starving feeder's would share the temp file.
static WRITING: Mutex<()> = Mutex::new(());

fn state() -> MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// An error for the health screen and the data partition, where the last `store::ERRORS` are kept: one that ends something (a session,
/// the process, the feeder), not one that repeats every frame.
pub fn error(text: String) {
    state().get_or_insert_with(State::default).store.error(text);
}

/// Safe mode: no optional feature starts, and nothing resumes.
pub fn safe_mode() -> bool {
    state().as_ref().is_some_and(|s| s.safe)
}

/// Home's line in safe mode, in place of the wireless one.
pub fn safe_mode_line() -> Option<&'static str> {
    safe_mode().then_some("Safe mode after repeated crashes: wireless is off until the car is switched off and on")
}

fn set_watchdog(text: String) {
    state().get_or_insert_with(State::default).watchdog = text;
}

fn live(base: Counts) -> Counts {
    base.plus(DECODER_RESTARTS.load(Relaxed), SESSION_ERRORS.load(Relaxed), AUDIO_UNDERRUNS.load(Relaxed))
}

fn uptime_s(path: &Path) -> Option<u64> {
    std::fs::read_to_string(path).ok().as_deref().and_then(crate::boot::parse_uptime).map(|d| d.as_secs())
}

fn facts(cfg: &Config) -> Facts {
    let text = |p: &Path| std::fs::read_to_string(p).ok();
    Facts {
        boot_id: text(&cfg.boot_id).map(|s| s.trim().to_string()).unwrap_or_default(),
        uptime_s: uptime_s(&cfg.uptime).unwrap_or(0),
        exits: text(&cfg.exits).as_deref().and_then(store::parse_exits),
        rsts: cfg.rsts.iter().find_map(|p| std::fs::read(p).ok().as_deref().and_then(store::parse_rsts)),
        clean: cfg.clean.exists(),
    }
}

/// Waits for the first frame (`SPLASH_WAIT` at most), then starts the watchdog, then this start's accounting: one small
/// read of the data partition, through `data::read`, so nothing planted there can make it wait. The writes are the flusher's, on its own
/// thread. True: start in safe mode. The ui-up thread calls it before ui-up.
pub fn start_after(gate: &FirstCommit, cfg: Config) -> bool {
    if !gate.wait(SPLASH_WAIT) {
        log::warn!("no frame on screen within {SPLASH_WAIT:?}; starting the health layer anyway");
    }
    let watch_cfg = cfg.clone();
    spawn("watchdog", move || watch(&watch_cfg)); // first: it needs nothing from the data partition
    let f = facts(&cfg);
    let mut store = Store::load(&cfg.store);
    let safe = {
        let mut g = state();
        let early = g.take().unwrap_or_default(); // errors from before tier 2, and the watchdog's state
        for e in early.store.errors {
            store.error(e);
        }
        let safe = store.start(&f);
        let c = store.counts;
        log::info!(
            "health: boot {}, restarts {}, unclean stops {}, rsts {}{}",
            c.boots,
            c.process_restarts,
            c.unclean_stops,
            f.rsts.map_or("unknown".into(), |r| format!("{r:#x}")),
            if f.clean { ", after a deliberate shutdown" } else { "" }
        );
        if safe {
            log::warn!(
                "health: safe mode, so no wireless and no resume: {} crashes or watchdog resets within {} min, {} unclean stops in a row within {} s of a boot",
                store.crashes.len(),
                CRASH_LOOP.1 / 60,
                store.short_stops,
                store::SHORT_STOPS.1
            );
        }
        let watchdog = if early.watchdog.is_empty() { "starting".into() } else { early.watchdog };
        *g = Some(State { base: c, store, safe, watchdog });
        safe
    };
    if f.clean {
        let _ = std::fs::remove_file(&cfg.clean);
    }
    spawn("health", move || {
        loop {
            flush(&cfg.store, &cfg.uptime); // this start's accounting at once, then once a minute
            std::thread::sleep(FLUSH);
        }
    });
    safe
}

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) {
    if let Err(e) = std::thread::Builder::new().name(name.into()).spawn(f) {
        log::error!("health: no {name} thread: {e}");
    }
}

/// The counts and running time to the data partition, written whole and atomically. The lock is not held while it writes.
fn flush(path: &Path, uptime: &Path) {
    static WARNED: AtomicBool = AtomicBool::new(false);
    let _one = WRITING.lock().unwrap_or_else(PoisonError::into_inner);
    let snapshot = {
        let mut g = state();
        let Some(s) = g.as_mut() else { return };
        s.store.counts = live(s.base);
        if let Some(up) = uptime_s(uptime) {
            s.store.run_s = s.store.run_s.max(s.store.now(up));
        }
        s.store.clone()
    };
    if let Err(e) = snapshot.save(path)
        && !WARNED.swap(true, Relaxed)
    {
        log::warn!("health: {}: {e}; the counts stay in memory", path.display());
    }
}

/// The watchdog thread: feeds the device while the loops beat; once one stalls, records why and stops for good.
fn watch(cfg: &Config) {
    if !cfg.watchdog {
        let done = watchdog::disarm(&cfg.device).map_or_else(|e| format!("{}: {e}", cfg.device.display()), |()| "stopped".into());
        log::warn!("watchdog: off (ONEAUTO_WATCHDOG=off): {done}");
        return set_watchdog("off (ONEAUTO_WATCHDOG=off)".into());
    }
    let Some(mut dev) = watchdog::open(&cfg.device, std::thread::sleep) else {
        return set_watchdog("none here".into());
    };
    log::info!("watchdog: {} armed: the Pi resets {:?} after a loop stalls past its limit", cfg.device.display(), watchdog::HW_TIMEOUT);
    set_watchdog("armed".into());
    let why = watchdog::feed(&mut dev, &mut watchdog::Watch::new(&watchdog::LOOPS, Instant::now()), Instant::now, std::thread::sleep);
    log::error!("watchdog: {why}; no more pings: the Pi resets within {:?}", watchdog::HW_TIMEOUT);
    set_watchdog(format!("starving: {why}"));
    error(format!("watchdog: {why}"));
    // B-H1: the mark that tells the next start this reset is the watchdog's, on the data partition before it comes.
    state().get_or_insert_with(State::default).store.stalled = true;
    flush(&cfg.store, &cfg.uptime);
    // The device stays open: no later OneAuto can take it over from this hung one, and the reset comes.
    loop {
        std::thread::park();
    }
}

/// The health screen's model.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Health {
    pub uptime: Option<Duration>,
    /// MemAvailable and MemTotal, in kB.
    pub memory_kb: Option<(u64, u64)>,
    pub temp_c: Option<f32>,
    /// diagnostics::throttled_line's, "throttled: ...".
    pub throttled: String,
    pub counts: Counts,
    /// The last errors, oldest first: this run's and the runs' before it.
    pub errors: Vec<String>,
    pub watchdog: String,
    pub safe_mode: bool,
    pub tiers: &'static [(&'static str, u8)],
}

/// `MemAvailable` and `MemTotal` from /proc/meminfo, in kB.
pub fn parse_meminfo(s: &str) -> Option<(u64, u64)> {
    let kb = |key: &str| s.lines().find_map(|l| l.strip_prefix(key)?.trim().strip_suffix("kB")?.trim().parse().ok());
    Some((kb("MemAvailable:")?, kb("MemTotal:")?))
}

/// The current values; `root` is "/" on the Pi. A few small reads and the firmware mailbox: about once a second.
pub fn snapshot(root: &Path) -> Health {
    let read = |p: &str| std::fs::read_to_string(root.join(p)).ok();
    let (counts, errors, watchdog, safe_mode) = match state().as_ref() {
        Some(s) => (live(s.base), s.store.errors.clone(), s.watchdog.clone(), s.safe),
        None => (live(Counts::default()), Vec::new(), String::new(), false),
    };
    Health {
        uptime: read("proc/uptime").as_deref().and_then(crate::boot::parse_uptime),
        memory_kb: read("proc/meminfo").as_deref().and_then(parse_meminfo),
        temp_c: read(crate::diagnostics::TEMP_PATH).as_deref().and_then(crate::diagnostics::parse_temp),
        throttled: crate::diagnostics::throttled_line(root),
        counts,
        errors,
        watchdog: if watchdog.is_empty() { "not started".into() } else { watchdog },
        safe_mode,
        tiers: &TIERS,
    }
}

impl Health {
    /// The Diagnostics page's lines; it shows the temperature and the throttling on lines of its own.
    pub fn lines(&self) -> String {
        let up = self.uptime.map_or("n/a".into(), |d| {
            let s = d.as_secs();
            format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
        });
        let mem = self.memory_kb.map_or("n/a".into(), |(free, total)| format!("{}/{} MB free", free / 1024, total / 1024));
        let c = &self.counts;
        let mut l = vec![
            format!("health: up {up}, memory {mem}, watchdog {}", self.watchdog),
            format!(
                "restarts: process {}, unclean stops {}, decoder {}; session errors {}, audio underruns {}; boots {}",
                c.process_restarts, c.unclean_stops, c.decoder_restarts, c.session_errors, c.audio_underruns, c.boots
            ),
        ];
        if self.safe_mode {
            l.push("safe mode after repeated crashes or watchdog resets; wireless and resume off".into());
        }
        let tier = |t: u8| self.tiers.iter().filter(|f| f.1 == t).map(|f| f.0).collect::<Vec<_>>().join(", ");
        l.push(format!("tiers: 0 {} | 1 {} | 2 {} | 3 {}", tier(0), tier(1), tier(2), tier(3)));
        l.extend(self.errors.last().map(|e| format!("last error: {e}")));
        l.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meminfo() {
        let s = "MemTotal:        3885416 kB\nMemFree:         3412780 kB\nMemAvailable:    3600000 kB\n";
        assert_eq!(parse_meminfo(s), Some((3600000, 3885416)));
        assert_eq!(parse_meminfo("MemTotal: 1 kB\n"), None);
    }

    #[test]
    fn lines_in_the_diagnostics_style() {
        let h = Health {
            uptime: Some(Duration::from_secs(3723)),
            memory_kb: Some((612 * 1024, 3794 * 1024)),
            counts: Counts { boots: 41, process_restarts: 2, decoder_restarts: 5, session_errors: 3, audio_underruns: 12, ..Counts::default() },
            errors: vec!["old".into(), "session: phone disconnected".into()],
            watchdog: "armed".into(),
            safe_mode: true,
            tiers: &TIERS,
            ..Health::default()
        };
        assert_eq!(
            h.lines(),
            "health: up 1:02:03, memory 612/3794 MB free, watchdog armed\n\
             restarts: process 2, unclean stops 0, decoder 5; session errors 3, audio underruns 12; boots 41\n\
             safe mode after repeated crashes or watchdog resets; wireless and resume off\n\
             tiers: 0 display, splash, settings | 1 USB phone, Android Auto, audio, mic, input | 2 watchdog, health, wireless | 3 diagnostics\n\
             last error: session: phone disconnected"
        );
    }

    fn config(dir: &Path) -> Config {
        Config {
            store: dir.join("health.toml"),
            clean: dir.join("clean-shutdown"),
            exits: dir.join("exits"),
            rsts: vec![dir.join("rsts")],
            boot_id: dir.join("boot_id"),
            uptime: dir.join("uptime"),
            device: dir.join("watchdog"),
            watchdog: false, // the feeder would run for the rest of the tests; `off` touches the device once
        }
    }

    /// R-I2: what a OneAuto compromised once could leave at the store or its temp file never blocks the start, and the
    /// watchdog starts whatever the store is.
    #[test]
    fn a_planted_store_never_blocks_the_start() {
        use rustix::fs::{CWD, FileType, Mode, mknodat};
        let fifo = |p: &Path| mknodat(CWD, p, FileType::Fifo, Mode::from_raw_mode(0o600), 0).unwrap();
        type Plant<'a> = (&'a str, &'a dyn Fn(&Path));
        let plant: [Plant; 4] = [
            ("fifo", &|p| fifo(p)),
            ("fifo-tmp", &|p| fifo(&p.with_extension("toml.tmp"))),
            ("link", &|p| std::os::unix::fs::symlink("/dev/zero", p).unwrap()),
            ("dir", &|p| std::fs::create_dir(p).unwrap()),
        ];
        for (name, plant) in plant {
            let dir = std::env::temp_dir().join(format!("oneauto-health-planted-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let cfg = config(&dir);
            std::fs::write(&cfg.device, b"").unwrap();
            plant(&cfg.store);
            let gate = FirstCommit::new();
            gate.signal();
            let (tx, rx) = std::sync::mpsc::channel();
            let c = cfg.clone();
            std::thread::spawn(move || tx.send(start_after(&gate, c)));
            assert_eq!(rx.recv_timeout(Duration::from_secs(3)), Ok(false), "{name}: the start blocked or failed");
            let deadline = Instant::now() + Duration::from_secs(3);
            while std::fs::read(&cfg.device).unwrap() != b"V" {
                assert!(Instant::now() < deadline, "{name}: the watchdog never started");
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }

    /// Nothing happens before the first frame: no read of the data partition, no write, no watchdog. After it, the accounting is
    /// written and the device gets the dev switch's magic close.
    #[test]
    fn nothing_before_the_first_frame() {
        let dir = std::env::temp_dir().join(format!("oneauto-health-start-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = config(&dir);
        std::fs::write(&cfg.device, b"").unwrap();
        std::fs::write(&cfg.boot_id, "b1\n").unwrap();
        std::fs::write(&cfg.uptime, "2.50 1.00\n").unwrap();
        std::fs::write(&cfg.rsts[0], [0, 0, 0x10, 0]).unwrap();
        std::fs::write(&cfg.clean, b"").unwrap();
        let gate = FirstCommit::new();
        let (g, c) = (gate.clone(), cfg.clone());
        let t = std::thread::spawn(move || start_after(&g, c));
        std::thread::sleep(Duration::from_millis(300));
        assert!(!cfg.store.exists() && cfg.clean.exists(), "the data partition touched before the first frame");
        assert_eq!(std::fs::read(&cfg.device).unwrap(), b"", "the watchdog touched before the first frame");
        gate.signal();
        assert!(!t.join().unwrap(), "no safe mode on a first boot");
        assert!(!cfg.clean.exists(), "the shutdown's marker is taken");
        let deadline = Instant::now() + Duration::from_secs(5);
        while !cfg.store.exists() {
            assert!(Instant::now() < deadline, "the flusher never wrote the accounting");
            std::thread::sleep(Duration::from_millis(20));
        }
        let s = Store::load(&cfg.store);
        assert_eq!((s.boot_id.as_str(), s.counts.boots, s.run_s), ("b1", 1, 2));
        while std::fs::read(&cfg.device).unwrap() != b"V" {
            assert!(Instant::now() < deadline, "the dev switch never stopped the watchdog");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
