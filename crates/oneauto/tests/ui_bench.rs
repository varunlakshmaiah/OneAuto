// SPDX-License-Identifier: GPL-3.0-or-later
//! The UI renderer benchmark (spec 7.5). Ignored; run in release on the Pi:
//! `cargo test --release -p oneauto --test ui_bench -- --ignored --nocapture`
//! (the hardware test plan).

use std::time::{Duration, Instant};

use oneauto::ui::{Screen, Ui};

/// 60 full 1080p redraws, alternating Splash and Home. Target on the Pi 4: median <= 16 ms.
/// Also prints the start-up cost: `Ui::new`, and the first render (it loads the fonts).
#[test]
#[ignore = "benchmark: run in release on the Pi"]
fn full_redraw_1080p() {
    let start = Instant::now();
    let mut ui = Ui::new(1920, 1080);
    let created = start.elapsed();
    let mut buf = vec![0u8; 1920 * 1080 * 4];
    let mut times: Vec<Duration> = (0..60)
        .map(|i| {
            ui.set_screen(if i % 2 == 0 { Screen::Splash } else { Screen::Home });
            let t = Instant::now();
            assert!(ui.render_into(&mut buf));
            t.elapsed()
        })
        .collect();
    let first = times[0];
    times.sort();
    println!("Ui::new {created:?}, first render {first:?}");
    println!("full redraw 1080p: median {:?}, max {:?}", times[30], times[59]);
}

/// The brand font's cost: the release binary's size, whether Chakra Petch is embedded in it, and the
/// time to the first splash frame (`Ui::new` and the first 1080p render, which loads the fonts). Ignored:
/// `bash tools/ci.sh --release -p oneauto --test ui_bench -- --ignored --nocapture brand_cost`
#[test]
#[ignore = "measurement: prints the size and the first-frame time"]
fn brand_cost() {
    let bin = std::fs::read(env!("CARGO_BIN_EXE_oneauto")).unwrap();
    let font = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/ui/fonts/ChakraPetch-Bold.ttf")).unwrap();
    // A 4 KB run from the font's middle (its glyph outlines) is in the binary only if the font is embedded.
    let probe = &font[font.len() / 2..font.len() / 2 + 4096];
    let embedded = bin.windows(probe.len()).any(|w| w == probe);
    let start = Instant::now();
    let mut ui = Ui::new(1920, 1080);
    let mut buf = vec![0u8; 1920 * 1080 * 4];
    assert!(ui.render_into(&mut buf)); // starts on Splash
    println!("binary {} bytes, Chakra Petch embedded: {embedded}, first splash frame {:?}", bin.len(), start.elapsed());
}

/// w2-ui-shell: the shell's cost, all after the first frame: `load_shell` (the icons, the Race fonts), the first
/// shell frame, and full 1080p redraws of Home and Now Playing in each theme. Ignored, like the rest:
/// `bash tools/ci.sh --release -p oneauto --test ui_bench -- --ignored --nocapture shell_cost`
#[test]
#[ignore = "measurement: prints the shell's load and redraw times"]
fn shell_cost() {
    let mut ui = Ui::new(1920, 1080);
    let mut buf = vec![0u8; 1920 * 1080 * 4];
    assert!(ui.render_into(&mut buf)); // the splash, tier 0
    let t = Instant::now();
    ui.load_shell(false);
    let load = t.elapsed();
    ui.set_screen(Screen::Home);
    let t = Instant::now();
    assert!(ui.render_into(&mut buf));
    println!("load_shell {load:?}, first shell frame {:?}", t.elapsed());
    for theme in ["oneauto", "race"] {
        ui.set_settings(&oneauto::settings::Settings { core: if theme == "race" { "race" } else { "main" }.into(), scheme: if theme == "race" { "race" } else { "amber" }.into(), ..Default::default() }, false);
        for screen in [Screen::Home, Screen::NowPlaying] {
            ui.set_screen(screen);
            let mut times: Vec<Duration> = (0..40)
                .map(|_| {
                    ui.redraw();
                    let t = Instant::now();
                    assert!(ui.render_into(&mut buf));
                    t.elapsed()
                })
                .collect();
            times.sort();
            println!("{theme} {screen:?} full redraw 1080p: median {:?}, max {:?}", times[20], times[39]);
        }
    }
}

/// O-14: an arrow key's cost (each control of the line focused in turn and its outline found, then the nearest
/// picked), on the busiest pages at 1080p. Ignored; on the Pi:
/// `cargo test --release -p oneauto --test ui_bench -- --ignored --nocapture arrow_key`
#[test]
#[ignore = "benchmark: run in release on the Pi"]
fn arrow_key_1080p() {
    use oneauto::ui::{UiInput, UiKey};
    let mut ui = Ui::new(1920, 1080);
    ui.load_shell(false);
    ui.set_phone(true);
    for screen in [Screen::Home, Screen::Settings, Screen::Apps, Screen::Phone] {
        ui.set_screen(screen);
        ui.input(UiInput::Key(UiKey::Down)); // shows the focus
        let mut times: Vec<Duration> = (0..20)
            .map(|i| {
                let t = Instant::now();
                ui.input(UiInput::Key(if i % 4 < 2 { UiKey::Down } else { UiKey::Up }));
                t.elapsed()
            })
            .collect();
        times.sort();
        println!("{screen:?}: an arrow key {:?} median, {:?} max", times[10], times[19]);
    }
}

/// drive: the Main view's CPU at 20 updates a second (the demo's values: rpm, speed, gear, G, tyres), drawn only where
/// it changed (the display's swapped buffers) against whole frames, at 800x480 and 1080p. Ignored; on the Pi:
/// `cargo test --release -p oneauto --test ui_bench -- --ignored --nocapture drive_main`
#[test]
#[ignore = "measurement: prints the Drive view's CPU share at 20 Hz"]
fn drive_main_20hz() {
    use oneauto::vehicle::drive::Drive;
    for (w, h) in [(800u32, 480u32), (1920, 1080)] {
        for whole in [false, true] {
            let mut ui = Ui::new(w, h);
            ui.load_shell(false);
            let ds = oneauto::settings::DriveSettings { demo: true, ..Default::default() };
            ui.set_settings(&oneauto::settings::Settings { drive: ds.clone(), ..Default::default() }, false);
            ui.set_screen(Screen::Drive);
            let t0 = Instant::now();
            let mut d = Drive::new(t0);
            let mut bufs = [vec![0u8; (w * h * 4) as usize], vec![0u8; (w * h * 4) as usize]];
            let (mut back, mut at, mut busy) = (0, t0, Duration::ZERO);
            let frames = 400; // 20 s of driving at 20 Hz, after 40 s of warm-up
            for i in 0..frames + 800 {
                at += Duration::from_millis(50);
                let start = Instant::now();
                let a = d.tick(at, &ds);
                ui.set_drive(&d, &a, at);
                if whole {
                    ui.redraw();
                }
                if ui.render_into(&mut bufs[back]) {
                    back ^= 1;
                }
                if i >= 800 {
                    busy += start.elapsed();
                }
            }
            let share = busy.as_secs_f64() / (frames as f64 * 0.05) * 100.0;
            println!("Drive Main {w}x{h} at 20 Hz, {}: {:.1} ms a frame, {share:.1} % of one core", if whole { "whole frames" } else { "only what changed" }, busy.as_secs_f64() * 1000.0 / frames as f64);
        }
    }
}
