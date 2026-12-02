// SPDX-License-Identifier: GPL-3.0-or-later
//! f-install: the Camera screen at each size: transparent over the video plane, the guide lines drawn in their three
//! colours, Back on the knob's line and its tap closing the camera. With ONEAUTO_RENDER_DIR set, the PNGs too.

use oneauto::settings::Settings;
use oneauto::ui::*;

/// The frame as RGBA (render_into's is B, G, R, A).
fn render(ui: &mut Ui, w: u32, h: u32) -> Vec<u8> {
    ui.redraw();
    let mut buf = vec![0u8; (w * h * 4) as usize];
    assert!(ui.render_into(&mut buf));
    buf.chunks_mut(4).for_each(|p| p.swap(0, 2));
    buf
}

#[test]
fn camera_screen_draws_guides_over_the_picture_at_every_size() {
    let cam = oneauto_camera::Settings::default();
    for theme in ["oneauto", "race"] {
        for (w, h) in [(800u32, 480u32), (1024, 600), (1280, 720), (1920, 1080)] {
            let mut ui = Ui::new(w, h);
            ui.load_shell(false);
            ui.set_settings(&Settings { core: if theme == "race" { "race" } else { "main" }.into(), scheme: if theme == "race" { "race" } else { "amber" }.into(), ..Default::default() }, false);
            ui.set_screen(Screen::Camera);
            ui.set_camera("Reverse", "", &oneauto_camera::guides(&cam));
            let buf = render(&mut ui, w, h);
            let px = |x: u32, y: u32| -> [u8; 4] { buf[((y * w + x) * 4) as usize..][..4].try_into().unwrap() };
            // The picture shows through the middle of the screen.
            assert_eq!(px(w / 2, h / 2)[3], 0, "{theme} {w}x{h}: transparent over the video plane");
            // Each guide colour is drawn somewhere (red near, yellow, green far).
            let has = |f: &dyn Fn([u8; 4]) -> bool| buf.chunks(4).any(|p| f(p.try_into().unwrap()));
            assert!(has(&|p| p[3] > 200 && p[0] > 180 && p[1] < 90), "{theme} {w}x{h}: red marks");
            assert!(has(&|p| p[3] > 200 && p[0] > 200 && p[1] > 180 && p[2] < 90), "{theme} {w}x{h}: yellow marks");
            assert!(has(&|p| p[3] > 200 && p[1] > 120 && p[0] < 100), "{theme} {w}x{h}: green marks");
            if let Some(dir) = std::env::var_os("ONEAUTO_RENDER_DIR") {
                std::fs::create_dir_all(&dir).unwrap();
                let path = std::path::Path::new(&dir).join(format!("{theme}-camera-{w}x{h}.png"));
                let mut enc = png::Encoder::new(std::io::BufWriter::new(std::fs::File::create(&path).unwrap()), w, h);
                enc.set_color(png::ColorType::Rgba);
                enc.set_depth(png::BitDepth::Eight);
                enc.write_header().unwrap().write_image_data(&buf).unwrap();
            }
            // The guides off: no marks; a problem is said over the picture.
            ui.set_camera("Camera", "No picture from the camera yet", &[]);
            let buf = render(&mut ui, w, h);
            assert!(!buf.chunks(4).any(|p| p[3] > 200 && p[0] > 200 && p[1] > 180 && p[2] < 90), "{theme} {w}x{h}: no yellow without guides");
            // Back closes the camera: by touch and from the knob.
            ui.input(UiInput::Key(UiKey::Next));
            ui.input(UiInput::Key(UiKey::Enter));
            assert_eq!(ui.take_actions(), [UiAction::CloseCamera], "{theme} {w}x{h}");
        }
    }
}

/// f-install (in-dash display support): the shell's scale follows the screen's height, so each of the four in-dash
/// sizes gets its own (no preset needed); the touch calibration page draws its cross at every size and its Back
/// closes it; a new display mode's panel has the knob and its Keep and Go back.
#[test]
fn in_dash_sizes_the_calibration_page_and_the_mode_trial() {
    for (w, h, u) in [(800u32, 480u32, 1.0f32), (1024, 600, 1.25), (1280, 720, 1.5), (1920, 1080, 2.25)] {
        assert!((oneauto::ui::metrics(h).u - u).abs() < 1e-6, "{w}x{h}");
        let mut ui = Ui::new(w, h);
        ui.load_shell(false);
        ui.set_screen(Screen::TouchCal);
        let buf = render(&mut ui, w, h);
        // The first cross at 10 %, 10 %: the accent there, black around.
        let px = |x: u32, y: u32| -> [u8; 4] { buf[((y * w + x) * 4) as usize..][..4].try_into().unwrap() };
        let c = px(w / 10, h / 10);
        assert!(c[0] > 150 || c[1] > 150, "{w}x{h}: the cross {c:?}");
        assert_eq!(px(w / 3, h / 5)[..3], [0, 0, 0], "{w}x{h}: black around it");
        ui.input(UiInput::Key(UiKey::Next));
        ui.input(UiInput::Key(UiKey::Enter));
        assert_eq!(ui.take_actions(), [UiAction::OpenDevices], "{w}x{h}: Back");
        ui.set_screen(Screen::Home);
        ui.set_mode_trial(Some(9));
        ui.input(UiInput::Key(UiKey::Enter));
        assert_eq!(ui.take_actions(), [UiAction::KeepMode], "{w}x{h}: the knob on Keep");
        ui.input(UiInput::Key(UiKey::Next));
        ui.input(UiInput::Key(UiKey::Enter));
        assert_eq!(ui.take_actions(), [UiAction::RevertMode], "{w}x{h}: then Go back");
        ui.set_mode_trial(None);
    }
}
