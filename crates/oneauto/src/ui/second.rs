// SPDX-License-Identifier: GPL-3.0-or-later
//! The second screen's picture (docs/design/storage.md): its own Slint window (ui/second.slint), drawn by the same
//! software renderer into a buffer the second KMS output scans out. Four views come from `SecondData` (the instrument
//! cluster, navigation, media, the camera's state); the mirror is the main screen's own pixels, scaled; then the picture is
//! turned (0, 90, 180, 270) and dimmed by the second screen's own settings. Load tier 3: nothing here exists until a second
//! display is found and the mode is not Off. Pure of the display: the tests render it to PNGs in every core.

use std::rc::Rc;

use oneauto_screen::second::{Second, SecondMode};
use slint::ComponentHandle;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};

use super::app::{Gauge, Icons, SecondApp, Theme};
use super::{Bgra, UiPlatform, WINDOW, shell, theme};

/// What the views show: plain text from the main screen's own models (units applied there), so this module reads none.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SecondData {
    pub speed: String,
    pub speed_unit: String,
    /// Up to four: name, value, unit, fill 0..1, and whether the reading is fresh.
    pub gauges: Vec<(String, String, String, f32, bool)>,
    pub turn: String,
    pub turn_dist: String,
    pub road: String,
    pub eta: String,
    pub title: String,
    pub artist: String,
    pub times: String,
    pub progress: f32,
    pub camera: String,
}

/// The second screen's window and its component, on the thread that renders it (Slint objects are not `Send`).
pub struct SecondUi {
    app: SecondApp,
    window: Rc<MinimalSoftwareWindow>,
    size: (u32, u32),
}

impl SecondUi {
    /// A window of `w` x `h` (the picture drawn upright: the panel's shape turned by the rotation), in a core and a scheme
    /// (settings' names).
    pub fn new(w: u32, h: u32, core: &str, scheme: &str) -> Self {
        let _ = slint::platform::set_platform(Box::new(UiPlatform));
        let app = SecondApp::new().expect("create the second screen's Slint window");
        let window = WINDOW.take().expect("Slint is set to another platform on this thread");
        window.set_size(slint::PhysicalSize::new(w, h));
        shell::register_fonts();
        let u = shell::metrics(h).u;
        let t = app.global::<Theme>();
        t.set_u(u);
        theme::apply_to(&t, core, scheme);
        let icons = shell::icon_images(u);
        super::app::set_icons(&app.global::<Icons>(), &|name| icons.get(name).cloned().unwrap_or_default());
        app.show().expect("show the second screen");
        SecondUi { app, window, size: (w, h) }
    }

    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// The core and scheme again (a change on the main screen).
    pub fn set_look(&mut self, core: &str, scheme: &str) {
        theme::apply_to(&self.app.global::<Theme>(), core, scheme);
    }

    /// The view for `mode` (the mirror shows a short wait until the main screen's first frame has come).
    pub fn show(&mut self, mode: SecondMode, d: &SecondData) {
        let a = &self.app;
        a.set_view(match mode {
            SecondMode::Cluster => 0,
            SecondMode::Navigation => 1,
            SecondMode::Media => 2,
            SecondMode::Camera => 3,
            SecondMode::Off | SecondMode::Mirror => 4,
        });
        a.set_note("Waiting for the main screen".into());
        a.set_speed(d.speed.as_str().into());
        a.set_speed_unit(d.speed_unit.as_str().into());
        let gauges: Vec<Gauge> = d
            .gauges
            .iter()
            .take(4)
            .map(|(name, value, unit, fill, fresh)| Gauge { name: name.as_str().into(), value: value.as_str().into(), unit: unit.as_str().into(), fill: *fill, fresh: *fresh })
            .collect();
        a.set_gauges(slint::ModelRc::new(slint::VecModel::from(gauges)));
        a.set_turn(d.turn.as_str().into());
        a.set_turn_dist(d.turn_dist.as_str().into());
        a.set_road(d.road.as_str().into());
        a.set_eta(d.eta.as_str().into());
        a.set_track(d.title.as_str().into());
        a.set_artist(d.artist.as_str().into());
        a.set_times(d.times.as_str().into());
        a.set_progress(d.progress);
        a.set_camera_line(d.camera.as_str().into());
    }

    /// Draws the whole picture into `argb` (premultiplied, B G R A, `size()` x 4 bytes a row).
    pub fn render_into(&mut self, argb: &mut [u8]) {
        let (w, h) = self.size;
        assert_eq!(argb.len(), w as usize * h as usize * 4, "second screen buffer size");
        slint::platform::update_timers_and_animations();
        self.window.request_redraw();
        // SAFETY: `Bgra` is four `u8`s (size 4, align 1, every bit pattern valid), so this views exactly `argb`.
        let pixels = unsafe { std::slice::from_raw_parts_mut(argb.as_mut_ptr().cast::<Bgra>(), argb.len() / 4) };
        self.window.draw_if_needed(|r| {
            r.set_repaint_buffer_type(RepaintBufferType::NewBuffer);
            r.render(pixels, w as usize);
        });
    }
}

/// The main screen's frame (`sw` x `sh`) scaled into `dst` (`dw` x `dh`), centred with black bars, nearest pixel: the mirror.
pub fn mirror(src: &[u8], (sw, sh): (u32, u32), dst: &mut [u8], (dw, dh): (u32, u32)) {
    assert_eq!(src.len(), sw as usize * sh as usize * 4);
    assert_eq!(dst.len(), dw as usize * dh as usize * 4);
    dst.fill(0);
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 {
        return;
    }
    // Fit: the larger of the two ratios decides, so the whole frame shows.
    let (fw, fh) = if u64::from(dw) * u64::from(sh) <= u64::from(dh) * u64::from(sw) { (dw, (u64::from(sh) * u64::from(dw) / u64::from(sw)).max(1) as u32) } else { ((u64::from(sw) * u64::from(dh) / u64::from(sh)).max(1) as u32, dh) };
    let (ox, oy) = ((dw - fw) / 2, (dh - fh) / 2);
    for y in 0..fh {
        let sy = (u64::from(y) * u64::from(sh) / u64::from(fh)) as usize;
        for x in 0..fw {
            let sx = (u64::from(x) * u64::from(sw) / u64::from(fw)) as usize;
            let (s, d) = ((sy * sw as usize + sx) * 4, ((oy + y) as usize * dw as usize + (ox + x) as usize) * 4);
            dst[d..d + 4].copy_from_slice(&src[s..s + 4]);
            dst[d + 3] = 255; // the mirror is opaque: the UI's transparent parts (over the video plane) are black
        }
    }
}

/// The upright picture (`sw` x `sh`) turned by `rotation` degrees clockwise into `dst` and dimmed to `percent`: the
/// panel's own shape (`Second::draw_size` is the shape to draw upright). Premultiplied pixels, so dimming scales every channel.
pub fn finish(src: &[u8], (sw, sh): (u32, u32), rotation: u16, percent: u8, dst: &mut [u8]) {
    assert_eq!(src.len(), sw as usize * sh as usize * 4);
    assert_eq!(dst.len(), src.len());
    let (sw, sh) = (sw as usize, sh as usize);
    let dw = if rotation == 90 || rotation == 270 { sh } else { sw };
    let dim = |v: u8| (u32::from(v) * u32::from(percent.min(100)) / 100) as u8;
    for y in 0..(if dw == sw { sh } else { sw }) {
        for x in 0..dw {
            let (sx, sy) = match rotation {
                90 => (y, sh - 1 - x),
                180 => (sw - 1 - x, sh - 1 - y),
                270 => (sw - 1 - y, x),
                _ => (x, y),
            };
            let (s, d) = ((sy * sw + sx) * 4, (y * dw + x) * 4);
            dst[d] = dim(src[s]);
            dst[d + 1] = dim(src[s + 1]);
            dst[d + 2] = dim(src[s + 2]);
            dst[d + 3] = src[s + 3];
        }
    }
}

/// The settings' dim for the picture: its brightness, halved at night (the main screen's night is a dimmer picture too).
pub fn dim_percent(s: &Second, night: bool) -> u8 {
    if night { s.brightness / 2 } else { s.brightness }.max(5)
}

impl super::Ui {
    /// What the second screen's views show now, from this UI's own models: the Vehicle gauges (speed first), the guide's
    /// turn card, the track playing. Text only; units were applied where each was made.
    pub fn second_data(&self) -> SecondData {
        use slint::Model as _;
        let v = self.view.borrow();
        let g: Vec<Gauge> = self.app.get_gauges().iter().collect();
        let text = |i: usize| g.get(i).map(|x| (x.name.to_string(), x.value.to_string(), x.unit.to_string(), x.fill, x.fresh));
        // The gauges' order is ui::vehicle::GAUGES: Speed, Rpm, Boost, Coolant, ..., Voltage (8), Fuel level (9).
        let speed = text(0).unwrap_or_default();
        let nav = &v.nav;
        let now = v.media.now.as_ref();
        let mmss = |ms: u64| format!("{}:{:02}", ms / 60_000, ms / 1000 % 60);
        SecondData {
            speed: if speed.4 { speed.1 } else { "–".into() },
            speed_unit: speed.2,
            gauges: [1, 3, 8, 9].into_iter().filter_map(text).collect(),
            turn: if nav.active { if nav.destination.is_empty() { "Next turn".into() } else { nav.destination.clone() } } else { "No route".into() },
            turn_dist: if nav.active { nav.distance.clone() } else { "–".into() },
            road: nav.road.clone(),
            eta: if nav.remaining.is_empty() { nav.eta.clone() } else { format!("{} · {}", nav.remaining, nav.eta) },
            title: now.map_or("Nothing playing".into(), |n| n.title.clone()),
            artist: now.map_or(String::new(), |n| n.artist.clone()),
            times: now.map_or(String::new(), |n| if n.duration_ms > 0 { format!("{} / {}", mmss(n.position_ms), mmss(n.duration_ms)) } else { mmss(n.position_ms) }),
            progress: now.filter(|n| n.duration_ms > 0).map_or(0.0, |n| n.position_ms as f32 / n.duration_ms as f32),
            camera: "Reverse camera: its picture is the main screen's video plane; the second screen shows it only as this note".into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn px(n: usize) -> Vec<u8> {
        (0..n).flat_map(|i| [i as u8, 100, 200, 255]).collect()
    }

    #[test]
    fn rotation_turns_clockwise_and_four_of_them_are_the_original() {
        // 3 x 2: pixels 0 1 2 / 3 4 5.
        let src = px(6);
        let at = |buf: &[u8], i: usize| buf[i * 4];
        let mut d = vec![0; 24];
        finish(&src, (3, 2), 90, 100, &mut d);
        // Turned clockwise it is 2 wide, 3 tall: 3 0 / 4 1 / 5 2.
        assert_eq!((0..6).map(|i| at(&d, i)).collect::<Vec<_>>(), [3, 0, 4, 1, 5, 2]);
        finish(&src, (3, 2), 180, 100, &mut d);
        assert_eq!((0..6).map(|i| at(&d, i)).collect::<Vec<_>>(), [5, 4, 3, 2, 1, 0]);
        finish(&src, (3, 2), 270, 100, &mut d);
        assert_eq!((0..6).map(|i| at(&d, i)).collect::<Vec<_>>(), [2, 5, 1, 4, 0, 3]);
        finish(&src, (3, 2), 0, 100, &mut d);
        assert_eq!(d, src);
        // Dimming scales every colour, not the alpha.
        finish(&src, (3, 2), 0, 50, &mut d);
        assert_eq!(&d[..4], &[0, 50, 100, 255]);
        assert_eq!(&d[20..24], &[2, 50, 100, 255]);
    }

    #[test]
    fn the_mirror_fits_and_letterboxes_and_is_opaque() {
        // A 4 x 2 frame into 4 x 4: two rows of picture in the middle, black above and below.
        let src: Vec<u8> = (0..8).flat_map(|_| [10, 20, 30, 0]).collect();
        let mut d = vec![7; 4 * 4 * 4];
        mirror(&src, (4, 2), &mut d, (4, 4));
        assert_eq!(&d[..4], &[0, 0, 0, 0], "the bar");
        assert_eq!(&d[(4 + 1) * 4..(4 + 1) * 4 + 4], &[10, 20, 30, 255], "the picture, opaque");
        let tall = d[12 * 4..12 * 4 + 4].to_vec();
        assert_eq!(tall, [0, 0, 0, 0]);
        // Same size: a straight copy.
        let mut same = vec![0; 32];
        mirror(&src, (4, 2), &mut same, (4, 2));
        assert_eq!(&same[..4], &[10, 20, 30, 255]);
    }

    #[test]
    fn night_dims_to_half_and_never_to_black() {
        let s = Second { brightness: 80, ..Second::default() };
        assert_eq!((dim_percent(&s, false), dim_percent(&s, true)), (80, 40));
        assert_eq!(dim_percent(&Second { brightness: 10, ..Second::default() }, true), 5);
    }
}
