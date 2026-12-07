// SPDX-License-Identifier: GPL-3.0-or-later
//! A rotary encoder with a push switch (an EC11 or the like) on three GPIO pins, A, B and the switch, each wired to
//! ground (the pull-ups are the Pi's or the board's; a closed contact reads low). [`Encoder::feed`] takes the pins' levels
//! with a millisecond time, as often as the poller reads them (1 ms), and returns what happened.
//!
//! - Contact bounce: a level counts only after it has held for [`PIN_DEBOUNCE_MS`] (the switch: [`SW_DEBOUNCE_MS`]).
//! - Direction and detents: the Gray-code sequence AB = 00, 01, 11, 10 is clockwise; a detent is `steps` such transitions
//!   (4 for an EC11 with detents at each cycle, 2 for the half-cycle ones). A jump of two (a missed sample) or any turn
//!   back before the detent drops the partial count, so a noisy contact never turns the knob by itself.
//! - Push: a short press and release is [`Event::Push`]; held [`LONG_MS`] it is [`Event::Long`] at once (the release
//!   after it is nothing); a press shorter than [`MIN_PRESS_MS`] is a glitch.

pub const PIN_DEBOUNCE_MS: u64 = 1;
pub const SW_DEBOUNCE_MS: u64 = 25;
pub const MIN_PRESS_MS: u64 = 40;
pub const LONG_MS: u64 = 800;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// One detent: +1 clockwise, -1 counter-clockwise.
    Turn(i32),
    Push,
    Long,
}

/// A level that changes only after it has been the same for `hold` ms.
#[derive(Clone, Copy, Debug)]
struct Debounced {
    level: bool,
    cand: bool,
    since: u64,
    hold: u64,
}

impl Debounced {
    fn new(level: bool, hold: u64) -> Self {
        Debounced { level, cand: level, since: 0, hold }
    }

    /// The accepted level now, and whether it changed.
    fn feed(&mut self, t: u64, raw: bool) -> (bool, bool) {
        if raw != self.cand {
            (self.cand, self.since) = (raw, t);
        }
        if self.cand != self.level && t.saturating_sub(self.since) >= self.hold {
            self.level = self.cand;
            return (self.level, true);
        }
        (self.level, false)
    }
}

#[derive(Debug)]
pub struct Encoder {
    a: Debounced,
    b: Debounced,
    sw: Debounced,
    steps: i32,
    acc: i32,
    down: Option<u64>,
    long_sent: bool,
    started: bool,
}

impl Encoder {
    /// `steps` transitions to a detent (clamped to 1 to 4).
    pub fn new(steps: u8) -> Self {
        Encoder {
            a: Debounced::new(true, PIN_DEBOUNCE_MS),
            b: Debounced::new(true, PIN_DEBOUNCE_MS),
            sw: Debounced::new(true, SW_DEBOUNCE_MS),
            steps: i32::from(steps.clamp(1, 4)),
            acc: 0,
            down: None,
            long_sent: false,
            started: false,
        }
    }

    /// The pins' levels (true is high) at time `t` (ms, never going back). The events they make, in order.
    pub fn feed(&mut self, t: u64, a: bool, b: bool, sw: bool) -> Vec<Event> {
        let mut out = Vec::new();
        if !self.started {
            // Whatever the knob rests on at the start is its position; a switch held down at the start is ignored
            // until it lets go (its first accepted change is then a release with no press before it).
            self.started = true;
            self.a = Debounced::new(a, PIN_DEBOUNCE_MS);
            self.b = Debounced::new(b, PIN_DEBOUNCE_MS);
            self.sw = Debounced::new(sw, SW_DEBOUNCE_MS);
            return out;
        }
        let old = u8::from(self.a.level) << 1 | u8::from(self.b.level);
        let (la, ca) = self.a.feed(t, a);
        let (lb, cb) = self.b.feed(t, b);
        if ca || cb {
            let now = u8::from(la) << 1 | u8::from(lb);
            let dir = match (old, now) {
                (0b00, 0b01) | (0b01, 0b11) | (0b11, 0b10) | (0b10, 0b00) => 1,
                (0b01, 0b00) | (0b11, 0b01) | (0b10, 0b11) | (0b00, 0b10) => -1,
                _ => 0, // a skipped state
            };
            if dir == 0 || (self.acc != 0 && dir != self.acc.signum()) {
                self.acc = 0;
            }
            self.acc += dir;
            if self.acc.abs() >= self.steps {
                out.push(Event::Turn(self.acc.signum()));
                self.acc = 0;
            }
        }
        let (ls, cs) = self.sw.feed(t, sw);
        if cs {
            if !ls {
                self.down = Some(t);
                self.long_sent = false;
            } else if let Some(d) = self.down.take()
                && !self.long_sent
                && t.saturating_sub(d) >= MIN_PRESS_MS
            {
                out.push(Event::Push);
            }
        } else if let (Some(d), false) = (self.down, self.long_sent)
            && !ls
            && t.saturating_sub(d) >= LONG_MS
        {
            self.long_sent = true;
            out.push(Event::Long);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type S = (bool, bool, bool);

    /// Plays levels one per ms, each state held `hold` ms.
    fn play(e: &mut Encoder, t: &mut u64, states: &[S], hold: u64) -> Vec<Event> {
        let mut out = Vec::new();
        for &(a, b, sw) in states {
            for _ in 0..hold {
                *t += 1;
                out.extend(e.feed(*t, a, b, sw));
            }
        }
        out
    }

    // From rest (11), A and B as bits: 10, 00, 01, 11 is one clockwise cycle (the table's 11, 10, 00, 01 order), the
    // reverse order the other way.
    const CW: [S; 4] = [(true, false, true), (false, false, true), (false, true, true), (true, true, true)];
    const CCW: [S; 4] = [(false, true, true), (false, false, true), (true, false, true), (true, true, true)];
    const DOWN: S = (true, true, false);
    const UP: S = (true, true, true);

    fn started(steps: u8) -> (Encoder, u64) {
        let mut e = Encoder::new(steps);
        e.feed(0, true, true, true);
        (e, 0)
    }

    #[test]
    fn a_detent_is_four_transitions_and_direction_follows_the_sequence() {
        let (mut e, mut t) = started(4);
        assert_eq!(play(&mut e, &mut t, &CW, 3), [Event::Turn(1)]);
        assert_eq!(play(&mut e, &mut t, &CCW, 3), [Event::Turn(-1)]);
        let three: Vec<S> = CW.iter().cycle().take(12).copied().collect();
        assert_eq!(play(&mut e, &mut t, &three, 3), [Event::Turn(1); 3]);
    }

    #[test]
    fn half_cycle_encoders_turn_per_two_transitions() {
        let (mut e, mut t) = started(2);
        assert_eq!(play(&mut e, &mut t, &CW, 3), [Event::Turn(1), Event::Turn(1)]);
    }

    #[test]
    fn bounce_shorter_than_the_debounce_is_nothing() {
        let (mut e, mut t) = started(4);
        let mut out = Vec::new();
        for i in 0..400 {
            t += 1;
            out.extend(e.feed(t, i % 2 == 0, true, true));
        }
        assert!(out.is_empty(), "{out:?}");
    }

    #[test]
    fn a_turn_back_or_a_skipped_state_drops_the_partial_count() {
        let (mut e, mut t) = started(4);
        // Forward, back, forward, back: it never gets four in one direction.
        let jitter = [CW[0], CW[1], CW[0], (true, true, true), CW[0], CW[1], CW[0]];
        assert!(play(&mut e, &mut t, &jitter, 3).is_empty());
        // From 01 straight to 10 is a skipped state; the count restarts and a clean cycle after it turns once.
        assert!(play(&mut e, &mut t, &[(true, true, true), (false, true, true), (true, false, true), (true, true, true)], 3).is_empty());
        assert_eq!(play(&mut e, &mut t, &CW, 3), [Event::Turn(1)], "and it recovers");
    }

    #[test]
    fn push_long_and_glitch() {
        let (mut e, mut t) = started(4);
        let mut got = play(&mut e, &mut t, &[DOWN], 100);
        got.extend(play(&mut e, &mut t, &[UP], 100));
        assert_eq!(got, [Event::Push]);
        // A press of 10 ms is not a press (and under the switch's debounce it is never seen at all).
        assert!(play(&mut e, &mut t, &[DOWN], 10).is_empty());
        assert!(play(&mut e, &mut t, &[UP], 100).is_empty());
        // A press of 30 ms passes the debounce but is a glitch.
        assert!(play(&mut e, &mut t, &[DOWN], 30).is_empty());
        assert!(play(&mut e, &mut t, &[UP], 100).is_empty());
        // Held: Long once, and the release is nothing.
        assert_eq!(play(&mut e, &mut t, &[DOWN], 1500), [Event::Long]);
        assert!(play(&mut e, &mut t, &[UP], 100).is_empty());
        // Bounce on the switch alone.
        let mut out = Vec::new();
        for i in 0..40 {
            t += 1;
            out.extend(e.feed(t, true, true, i % 2 == 0));
        }
        assert!(out.is_empty());
    }

    #[test]
    fn a_switch_held_at_start_is_ignored_until_released() {
        let mut e = Encoder::new(4);
        e.feed(0, true, true, false);
        let mut t = 0;
        assert!(play(&mut e, &mut t, &[DOWN], 2000).is_empty());
        assert!(play(&mut e, &mut t, &[UP], 100).is_empty());
    }
}
