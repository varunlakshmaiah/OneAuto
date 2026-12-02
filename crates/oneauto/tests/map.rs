// SPDX-License-Identifier: GPL-3.0-or-later
//! f-maps: the Map page in the real UI: opened from Apps, drawn from a generated map file, following the position,
//! panned by a drag and by the knob, zoomed by its keys and a pinch, every key reached by the knob; its map reader
//! stopping mid-request survived (g-mapproc); and what a pan costs (an ignored bench, run on the server). The map
//! reader is served from a thread here (the same code as root's `oneauto-maps` process, crates/oneauto-mapread).

use std::io::{BufRead, BufReader};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
use std::time::{Duration, Instant};

use oneauto_maps::tiles::{Connect, RESTARTS};

use oneauto::settings::Settings;
use oneauto::ui::map::Fix;
use oneauto::ui::{PageKind, Screen, Ui, UiAction, UiInput, UiKey, page_rect};

/// A volume with a `maps` folder holding a generated map: zooms 0 to 4 of synthetic PNG tiles.
fn media(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("oneauto-map-ui-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join("usb-1/maps")).unwrap();
    let tiles = oneauto_mapread::fixture::png_tiles(0..=4);
    std::fs::write(d.join("usb-1/maps/test.pmtiles"), oneauto_mapread::fixture::pmtiles(&tiles, 2, true, "© OpenStreetMap contributors")).unwrap();
    d
}

/// The map reader on a thread, `media` its media folder; with `stops`, its `n`th start drops the link at the first
/// tile asked when `stops(n)`, as a crash mid-request would.
fn reader(media: &Path, calls: Arc<AtomicU32>, stops: fn(u32) -> bool) -> Connect {
    let media = media.to_path_buf();
    Arc::new(move || {
        let n = calls.fetch_add(1, SeqCst) + 1;
        let (a, b) = UnixStream::pair()?;
        let m = media.clone();
        std::thread::spawn(move || {
            let mut s = oneauto_mapread::server::Server::new(&m);
            let mut w = b.try_clone().unwrap();
            for line in BufReader::new(b).lines().map_while(Result::ok) {
                if line.starts_with("tile") && stops(n) {
                    return;
                }
                if oneauto_maps::proto::write(&mut w, &s.handle(&line)).is_err() {
                    return;
                }
            }
        });
        Ok(a)
    })
}

fn shell(w: u32, h: u32, media: &Path) -> Ui {
    let mut ui = Ui::new(w, h);
    ui.load_shell(false);
    ui.set_settings(&Settings::default(), false);
    ui.set_map_dirs(media.to_path_buf(), media.join("data"));
    ui.set_map_reader(reader(media, Arc::new(AtomicU32::new(0)), |_| false));
    let _ = std::fs::create_dir_all(media.join("data"));
    ui
}

/// Frames until the picture is whole (its size known, its tiles decoded).
fn settle(ui: &mut Ui, buf: &mut [u8]) {
    for _ in 0..400 {
        ui.render_into(buf);
        ui.map_tick();
        if !ui.map().waiting() {
            ui.redraw();
            ui.render_into(buf);
            return;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    panic!("the map never settled");
}

/// R, G, B at a window pixel (the buffer is premultiplied B, G, R, A).
fn px(buf: &[u8], w: u32, x: i32, y: i32) -> [u8; 3] {
    let i = ((y as u32 * w + x as u32) * 4) as usize;
    [buf[i + 2], buf[i + 1], buf[i]]
}

fn tap(ui: &mut Ui, x: i32, y: i32) -> Vec<UiAction> {
    ui.input(UiInput::Pointer { x, y, down: true });
    ui.input(UiInput::Pointer { x, y, down: false });
    ui.take_actions()
}

/// A stop's centre on screen, by its button's name.
fn at(ui: &mut Ui, name: &str) -> (i32, i32) {
    let stop = ui.focus_map().into_iter().find(|s| s.0 == name).unwrap_or_else(|| panic!("{name}: not in the knob's line"));
    let (x, y, w, h) = stop.1.unwrap_or_else(|| panic!("{name}: not drawn"));
    ((x + w / 2.0) as i32, (y + h / 2.0) as i32)
}

const FIX: Fix = Fix { lat: 13.0, lon: 80.0, heading: Some(90.0), kph: Some(42.0), acc_m: 5.0, stale: false };
const SYNTH: [[u8; 3]; 3] = [[0x16, 0x1d, 0x26], [0x19, 0x21, 0x2b], [0x2b, 0x35, 0x41]];

#[test]
fn the_map_page_draws_follows_pans_and_zooms() {
    let (w, h) = (800, 480);
    let dir = media("page");
    let mut ui = shell(w, h, &dir);
    let mut buf = vec![0u8; (w * h * 4) as usize];
    // Apps lists Map; its tile opens the page.
    ui.set_screen(Screen::Apps);
    ui.render_into(&mut buf);
    let (x, y) = at(&mut ui, "Map");
    assert_eq!(tap(&mut ui, x, y), [UiAction::OpenMap]);
    ui.set_map_fix(Some(FIX));
    ui.set_screen(Screen::Map);
    settle(&mut ui, &mut buf);
    let (mx, my, mw, mh) = page_rect(PageKind::Map, w, h);
    let (cx, cy) = (mx + mw / 2, my + mh / 2);
    // The map: the file's tiles (enlarged past its zoom 4), the marker on the position at the centre, followed.
    let m = ui.map().view().unwrap();
    assert_eq!((m.z, m.w, m.h), (7, mw as u32, mh as u32), "zoom 4 and three enlarged");
    assert!(SYNTH.contains(&px(&buf, w, mx + mw / 3, my + mh / 3)), "{:?}", px(&buf, w, mx + mw / 3, my + mh / 3));
    assert_eq!(px(&buf, w, cx, cy), [0xFF, 0xB0, 0x20], "the marker, in the accent");
    assert!(ui.map().follow);
    // A drag pans and lets the position go; Follow takes it again.
    ui.input(UiInput::Pointer { x: cx + 100, y: cy - 60, down: true });
    for i in 1..=6 {
        ui.input(UiInput::Move { x: cx + 100 - 10 * i, y: cy - 60 });
    }
    ui.input(UiInput::Pointer { x: cx + 40, y: cy - 60, down: false });
    ui.map_tick();
    let panned = ui.map().view().unwrap();
    assert!(!ui.map().follow);
    assert!((panned.x - m.x - 60.0).abs() < 1.0, "the ground moved with the finger: {} {}", m.x, panned.x);
    ui.render_into(&mut buf);
    let (fx, fy) = at(&mut ui, "MapFollow");
    tap(&mut ui, fx, fy);
    ui.map_tick();
    assert!(ui.map().follow && (ui.map().view().unwrap().x - m.x).abs() < 1e-6);
    // Zoom out with its key; a pinch spread zooms in again.
    let (zx, zy) = at(&mut ui, "MapZoomOut");
    tap(&mut ui, zx, zy);
    ui.map_tick();
    assert_eq!(ui.map().view().unwrap().z, 6);
    ui.input(UiInput::Pinch(Some(120.0)));
    ui.input(UiInput::Pinch(Some(200.0)));
    ui.input(UiInput::Pinch(None));
    ui.map_tick();
    assert_eq!(ui.map().view().unwrap().z, 7);
    // The knob: a turn shows the focus on the first key; more turns reach Move; a push holds the map: Right pans, a
    // turn zooms, Back lets go (and stays on the page).
    let to_move = ui.focus_map().iter().position(|s| s.0 == "MapMove").unwrap();
    ui.input(UiInput::Key(UiKey::Next));
    (0..to_move).for_each(|_| ui.input(UiInput::Key(UiKey::Next)));
    ui.input(UiInput::Key(UiKey::Enter));
    assert!(ui.map().moving);
    let before = ui.map().view().unwrap();
    ui.input(UiInput::Key(UiKey::Right));
    ui.input(UiInput::Key(UiKey::Prev));
    let after = ui.map().view().unwrap();
    assert_eq!(after.z, before.z - 1);
    assert!(after.x > before.x / 2.0, "east, then out");
    ui.input(UiInput::Key(UiKey::Back));
    assert!(!ui.map().moving);
    assert_eq!(ui.take_actions(), [], "Back let go of the map; it did not leave the page");
    // Heading-up: the key turns the map to the heading (east up).
    let (nx, ny) = at(&mut ui, "MapNorth");
    tap(&mut ui, nx, ny);
    ui.map_tick();
    assert_eq!(ui.map().view().unwrap().rot, 90.0);
}

/// No map file: the page still works on synthetic tiles and says why it is blank.
#[test]
fn no_map_file_says_so() {
    let dir = std::env::temp_dir().join(format!("oneauto-map-ui-{}-none", std::process::id()));
    let (w, h) = (800, 480);
    let mut ui = shell(w, h, &dir);
    let mut buf = vec![0u8; (w * h * 4) as usize];
    ui.set_screen(Screen::Map);
    settle(&mut ui, &mut buf);
    let (mx, my, mw, mh) = page_rect(PageKind::Map, w, h);
    assert!(SYNTH.contains(&px(&buf, w, mx + mw / 3, my + mh * 2 / 3)));
    assert_eq!(ui.map().view().unwrap().z, 5, "no position, no file: India");
}

/// g-mapproc: a drag moves the last picture with the finger (what was under it stays under it) and makes it again
/// only every few moves and at the lift.
#[test]
fn a_drag_moves_the_picture_and_makes_it_every_few_moves() {
    let (w, h) = (800, 480);
    let dir = media("slide");
    let mut ui = shell(w, h, &dir);
    let mut buf = vec![0u8; (w * h * 4) as usize];
    ui.set_map_fix(Some(FIX));
    ui.set_screen(Screen::Map);
    settle(&mut ui, &mut buf);
    let (mx, my, mw, mh) = page_rect(PageKind::Map, w, h);
    let (x0, y) = (mx + mw / 2, my + mh * 2 / 3);
    let row = |buf: &[u8], dx: i32| (mx + mw / 4..mx + mw / 2).map(|x| px(buf, w, x + dx, y)).collect::<Vec<_>>();
    let before = row(&buf, 0);
    let made = ui.map().made;
    ui.input(UiInput::Pointer { x: x0, y, down: true });
    for i in 1..=8 {
        ui.input(UiInput::Move { x: x0 + 7 * i, y });
        ui.map_tick();
        ui.render_into(&mut buf);
    }
    assert_eq!(ui.map().made - made, 1, "made again once in eight moves");
    // Three moves since: the ground 56 px right of where it was, moved, not made.
    assert_eq!(row(&buf, 56), before, "the ground under the finger moved with it");
    ui.input(UiInput::Pointer { x: x0 + 56, y, down: false });
    ui.map_tick();
    ui.render_into(&mut buf);
    assert_eq!(ui.map().made - made, 2, "and at the lift");
    assert_eq!(row(&buf, 56), before);
}

/// g-mapproc: the map reader stopping mid-request (a crash, its watchdog): the page starts it again and draws the
/// map; one that always stops (a tile that crashes it) is given up after `RESTARTS` restarts, the file named as
/// unreadable with the reason, the grid drawn, and no more tries.
#[test]
fn the_map_page_survives_its_reader_stopping() {
    let (w, h) = (800, 480);
    let dir = media("stops");
    for (always, starts) in [(false, 2), (true, RESTARTS + 1)] {
        let calls = Arc::new(AtomicU32::new(0));
        let mut ui = shell(w, h, &dir);
        ui.set_map_reader(reader(&dir, calls.clone(), if always { |_| true } else { |n| n == 1 }));
        let mut buf = vec![0u8; (w * h * 4) as usize];
        ui.set_map_fix(Some(FIX));
        ui.set_screen(Screen::Map);
        settle(&mut ui, &mut buf);
        for _ in 0..20 {
            ui.render_into(&mut buf);
            ui.map_tick();
        }
        let (mx, my, mw, mh) = page_rect(PageKind::Map, w, h);
        // Below the note (a file refused) at its top.
        assert!(SYNTH.contains(&px(&buf, w, mx + mw / 3, my + mh * 2 / 3)), "{always}: the map is drawn");
        let map = ui.map();
        let t = map.tiles().unwrap();
        assert_eq!(calls.load(SeqCst), starts, "{always}: the reader's starts");
        if always {
            assert!(t.synthetic() && t.refused.len() == 1, "{:?}", t.refused);
            assert!(t.refused[0].1.contains("stopped while reading tile") && t.refused[0].1.ends_with("given up after 3 restarts"), "{}", t.refused[0].1);
        } else {
            assert!(!t.synthetic() && t.refused.is_empty(), "{:?}", t.refused);
        }
    }
}

/// What a pan costs on this machine: a finger moving 4 px a frame across the map, each frame the picture made again
/// and drawn by the software renderer. `cargo test -p oneauto --release --test map -- --ignored --nocapture`.
#[test]
#[ignore = "a bench: prints the cost of a pan per frame"]
fn pan_cost() {
    let dir = media("bench");
    for (w, h) in [(800, 480), (1920, 1080)] {
        let mut ui = shell(w, h, &dir);
        let mut buf = vec![0u8; (w * h * 4) as usize];
        ui.set_map_fix(Some(FIX));
        ui.set_screen(Screen::Map);
        settle(&mut ui, &mut buf);
        let (mx, my, mw, mh) = page_rect(PageKind::Map, w, h);
        let (x0, y) = (mx + mw * 3 / 4, my + mh / 2);
        let frames = 240;
        let mut slowest = Duration::ZERO;
        ui.input(UiInput::Pointer { x: x0, y, down: true });
        let start = Instant::now();
        for i in 0..frames {
            let t = Instant::now();
            ui.input(UiInput::Move { x: x0 - 2 * (i % 120) - 13, y });
            ui.map_tick();
            ui.render_into(&mut buf);
            slowest = slowest.max(t.elapsed());
        }
        let per = start.elapsed() / frames as u32;
        ui.input(UiInput::Pointer { x: x0, y, down: false });
        println!("map pan {w}x{h}: {per:?} a frame on average ({:.0}% of one core at 30 frames a second), slowest {slowest:?}", per.as_secs_f64() * 30.0 * 100.0);
    }
}

/// The Map page as PNGs, both themes, for a look by eye:
/// `ONEAUTO_RENDER_DIR=/src/target-renders cargo test -p oneauto --test map -- --ignored render_map`.
#[test]
#[ignore = "writes PNGs to $ONEAUTO_RENDER_DIR"]
fn render_map() {
    let Some(out) = std::env::var_os("ONEAUTO_RENDER_DIR").map(PathBuf::from) else { return };
    std::fs::create_dir_all(&out).unwrap();
    let dir = media("render");
    for theme in ["oneauto", "race"] {
        for (w, h) in [(800, 480), (1920, 1080)] {
            let mut ui = shell(w, h, &dir);
            ui.set_settings(&Settings { core: if theme == "race" { "race" } else { "main" }.into(), scheme: if theme == "race" { "race" } else { "amber" }.into(), ..Default::default() }, false);
            ui.set_map_fix(Some(FIX));
            ui.set_screen(Screen::Map);
            let mut buf = vec![0u8; (w * h * 4) as usize];
            settle(&mut ui, &mut buf);
            save(&out, &format!("{theme}-map-{w}x{h}"), w, h, &buf);
            // The demo: no map file (the synthetic grid), the drive's track, a place marked and picked, and the
            // simulated aircraft, vessels and mesh nodes.
            let none = std::env::temp_dir().join(format!("oneauto-map-ui-{}-render-none", std::process::id()));
            let _ = std::fs::remove_dir_all(&none);
            let mut ui = shell(w, h, &none);
            let drive = oneauto::settings::DriveSettings { demo: true, ..Default::default() };
            ui.set_settings(&Settings { core: if theme == "race" { "race" } else { "main" }.into(), scheme: if theme == "race" { "race" } else { "amber" }.into(), drive, ..Default::default() }, false);
            for i in 0..=40 {
                let a = f64::from(i) / 40.0 * 1.5;
                ui.set_map_fix(Some(Fix { lat: 13.0 - 0.004 * a.cos(), lon: 80.0 - 0.004 * a.sin(), heading: Some(90.0 - a.to_degrees()), ..FIX }));
                if i == 10 {
                    ui.set_screen(Screen::Map);
                    settle(&mut ui, &mut buf);
                    let (x, y) = at(&mut ui, "MapMark");
                    tap(&mut ui, x, y);
                }
            }
            settle(&mut ui, &mut buf);
            save(&out, &format!("{theme}-map-demo-{w}x{h}"), w, h, &buf);
        }
    }
}

fn save(out: &Path, name: &str, w: u32, h: u32, buf: &[u8]) {
    let rgba: Vec<u8> = buf.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0], 255]).collect();
    let path = out.join(format!("{name}.png"));
    let mut png = png::Encoder::new(std::io::BufWriter::new(std::fs::File::create(&path).unwrap()), w, h);
    png.set_color(png::ColorType::Rgba);
    png.set_depth(png::BitDepth::Eight);
    png.write_header().unwrap().write_image_data(&rgba).unwrap();
    println!("{}", path.display());
}

/// On the Map page two fingers are a pinch: their distance at each move, None when one lifts; one finger is a pointer
/// as on every page; elsewhere two fingers stay one pointer.
#[test]
fn two_fingers_on_the_map_are_a_pinch() {
    use aa_channels::PointerAction::*;
    use oneauto::input::Gesture;
    use oneauto::input::route::{Route, Router};
    use oneauto::outbox::Outbox;
    use oneauto::screen::{ScreenSize, SessionProjection};
    let g = |p: &[(i32, i32, u32)], action, i| Gesture { pointers: p.to_vec(), action, action_index: i };
    let (size, session) = (ScreenSize::new(), SessionProjection::new());
    size.set(800, 480);
    let (router, ui) = Router::new();
    let mut route = Route::new(Outbox::new(), size, session, router.clone());
    router.set_screen(Screen::Map);
    route.send(&g(&[(100, 100, 0)], Down, 0));
    route.send(&g(&[(100, 100, 0), (130, 140, 1)], PointerDown, 1));
    route.send(&g(&[(100, 100, 0), (160, 180, 1)], Moved, 1));
    route.send(&g(&[(100, 100, 0), (160, 180, 1)], PointerUp, 1));
    route.send(&g(&[(100, 100, 0)], Up, 0));
    let got: Vec<UiInput> = std::iter::from_fn(|| ui.try_recv().ok()).collect();
    assert_eq!(got, [UiInput::Pointer { x: 100, y: 100, down: true }, UiInput::Pinch(Some(50.0)), UiInput::Pinch(Some(100.0)), UiInput::Pinch(None), UiInput::Pointer { x: 100, y: 100, down: false }]);
    router.set_screen(Screen::Home);
    route.send(&g(&[(100, 100, 0), (160, 180, 1)], Moved, 0));
    assert_eq!(ui.try_recv(), Ok(UiInput::Move { x: 100, y: 100 }));
}

/// Android Auto projecting, in each of its layouts: the Map page is a page like the others (the rail beside it, the
/// page map-class), its knob's line ends with the rail, and the rail's Auto key gives the screen back to the phone.
#[test]
fn the_map_beside_android_auto() {
    use oneauto::display::geometry::{LayoutMode, ProjectionLayout};
    let (w, h) = (800, 480);
    let dir = media("aa");
    for layout in [LayoutMode::Shell, LayoutMode::Split, LayoutMode::Strip] {
        let mut ui = shell(w, h, &dir);
        let mut buf = vec![0u8; (w * h * 4) as usize];
        ui.set_phone(true);
        ui.set_layout(Some(ProjectionLayout::new(layout, (w, h))));
        ui.set_map_fix(Some(FIX));
        ui.set_screen(Screen::Map);
        settle(&mut ui, &mut buf);
        let view = ui.map().view().unwrap();
        let (_, _, mw, mh) = page_rect(PageKind::Map, w, h);
        assert_eq!((view.w, view.h), (mw as u32, mh as u32), "{layout:?}: the page's whole area");
        let line: Vec<String> = ui.focus_map().into_iter().map(|s| s.0).collect();
        assert_eq!(line.last().map(String::as_str), Some("Voice"), "{layout:?}: {line:?}");
        let (x, y) = at(&mut ui, "RailAuto");
        assert_eq!(tap(&mut ui, x, y), [UiAction::BackToAndroidAuto], "{layout:?}");
    }
}
