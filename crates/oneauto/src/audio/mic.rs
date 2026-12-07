// SPDX-License-Identifier: GPL-3.0-or-later
//! The mic thread: while the phone has the mic open, 16 kHz mono S16_LE from ALSA, one message per
//! 10 ms period stamped with CLOCK_MONOTONIC µs (or wall-clock µs with `ONEAUTO_MIC_CLOCK=wall`),
//! through the outbox (docs/protocol/input-audio-and-focus.md 4.4). While a Bluetooth call holds the tap (M5b, RB8), the periods go to
//! the call instead, and the device stays open for it whatever the phone's AA mic does.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed, Ordering::SeqCst};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TryRecvError, sync_channel};
use std::sync::{Mutex, MutexGuard};
use std::thread::sleep;
use std::time::{Duration, Instant};

use aa_channels::mic_message;
use oneauto_dsp::CallCleaner;
use alsa::Direction;
use alsa::pcm::Format;

use super::out::{Card, ERROR_EVERY, Error, cards, configure, open_pcm, quiet_alsa};
use crate::boot::{monotonic_us, wall_us};
use crate::display::run::once_per;
use crate::outbox::Outbox;
use crate::panics::restarting;
use crate::screen::{FirstCommit, SPLASH_WAIT};
use crate::settings::SettingsHub;

const RATE: u32 = 16_000;
/// 10 ms: 320 bytes a message, what LIVI ends up sending.
const PERIOD: usize = 160;
const PERIOD_TIME: Duration = Duration::from_millis(10);
/// O-17: how often a mic that is wanted and missing (or failed) is looked for again.
const LOOK_EVERY: Duration = Duration::from_secs(1);

/// O-17: the mic is wanted and none opens (no card can capture, or its open failed): a call says "No microphone".
static MISSING: AtomicBool = AtomicBool::new(false);

/// O-17: no mic opened when one was last wanted.
pub fn missing() -> bool {
    MISSING.load(Relaxed)
}

/// The mic thread's switch: open while the phone wants mic data. Clones share the one thread, which
/// returns once every clone is gone. Never blocks.
#[derive(Clone)]
pub struct Mic {
    /// The phone's latest command, which the thread acts on however many came before it.
    open: Arc<AtomicBool>,
    /// A call's tap: while set, every period goes here and none to the outbox.
    call: Arc<Mutex<Option<SyncSender<Vec<i16>>>>>,
    /// Wakes the thread. Bounded: a full channel loses only a wake-up while 8 wait to be taken.
    wake: SyncSender<()>,
    /// Call clean-up (echo and noise): the far end goes in through `far`, the mic thread cleans the call's periods.
    clean: Shared,
}

/// The cleaner and its switch (the `call_cleanup` setting, read once a second while a call is on).
#[derive(Clone)]
struct Shared(Arc<(AtomicBool, Mutex<Box<CallCleaner>>, AtomicBool)>);

/// The mic thread's end of a `Mic`.
struct Commands {
    open: Arc<AtomicBool>,
    call: Arc<Mutex<Option<SyncSender<Vec<i16>>>>>,
    wake: Receiver<()>,
    clean: Shared,
}

impl Mic {
    /// Starts the mic thread, closed. It waits for the splash (`SPLASH_WAIT` at most) before any ALSA
    /// work. At every open the device is the `mic` setting, if set (R38), else `device`, else the
    /// first card that can capture.
    pub fn spawn(outbox: Outbox, device: Option<String>, splash: FirstCommit, settings: Option<SettingsHub>) -> Mic {
        let (wake, woken) = sync_channel(8);
        let (open, call) = (Arc::new(AtomicBool::new(false)), Arc::new(Mutex::new(None)));
        let clean = Shared(Arc::new((AtomicBool::new(true), Mutex::new(CallCleaner::new(RATE)), AtomicBool::new(false))));
        let rx = Commands { open: open.clone(), call: Arc::clone(&call), wake: woken, clean: clean.clone() };
        let start = move || {
            if !splash.wait(SPLASH_WAIT) {
                log::warn!("no frame on screen within {SPLASH_WAIT:?}; starting the mic anyway");
            }
            // The commands outlive a panic; the phone's next open finds the thread again.
            restarting("mic", || run(&rx, &outbox, device.as_deref(), settings.as_ref()))
        };
        std::thread::Builder::new().name("mic".into()).spawn(start).expect("start the mic thread");
        Mic { open, call, wake, clean }
    }

    /// A call takes the mic (`Some`), or gives it back (`None`). Idempotent; never blocks.
    pub fn call(&self, tap: Option<SyncSender<Vec<i16>>>) {
        self.clean.0.2.store(false, Relaxed);
        if tap.is_some() {
            lock(&self.clean.0.1).reset();
        }
        *lock(&self.call) = tap;
        let _ = self.wake.try_send(());
    }

    /// The Calibrate microphone page takes the raw periods (no correction, no clean-up) in a call's place, or gives them back
    /// (`None`). False, and nothing taken, while a call has the tap.
    pub fn raw(&self, tap: Option<SyncSender<Vec<i16>>>) -> bool {
        let mut slot = lock(&self.call);
        if tap.is_some() && slot.is_some() {
            return false;
        }
        self.clean.0.2.store(tap.is_some(), Relaxed);
        *slot = tap;
        drop(slot);
        let _ = self.wake.try_send(());
        true
    }

    /// What the call plays to the speakers (16 kHz), the echo canceller's reference. Never waits for long.
    pub fn far(&self, pcm: &[i16]) {
        if self.clean.0.0.load(Relaxed) && lock(&self.call).is_some() {
            lock(&self.clean.0.1).far(pcm);
        }
    }

    /// Idempotent.
    pub fn open(&self) {
        self.set(true);
    }

    /// Idempotent. Capture stops within a period; what it captured since is dropped.
    pub fn close(&self) {
        self.set(false);
    }

    fn set(&self, open: bool) {
        self.open.store(open, SeqCst);
        let _ = self.wake.try_send(()); // after the store: the wake-up the thread takes sees it
    }
}

/// The mic timestamps' clock and its name for the log, from `ONEAUTO_MIC_CLOCK`'s value: "wall" for
/// wall-clock µs since 1970 as LIVI sends (the fallback), anything else (or nothing) for
/// CLOCK_MONOTONIC µs (docs/protocol/input-audio-and-focus.md 4.4, 10.3).
pub fn mic_clock(value: Option<&str>) -> (fn() -> u64, &'static str) {
    match value {
        Some("wall") => (wall_us, "wall-clock µs since 1970 (ONEAUTO_MIC_CLOCK=wall)"),
        _ => (monotonic_us, "monotonic µs"),
    }
}

/// pre2: the microphone's role, apart from the output's: `plughw:CARD=<id>,DEV=0` for the card the `mic` setting saved
/// ("card:<id>") while it is plugged in and records, else `env` (`ONEAUTO_MIC`), else the first of `cards` that records.
pub fn mic_device(cards: &[Card], setting: &str, env: Option<&str>) -> Option<String> {
    let at = |c: &Card| format!("plughw:CARD={},DEV=0", c.id);
    let saved = setting.strip_prefix("card:").and_then(|id| cards.iter().find(|c| c.capture && c.id == id));
    saved.map(at).or_else(|| env.map(str::to_string)).or_else(|| cards.iter().find(|c| c.capture).map(at))
}

fn run(rx: &Commands, outbox: &Outbox, device: Option<&str>, settings: Option<&SettingsHub>) {
    quiet_alsa();
    let (clock, name) = mic_clock(std::env::var("ONEAUTO_MIC_CLOCK").ok().as_deref());
    log::info!("mic clock: {name}");
    let mut logged = None;
    while rx.until(true) {
        let set = settings.map(|h| h.get().mic).unwrap_or_default();
        // A device named by hand in the file is taken as it is; a card chosen in Settings, or none, by its role.
        let found = if !set.is_empty() && !set.starts_with("card:") { Some(set) } else { mic_device(&cards(), &set, device) };
        let why = match &found {
            None => "mic: no sound card can capture; set ONEAUTO_MIC to an ALSA device".to_string(),
            Some(device) => match capture(device, rx, outbox, clock, settings) {
                Ok(true) => continue,
                Ok(false) => return,
                Err(e) => format!("mic {device}: {e}"),
            },
        };
        // O-17: a missing or failed mic is looked for again every second while it is wanted (one plugged in during a
        // call is found), and the call says so meanwhile; logged once a minute.
        MISSING.store(true, Relaxed);
        if once_per(ERROR_EVERY, &mut logged, Instant::now()) {
            log::error!("{why}; looking again every {LOOK_EVERY:?} while it is wanted");
        }
        if !rx.pause(LOOK_EVERY) {
            return;
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Commands {
    /// The phone has its AA mic open, or a call has the tap.
    fn wanted(&self) -> bool {
        self.open.load(SeqCst) || lock(&self.call).is_some()
    }

    /// Waits until the latest command is `want`; false once every `Mic` is gone.
    fn until(&self, want: bool) -> bool {
        while self.wanted() != want {
            if self.wake.recv().is_err() {
                return false;
            }
        }
        true
    }

    /// Waits `d` or until a command comes; false once every `Mic` is gone.
    fn pause(&self, d: Duration) -> bool {
        !matches!(self.wake.recv_timeout(d), Err(RecvTimeoutError::Disconnected))
    }

    /// The latest command; `None` once every `Mic` is gone.
    fn latest(&self) -> Option<bool> {
        loop {
            match self.wake.try_recv() {
                Ok(()) => {}
                Err(TryRecvError::Empty) => return Some(self.wanted()),
                Err(TryRecvError::Disconnected) => return None,
            }
        }
    }
}

/// Opens `device` and sends what it captures until the close (`Ok(true)`) or until every `Mic` is
/// gone (`Ok(false)`); the device is closed on return. An outbox that refuses (no session, or full)
/// costs that period: the capture never waits for the session.
fn capture(device: &str, rx: &Commands, outbox: &Outbox, clock: fn() -> u64, settings: Option<&SettingsHub>) -> Result<bool, Error> {
    let pcm = open_pcm(device, Direction::Capture)?;
    let (_, params) = configure(&pcm, RATE, 1, PERIOD, &[Format::S16LE])?; // not inside log!: its arguments run only when info is on
    log::info!("mic {device}: opened, {params}");
    MISSING.store(false, Relaxed);
    let (io, buffer) = (pcm.io_i16()?, pcm.hw_params_current()?.get_buffer_size()?);
    let (mut sent, mut dropped, mut to_call, mut warned) = (0u32, 0u32, 0u32, None);
    let mut period = [0i16; PERIOD];
    let end = loop {
        let frames = match io.readi(&mut period) {
            Ok(n) => n,
            // An overrun (EPIPE) or a suspend: prepare the device and go on. Anything else: it is gone.
            Err(e) => match pcm.try_recover(e, true) {
                Ok(()) => {
                    if once_per(ERROR_EVERY, &mut warned, Instant::now()) {
                        log::warn!("mic {device}: {e}; prepared it again");
                    }
                    continue;
                }
                Err(e) => break Err(e.into()),
            },
        };
        let at = clock();
        // A clocked device that held a whole buffer would have overrun: this one (the null PCM) is
        // not clocked, so pace it here.
        if matches!(pcm.avail(), Ok(a) if a >= buffer) {
            sleep(PERIOD_TIME);
        }
        match rx.latest() {
            Some(true) => {}
            Some(false) => break Ok(true),
            None => break Ok(false),
        }
        if let Some(tap) = lock(&rx.call).as_ref() {
            if let (0, Some(h)) = (to_call % 100, settings) {
                let set = h.get();
                rx.clean.0.0.store(set.call_cleanup, Relaxed);
                if let Some(g) = oneauto_dsp::mic_eq_parse(&set.call_mic_eq) {
                    lock(&rx.clean.0.1).set_mic_eq(&g);
                }
            }
            // The correction belongs to the microphone: it runs with the clean-up off too. The calibration takes the raw capture.
            if !rx.clean.0.2.load(Relaxed) {
                if rx.clean.0.0.load(Relaxed) {
                    lock(&rx.clean.0.1).process(&mut period[..frames]);
                } else {
                    lock(&rx.clean.0.1).equalise(&mut period[..frames]);
                }
            }
            // A full tap loses this period: the call's bridge keeps only the newest 80 ms anyway.
            let _ = tap.try_send(period[..frames].to_vec());
            to_call += 1;
            continue;
        }
        let bytes: Vec<u8> = period[..frames].iter().flat_map(|s| s.to_le_bytes()).collect();
        if outbox.send(mic_message(at, &bytes)) {
            sent += 1;
        } else {
            dropped += 1;
        }
    };
    log::info!("mic {device}: closed; sent {sent} periods, the outbox refused {dropped}, {to_call} to a call");
    end
}
