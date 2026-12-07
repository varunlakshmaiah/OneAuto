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
    let rgba: Vec<u8> = buf.as_chunks::<4>().0.iter().flat_map(|p| [p[2], p[1], p[0], 255]).collect();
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

// --- Offline navigation on the Map page and the Search page: a synthetic street grid as a vector map, the simulated city
// as the helper (`Nav::demo()`), and the demo drive's car along the route. ---

use oneauto::nav::{Nav, Route};
use oneauto_navd::client::Backend;
use oneauto_navd::fake::{DEMO_CENTRE, Fake};
use oneauto_navd::proto::{NavError, Progress, Reply, Request};

const CITY: Fix = Fix { lat: 12.9716, lon: 77.5946, heading: Some(0.0), kph: Some(0.0), acc_m: 5.0, stale: false };

fn field(out: &mut Vec<u8>, n: u64, body: &[u8]) {
    oneauto_mapread::fixture::varint(out, n << 3 | 2);
    oneauto_mapread::fixture::varint(out, body.len() as u64);
    out.extend_from_slice(body);
}

/// A vector map of the simulated city: a street grid every 0.001 degrees (every fifth a main road), a park and a lake,
/// at zooms 12 to 16 around the centre. Plainly synthetic.
fn city_pmtiles() -> Vec<u8> {
    use oneauto_mapread::fixture::{gzip, mvt_layer, pmtiles_c};
    let (lat0, lon0) = (DEMO_CENTRE.lat, DEMO_CENTRE.lon);
    let mut tiles = Vec::new();
    for z in 12..=16u8 {
        let (cx, cy) = oneauto_maps::merc::to_px(lat0, lon0, z);
        let reach = if z >= 15 { 8.0 } else { 3.0 };
        let (x0, x1, y0, y1) = (((cx - reach * 256.0) / 256.0).floor() as u32, ((cx + reach * 256.0) / 256.0) as u32, ((cy - reach * 256.0) / 256.0).floor() as u32, ((cy + reach * 256.0) / 256.0) as u32);
        for x in x0..=x1 {
            for y in y0..=y1 {
                // lat/lon to this tile's 4096 grid
                let g = |lat: f64, lon: f64| {
                    let (px, py) = oneauto_maps::merc::to_px(lat, lon, z);
                    (((px - f64::from(x) * 256.0) / 256.0 * 4096.0) as i32, ((py - f64::from(y) * 256.0) / 256.0 * 4096.0) as i32)
                };
                #[allow(clippy::type_complexity)] // three lists of polylines
                let (mut minor, mut major, mut medium): (Vec<Vec<(i32, i32)>>, Vec<Vec<(i32, i32)>>, Vec<Vec<(i32, i32)>>) = (Vec::new(), Vec::new(), Vec::new());
                let step = if z >= 15 { 1 } else { 5 };
                for k in (-60..=60).step_by(step) {
                    let d = f64::from(k) * 0.001;
                    let (v, h) = (vec![g(lat0 - 0.06, lon0 + d), g(lat0 + 0.06, lon0 + d)], vec![g(lat0 + d, lon0 - 0.06), g(lat0 + d, lon0 + 0.06)]);
                    let inside = |l: &[(i32, i32)], vertical: bool| {
                        let c = if vertical { l[0].0 } else { l[0].1 };
                        (-64..4160).contains(&c)
                    };
                    for (l, vertical) in [(v, true), (h, false)] {
                        if !inside(&l, vertical) {
                            continue;
                        }
                        match (k % 5 == 0, z >= 15) {
                            (true, true) => major.push(l),
                            (true, false) => medium.push(l),
                            _ => minor.push(l),
                        }
                    }
                }
                let mut tile = Vec::new();
                let mut layer = |l: Vec<u8>| field(&mut tile, 3, &l);
                layer(mvt_layer("earth", 4096, &[(3, &[("kind", "earth")], vec![vec![(-100, -100), (4200, -100), (4200, 4200), (-100, 4200)]])]));
                let poly = |a: (f64, f64), b: (f64, f64)| vec![g(a.0, a.1), g(a.0, b.1), g(b.0, b.1), g(b.0, a.1)];
                layer(mvt_layer("landuse", 4096, &[(3, &[("kind", "park")], vec![poly((lat0 - 0.0045, lon0 + 0.0015), (lat0 - 0.0015, lon0 + 0.0045))])]));
                layer(mvt_layer("water", 4096, &[(3, &[("kind", "lake")], vec![poly((lat0 - 0.0105, lon0 + 0.0125), (lat0 - 0.0065, lon0 + 0.0175))])]));
                const MAJOR: &[(&str, &str)] = &[("kind", "major_road")];
                const MEDIUM: &[(&str, &str)] = &[("kind", "medium_road")];
                const MINOR: &[(&str, &str)] = &[("kind", "minor_road")];
                let roads: Vec<oneauto_mapread::fixture::Feat> = [(MAJOR, major), (MEDIUM, medium), (MINOR, minor)].into_iter().filter(|r| !r.1.is_empty()).map(|(tags, parts)| (2u8, tags, parts)).collect();
                layer(mvt_layer("roads", 4096, &roads));
                tiles.push((z, x, y, gzip(&tile)));
            }
        }
    }
    pmtiles_c(&tiles, 2, 1, true, "© OpenStreetMap contributors (synthetic)")
}

/// The simulated city whose routes take a moment (a recalculation visibly "recalculating"), after the first.
struct Slow(Fake, u32);
impl Backend for Slow {
    fn call(&mut self, q: &Request, progress: &mut dyn FnMut(Progress)) -> Result<Reply, NavError> {
        if matches!(q, Request::Route { .. }) {
            self.1 += 1;
            if self.1 > 1 {
                std::thread::sleep(Duration::from_millis(2500));
            }
        }
        let mut r = self.0.call(q, progress);
        // A posted limit of 50 along the whole route (the simulated city has none).
        if let Ok(Reply::Route(route)) = &mut r {
            route.limits = vec![oneauto_navd::navtypes::LimitSpan { at: 0, kmh: Some(50) }];
        }
        r
    }
}

/// Where a shot goes: Main/Amber into the export's area (raw/WxH/nav), other cores into cores/.
fn nav_save(out: &Path, core: &str, name: &str, w: u32, h: u32, buf: &[u8]) {
    if core == "main" {
        let d = out.join(format!("{w}x{h}/nav"));
        std::fs::create_dir_all(&d).unwrap();
        save(&d, name, w, h, buf);
    } else {
        let d = out.join("cores");
        std::fs::create_dir_all(&d).unwrap();
        save(&d, &format!("nav-{core}-{name}-{w}x{h}"), w, h, buf);
    }
}

/// Types `text` on the on-screen keyboard, switching to the digits where a character is not on the letters.
fn type_text(ui: &mut Ui, text: &str) {
    for c in text.chars() {
        let key = if c == ' ' { "Space".to_string() } else { c.to_string() };
        for _ in 0..2 {
            let labels = ui.key_labels();
            if let Some(i) = labels.iter().position(|l| *l == key) {
                ui.press_key_index(i);
                break;
            }
            let i = labels.iter().position(|l| l == "123" || l == "ABC").expect("a layer key");
            ui.press_key_index(i);
        }
    }
}

fn has_row(ui: &mut Ui) -> bool {
    ui.focus_map().iter().any(|s| s.0 == "Row(0)")
}

/// Every navigation screen, in the cores, at both sizes:
/// `ONEAUTO_RENDER_DIR=/src/target-renders cargo test -p oneauto --test map -- --ignored render_map_navigation`.
#[test]
#[ignore = "writes PNGs to $ONEAUTO_RENDER_DIR"]
fn render_map_navigation() {
    let Some(out) = std::env::var_os("ONEAUTO_RENDER_DIR").map(PathBuf::from) else { return };
    let media = std::env::temp_dir().join(format!("oneauto-map-ui-{}-navshots", std::process::id()));
    let _ = std::fs::remove_dir_all(&media);
    std::fs::create_dir_all(media.join("usb-1/maps")).unwrap();
    std::fs::create_dir_all(media.join("data")).unwrap();
    std::fs::write(media.join("usb-1/maps/city.pmtiles"), city_pmtiles()).unwrap();
    std::fs::write(media.join("data/places.txt"), "home 12.976600 77.600600 Home\nfav 12.961600 77.606600 Workshop\nfav 12.981600 77.589600 Gym\n").unwrap();
    std::fs::write(media.join("data/recent.txt"), "fav 12.975600 77.600600 Demo Cafe\nfav 12.961600 77.606600 Demo Fuel Station\n").unwrap();
    let cores = [("main", "amber"), ("race", "race"), ("cockpit", "glacier"), ("editorial", "daylight"), ("mosaic", "ember")];
    let only = std::env::var("ONEAUTO_NAV_CORES").ok();
    for (core, scheme) in cores.into_iter().filter(|c| only.as_deref().is_none_or(|o| o.split(',').any(|x| x == c.0))) {
        for (w, h) in [(800u32, 480u32), (1920, 1080)] {
            let drive = oneauto::settings::DriveSettings { demo: true, ..Default::default() };
            let settings = Settings { core: core.into(), scheme: scheme.into(), drive, ..Default::default() };
            let mut ui = shell(w, h, &media);
            ui.set_settings(&settings, false);
            ui.set_nav(Nav::with(Box::new(|| Box::new(Slow(Fake::new(DEMO_CENTRE), 0)))));
            ui.tick(1_795_893_840);
            let mut buf = vec![0u8; (w * h * 4) as usize];
            let t0 = Instant::now();
            let mut clock = 0u64;
            let mut frame = |ui: &mut Ui, buf: &mut Vec<u8>, fix: Option<Fix>, secs: u64| {
                clock += secs;
                ui.set_map_fix_at(fix, t0 + Duration::from_secs(clock));
                settle(ui, buf);
            };
            let shot = |ui: &mut Ui, buf: &mut Vec<u8>, name: &str| {
                ui.redraw();
                ui.render_into(buf);
                nav_save(&out, core, name, w, h, buf);
            };
            // Home with offline maps installed: its idle card offers Navigate.
            ui.set_offline_maps(true);
            ui.set_screen(Screen::Home);
            frame(&mut ui, &mut buf, Some(CITY), 1);
            shot(&mut ui, &mut buf, "00-home-navigate");
            // The Map page with its Navigate key; a saved place picked, with Go to.
            frame(&mut ui, &mut buf, Some(CITY), 1);
            ui.set_screen(Screen::Map);
            frame(&mut ui, &mut buf, Some(CITY), 1);
            // The demo's simulated aircraft, vessels and mesh nodes off, so the route reads.
            for layer in ["MapAircraft", "MapVessels", "MapMesh"] {
                let (x, y) = at(&mut ui, layer);
                tap(&mut ui, x, y);
            }
            frame(&mut ui, &mut buf, Some(CITY), 1);
            shot(&mut ui, &mut buf, "01-map-navigate");
            // A saved place (Home) tapped: its panel with Go to.
            let (mx, my, _, _) = oneauto::ui::page_rect_nav(oneauto::ui::Nav::of(core), PageKind::Map, w, h);
            let (px, py) = ui.map().view().unwrap().to_screen(12.9766, 77.6006);
            tap(&mut ui, mx + px as i32, my + py as i32);
            frame(&mut ui, &mut buf, Some(CITY), 1);
            shot(&mut ui, &mut buf, "02-map-place-go-to");
            if ui.focus_map().iter().any(|s| s.0 == "MapClose") {
                let (x, y) = at(&mut ui, "MapClose");
                tap(&mut ui, x, y);
            } else {
                println!("{core} {w}x{h}: the saved place was not under the tap");
            }
            // The Search page: saved and recent places; typing; the results.
            let (x, y) = at(&mut ui, "NavGo");
            assert_eq!(tap(&mut ui, x, y), [UiAction::OpenNavSearch]);
            ui.set_screen(Screen::NavSearch);
            frame(&mut ui, &mut buf, Some(CITY), 1);
            shot(&mut ui, &mut buf, "03-search-saved-and-recent");
            let (x, y) = at(&mut ui, "Entry");
            tap(&mut ui, x, y);
            type_text(&mut ui, "demo");
            for _ in 0..200 {
                frame(&mut ui, &mut buf, Some(CITY), 0);
                if has_row(&mut ui) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(3));
            }
            shot(&mut ui, &mut buf, "04-search-typing");
            let i = ui.key_labels().iter().position(|l| l == "Done").unwrap();
            ui.press_key_index(i);
            frame(&mut ui, &mut buf, Some(CITY), 1);
            shot(&mut ui, &mut buf, "05-search-results");
            // A category chip.
            let (x, y) = at(&mut ui, "NavFuel");
            tap(&mut ui, x, y);
            for _ in 0..200 {
                frame(&mut ui, &mut buf, Some(CITY), 0);
                std::thread::sleep(Duration::from_millis(3));
                if ui.guide().search.rows(None, oneauto::units::cur()).len() == 1 {
                    break;
                }
            }
            shot(&mut ui, &mut buf, "06-search-category-chip");
            // The first result's route.
            let (x, y) = at(&mut ui, "Row(0)");
            assert_eq!(tap(&mut ui, x, y), [UiAction::OpenMap]);
            ui.set_screen(Screen::Map);
            frame(&mut ui, &mut buf, Some(CITY), 0);
            shot(&mut ui, &mut buf, "07-route-asking");
            for _ in 0..1500 {
                frame(&mut ui, &mut buf, Some(CITY), 0);
                if ui.guide().phase() == oneauto::ui::navigate::Phase::Preview {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            frame(&mut ui, &mut buf, Some(CITY), 0);
            {
                let (v, route) = (ui.map().view().unwrap(), ui.guide().route().cloned().unwrap());
                let last = route.points.last().unwrap();
                let (x, y) = v.to_screen(last.lat, last.lon);
                assert!((0.0..f64::from(v.w)).contains(&x) && (0.0..f64::from(v.h) * 0.62).contains(&y), "{core} {w}x{h}: the route's end at {x:.0},{y:.0} (zoom {})", v.z);
            }
            shot(&mut ui, &mut buf, "08-route-preview");
            // Start: the demo car along the route, the map following, heading up.
            let (x, y) = at(&mut ui, "NavStart");
            tap(&mut ui, x, y);
            for s in 0..6 {
                frame(&mut ui, &mut buf, Some(CITY), 1);
                if s == 3 {
                    shot(&mut ui, &mut buf, "09-guiding");
                }
            }
            for _ in 0..22 {
                frame(&mut ui, &mut buf, Some(CITY), 1);
            }
            shot(&mut ui, &mut buf, "10-guiding-next-turn");
            ui.set_screen(Screen::Media);
            frame(&mut ui, &mut buf, Some(CITY), 1);
            shot(&mut ui, &mut buf, "11-strip-on-media");
            ui.set_screen(Screen::Home);
            frame(&mut ui, &mut buf, Some(CITY), 1);
            shot(&mut ui, &mut buf, "12-home-turn-card");
            ui.set_screen(Screen::Map);
            for _ in 0..200 {
                frame(&mut ui, &mut buf, Some(CITY), 1);
                if ui.guide().phase() == oneauto::ui::navigate::Phase::Arrived {
                    break;
                }
            }
            frame(&mut ui, &mut buf, Some(CITY), 1);
            shot(&mut ui, &mut buf, "13-arrived");
            let (x, y) = at(&mut ui, "NavDone");
            tap(&mut ui, x, y);
            // A route that cannot be made: a place no installed map covers (typed coordinates).
            let (x, y) = at(&mut ui, "NavGo");
            tap(&mut ui, x, y);
            ui.set_screen(Screen::NavSearch);
            let (x, y) = at(&mut ui, "Entry");
            tap(&mut ui, x, y);
            type_text(&mut ui, "40.5, 10.5");
            frame(&mut ui, &mut buf, Some(CITY), 1);
            assert!(has_row(&mut ui), "the typed coordinates are a result: field {:?} query {:?} labels {:?}", ui.field_text(), ui.guide().search.query, ui.key_labels());
            let i = ui.key_labels().iter().position(|l| l == "Done").unwrap();
            ui.press_key_index(i);
            let (x, y) = at(&mut ui, "Row(0)");
            tap(&mut ui, x, y);
            ui.set_screen(Screen::Map);
            for _ in 0..1500 {
                frame(&mut ui, &mut buf, Some(CITY), 0);
                if ui.guide().phase() == oneauto::ui::navigate::Phase::Preview {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            frame(&mut ui, &mut buf, Some(CITY), 0);
            shot(&mut ui, &mut buf, "14-route-no-map");
            let (x, y) = at(&mut ui, "NavCancel");
            tap(&mut ui, x, y);
            // Several stops: five places chosen from the saved and recent ones, the list, the drive past the first (Stop 1 of 5).
            macro_rules! pick {
                ($row:expr) => {{
                    for _ in 0..200 {
                        frame(&mut ui, &mut buf, Some(CITY), 0);
                        if has_row(&mut ui) {
                            break;
                        }
                    }
                    // A name in the list, or (a leading "?") a search typed on the keyboard.
                    let row = if let Some(q) = $row.strip_prefix('?') {
                        let (x, y) = at(&mut ui, "Entry");
                        tap(&mut ui, x, y);
                        type_text(&mut ui, q);
                        let i = ui.key_labels().iter().position(|l| l == "Done").unwrap();
                        ui.press_key_index(i);
                        for _ in 0..200 {
                            frame(&mut ui, &mut buf, Some(CITY), 0);
                            if has_row(&mut ui) {
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(3));
                        }
                        0
                    } else {
                        ui.guide().search.rows(None, oneauto::units::cur()).iter().position(|r| r.text == $row).unwrap_or_else(|| panic!("no row {}", $row))
                    };
                    let (x, y) = at(&mut ui, &format!("Row({row})"));
                    assert_eq!(tap(&mut ui, x, y), [UiAction::OpenMap]);
                    ui.set_screen(Screen::Map);
                    for _ in 0..1500 {
                        frame(&mut ui, &mut buf, Some(CITY), 0);
                        if ui.guide().phase() == oneauto::ui::navigate::Phase::Preview {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    frame(&mut ui, &mut buf, Some(CITY), 0);
                }};
            }
            let (x, y) = at(&mut ui, "NavGo");
            tap(&mut ui, x, y);
            ui.set_screen(Screen::NavSearch);
            pick!("Home");
            for row in ["Workshop", "Gym", "?demo cafe", "?demo fuel"] {
                let (x, y) = at(&mut ui, "NavAdd");
                assert_eq!(tap(&mut ui, x, y), [UiAction::OpenNavSearch]);
                ui.set_screen(Screen::NavSearch);
                pick!(row);
            }
            assert_eq!(ui.guide().stops().len(), 5);
            shot(&mut ui, &mut buf, "16-stops-preview");
            let (x, y) = at(&mut ui, "NavStops");
            assert_eq!(tap(&mut ui, x, y), [UiAction::OpenNavStops]);
            ui.set_screen(Screen::NavStops);
            frame(&mut ui, &mut buf, Some(CITY), 0);
            shot(&mut ui, &mut buf, "17-stops-list");
            let (x, y) = at(&mut ui, "Back");
            assert_eq!(tap(&mut ui, x, y), [UiAction::OpenMap]);
            ui.set_screen(Screen::Map);
            frame(&mut ui, &mut buf, Some(CITY), 0);
            let (x, y) = at(&mut ui, "NavStart");
            tap(&mut ui, x, y);
            for _ in 0..8 {
                frame(&mut ui, &mut buf, Some(CITY), 1);
            }
            shot(&mut ui, &mut buf, "18-guiding-first-stop");
            for _ in 0..400 {
                frame(&mut ui, &mut buf, Some(CITY), 1);
                if matches!(ui.guide().output().map(|o| &o.guidance), Some(oneauto_guidance::Guidance::AtStop { .. })) {
                    break;
                }
            }
            assert!(matches!(ui.guide().output().map(|o| &o.guidance), Some(oneauto_guidance::Guidance::AtStop { .. })), "the car reached the first stop");
            frame(&mut ui, &mut buf, Some(CITY), 1);
            shot(&mut ui, &mut buf, "19-at-stop");
            // The helper takes a moment (real time) for the next leg.
            for _ in 0..400 {
                frame(&mut ui, &mut buf, Some(CITY), 1);
                if matches!(ui.guide().output().map(|o| &o.guidance), Some(oneauto_guidance::Guidance::OnRoute(_))) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            for _ in 0..10 {
                frame(&mut ui, &mut buf, Some(CITY), 1);
            }
            shot(&mut ui, &mut buf, "20-guiding-stop-2-of-5-speeding");
            let (x, y) = at(&mut ui, "NavSkip");
            tap(&mut ui, x, y);
            for _ in 0..400 {
                frame(&mut ui, &mut buf, Some(CITY), 1);
                if !matches!(ui.guide().output().map(|o| &o.guidance), Some(oneauto_guidance::Guidance::Rerouting)) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            for _ in 0..10 {
                frame(&mut ui, &mut buf, Some(CITY), 1);
            }
            shot(&mut ui, &mut buf, "21-guiding-after-skip");
            let (x, y) = at(&mut ui, "NavStop");
            tap(&mut ui, x, y);
            // Off the route: recalculating (the helper takes a moment). A real (not demo) drive, off the first leg.
            let real = Settings { drive: oneauto::settings::DriveSettings { demo: false, ..Default::default() }, ..settings.clone() };
            ui.set_settings(&real, false);
            let (x, y) = at(&mut ui, "NavGo");
            tap(&mut ui, x, y);
            ui.set_screen(Screen::NavSearch);
            let (x, y) = at(&mut ui, "NavFuel");
            tap(&mut ui, x, y);
            // (a reroute the helper is still working on may hold the search up)
            for _ in 0..2000 {
                frame(&mut ui, &mut buf, Some(CITY), 0);
                std::thread::sleep(Duration::from_millis(3));
                if ui.guide().search.rows(None, oneauto::units::cur()).len() == 1 {
                    break;
                }
            }
            let (x, y) = at(&mut ui, "Row(0)");
            tap(&mut ui, x, y);
            ui.set_screen(Screen::Map);
            for _ in 0..1500 {
                frame(&mut ui, &mut buf, Some(CITY), 0);
                if ui.guide().phase() == oneauto::ui::navigate::Phase::Preview {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            let (x, y) = at(&mut ui, "NavStart");
            tap(&mut ui, x, y);
            let route: Route = ui.guide().route().unwrap().clone();
            let on = |m: f64| {
                let p = route.points[(m / 50.0) as usize];
                Fix { lat: p.lat, lon: p.lon, heading: Some(180.0), kph: Some(40.0), ..CITY }
            };
            for i in 1..5 {
                frame(&mut ui, &mut buf, Some(on(f64::from(i) * 100.0)), 1);
            }
            let off = Fix { lon: on(400.0).lon + 0.0028, heading: Some(90.0), kph: Some(40.0), ..on(400.0) };
            for _ in 0..8 {
                frame(&mut ui, &mut buf, Some(off), 1);
            }
            shot(&mut ui, &mut buf, "15-guiding-recalculating");
        }
    }
}

/// The route preview shows the whole route above its card, and guidance follows the car, heading up.
#[test]
fn the_preview_fits_the_route_and_guidance_follows_the_car() {
    use oneauto::ui::navigate::Phase;
    let (w, h) = (800, 480);
    let dir = std::env::temp_dir().join(format!("oneauto-map-ui-{}-fit", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("usb-1/maps")).unwrap();
    std::fs::write(dir.join("usb-1/maps/city.pmtiles"), city_pmtiles()).unwrap();
    let mut ui = shell(w, h, &dir);
    let drive = oneauto::settings::DriveSettings { demo: true, ..Default::default() };
    ui.set_settings(&Settings { drive, ..Default::default() }, false);
    ui.set_nav(Nav::demo());
    let (mut buf, t0) = (vec![0u8; (w * h * 4) as usize], Instant::now());
    ui.set_map_fix_at(Some(CITY), t0);
    ui.set_screen(Screen::Map);
    settle(&mut ui, &mut buf);
    ui.set_screen(Screen::NavSearch);
    let (x, y) = at(&mut ui, "NavFuel");
    tap(&mut ui, x, y);
    for i in 0..200 {
        ui.set_map_fix_at(Some(CITY), t0 + Duration::from_millis(i));
        std::thread::sleep(Duration::from_millis(2));
        if ui.focus_map().iter().any(|s| s.0 == "Row(0)") {
            break;
        }
    }
    let (x, y) = at(&mut ui, "Row(0)");
    assert_eq!(tap(&mut ui, x, y), [UiAction::OpenMap]);
    ui.set_screen(Screen::Map);
    for i in 0..400 {
        ui.set_map_fix_at(Some(CITY), t0 + Duration::from_millis(300 + i));
        settle(&mut ui, &mut buf);
        if ui.guide().phase() == Phase::Preview {
            break;
        }
    }
    settle(&mut ui, &mut buf);
    let v = ui.map().view().expect("a view");
    let route = ui.guide().route().cloned().unwrap();
    let (mw, mh) = (f64::from(v.w), f64::from(v.h));
    for p in route.points.iter().step_by(5).chain(route.points.last()) {
        let (x, y) = v.to_screen(p.lat, p.lon);
        assert!((0.0..mw).contains(&x) && (0.0..mh * 0.62).contains(&y), "route point {p:?} at {x:.0},{y:.0} of {mw}x{mh} (zoom {})", v.z);
    }
    // Start: following the car, heading up, at street zoom.
    let (x, y) = at(&mut ui, "NavStart");
    tap(&mut ui, x, y);
    for i in 0..5 {
        ui.set_map_fix_at(Some(CITY), t0 + Duration::from_secs(10 + i));
        settle(&mut ui, &mut buf);
    }
    let m = ui.map();
    assert!(m.follow && m.heading_up && m.view().is_some_and(|v| v.z >= 16), "follow {} heading up {} zoom {:?}", m.follow, m.heading_up, m.view().map(|v| v.z));
}

/// L-1: user data in Devanagari, Kannada, Tamil, Telugu and Bengali on the Search page (saved places), drawn by the real
/// renderer with the registered Noto faces: PNGs in $ONEAUTO_RENDER_DIR/languages, to be looked at (shaped clusters, not
/// boxes). The assertion only catches an empty row: the page differs from the Latin-only one by a lot of ink.
#[test]
#[ignore = "writes PNGs to $ONEAUTO_RENDER_DIR"]
fn render_indic_names() {
    let Some(out) = std::env::var_os("ONEAUTO_RENDER_DIR").map(|d| PathBuf::from(d).join("languages")) else { return };
    std::fs::create_dir_all(&out).unwrap();
    let media = std::env::temp_dir().join(format!("oneauto-map-ui-{}-indic", std::process::id()));
    let _ = std::fs::remove_dir_all(&media);
    std::fs::create_dir_all(media.join("usb-1/maps")).unwrap();
    std::fs::create_dir_all(media.join("data")).unwrap();
    std::fs::write(media.join("usb-1/maps/city.pmtiles"), city_pmtiles()).unwrap();
    let (w, h) = (800u32, 480u32);
    let mut shots = Vec::new();
    for (tag, names) in [
        ("latin", ["Gym", "Cafe", "Fuel", "Home", "Work"]),
        ("indic", ["ಬೆಂಗಳೂರು ವಿಧಾನಸೌಧ", "नई दिल्ली रेलवे स्टेशन", "சென்னை சென்ட்ரல்", "హైదరాబాద్ చార్మినార్", "কলকাতা হাওড়া"]),
    ] {
        let rows: String = names.iter().enumerate().map(|(i, n)| format!("fav 12.97{i}600 77.60{i}600 {n}\n")).collect();
        std::fs::write(media.join("data/places.txt"), rows).unwrap();
        let drive = oneauto::settings::DriveSettings { demo: true, ..Default::default() };
        let mut ui = shell(w, h, &media);
        ui.set_settings(&Settings { drive, ..Default::default() }, false);
        ui.set_nav(Nav::with(Box::new(|| Box::new(Fake::new(DEMO_CENTRE)))));
        ui.tick(1_795_893_840);
        ui.set_offline_maps(true);
        ui.set_screen(Screen::NavSearch);
        let mut buf = vec![0u8; (w * h * 4) as usize];
        settle(&mut ui, &mut buf);
        save(&out, &format!("search-saved-{tag}-{w}x{h}"), w, h, &buf);
        shots.push(buf);
    }
    let differ = shots[0].as_chunks::<4>().0.iter().zip(shots[1].as_chunks::<4>().0.iter()).filter(|(a, b)| a != b).count();
    assert!(differ > 2000, "only {differ} pixels differ: the names were not drawn");
}
