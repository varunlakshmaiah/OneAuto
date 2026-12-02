// SPDX-License-Identifier: GPL-3.0-or-later
//! A mouse as a single finger (spec 7.6, docs/protocol/input-audio-and-focus.md 5.3): the left button is the finger.

use aa_channels::PointerAction::{self, *};
use evdev::{EventSummary, KeyCode, RelativeAxisCode as Rel, SynchronizationCode};

use super::Gesture;

pub struct MouseTracker {
    /// The display's size: the cursor stays on it.
    pub screen: (u32, u32),
    pos: (i32, i32),
    held: bool,
    /// Moved since the last SYN_REPORT, button down.
    dragged: bool,
}

impl MouseTracker {
    /// The cursor starts at the screen's centre (R30).
    pub fn new(screen: (u32, u32)) -> Self {
        let centre = |v: u32| i32::try_from(v / 2).unwrap_or(i32::MAX);
        Self { screen, pos: (centre(screen.0), centre(screen.1)), held: false, dragged: false }
    }

    /// The left button gives Down and Up at once; motion with it held gives one Moved per SYN_REPORT.
    pub fn feed(&mut self, ev: evdev::InputEvent) -> Option<Gesture> {
        let last = |v: u32| i32::try_from(v).unwrap_or(i32::MAX).saturating_sub(1).max(0);
        match ev.destructure() {
            EventSummary::RelativeAxis(_, Rel::REL_X, d) => self.pos.0 = self.pos.0.saturating_add(d).clamp(0, last(self.screen.0)),
            EventSummary::RelativeAxis(_, Rel::REL_Y, d) => self.pos.1 = self.pos.1.saturating_add(d).clamp(0, last(self.screen.1)),
            EventSummary::Key(_, KeyCode::BTN_LEFT, v @ (0 | 1)) if self.held != (v == 1) => {
                self.held = v == 1;
                self.dragged = false; // the Down or Up carries the position
                return Some(self.gesture(if self.held { Down } else { Up }));
            }
            EventSummary::Synchronization(_, SynchronizationCode::SYN_REPORT, _) if self.dragged => {
                self.dragged = false;
                return Some(self.gesture(Moved));
            }
            _ => return None,
        }
        self.dragged = self.held;
        None
    }

    pub fn cursor(&self) -> (i32, i32) {
        self.pos
    }

    fn gesture(&self, action: PointerAction) -> Gesture {
        Gesture { pointers: vec![(self.pos.0, self.pos.1, 0)], action, action_index: 0 }
    }
}
