// SPDX-License-Identifier: GPL-3.0-or-later
//! The second screen's pictures (docs/design/storage.md), headless: every view in every core, rendered by the same software
//! renderer the Pi uses, checked to have drawn something distinct per view and per core, and (with ONEAUTO_RENDER_DIR set)
//! saved as PNGs to look at: `ONEAUTO_RENDER_DIR=/src/target-renders/second cargo test -p oneauto --test second`.

use std::path::PathBuf;

use oneauto::ui::second::{SecondData, SecondUi, dim_percent, finish};
use oneauto_screen::second::{Second, SecondMode};

const CORES: [(&str, &str); 5] = [("main", "amber"), ("race", "race"), ("cockpit", "glacier"), ("editorial", "daylight"), ("mosaic", "ember")];

fn sample() -> SecondData {
    SecondData {
        speed: "62".into(),
        speed_unit: "km/h".into(),
        gauges: vec![
            ("Engine speed".into(), "2150".into(), "rpm".into(), 0.31, true),
            ("Coolant".into(), "91".into(), "°C".into(), 0.62, true),
            ("Battery".into(), "13.9".into(), "V".into(), 0.7, true),
            ("Fuel level".into(), "–".into(), "%".into(), 0.0, false),
        ],
        turn: "Turn left onto Elm Street".into(),
        turn_dist: "250 m".into(),
        road: "then Oak Avenue".into(),
        eta: "12.4 km · 25 min · 09:42".into(),
        title: "Blue Monday".into(),
        artist: "New Order".into(),
        times: "1:23 / 7:29".into(),
        progress: 0.18,
        camera: "Reverse camera: its picture is the main screen's video plane; the second screen shows it only as this note".into(),
    }
}

fn save(path: &std::path::Path, w: u32, h: u32, bgra: &[u8]) {
    let rgba: Vec<u8> = bgra.as_chunks::<4>().0.iter().flat_map(|p| [p[2], p[1], p[0], 255]).collect();
    let mut png = png::Encoder::new(std::io::BufWriter::new(std::fs::File::create(path).unwrap()), w, h);
    png.set_color(png::ColorType::Rgba);
    png.set_depth(png::BitDepth::Eight);
    png.write_header().unwrap().write_image_data(&rgba).unwrap();
}

#[test]
fn every_view_in_every_core_draws_and_differs() {
    let dir = std::env::var_os("ONEAUTO_RENDER_DIR").map(PathBuf::from);
    if let Some(d) = &dir {
        std::fs::create_dir_all(d).unwrap();
    }
    let views = [(SecondMode::Cluster, "cluster"), (SecondMode::Navigation, "navigation"), (SecondMode::Media, "media"), (SecondMode::Camera, "camera"), (SecondMode::Mirror, "waiting")];
    for (w, h) in [(800u32, 480u32), (1920, 1080)] {
        let mut seen: Vec<(String, Vec<u8>)> = Vec::new();
        for (core, scheme) in CORES {
            let mut ui = SecondUi::new(w, h, core, scheme);
            for (mode, name) in views {
                ui.show(mode, &sample());
                let mut buf = vec![0u8; (w * h * 4) as usize];
                ui.render_into(&mut buf);
                let lit = buf.as_chunks::<4>().0.iter().filter(|p| p[..3] != buf[..3]).count();
                assert!(lit > (w * h / 50) as usize, "{core} {name} {w}x{h}: only {lit} pixels differ from the corner's");
                // Opaque: the second screen has no video plane under it.
                assert!(buf.as_chunks::<4>().0.iter().all(|p| p[3] == 255), "{core} {name}: not opaque");
                if let Some(d) = &dir {
                    save(&d.join(format!("second-{core}-{name}-{w}x{h}.png")), w, h, &buf);
                }
                seen.push((format!("{core}-{name}"), buf));
            }
        }
        // Every view of every core is its own picture.
        for (i, a) in seen.iter().enumerate() {
            for b in &seen[i + 1..] {
                assert!(a.1 != b.1, "{} and {} at {w}x{h} are the same picture", a.0, b.0);
            }
        }
    }
}

#[test]
fn a_turned_screen_is_drawn_in_its_own_shape_and_dimmed() {
    // A portrait panel (1080 x 1920 as the monitor reports it) turned 90: drawn upright at 1920 x 1080 then turned.
    let s = Second { mode: SecondMode::Cluster, rotation: 90, brightness: 60, ..Second::default() };
    let (panel_w, panel_h) = (1080u32, 1920u32);
    let (w, h) = s.draw_size(panel_w, panel_h);
    assert_eq!((w, h), (1920, 1080));
    let mut ui = SecondUi::new(w, h, "main", "amber");
    ui.show(SecondMode::Cluster, &sample());
    let mut up = vec![0u8; (w * h * 4) as usize];
    ui.render_into(&mut up);
    let mut out = vec![0u8; up.len()];
    finish(&up, (w, h), s.rotation, dim_percent(&s, false), &mut out);
    // The turned picture is portrait: the upright picture's top-left corner is at the panel's top-right.
    let px = |b: &[u8], x: usize, y: usize, width: usize| b[(y * width + x) * 4..(y * width + x) * 4 + 4].to_vec();
    let (a, b) = (px(&up, 0, 0, w as usize), px(&out, panel_w as usize - 1, 0, panel_w as usize));
    assert_eq!(a[3], b[3]);
    assert!(b[0] <= a[0] && b[1] <= a[1], "dimmed");
    if let Some(d) = std::env::var_os("ONEAUTO_RENDER_DIR").map(PathBuf::from) {
        std::fs::create_dir_all(&d).unwrap();
        save(&d.join("second-main-cluster-turned-1080x1920.png"), panel_w, panel_h, &out);
    }
}
