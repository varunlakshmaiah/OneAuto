// SPDX-License-Identifier: GPL-3.0-or-later
//! The connect-and-session round, its errors, and M0's session: send the version request, then
//! hand every frame from the phone to `on_frame`.

use std::time::Duration;

use aa_session::frame::{Frame, FrameError, message_id};
use aa_session::reader::FrameReader;
use aa_session::tls::TlsError;
use aa_session::version::version_request;
use aa_transport::error::TransportError;
use aa_transport::usb::Link;

pub const RETRY_NO_PHONE: Duration = Duration::from_secs(1);
pub const RETRY_PERMISSION: Duration = Duration::from_secs(5);
/// The longest wait between sessions that keep failing (`backoff`).
pub const RETRY_MAX: Duration = Duration::from_secs(30);

std::thread_local! {
    /// Sessions in a row that ended with an error (the session loop's thread).
    static FAILED: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// The wait after a failed session: `base` twice, then twice as long each time, up to RETRY_MAX (on the Pi a cable
/// phone stuck elsewhere failed its session every 3 s for minutes).
fn backoff(base: Duration) -> Duration {
    let n = FAILED.get() + 1;
    FAILED.set(n);
    if n <= 2 { base } else { base.saturating_mul(1 << (n - 2).min(5)).min(RETRY_MAX.max(base)) }
}

/// Between rounds the session loop waits on purpose (`run_once`'s back-off, up to RETRY_MAX): idle for the watchdog
/// until the next round's beat, so a phone whose sessions keep failing never reads as a hang (bug audit C1: the 30 s
/// back-off was the loop's whole limit, and the Pi reset every two minutes for as long as that phone was there).
pub fn rest(heart: &crate::health::watchdog::Heart, wait: Duration, sleep: impl FnOnce(Duration)) {
    heart.idle();
    sleep(wait);
}

const LOGGED_BYTES: usize = 32;

#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error(transparent)]
    Transport(#[from] TransportError),
    #[error("bad frame from phone: {0}")]
    Frame(#[from] FrameError),
    #[error(transparent)]
    Tls(#[from] TlsError),
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error("video capture: {0}")]
    Capture(String),
}

/// R133: Bluetooth channel 10 only on a wireless session, once the adapter's address is known (R124);
/// a USB session's discovery stays what it was before M5.
pub fn with_bluetooth(cfg: aa_channels::HeadUnitConfig, wireless: bool, address: Option<String>) -> aa_channels::HeadUnitConfig {
    if !wireless {
        return cfg;
    }
    aa_channels::HeadUnitConfig { bt_address: address, bt_bonded: aa_wireless::bonded, ..cfg }
}

/// Runs until the link or the phone's framing fails; never returns `Ok` while the phone stays.
pub fn run_m0<L: Link>(link: &mut L, on_frame: &mut dyn FnMut(&Frame)) -> Result<(), SessionError> {
    link.write(&version_request())?;
    let mut reader = FrameReader::default();
    loop {
        reader.push(&link.read()?);
        while let Some(frame) = reader.next_frame()? {
            on_frame(&frame);
        }
    }
}

/// One log line per frame: header fields, message id and the first 32 payload bytes in hex.
pub fn format_frame(f: &Frame) -> String {
    let msg = message_id(&f.payload).map_or_else(|| "none".to_string(), |id| format!("{id:#06x}"));
    let data: Vec<String> = f.payload.iter().take(LOGGED_BYTES).map(|b| format!("{b:02x}")).collect();
    format!("ch={} flags={:#04x} len={} msg={msg} data={}", f.channel, f.flags, f.payload.len(), data.join(" "))
}

/// A session that ended with an error, for the health counts and their last errors.
fn counted(err: &SessionError) {
    crate::health::SESSION_ERRORS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    crate::health::error(format!("session: {err}"));
}

/// One connect-and-session round. Returns how long to wait before the next round, so a phone
/// that keeps failing straight after connecting cannot spin the loop or flood the log.
/// A TLS failure (usually a missing or bad head-unit certificate) waits the longer delay.
pub fn run_once<L: Link>(
    connect: impl FnOnce() -> Result<L, TransportError>,
    session: impl FnOnce(&mut L) -> Result<(), SessionError>,
) -> Duration {
    match connect() {
        Ok(mut link) => {
            // The USB line stays as M0's: the hardware checklist looks for it.
            log::info!("{}", if link.wireless() { "phone connected over wifi" } else { "phone connected in accessory mode" });
            match session(&mut link) {
                Err(SessionError::Transport(TransportError::Preempted)) => {
                    log::info!("session ended: a phone on the cable takes over");
                    FAILED.set(0);
                    Duration::ZERO
                }
                Ok(()) => {
                    log::info!("session ended by the phone");
                    FAILED.set(0);
                    RETRY_NO_PHONE
                }
                // A phone found in accessory mode whose sessions fail (an earlier session's data, or failure after
                // failure): its device is reset (`Stale`: once per attach), so it re-enumerates and starts clean.
                Err(err) if link.reset_stale() => {
                    log::warn!("session ended: {err}; the phone on the cable is stuck in an earlier state: its USB device was reset");
                    counted(&err);
                    FAILED.set(0);
                    RETRY_NO_PHONE
                }
                Err(err @ SessionError::Tls(_)) => {
                    log::error!("session ended: {err} ({err:?})");
                    counted(&err);
                    backoff(RETRY_PERMISSION)
                }
                Err(err) => {
                    log::warn!("session ended: {err} ({err:?})");
                    counted(&err);
                    backoff(RETRY_NO_PHONE)
                }
            }
        }
        Err(TransportError::NoPhone) => {
            FAILED.set(0);
            RETRY_NO_PHONE
        }
        // Bug audit H4: a device that ignores the request is not probed every second (its port is given up, too).
        Err(err @ TransportError::NoAccessory(_)) => {
            log::warn!("{err}: the phone ignored the accessory request; check the identification strings in docs/protocol/checked-values.md");
            backoff(RETRY_NO_PHONE)
        }
        Err(err @ TransportError::PermissionDenied(_)) => {
            log::error!("{err}");
            RETRY_PERMISSION
        }
        Err(err) => {
            log::warn!("{err}");
            RETRY_NO_PHONE
        }
    }
}

#[cfg(test)]
mod watchdog_tests {
    use std::cell::Cell;
    use std::time::Instant;

    use super::*;
    use crate::health::watchdog::{Heart, Watch};

    /// Bug audit C1: rounds that keep failing, each as slow as a round gets (a connect and a failed session, 25 s) and
    /// each followed by the longest back-off, never starve the watchdog when the wait is a `rest`; with a plain sleep
    /// (the code before) the same rounds do; and a round stuck with no beat still trips it at the limit.
    #[test]
    fn failing_rounds_rest_idle_but_a_stuck_round_trips() {
        const LIMIT: Duration = Duration::from_secs(30); // LOOPS' session limit
        let (name, heart, limit) = crate::health::watchdog::LOOPS[0];
        assert!(name == "session" && std::ptr::eq(heart, &crate::health::SESSION) && limit == LIMIT);
        let start = Instant::now();
        // `d` of time going by, the feeder looking each second: the second it saw a stall, if it did.
        let pass = |watch: &mut Watch, now: &Cell<Instant>, d: Duration| -> Option<u64> {
            (1..=d.as_secs()).find(|_| {
                now.set(now.get() + Duration::from_secs(1));
                watch.stalled(now.get()).is_some()
            })
        };
        let rounds = |rested: bool| -> bool {
            let heart = Heart::new();
            let loops = [("session", &heart, LIMIT)];
            let (now, mut watch) = (Cell::new(start), Watch::new(&loops, start));
            (0..10).any(|_| {
                heart.beat();
                let busy = pass(&mut watch, &now, Duration::from_secs(25)).is_some();
                let mut waited = None;
                if rested {
                    rest(&heart, RETRY_MAX, |d| waited = pass(&mut watch, &now, d));
                } else {
                    waited = pass(&mut watch, &now, RETRY_MAX);
                }
                busy || waited.is_some()
            })
        };
        assert!(!rounds(true), "a failing phone's rounds starved the watchdog");
        assert!(rounds(false), "without the rest the same rounds should starve it (the test sees the bug)");
        // A round stuck past the limit, with no rest: tripped at 30 s.
        let heart = Heart::new();
        let loops = [("session", &heart, LIMIT)];
        let (now, mut watch) = (Cell::new(start), Watch::new(&loops, start));
        heart.beat();
        // The feeder sees the beat at its next look, and the limit runs from there.
        let tripped = pass(&mut watch, &now, Duration::from_secs(60));
        assert!(matches!(tripped, Some(30 | 31)), "a stuck round tripped at {tripped:?} s");
    }
}
