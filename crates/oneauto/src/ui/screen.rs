// SPDX-License-Identifier: GPL-3.0-or-later
//! f-install: the in-dash display's setup on the UI side (ui/screen.slint): the touch calibration page (four crosses,
//! the fit in oneauto_screen) and a new display mode's "keep or go back" panel.

use oneauto_screen::{Calibrating, Step, TARGETS};

use super::app::App;
use super::{UiAction, Ui};
use crate::display::geometry::Rect;
use crate::settings::SettingChange;

/// Where app.slint draws the mode trial's panel (20 % in, 30 % down, 60 % by 40 %): routed to the UI over the
/// projection too.
pub fn trial_rect(w: u32, h: u32) -> Rect {
    Rect { x: (w / 5) as i32, y: (h * 3 / 10) as i32, w: w * 3 / 5, h: h * 2 / 5 }
}

fn show_target(app: &App, c: &Calibrating, line: &str) {
    let (x, y) = TARGETS[c.target()];
    app.set_cal_x(x as f32);
    app.set_cal_y(y as f32);
    app.set_cal_line(line.into());
}

/// The page opened: the first cross.
pub fn cal_start(app: &App, c: &mut Calibrating) {
    *c = Calibrating::default();
    show_target(app, c, "Tap the centre of the cross (1 of 4)");
}

/// A tap on the page at `at` (window pixels, uncalibrated: the input layer leaves this page's touches raw).
pub fn cal_tap(app: &App, c: &mut Calibrating, actions: &mut Vec<UiAction>, at: (f32, f32), (w, h): (u32, u32)) {
    match c.tap((f64::from(at.0), f64::from(at.1)), w, h) {
        Step::Next(i) => show_target(app, c, &format!("Tap the centre of the cross ({} of 4)", i + 1)),
        Step::Again => show_target(app, c, "The taps didn't line up: again, from the first cross"),
        Step::Done(cal) => {
            actions.push(UiAction::SetSetting(SettingChange::Screen(oneauto_screen::Change::TouchCal(cal.0.to_vec()))));
            actions.push(UiAction::OpenDevices);
        }
    }
}

impl Ui {
    /// f-install: a new display mode's seconds left to keep it; `None` ends the trial (kept, or gone back).
    pub fn set_mode_trial(&mut self, left: Option<u64>) {
        let left = left.unwrap_or(0);
        let was = std::mem::replace(&mut self.view.borrow_mut().mode_left, left);
        if was != left {
            self.app.set_mode_left(i32::try_from(left).unwrap_or(0));
            if left > 0 && was == 0 {
                self.app.set_focused(super::app::ButtonId::ModeKeep); // the knob on Keep at once
            }
        }
    }
}
