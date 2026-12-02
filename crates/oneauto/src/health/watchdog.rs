// SPDX-License-Identifier: GPL-3.0-or-later
//! The Pi's hardware watchdog (bcm2835-wdt, `/dev/watchdog`), fed by OneAuto itself, and only while its session,
//! display and audio loops come round. Tier 2: opened after the first frame.
//!
//! Who feeds it: a thread of OneAuto's, not BusyBox's `watchdog` daemon nor the kernel. Those would see only that the
//! system runs; init already restarts a OneAuto that dies. The feeder checks a heartbeat from each loop, so a loop
//! that hangs (in a driver, on a lock, in a write that never returns) starves the watchdog and the Pi resets. So does
//! a hung feeder, or a frozen kernel.
//!
//! Timing: a loop may be quiet for its limit (`LOOPS`): a decoder restart, a display reopen and an AOAP switch take a
//! few seconds at most. Past it the feeder stops for good, and the hardware resets the Pi `HW_TIMEOUT` later: the
//! driver's default and its maximum (PM_WDOG holds 20 bits of 1/65536 s). The same 15 s cover a OneAuto that dies:
//! init starts the next within a second, and its feeder opens the device once its first frame is up.
//!
//! Stopping: OneAuto never writes the magic 'V', as any exit of it is a crash; inittab's shutdown does, once OneAuto
//! is stopped (nowayout is off, linux.fragment), so the watchdog never fires during a shutdown.

use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::time::{Duration, Instant};

pub const DEVICE: &str = "/dev/watchdog";
/// How often the feeder pings, and checks the loops.
pub const PING: Duration = Duration::from_secs(1);
/// bcm2835-wdt's default timeout.
pub const HW_TIMEOUT: Duration = Duration::from_secs(15);
/// How often an open that failed (mdev may not have given the node to oneauto yet) is tried again.
const REOPEN: Duration = Duration::from_secs(5);

/// One loop's sign of life. `beat` is the only part that runs before the first frame: one relaxed add, no clock
/// and no system call.
pub struct Heart {
    beats: AtomicU32,
    idle: AtomicBool,
}

impl Heart {
    /// Idle until its first beat: a loop that has not started is not watched.
    pub const fn new() -> Self {
        Self { beats: AtomicU32::new(0), idle: AtomicBool::new(true) }
    }

    /// The loop came round.
    pub fn beat(&self) {
        self.beats.fetch_add(1, Relaxed);
        self.idle.store(false, Relaxed);
    }

    /// The loop waits for work with no deadline (no audio to play): not a stall however long it lasts. The next
    /// `beat` ends it.
    pub fn idle(&self) {
        self.idle.store(true, Relaxed);
    }
}

impl Default for Heart {
    fn default() -> Self {
        Self::new()
    }
}

pub static SESSION: Heart = Heart::new();
pub static DISPLAY: Heart = Heart::new();
pub static AUDIO: Heart = Heart::new();

/// The loops watched, and how long each may be quiet. The session's is the longest: finding a phone may probe a
/// few USB devices at 1 s each and wait 5 s for the AOAP re-enumeration.
pub static LOOPS: [(&str, &Heart, Duration); 3] = [
    ("session", &SESSION, Duration::from_secs(30)),
    ("display", &DISPLAY, Duration::from_secs(10)),
    ("audio", &AUDIO, Duration::from_secs(10)),
];

struct Pulse<'a> {
    name: &'a str,
    heart: &'a Heart,
    limit: Duration,
    seen: u32,
    since: Instant,
}

/// The feeder's view of the loops.
pub struct Watch<'a>(Vec<Pulse<'a>>);

impl<'a> Watch<'a> {
    pub fn new(loops: &'a [(&'a str, &'a Heart, Duration)], now: Instant) -> Self {
        Self(loops.iter().map(|&(name, heart, limit)| Pulse { name, heart, limit, seen: heart.beats.load(Relaxed), since: now }).collect())
    }

    /// The first loop quiet past its limit, said for the log; `None` while every loop is well.
    pub fn stalled(&mut self, now: Instant) -> Option<String> {
        for p in &mut self.0 {
            let beats = p.heart.beats.load(Relaxed);
            if beats != p.seen || p.heart.idle.load(Relaxed) {
                (p.seen, p.since) = (beats, now);
                continue;
            }
            let quiet = now.saturating_duration_since(p.since);
            if quiet >= p.limit {
                return Some(format!("the {} loop has not come round for {} s", p.name, quiet.as_secs()));
            }
        }
        None
    }
}

/// Pings `dev` every `PING` while every loop is well, and returns why it stopped. `now` and `sleep` are the test's
/// clock. A failed ping is logged once; the next may work, and if none does, the watchdog resets the Pi.
pub fn feed(dev: &mut impl Write, watch: &mut Watch, now: impl Fn() -> Instant, mut sleep: impl FnMut(Duration)) -> String {
    let mut warned = false;
    loop {
        if let Some(why) = watch.stalled(now()) {
            return why;
        }
        // Any byte but 'V' is a ping that keeps the watchdog armed.
        if let Err(e) = dev.write_all(b"\0").and_then(|()| dev.flush())
            && !std::mem::replace(&mut warned, true)
        {
            log::error!("watchdog: a ping failed: {e}");
        }
        sleep(PING);
    }
}

/// Opens the device, trying again every 5 s while it can't be (permissions not set yet, or a OneAuto before this one
/// still holding it). `None`: there is no watchdog here (QEMU, a Mac).
pub fn open(path: &Path, mut sleep: impl FnMut(Duration)) -> Option<File> {
    let mut logged = false;
    loop {
        match OpenOptions::new().write(true).open(path) {
            Ok(f) => return Some(f),
            Err(e) if e.kind() == ErrorKind::NotFound => {
                log::warn!("watchdog: {}: no such device; running without one", path.display());
                return None;
            }
            Err(e) => {
                if !std::mem::replace(&mut logged, true) {
                    log::warn!("watchdog: {}: {e}; trying again every {REOPEN:?}", path.display());
                }
                sleep(REOPEN);
            }
        }
    }
}

/// The dev image's switch (`ONEAUTO_WATCHDOG=off`): stops a watchdog the OneAuto before this one left running, with
/// the magic close, so a debugger can hold the process. Opening a stopped one and closing it the same way is a no-op.
pub fn disarm(path: &Path) -> std::io::Result<()> {
    OpenOptions::new().write(true).open(path)?.write_all(b"V")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    /// A fake clock: `sleep` moves it on and runs `world`, which beats the hearts as the loops would.
    fn run(loops: &[(&str, &Heart, Duration)], mut world: impl FnMut(Duration)) -> (String, Vec<u8>, Duration) {
        let t0 = Instant::now();
        let at = Cell::new(t0);
        let dev = RefCell::new(Vec::new());
        let mut watch = Watch::new(loops, t0);
        let why = feed(&mut *dev.borrow_mut(), &mut watch, || at.get(), |d| {
            at.set(at.get() + d);
            world(at.get() - t0);
        });
        (why, dev.into_inner(), at.get() - t0)
    }

    #[test]
    fn fed_while_the_loops_beat_and_starved_once_one_stops() {
        let (session, display) = (Heart::new(), Heart::new());
        let loops = [("session", &session, Duration::from_secs(30)), ("display", &display, Duration::from_secs(10))];
        let (why, pings, at) = run(&loops, |t| {
            session.beat();
            if t < Duration::from_secs(20) {
                display.beat(); // the display thread hangs at 20 s
            }
        });
        assert_eq!(why, "the display loop has not come round for 10 s");
        assert_eq!(at, Duration::from_secs(29), "its last beat at 19 s, starved 10 s later");
        assert_eq!(pings.len(), 29, "a ping a second until then");
        assert!(!pings.contains(&b'V'), "never the magic close");
    }

    #[test]
    fn an_idle_loop_is_never_a_stall() {
        let (audio, session) = (Heart::new(), Heart::new());
        let loops = [("audio", &audio, Duration::from_secs(10)), ("session", &session, Duration::from_secs(30))];
        audio.beat();
        audio.idle(); // no audio to play: blocked on its queue for ever
        let (why, _, at) = run(&loops, |t| {
            if t < Duration::from_secs(100) {
                session.beat();
            }
        });
        assert!(why.starts_with("the session loop") && at == Duration::from_secs(129), "{why} at {at:?}");
    }

    #[test]
    fn a_loop_that_never_started_is_not_watched_but_one_that_beat_once_is() {
        let (never, once) = (Heart::new(), Heart::new());
        let loops = [("never", &never, Duration::from_secs(1)), ("once", &once, Duration::from_secs(5))];
        once.beat();
        let (why, _, at) = run(&loops, |_| {});
        assert_eq!((why.as_str(), at), ("the once loop has not come round for 5 s", Duration::from_secs(5)));
    }

    fn temp(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("oneauto-watchdog-{}-{name}", std::process::id()))
    }

    #[test]
    fn open_gives_up_only_on_a_missing_device() {
        assert!(open(&temp("missing"), |_| panic!("no retry for a missing device")).is_none());
        let dev = temp("fake");
        std::fs::write(&dev, b"").unwrap();
        assert!(open(&dev, |_| {}).is_some());
        // A directory can't be opened for writing: tried again, as a node mdev hasn't given to oneauto yet would be.
        let dir = temp("dir");
        std::fs::create_dir_all(&dir).unwrap();
        let tries = Cell::new(0);
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            open(&dir, |_| {
                tries.set(tries.get() + 1);
                assert!(tries.get() < 3, "stop the test's retries");
            })
        }));
        assert_eq!(tries.get(), 3);
    }

    #[test]
    fn disarm_is_the_magic_close() {
        let dev = temp("disarm");
        std::fs::write(&dev, b"").unwrap();
        disarm(&dev).unwrap();
        assert_eq!(std::fs::read(&dev).unwrap(), b"V");
    }
}
