// SPDX-License-Identifier: GPL-3.0-or-later
//! Touch, mouse and keyboard input (spec 7.6): evdev events become gestures in display pixels, routed
//! to the UI or to the phone, where the gate turns them into the touch reports the phone should see
//! (docs/protocol/input-audio-and-focus.md 5.3, 5.4); keys become key reports (5.5) or the UI's keys (`keys`).

pub mod controls;
pub mod devices;
pub mod keys;
mod mouse;
pub mod route;
pub mod touch;

use aa_channels::PointerAction::{self, *};
use aa_channels::Projection;

use crate::display::geometry::{Touch, to_touch};
pub use mouse::MouseTracker;
pub use touch::TouchTracker;

/// What a touchscreen or mouse did: every pointer down as (x, y, pointer id) in display pixels, and
/// the action of the one at `action_index`.
#[derive(Debug, Clone, PartialEq)]
pub struct Gesture {
    pub pointers: Vec<(i32, i32, u32)>,
    pub action: PointerAction,
    pub action_index: u32,
}

/// The pointers the phone has down, so it gets every Up for a Down it got and nothing for a pointer
/// it never saw go down: one that landed off the content, before a session or display, or in an
/// earlier session or before the phone opened the input channel (`Outbox::generation`).
#[derive(Default)]
pub struct GenerationGate {
    generation: u64,
    /// The pointers the phone has down, where it was last told they are (content pixels).
    down: Vec<(u32, u32, u32)>,
}

impl GenerationGate {
    fn at(&mut self, generation: u64) {
        if generation != self.generation {
            self.down.clear(); // a new session never saw those downs
            self.generation = generation;
        }
    }

    fn has(&self, id: u32) -> bool {
        self.down.iter().any(|d| d.2 == id)
    }

    /// Lifts every pointer the phone has down, the last first, where it was last told: for input that
    /// turns away from the phone mid-gesture (R41). A refused Up is not tried again.
    pub fn lift_all(&mut self, generation: u64, mut send: impl FnMut(&[(u32, u32, u32)], PointerAction, u32) -> bool) {
        self.at(generation);
        while let Some(last) = self.down.len().checked_sub(1) {
            send(&self.down, if last == 0 { Up } else { PointerUp }, last as u32);
            self.down.pop();
        }
    }

    /// Hands `send` the report the phone should see for `g`, in content pixels: `view` is the screen
    /// size and the session's projection, `None` without either (R31). A pointer that landed on the
    /// content stays on it: off it, it is clamped to the edge. `send` returns false if the report
    /// was refused, which leaves a Down unsent.
    pub fn pass(
        &mut self,
        g: &Gesture,
        view: Option<((u32, u32), Projection)>,
        generation: u64,
        send: impl FnOnce(&[(u32, u32, u32)], PointerAction, u32) -> bool,
    ) {
        self.at(generation);
        let Some(&(ax, ay, actor)) = g.pointers.get(g.action_index as usize) else { return };
        let (lands, lifts) = (matches!(g.action, Down | PointerDown), matches!(g.action, Up | PointerUp));
        let known = self.has(actor);
        if lifts {
            self.down.retain(|d| d.2 != actor);
        }
        let Some((screen, p)) = view else { return };
        let new = lands && !known && matches!(to_touch(ax, ay, screen, &p), Touch::Inside(..));
        if (lands && !new) || (lifts && !known) {
            return;
        }
        // The phone's pointers: those it has down, the one landing and the one lifting.
        let seen = |id| self.has(id) || id == actor && (new || lifts);
        let content = |&(x, y, id)| match to_touch(x, y, screen, &p) {
            Touch::Inside(x, y) | Touch::Outside { clamped: (x, y) } => (x, y, id),
        };
        let pointers: Vec<_> = g.pointers.iter().filter(|&&(_, _, id)| seen(id)).map(content).collect();
        let index = pointers.iter().position(|&(_, _, id)| id == actor);
        let (action, index) = match (lands, lifts, pointers.len(), index) {
            (_, _, 0, _) => return, // a move of nothing the phone has down
            (true, _, 1, Some(i)) => (Down, i),
            (true, _, _, Some(i)) => (PointerDown, i),
            (_, true, 1, Some(i)) => (Up, i),
            (_, true, _, Some(i)) => (PointerUp, i),
            _ => (Moved, 0),
        };
        if !send(&pointers, action, index as u32) && new {
            return; // a Down the phone never got
        }
        // Where the phone now has its pointers: each one in this report moves there, a new one is added.
        for p in pointers.into_iter().filter(|p| !(lifts && p.2 == actor)) {
            match self.down.iter_mut().find(|d| d.2 == p.2) {
                Some(d) => *d = p,
                None => self.down.push(p),
            }
        }
    }
}
