// SPDX-License-Identifier: GPL-3.0-or-later
//! f-install: the amplifier's remote-on output, sequenced with the audio device so neither end pops: on `SETTLE` after
//! the device has opened (the DAC's own open click is over, the first silence is playing), and off `OFF_WAIT` before
//! the device closes for the shutdown (the amplifier is muted before the DAC's close click). Root's oneauto-power
//! drives the pin (`a` on, `m` off through its FIFO), and only when "Ignition and power latch" is added with an
//! amplifier pin: otherwise it ignores both bytes. Moves between cards and rate changes keep it on (each fades).

use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use super::{REQUEST_PATH, Request, request};

/// After the device opens, the amplifier is switched on this much later.
pub const SETTLE: Duration = Duration::from_millis(250);
/// The amplifier is switched off this long before the device closes (its remote input mutes in well under that).
pub const OFF_WAIT: Duration = Duration::from_millis(150);

/// The sequence, pure: what to ask of root, and when.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Amp {
    on: bool,
    opened: Option<Instant>,
}

impl Amp {
    /// The audio device opened (or opened again): the amplifier follows `SETTLE` later, if it is off.
    pub fn opened(&mut self, now: Instant) {
        if !self.on && self.opened.is_none() {
            self.opened = Some(now);
        }
    }

    /// A pass of the audio loop: `Some(true)` when the amplifier is to be switched on now.
    pub fn tick(&mut self, now: Instant) -> Option<bool> {
        let at = self.opened?;
        (now.saturating_duration_since(at) >= SETTLE).then(|| {
            (self.on, self.opened) = (true, None);
            true
        })
    }

    /// The device is about to close for good (the shutdown): `Some(false)` when the amplifier is to be switched off
    /// first, and the caller waits `OFF_WAIT` before it closes the device.
    pub fn closing(&mut self) -> Option<bool> {
        self.opened = None;
        std::mem::replace(&mut self.on, false).then_some(false)
    }
}

static AMP: Mutex<Amp> = Mutex::new(Amp { on: false, opened: None });

fn ask(on: bool) {
    let r = if on { Request::AmpOn } else { Request::AmpOff };
    if let Err(e) = request(std::path::Path::new(REQUEST_PATH), r) {
        log::debug!("amplifier: {r:?} not asked of oneauto-power: {e}"); // none on the bench, or no root helper
    }
}

/// The audio thread: its device opened.
pub fn opened() {
    AMP.lock().unwrap_or_else(PoisonError::into_inner).opened(Instant::now());
}

/// The audio thread, at each period: switches the amplifier on once the device has settled.
pub fn tick() {
    let r = AMP.lock().unwrap_or_else(PoisonError::into_inner).tick(Instant::now());
    if let Some(on) = r {
        ask(on);
    }
}

/// The audio thread, before it closes the device for the shutdown: the amplifier off, then `OFF_WAIT`.
pub fn before_close() {
    let r = AMP.lock().unwrap_or_else(PoisonError::into_inner).closing();
    if let Some(on) = r {
        ask(on);
        std::thread::sleep(OFF_WAIT);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn on_after_the_device_settles_and_off_before_it_closes() {
        let (mut a, t) = (Amp::default(), Instant::now());
        assert_eq!(a.tick(t), None, "no device: nothing");
        assert_eq!(a.closing(), None, "off already: nothing to ask");
        a.opened(t);
        assert_eq!(a.tick(t + SETTLE / 2), None, "the DAC's open is not over");
        assert_eq!(a.tick(t + SETTLE), Some(true));
        assert_eq!(a.tick(t + SETTLE * 3), None, "asked once");
        // A move to another card opens again: the amplifier stays on, nothing asked.
        a.opened(t + SETTLE * 4);
        assert_eq!(a.tick(t + SETTLE * 9), None);
        assert_eq!(a.closing(), Some(false), "off before the close");
        assert_eq!(a.closing(), None);
        // A shutdown before it settled: it never came on, so nothing to switch off.
        let mut a = Amp::default();
        a.opened(t);
        assert_eq!(a.closing(), None);
        assert_eq!(a.tick(t + SETTLE * 2), None);
    }
}
