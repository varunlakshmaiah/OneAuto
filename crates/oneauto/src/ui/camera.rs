// SPDX-License-Identifier: GPL-3.0-or-later
//! f-install: the Camera screen (ui/camera.slint): the guide marks oneauto_camera draws in screen fractions, its
//! header ("Reverse" or "Camera") and a problem line. The picture is the video plane's (display::run).

use slint::{ModelRc, VecModel};

use super::Ui;
use super::app::GuideMark;

impl Ui {
    /// What the Camera screen shows; each property set only when it changed.
    pub fn set_camera(&mut self, title: &str, note: &str, marks: &[oneauto_camera::Mark]) {
        if self.app.get_camera_title() != title {
            self.app.set_camera_title(title.into());
        }
        if self.app.get_camera_note() != note {
            self.app.set_camera_note(note.into());
        }
        let marks: Vec<GuideMark> = marks.iter().map(|m| GuideMark { x: m.x, y: m.y, w: m.w, h: m.h, level: i32::from(m.level) }).collect();
        if !slint::Model::iter(&self.app.get_camera_marks()).eq(marks.iter().cloned()) {
            self.app.set_camera_marks(ModelRc::new(VecModel::from(marks)));
        }
    }
}
