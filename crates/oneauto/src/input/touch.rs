// SPDX-License-Identifier: GPL-3.0-or-later
//! An evdev multi-touch (protocol B) screen's events as gestures (docs/protocol/input-audio-and-focus.md 5.3).

use aa_channels::PointerAction::{self, *};
use evdev::{AbsoluteAxisCode as Abs, EventSummary, SynchronizationCode};

use super::Gesture;

/// f-install: the touch calibration (oneauto_screen::Cal) the display thread sets from the settings, and whether the
/// calibration page is up (its taps are the panel's own, uncalibrated).
static CAL: std::sync::Mutex<Option<oneauto_screen::Cal>> = std::sync::Mutex::new(None);
static CALIBRATING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_calibration(c: Option<oneauto_screen::Cal>) {
    *CAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = c;
}

pub fn calibrating(on: bool) {
    CALIBRATING.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// A position as the panel's range scales it, through the calibration, on a `screen`-sized display.
fn calibrated((x, y): (i32, i32), screen: (u32, u32)) -> (i32, i32) {
    let cal = *CAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    match cal.filter(|_| !CALIBRATING.load(std::sync::atomic::Ordering::Relaxed)) {
        Some(c) => {
            let (cx, cy) = c.apply(f64::from(x), f64::from(y));
            (cx.round().clamp(0.0, f64::from(screen.0.max(1) - 1)) as i32, cy.round().clamp(0.0, f64::from(screen.1.max(1) - 1)) as i32)
        }
        None => (x, y),
    }
}

/// Fingers tracked at most; a slot past them is ignored. The pointer id is the slot.
const SLOTS: usize = 10;

#[derive(Clone, Copy, Default)]
struct Slot {
    /// The finger's tracking id while it is down.
    id: Option<i32>,
    pos: (i32, i32),
}

pub struct TouchTracker {
    /// The display's size, which the ABS ranges are scaled to.
    pub screen: (u32, u32),
    range: [(i32, i32); 2],
    slot: Option<usize>,
    /// The device's state, and the state the gestures so far have reported.
    live: [Slot; SLOTS],
    told: [Slot; SLOTS],
    /// Between a SYN_DROPPED and the next SYN_REPORT.
    dropped: bool,
}

impl TouchTracker {
    /// `x` and `y` are the device's ABS_MT_POSITION_X and _Y (min, max).
    pub fn new(x: (i32, i32), y: (i32, i32), screen: (u32, u32)) -> Self {
        Self { screen, range: [x, y], slot: Some(0), live: [Slot::default(); SLOTS], told: [Slot::default(); SLOTS], dropped: false }
    }

    /// True from a SYN_DROPPED to the SYN_REPORT after it, which lifts every finger: the device's
    /// state is unknown then, and a finger still down stays unseen until it lifts. The caller sets
    /// the current slot again after it (an ABS_MT_SLOT read from the device).
    pub fn resyncing(&self) -> bool {
        self.dropped
    }

    /// The gestures a SYN_REPORT completes: one for each finger that went up, then one for each that
    /// went down (one action per report), then one Moved if a finger that stayed down moved.
    pub fn feed(&mut self, ev: evdev::InputEvent) -> Vec<Gesture> {
        let slot = self.slot.map(|s| &mut self.live[s]);
        match (ev.destructure(), slot) {
            (EventSummary::Synchronization(_, SynchronizationCode::SYN_DROPPED, _), _) => self.dropped = true,
            (EventSummary::Synchronization(_, SynchronizationCode::SYN_REPORT, _), _) if self.dropped => {
                self.dropped = false;
                return self.lift_all();
            }
            _ if self.dropped => {}
            (EventSummary::AbsoluteAxis(_, Abs::ABS_MT_SLOT, v), _) => {
                self.slot = usize::try_from(v).ok().filter(|&s| s < SLOTS);
            }
            (EventSummary::AbsoluteAxis(_, Abs::ABS_MT_TRACKING_ID, v), Some(s)) => s.id = (v >= 0).then_some(v),
            (EventSummary::AbsoluteAxis(_, Abs::ABS_MT_POSITION_X, v), Some(s)) => s.pos.0 = v,
            (EventSummary::AbsoluteAxis(_, Abs::ABS_MT_POSITION_Y, v), Some(s)) => s.pos.1 = v,
            (EventSummary::Synchronization(_, SynchronizationCode::SYN_REPORT, _), _) => return self.sync(),
            _ => {}
        }
        Vec::new()
    }

    /// Every finger up, as if lifted: for a device that is gone.
    pub fn lift_all(&mut self) -> Vec<Gesture> {
        self.live.iter_mut().for_each(|s| s.id = None);
        self.sync()
    }

    fn sync(&mut self) -> Vec<Gesture> {
        let mut out = Vec::new();
        for i in 0..SLOTS {
            if self.told[i].id.is_some() && self.told[i].id != self.live[i].id {
                out.push(self.gesture(i, Up));
                self.told[i].id = None;
            }
        }
        for i in 0..SLOTS {
            if self.told[i].id.is_none() && self.live[i].id.is_some() {
                self.told[i] = self.live[i];
                out.push(self.gesture(i, Down));
            }
        }
        let moved = (0..SLOTS).any(|i| self.told[i].id.is_some() && self.told[i].pos != self.live[i].pos);
        self.told = self.live;
        if moved {
            out.push(self.gesture(0, Moved));
        }
        out
    }

    /// Every finger reported down, at its latest position, with `slot`'s action (Up or Down become
    /// PointerUp or PointerDown when other fingers stay down).
    fn gesture(&self, slot: usize, action: PointerAction) -> Gesture {
        let down = (0..SLOTS).filter(|&i| self.told[i].id.is_some());
        let pointers: Vec<_> = down
            .clone()
            .map(|i| {
                let (x, y) = calibrated((self.scale(0, self.live[i].pos.0), self.scale(1, self.live[i].pos.1)), self.screen);
                (x, y, i as u32)
            })
            .collect();
        let action_index = down.clone().position(|i| i == slot).unwrap_or(0) as u32;
        let action = match (action, pointers.len()) {
            (Down, n) if n > 1 => PointerDown,
            (Up, n) if n > 1 => PointerUp,
            (a, _) => a,
        };
        Gesture { pointers, action, action_index: if action == Moved { 0 } else { action_index } }
    }

    /// A position on `axis` in display pixels: the ABS range spans the screen; values outside it clamp.
    fn scale(&self, axis: usize, v: i32) -> i32 {
        let ((min, max), size) = (self.range[axis], [self.screen.0, self.screen.1][axis]);
        let span = (i64::from(max) - i64::from(min) + 1).max(1); // a zero or inverted range is one unit
        let offset = (i64::from(v) - i64::from(min)).clamp(0, span - 1);
        (offset as u64 * u64::from(size) / span as u64) as i32
    }
}

#[cfg(test)]
mod cal_tests {
    use super::*;

    /// f-install: the calibration maps every touch, clamped to the screen, and not while the calibration page is up.
    #[test]
    fn the_calibration_applies_to_touches_but_not_on_its_own_page() {
        let mirror = oneauto_screen::Cal::from_vec(&[-1.0, 0.0, 799.0, 0.0, 1.0, 10.0]).unwrap();
        set_calibration(Some(mirror));
        assert_eq!(calibrated((100, 200), (800, 480)), (699, 210));
        assert_eq!(calibrated((0, 475), (800, 480)), (799, 479), "clamped");
        calibrating(true);
        assert_eq!(calibrated((100, 200), (800, 480)), (100, 200), "raw on the calibration page");
        calibrating(false);
        set_calibration(None);
        assert_eq!(calibrated((100, 200), (800, 480)), (100, 200));
    }
}
