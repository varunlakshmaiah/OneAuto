// SPDX-License-Identifier: GPL-3.0-or-later
//! The Dashcam page drawn by the real software renderer in every core (PNGs to look at, with ONEAUTO_RENDER_DIR):
//! `ONEAUTO_RENDER_DIR=/src/target-renders cargo test -p oneauto --test dashcam_render -- --ignored`

use std::path::PathBuf;

use oneauto::settings::Settings;
use oneauto::ui::{Screen, Ui, UiInput, UiKey};
use oneauto_dashcam::recorder::State;
use oneauto_dashcam::store::{Clip, stem_time};

fn view(drive: bool, enabled: bool, state: State, n: usize) -> oneauto::dashcam::View {
    let clip = |i: usize| {
        let stem = format!("20261203-{:02}{:02}00", 9 + i / 60, i % 60);
        Clip { start: stem_time(&stem).unwrap(), stem, bytes: 40_000_000 + i as u64 * 1_000_000, protected: i % 5 == 1, modified: 0 }
    };
    let clips: Vec<Clip> = if drive { (0..n).map(clip).collect() } else { vec![] };
    oneauto::dashcam::View {
        settings: oneauto_dashcam::Settings { enabled, ..Default::default() },
        current: clips.last().map(|c| c.stem.clone()).filter(|_| state == State::Recording),
        state,
        drive,
        free: drive.then_some(118_400_000_000),
        clips,
        older: 0,
        used: 0,
        incident: false,
        incident_failed: false,
        note: None,
        candidate: None,
    }
}

fn shot(ui: &mut Ui, w: u32, h: u32, dir: &std::path::Path, name: &str) {
    let mut buf = vec![0u8; (w * h * 4) as usize];
    let mut last = Vec::new();
    for _ in 0..50 {
        ui.redraw();
        ui.render_into(&mut buf);
        if buf == last {
            break;
        }
        last.clone_from(&buf);
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    // Premultiplied BGRA over the scheme's ground, as the display shows it, to RGB PNG.
    let rgb: Vec<u8> = buf.as_chunks::<4>().0.iter().flat_map(|p| [p[2], p[1], p[0]]).collect(); // premultiplied over black
    std::fs::create_dir_all(dir).unwrap();
    let f = std::fs::File::create(dir.join(format!("{name}.png"))).unwrap();
    let mut enc = png::Encoder::new(std::io::BufWriter::new(f), w, h);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header().unwrap().write_image_data(&rgb).unwrap();
}

#[test]
#[ignore = "writes PNGs to $ONEAUTO_RENDER_DIR, for a look by eye"]
fn render_dashcam_to_png() {
    let Some(dir) = std::env::var_os("ONEAUTO_RENDER_DIR").map(PathBuf::from) else { return };
    let runs: [(&str, u32, u32); 8] = [("main", 800, 480), ("race", 800, 480), ("cockpit", 800, 480), ("editorial", 800, 480), ("mosaic", 800, 480), ("main", 1920, 1080), ("race", 1920, 1080), ("cockpit", 1920, 1080)];
    for (core, w, h) in runs {
        let out = dir.join(format!("{w}x{h}")).join(core);
        let fresh = || {
            let mut ui = Ui::new(w, h);
            ui.load_shell(false);
            ui.set_settings(&Settings { core: core.into(), scheme: if core == "race" { "race" } else { "amber" }.into(), time_zone: "Asia/Kolkata".into(), ..Default::default() }, false);
            ui.tick(1_796_300_000);
            ui.set_screen(Screen::Dashcam);
            ui
        };
        let mut ui = fresh();
        ui.set_dashcam(view(true, false, State::Idle, 0));
        shot(&mut ui, w, h, &out, "1-off-no-clips");
        ui.set_dashcam(view(false, true, State::NoDrive, 0));
        shot(&mut ui, w, h, &out, "2-no-drive");
        ui.set_dashcam(view(true, true, State::Recording, 9));
        ui.set_dashcam_flags(true, false);
        shot(&mut ui, w, h, &out, "3-recording-clips");
        // Down to a clip, chosen: Play, Protect and Delete work (the playback entry).
        let k = |ui: &mut Ui, key| ui.input(UiInput::Key(key));
        (0..3).for_each(|_| k(&mut ui, UiKey::Next));
        k(&mut ui, UiKey::Enter);
        shot(&mut ui, w, h, &out, "4-clip-chosen-playback");
        k(&mut ui, UiKey::Prev); // from the first row back to Delete
        k(&mut ui, UiKey::Enter);
        shot(&mut ui, w, h, &out, "5-delete-question");
        k(&mut ui, UiKey::Back);
        ui.set_dashcam_flags(true, true);
        shot(&mut ui, w, h, &out, "6-incident-saved-strip");
        ui.set_screen(Screen::Home);
        shot(&mut ui, w, h, &out, "7-home-recording-dot-incident");
        ui.set_dashcam(view(true, true, State::Full, 4));
        ui.set_screen(Screen::Dashcam);
        ui.set_dashcam_flags(false, false);
        shot(&mut ui, w, h, &out, "8-drive-full");
        // A labelled drive nobody paired: offered with its size; a paired one with many clips (the newest 200 listed).
        ui.set_dashcam(oneauto::dashcam::View { candidate: Some(oneauto_dashcam::store::Candidate { fs: "FAT".into(), size: 31_914_983_424 }), ..view(false, true, State::NoDrive, 0) });
        shot(&mut ui, w, h, &out, "10-unpaired-drive");
        ui.set_dashcam(oneauto::dashcam::View { older: 5600, used: 31_000_000_000, note: Some("The microphone chosen under Sound is not plugged in: recording without sound".into()), ..view(true, true, State::Recording, 200) });
        shot(&mut ui, w, h, &out, "11-many-clips-paired");
        ui.set_screen(Screen::Settings);
        // Vehicle (fifth group), its Cameras section (the fifth).
        let mut s = fresh();
        s.set_screen(Screen::Settings);
        (0..6 + 4).for_each(|_| k(&mut s, UiKey::Next));
        k(&mut s, UiKey::Enter);
        (0..4).for_each(|_| k(&mut s, UiKey::Next));
        k(&mut s, UiKey::Enter);
        s.take_actions();
        shot(&mut s, w, h, &out, "9-settings-cameras");
    }
}
