// SPDX-License-Identifier: GPL-3.0-or-later
//! The physical power button (docs/user/power-button-wiring.md): a momentary switch to GND on one header pin, read by the
//! sensor process like the ignition (root exports the pin; OneAuto never opens a GPIO chip). `Classifier` is the pure part: a
//! short press, or a long one that fires while still held. A short press blanks the screen (to the backlight's floor) or
//! wakes it, and during the ignition's grace period it is "Stay on"; a long press is the Power off of Settings, a clean
//! shutdown through the power machine (it waits for an update's write). Holding longer does nothing more.

use std::sync::atomic::{AtomicU8, Ordering::Relaxed};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Contact bounce: a change shorter than this is not one (a release that is pressed again within it joins the press).
pub const DEBOUNCE: Duration = Duration::from_millis(30);
/// A press shorter than this is a glitch, not a press.
pub const MIN_PRESS: Duration = Duration::from_millis(50);
/// Held this long, the press is a long one, at once (not at the release).
pub const LONG: Duration = Duration::from_secs(2);
const POLL: Duration = Duration::from_millis(25);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Press {
    Short,
    Long,
}

/// Fed the button's state every few tens of milliseconds: `Some(true)` pressed, `Some(false)` released, `None` no reading
/// (no pin set, or the sensor process is away).
#[derive(Debug, Default)]
pub struct Classifier {
    /// Seen released since the last gap in readings: a button already down at start-up (or held shut) is ignored until it lets go.
    armed: bool,
    down: Option<Instant>,
    /// Released at; within `DEBOUNCE` of it the press may still go on.
    up: Option<Instant>,
    long_sent: bool,
}

impl Classifier {
    pub fn feed(&mut self, now: Instant, pressed: Option<bool>) -> Option<Press> {
        let Some(pressed) = pressed else {
            *self = Classifier::default();
            return None;
        };
        match (pressed, self.down) {
            (true, _) if !self.armed => None,
            (true, None) => {
                self.down = Some(now);
                None
            }
            (true, Some(d)) => {
                self.up = None; // a bounce
                (!self.long_sent && now.saturating_duration_since(d) >= LONG).then(|| {
                    self.long_sent = true;
                    Press::Long
                })
            }
            (false, None) => {
                self.armed = true;
                None
            }
            (false, Some(d)) => {
                let up = *self.up.get_or_insert(now);
                if now.saturating_duration_since(up) < DEBOUNCE {
                    return None;
                }
                let short = !self.long_sent && up.saturating_duration_since(d) >= MIN_PRESS;
                (self.down, self.up, self.long_sent) = (None, None, false);
                short.then_some(Press::Short)
            }
        }
    }
}

/// The button's thread: `level` is the sensor link's word (0 no reading, 1 released, 2 pressed; `Vehicle::button`).
pub fn spawn(shared: super::PowerShared, level: Arc<AtomicU8>) {
    let run = move || {
        let mut c = Classifier::default();
        loop {
            std::thread::sleep(POLL);
            let pressed = match level.load(Relaxed) {
                1 => Some(false),
                2 => Some(true),
                _ => None,
            };
            match c.feed(Instant::now(), pressed) {
                Some(Press::Short) => shared.button_short(),
                Some(Press::Long) => {
                    log::info!("power: the power button was held: power off");
                    shared.ask(super::Request::PowerOff);
                }
                None => {}
            }
        }
    };
    std::thread::Builder::new().name("power-button".into()).spawn(run).expect("start the power button thread");
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    /// Runs (milliseconds, state) readings in order; gives the presses with their times.
    fn run(c: &mut Classifier, t0: Instant, steps: &[(u64, Option<bool>)]) -> Vec<(u64, Press)> {
        steps.iter().filter_map(|&(ms, p)| c.feed(t0 + MS * ms as u32, p).map(|x| (ms, x))).collect()
    }

    /// The button as `pressed` from `from` to `to` ms, read every 25 ms.
    fn held(from: u64, to: u64, pressed: bool) -> Vec<(u64, Option<bool>)> {
        (from..=to).step_by(25).map(|t| (t, Some(pressed))).collect()
    }

    #[test]
    fn short_press_fires_after_the_release_settles() {
        let (mut c, t) = (Classifier::default(), Instant::now());
        let mut s = held(0, 100, false);
        s.extend(held(125, 325, true));
        s.extend(held(350, 500, false));
        assert_eq!(run(&mut c, t, &s), [(400, Press::Short)], "once, 30 ms or more after the release read");
    }

    #[test]
    fn long_press_fires_while_held_once_and_the_release_adds_nothing() {
        let (mut c, t) = (Classifier::default(), Instant::now());
        let mut s = held(0, 50, false);
        s.extend(held(75, 12_000, true)); // a very long hold: nothing beyond the one
        s.extend(held(12_025, 12_200, false));
        assert_eq!(run(&mut c, t, &s), [(2_075, Press::Long)]);
    }

    #[test]
    fn bounce_is_not_a_press_and_does_not_split_one() {
        let (mut c, t) = (Classifier::default(), Instant::now());
        let s = [(0, Some(false)), (25, Some(true)), (50, Some(false)), (100, Some(false)), (150, Some(false))];
        assert_eq!(run(&mut c, t, &s), [], "a 25 ms spike is under MIN_PRESS");
        let mut s = held(200, 300, false);
        s.extend([(325, Some(true)), (350, Some(true)), (375, Some(false)), (385, Some(true)), (400, Some(true)), (425, Some(false)), (475, Some(false)), (500, Some(false))]);
        assert_eq!(run(&mut c, t, &s), [(475, Press::Short)], "a release of 10 ms inside one press is one press");
    }

    #[test]
    fn a_button_held_at_start_or_stuck_shut_is_ignored_until_released() {
        let (mut c, t) = (Classifier::default(), Instant::now());
        let mut s = held(0, 10_000, true); // closed at boot, far past LONG
        s.extend(held(10_025, 10_200, false)); // let go: nothing
        s.extend(held(10_225, 10_400, true));
        s.extend(held(10_425, 10_600, false));
        assert_eq!(run(&mut c, t, &s), [(10_475, Press::Short)], "the next press counts");
    }

    #[test]
    fn a_gap_in_readings_disarms_a_held_button() {
        let (mut c, t) = (Classifier::default(), Instant::now());
        let mut s = held(0, 100, false);
        s.extend(held(125, 200, true));
        s.push((225, None)); // the sensor process went away
        s.extend(held(250, 3_000, true)); // and came back with the button down
        assert_eq!(run(&mut c, t, &s), [], "not a long press: it was not seen going down");
    }
}
