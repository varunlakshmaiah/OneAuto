// SPDX-License-Identifier: GPL-3.0-or-later
//! R52: each screen drawn by the real software renderer into the display's buffer (premultiplied
//! B, G, R, A), saved as PNGs to look at without the Pi:
//! `ONEAUTO_RENDER_DIR=/src/target-renders bash tools/ci.sh -p oneauto --test render -- --ignored render_screens_to_png`

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};

use aa_channels::{CurrentPosition, MediaUpdate, NavUpdate, NextTurn, Playback, RouteState, Track, TurnDistance};
use aa_wireless::{Confirmation, WirelessState};
use oneauto::diagnostics::{Diag, DiagSources, VideoDiag, snapshot};
use oneauto::display::geometry::{LayoutMode, ProjectionLayout};
use oneauto::logging::LogRing;
use oneauto::metadata::Metadata;
use oneauto::media::browse::{Item, Kind};
use oneauto::media::queue::{QItem, Repeat};
use oneauto::media::sources::Source;
use oneauto::settings::Settings;
use oneauto::ui::{Art, Folder, MediaView, NowPlaying, PageKind, Screen, Ui, UiInput, UiKey, VideoView, format_line, page_rect};
use oneauto_dsp::{Cmd as Dsp, Field};
use oneauto_obd::pid::Ch;
use oneauto_obd::telemetry::{Source as ObdSource, Status, Telemetry};

const LOG: [&str; 33] = [
    "[2026-11-28T09:14:01Z INFO  oneauto] oneauto started 2.31s after boot",
    "[2026-11-28T09:14:01Z INFO  oneauto] settings loaded in 1 ms",
    "[2026-11-28T09:14:01Z INFO  oneauto::display::kms] display HDMI-A-1 1920x1080@60 on CRTC 99 (/dev/dri/card1, plane layout A)",
    "[2026-11-28T09:14:02Z INFO  oneauto::display::run] first frame on screen 2.95s after boot",
    "[2026-11-28T09:14:02Z INFO  oneauto::audio::out] audio ducking: media at 30% while guidance or system audio plays",
    "[2026-11-28T09:14:02Z INFO  oneauto::audio::mic] mic clock: monotonic µs",
    "[2026-11-28T09:14:02Z INFO  oneauto::input::devices] input /dev/input/event0 (Logitech USB Receiver): Mouse",
    "[2026-11-28T09:14:02Z INFO  oneauto::input::devices] input /dev/input/event1 (Logitech USB Keyboard): Keyboard",
    "[2026-11-28T09:14:04Z INFO  aa_transport::usb] 1:4 (22d9:2765) speaks AOAP v2",
    "[2026-11-28T09:14:04Z INFO  aa_transport::usb] 1:4 (22d9:2765) asked to switch to accessory mode",
    "[2026-11-28T09:14:05Z INFO  oneauto::session] phone connected in accessory mode",
    "[2026-11-28T09:14:05Z INFO  oneauto::m1] phone speaks protocol 1.7",
    "[2026-11-28T09:14:06Z INFO  oneauto::m1] TLS handshake complete (TLSv1_2)",
    "[2026-11-28T09:14:06Z INFO  oneauto::m1] input: key binding request ([]) answered with status 0",
    "[2026-11-28T09:14:06Z INFO  oneauto::m1] phone accepted video config 0: H.264 1920x1080@60",
    "[2026-11-28T09:14:07Z INFO  oneauto::audio::out] audio hdmi:CARD=vc4hdmi0,DEV=0: opened, 48000 Hz, 2 channels, S16_LE, period 480 frames, buffer 1920 frames",
    "[2026-11-28T09:14:07Z INFO  oneauto::m1] audio focus request 1, answered 1",
    "[2026-11-28T09:14:07Z INFO  oneauto::m1] audio ch 4 start, session 4",
    "[2026-11-28T09:14:07Z INFO  oneauto::m1] audio ch 4 media 1: 3840 bytes of PCM, timestamp 1764321247000",
    "[2026-11-28T09:14:09Z INFO  oneauto::m1] media status: 0x8003 received (#1)",
    "[2026-11-28T09:14:09Z INFO  oneauto::m1] media status: 0x8001 received (#1)",
    "[2026-11-28T09:14:12Z INFO  oneauto::m1] nav: 0x8001 received (#1)",
    "[2026-11-28T09:14:12Z INFO  oneauto::m1] nav: 0x8004 received (#1)",
    "[2026-11-28T09:14:12Z INFO  oneauto::m1] nav: 0x8005 received (#1)",
    "[2026-11-28T09:14:12Z INFO  oneauto::m1] nav: turn image, 2210 bytes, starting [89, 50, 4e, 47, 0d, 0a, 1a, 0a] (#1)",
    "[2026-11-28T09:14:13Z INFO  oneauto::m1] nav: 0x8005 received (#2)",
    "[2026-11-28T09:14:15Z INFO  oneauto::m1] audio ch 5 start, session 5",
    "[2026-11-28T09:14:17Z INFO  oneauto::m1] audio ch 5 stop",
    "[2026-11-28T09:14:20Z INFO  oneauto::settings] settings: Night(true)",
    "[2026-11-28T09:14:31Z INFO  oneauto::m1] video focus request: mode Some(2), reason Some(1); answered native",
    "[2026-11-28T09:15:06Z INFO  oneauto::display::run] video: shown 3593 repeats 2 drops 8 idle 400 (0.28% bad)",
    "[2026-11-28T09:15:09Z WARN  oneauto::display::run] Android Auto button: no session took the projected focus",
    "[2026-11-28T09:15:10Z WARN  oneauto::display::run] decoder restart #3: GStreamer: Internal data stream error. (streaming stopped, reason not-negotiated (-4)) [src]",
];

/// The diagnostics page mid-route: built by the real `snapshot`, from a fake sysfs (the board kernel's `throttled`, S-M3)
/// and sample metadata.
/// N-2: the Software update page's states, as the update worker and the root helper make them.
fn sample_update() -> Vec<(&'static str, oneauto_update::ui::Model)> {
    use oneauto_update::download::Want;
    use oneauto_update::format::{Kind, Release, Version};
    use oneauto_update::helper::{Outcome, Phase, Record, State, Status};
    use oneauto_update::slots::Slot;
    use oneauto_update::ui::{Model, Offer, Source, Step};
    let v = |s: &str| Version::parse(s).unwrap();
    let rel = |s: &str| Release { version: v(s), build: "20261201.8c3eeb9abcde".into(), kind: Kind::Car, from: v("0.9.0") };
    let helper = |state, last| Some(Status { running: rel("0.9.0"), slot: Some(Slot::A), state, last, notice: true });
    let notes = vec![
        "Over-the-air updates: Settings › System › About › Check for update.".into(),
        "Wi-Fi: join a network from Settings › Network.".into(),
        "Fixes: the volume keys during Android Auto, the DAC after a re-plug, the Controls page's Reset all.".into(),
    ];
    let offer = Offer { release: rel("0.10.0"), source: Source::Online(Want { url: String::new(), size: 36_741_120, sha256: [0; 32] }), notes, size: 36_741_120 };
    let m = |step, state, last| Model { step, helper: helper(state, last), ..Model::default() };
    // 37% in, at 1.5 MB/s for the last 6 s: a sample each half second, as the worker takes them.
    let mut downloading = m(Step::Found(offer.clone()), State::Idle, None);
    let t0 = std::time::Instant::now();
    for i in 0..=12u64 {
        downloading.progress(t0 + std::time::Duration::from_millis(500 * i), &offer, 13_600_000 - 750_000 * (12 - i), 36_741_120);
    }
    let back = Record { phase: Phase::Done, slot: Slot::B, version: v("0.10.0"), previous: v("0.9.0"), outcome: Some(Outcome::RolledBack), reason: "no picture on the screen within 90 s".into(), shown: false };
    vec![
        ("idle", m(Step::Idle, State::Idle, None)),
        ("found", m(Step::Found(offer.clone()), State::Idle, None)),
        ("downloading", downloading),
        ("verifying", m(Step::Handed(offer.clone()), State::Installing { target: v("0.10.0"), done: 0, total: 36_741_120 }, None)),
        ("installing", m(Step::Handed(offer.clone()), State::Installing { target: v("0.10.0"), done: 20_000_000, total: 36_741_120 }, None)),
        ("ready", m(Step::Idle, State::Ready { target: v("0.10.0") }, None)),
        ("ready-moving", Model { moving: true, ..m(Step::Idle, State::Ready { target: v("0.10.0") }, None) }),
        ("trial", m(Step::Idle, State::Trial { target: v("0.10.0") }, None)),
        ("rolled-back", m(Step::Idle, State::Idle, Some(back))),
        ("failed", m(Step::Idle, State::Failed("the update file is cut short".into()), None)),
        ("stick-refused", m(Step::Nothing("no internet connection. Checked 1 drive (KINGSTON): oneauto-0.12.1-dev.oaupd is for the dev image, and this is the car image".into()), State::Idle, None)),
        ("no-room", m(Step::Failed(oneauto_update::download::DlError::NoRoom { need: 52 << 20, free: 21 << 20 }.to_string()), State::Idle, None)),
        ("not-published", Model { auto: true, ..m(Step::Nothing("Updates aren't published yet, or the update address is wrong (HTTP 404)".into()), State::Idle, None) }),
    ]
}

fn sample_diag() -> Diag {
    let root = std::env::temp_dir().join(format!("oneauto-render-{}", std::process::id()));
    for (dir, file, text) in [("sys/class/thermal/thermal_zone0", "temp", "52618\n"), ("sys/class/hwmon/hwmon0", "name", "rpi_volt\n"), ("sys/class/hwmon/hwmon0", "in0_lcrit_alarm", "1\n"), ("sys/class/hwmon/hwmon0", "throttled", "0x50005\n")] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
        std::fs::write(root.join(dir).join(file), text).unwrap();
    }
    let mut s = DiagSources::new(LogRing::default(), Metadata::new(), root);
    for (slot, ms) in [(&s.boot.started, 2310), (&s.boot.first_frame, 2950), (&s.boot.phone_connected, 5120)] {
        slot.store(ms + 1, Relaxed);
    }
    s.video = Arc::new(Mutex::new(VideoDiag { mode: "1920x1080@60".into(), last_minute: "shown 3593 repeats 2 drops 8 idle 400 (0.28% bad)".into() }));
    s.metadata.apply_nav(NavUpdate {
        guidance: Some(true),
        status: Some(1),
        next_turn: Some(NextTurn { road: "Elm Street".into(), side: Some(1), turn_type: Some(4), roundabout_exit: None, image_len: Some(2210) }),
        turn_distance: Some(TurnDistance { distance_m: 250, time_s: 18, display_e3: Some(250_000), unit: Some(1) }),
        state: Some(RouteState { maneuver: Some(7), roundabout_exit: None, road: Some("Elm Street".into()), destination: Some("1600 Amphitheatre Pkwy".into()), ..Default::default() }),
        position: Some(CurrentPosition { distance_m: Some(250), display_distance: Some("250 m".into()), unit: Some(1), time_s: Some(18), eta: Some("09:42".into()), ..Default::default() }),
    });
    s.metadata.apply_media(MediaUpdate {
        playback: Some(Playback { state: Some(2), source: Some("Spotify".into()), position_s: Some(83), ..Default::default() }),
        track: Some(Track { song: Some("Blue Monday".into()), artist: Some("New Order".into()), album: Some("Power, Corruption & Lies".into()), ..Default::default() }),
    });
    LOG.iter().for_each(|l| s.ring.push(l));
    *oneauto::audio::out::DIAG_LINE.lock().unwrap() = "audio: USB Audio DAC (usb) 48000 Hz S32_LE bit-perfect".into();
    snapshot(&s)
}

/// Premultiplied B, G, R, A over black is the colour seen: R, G, B as they are, opaque.
fn save(path: &Path, w: u32, h: u32, bgra: &[u8]) {
    let rgba: Vec<u8> = bgra.as_chunks::<4>().0.iter().flat_map(|p| [p[2], p[1], p[0], 255]).collect();
    let mut png = png::Encoder::new(std::io::BufWriter::new(std::fs::File::create(path).unwrap()), w, h);
    png.set_color(png::ColorType::Rgba);
    png.set_depth(png::BitDepth::Eight);
    png.write_header().unwrap().write_image_data(&rgba).unwrap();
}

#[test]
#[ignore = "writes PNGs to $ONEAUTO_RENDER_DIR, for a look by eye"]
fn render_screens_to_png() {
    let Some(dir) = std::env::var_os("ONEAUTO_RENDER_DIR").map(PathBuf::from) else {
        return eprintln!("ONEAUTO_RENDER_DIR is not set: nothing rendered");
    };
    std::fs::create_dir_all(&dir).unwrap();
    let diag = sample_diag();
    assert!(diag.temp.contains("52.6") && diag.throttled.contains("under-voltage now"), "{diag:?}");
    let sizes: Vec<(u32, u32)> = match std::env::var("ONEAUTO_RENDER_SIZES") {
        Ok(list) => list.split(',').filter_map(|s| s.split_once('x')).map(|(w, h)| (w.parse().unwrap(), h.parse().unwrap())).collect(),
        Err(_) => vec![(800, 480), (1920, 1080)],
    };
    let draw = |ui: &mut Ui, name: &str, w: u32, h: u32| {
        ui.redraw();
        let mut buf = vec![0u8; (w * h * 4) as usize];
        assert!(ui.render_into(&mut buf), "{name} drew nothing");
        let path = dir.join(format!("{name}-{w}x{h}.png"));
        save(&path, w, h, &buf);
        println!("{}", path.display());
    };
    // 2026-11-28 19:24 UTC: the clock shows it in the default zone (India, 00:54 the next day).
    const NOW: i64 = 1_795_893_840;
    let meta = sample_meta();
    for theme in ["oneauto", "race"] {
        let settings = Settings { core: if theme == "race" { "race" } else { "main" }.into(), scheme: if theme == "race" { "race" } else { "amber" }.into(), ..Default::default() };
        for &(w, h) in &sizes {
            // The boot animation over the splash: two frames into it.
            let mut ui = Ui::new(w, h);
            ui.set_settings(&settings, false);
            ui.tick(NOW);
            ui.set_screen(Screen::Home);
            draw(&mut ui, &format!("{theme}-splash"), w, h);
            ui.load_shell(true);
            for (ms, name) in [(560, "boot-a"), (1060, "boot-b")] {
                std::thread::sleep(std::time::Duration::from_millis(ms) - std::time::Duration::from_millis(if name == "boot-a" { 0 } else { 560 }));
                draw(&mut ui, &format!("{theme}-{name}"), w, h);
            }

            let mut ui = Ui::new(w, h);
            ui.load_shell(false);
            ui.set_modes(&[(1920, 1080), (1280, 720)]);
            ui.set_settings(&settings, false);
            ui.set_diag(&diag);
            ui.tick(NOW);
            ui.set_audio_line("audio: USB Audio DAC (usb) 48000 Hz S32_LE bit-perfect");
            let ready = WirelessState::Ready;
            let request = Some(Confirmation { device: "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF".into(), code: 4821 });
            let window = WirelessState::Pairing { secs_left: 97, request: None };
            let code = WirelessState::Pairing { secs_left: 63, request };
            let none = Metadata::new().snapshot();
            for (name, screen, phone, no_cert, wireless, nav) in [
                ("home", Screen::Home, false, false, &ready, &none),
                ("home-no-cert", Screen::Home, false, true, &WirelessState::NoAdapter, &none),
                ("home-phone", Screen::Home, true, false, &WirelessState::Projecting, &none),
                ("home-nav", Screen::Home, true, false, &ready, &meta),
                ("settings", Screen::Settings, false, false, &ready, &none),
                ("pair-waiting", Screen::Settings, false, false, &window, &none),
                ("pair-code", Screen::Settings, false, false, &code, &none),
                ("home-pairing", Screen::Home, false, false, &window, &none),
                ("diagnostics", Screen::Diagnostics, false, false, &ready, &none),
                ("phone", Screen::Phone, true, false, &ready, &none),
                ("connect", Screen::Connect, false, false, &ready, &none),
                ("connect-wired", Screen::ConnectWired, false, true, &ready, &none),
                ("connect-wireless", Screen::ConnectWireless, false, false, &WirelessState::Connecting("RFCOMM"), &none),
                ("apps", Screen::Apps, false, false, &ready, &none),
                ("apps-phone", Screen::Apps, true, false, &WirelessState::Projecting, &none),
            ] {
                ui.set_wireless(wireless, None);
                ui.set_screen(screen);
                ui.set_phone(phone);
                ui.set_cert_missing(no_cert);
                ui.set_metadata(&nav.nav, &nav.media);
                draw(&mut ui, &format!("{theme}-{name}"), w, h);
            }
            // Offline maps installed: Home's idle card offers Navigate, with a phone and without.
            ui.set_offline_maps(true);
            ui.set_metadata(&none.nav, &none.media);
            for (name, phone) in [("home-navigate", true), ("home-navigate-no-phone", false)] {
                ui.set_wireless(&ready, None);
                ui.set_screen(Screen::Home);
                ui.set_phone(phone);
                ui.set_cert_missing(false);
                draw(&mut ui, &format!("{theme}-{name}"), w, h);
            }
            ui.set_offline_maps(false);
            // f-mesh: the Messages page on the simulated mesh.
            ui.set_wireless(&ready, None);
            ui.set_messages_demo(10);
            ui.set_screen(Screen::Messages);
            draw(&mut ui, &format!("{theme}-messages"), w, h);
            // g-batch: the unread messages' card on Home.
            ui.set_screen(Screen::Home);
            draw(&mut ui, &format!("{theme}-home-messages"), w, h);
            ui.set_phone(false);
            ui.set_cert_missing(false);
            // w1-sys: Home with a clock no reliable source set (the card's saved time): the status bar's "?".
            ui.set_wireless(&ready, None);
            ui.set_metadata(&none.nav, &none.media);
            ui.set_screen(Screen::Home);
            ui.set_clock_verified(false);
            draw(&mut ui, &format!("{theme}-home-clock-unverified"), w, h);
            ui.set_clock_verified(true);
            // The maintainer's Pi: wireless AA (the session's own link), a route from 0x8006/0x8007 alone, the phone's music
            // with its controls; the paired phones on the Phone page, and Forget's question.
            let newer = NavUpdate { guidance: None, next_turn: None, turn_distance: None, ..meta.nav.clone() };
            ui.set_phone(true);
            ui.set_phone_link(true);
            ui.set_phone_name("realme RMX3851");
            ui.set_wireless(&WirelessState::Connecting("RFCOMM"), None);
            ui.set_screen(Screen::Home);
            ui.set_metadata(&newer, &meta.media);
            let cover = (0..200u32 * 200).flat_map(|i| [0x20, (i / 200 * 255 / 200) as u8, (i % 200 * 255 / 200) as u8, 255]).collect();
            ui.set_aa_art(Some(&std::sync::Arc::new(Art { width: 200, height: 200, rgba: cover })));
            draw(&mut ui, &format!("{theme}-home-wireless"), w, h);
            let phone = |name: &str, address: &str, connected| aa_wireless::Phone { name: name.into(), address: address.into(), connected, ..Default::default() };
            // O-19: the maintainer's Home: the wireless phone's hands-free signal and battery on its card (they overlapped
            // its caption and link before), a long phone name, and the simulated car's speed.
            ui.set_paired(&[aa_wireless::Phone { aa: true, signal: Some(3), battery: Some(4), ..phone("realme RMX3851", "AA:AA:AA:AA:AA:01", true) }]);
            draw(&mut ui, &format!("{theme}-home-signal"), w, h);
            ui.set_phone_name("Google Pixel 9 Pro XL");
            ui.set_paired(&[aa_wireless::Phone { aa: true, signal: Some(5), battery: Some(1), ..phone("Google Pixel 9 Pro XL", "AA:AA:AA:AA:AA:01", true) }]);
            draw(&mut ui, &format!("{theme}-home-long-name"), w, h);
            ui.set_phone_name("realme RMX3851");
            // O-21: the volume over the projection (Full; the phone's video stands in as slate) after a change; O-17:
            // the sound moved to the DAC, on Home.
            {
                let s = Settings { volume: settings.volume.saturating_sub(10), ..settings.clone() };
                ui.set_settings(&s, false);
                ui.set_layout(None);
                ui.set_screen(Screen::Projection);
                ui.redraw();
                let mut buf = vec![0u8; (w * h * 4) as usize];
                assert!(ui.render_into(&mut buf), "volume-aa drew nothing");
                for px in buf.as_chunks_mut::<4>().0 {
                    let a = 255 - u32::from(px[3]);
                    for (c, bg) in [(0, 0x4d), (1, 0x35), (2, 0x23)] {
                        px[c] = (u32::from(px[c]) + a * bg / 255) as u8;
                    }
                    px[3] = 255;
                }
                let path = dir.join(format!("{theme}-volume-aa-{w}x{h}.png"));
                save(&path, w, h, &buf);
                println!("{}", path.display());
                ui.set_muted(true);
                ui.set_screen(Screen::Settings);
                draw(&mut ui, &format!("{theme}-volume-muted-settings"), w, h);
                ui.set_muted(false);
                ui.set_settings(&settings, false);
                ui.controls_tick(std::time::Instant::now() + std::time::Duration::from_secs(2));
                ui.set_audio_line("audio: vc4-hdmi-0 (hdmi) 48000 Hz S32_LE via hdmi:CARD=vc4hdmi0,DEV=0");
                ui.set_audio_line("audio: Fosi Audio ZD3 (usb) 48000 Hz S32_LE bit-perfect");
                ui.set_screen(Screen::Home);
                draw(&mut ui, &format!("{theme}-notice-moved"), w, h);
                ui.controls_tick(std::time::Instant::now() + std::time::Duration::from_secs(5));
                ui.set_audio_line("audio: USB Audio DAC (usb) 48000 Hz S32_LE bit-perfect");
                ui.controls_tick(std::time::Instant::now() + std::time::Duration::from_secs(5));
            }
            ui.set_paired(&[phone("realme RMX3851", "AA:AA:AA:AA:AA:01", true), phone("Pixel 9", "BB:BB:BB:BB:BB:02", false), phone("Samsung Galaxy S24 Ultra of the family", "CC:CC:CC:CC:CC:03", false)]);
            ui.set_screen(Screen::Phone);
            draw(&mut ui, &format!("{theme}-phone-paired"), w, h);
            for k in [UiKey::Down, UiKey::Down, UiKey::Down, UiKey::Down, UiKey::Enter] {
                ui.input(UiInput::Key(k)); // Android Auto, Pair phone, Connect next, Forget: it asks
            }
            ui.take_actions();
            draw(&mut ui, &format!("{theme}-phone-forget"), w, h);
            ui.set_screen(Screen::Home);
            ui.input(UiInput::Pointer { x: 1, y: 1, down: true });
            ui.input(UiInput::Pointer { x: 1, y: 1, down: false });
            ui.set_phone(false);
            ui.set_phone_link(false);
            ui.set_aa_art(None);
            ui.set_metadata(&none.nav, &none.media);
            // Round 2: a paired phone on Bluetooth with nothing projecting: Home offers to connect it; then the reason a
            // Connect failed, on Home and on the Phone page.
            draw(&mut ui, &format!("{theme}-home-nearby"), w, h);
            let failed = "Couldn't connect: no Android Auto link came; is wireless Android Auto on in the phone's Android Auto settings?";
            ui.set_paired(&[aa_wireless::Phone { progress: failed.into(), ..phone("realme RMX3851", "AA:AA:AA:AA:AA:01", true) }, phone("Pixel 9", "BB:BB:BB:BB:BB:02", false)]);
            draw(&mut ui, &format!("{theme}-home-nearby-failed"), w, h);
            ui.set_screen(Screen::Phone);
            draw(&mut ui, &format!("{theme}-phone-failed"), w, h);
            // The maintainer's O-2: the tablet, on hands-free with no Android Auto, says so on its row.
            ui.set_paired(&[aa_wireless::Phone { no_aa: true, ..phone("VarTab", "DD:DD:DD:DD:DD:04", true) }, phone("realme RMX3851", "AA:AA:AA:AA:AA:01", false)]);
            draw(&mut ui, &format!("{theme}-phone-tablet"), w, h);
            ui.set_paired(&[]);
            // w1-calls: the call screens. A call ringing over Home and over the projection (Full; the phone's video stands
            // in as slate), then the Phone page: the keypad with a number typed, the recent calls, a call being dialled,
            // the call card, tones in a call; and Home's Phone card during it.
            {
                use aa_wireless::hfp::{Call, Recent, Setup};
                let u = h as f32 / 480.0;
                let (cx, cy, cw, ch) = page_rect(PageKind::Normal, w, h);
                let (cx, cy, cw, ch) = (cx as f32, cy as f32, cw as f32, ch as f32);
                let tap = |ui: &mut Ui, x: f32, y: f32| {
                    let (x, y) = (x as i32, y as i32);
                    ui.input(UiInput::Pointer { x, y, down: true });
                    ui.input(UiInput::Pointer { x, y, down: false });
                    ui.take_actions()
                };
                let lw = (cw - 8.0 * u) * 0.5;
                let tab_w = (lw - 40.0 * u) / 3.0;
                let tab = |ui: &mut Ui, i: f32| tap(ui, cx + 12.0 * u + i * (tab_w + 8.0 * u) + tab_w / 2.0, cy + 144.0 * u);
                let (rx, rw) = (cx + lw + 8.0 * u, cw - lw - 8.0 * u);
                let (kw, kh) = ((rw - 42.0 * u) / 4.0, ((ch - 78.0 * u) / 4.0).max(64f32.max(64.0 * u)));
                let key = |ui: &mut Ui, col: f32, row: f32| tap(ui, rx + 12.0 * u + col * (kw + 6.0 * u) + kw / 2.0, cy + 48.0 * u + row * (kh + 6.0 * u) + kh / 2.0);
                let state = |active, setup, number: &str, name: Option<&str>, audio| aa_wireless::PhoneState {
                    connected: true,
                    call: Call { active, setup, number: Some(number.into()), name: name.map(str::to_string), ..Default::default() },
                    audio,
                    ..Default::default()
                };
                let mut idle = aa_wireless::PhoneState { connected: true, ..Default::default() };
                let recents = [("Alice Fernandes", "+919845012345"), ("", "08041234567"), ("Office reception, Whitefield campus", "+918022223333")];
                idle.recents[aa_wireless::hfp::MISSED] = recents.iter().map(|&(n, x)| Recent { number: x.into(), name: (!n.is_empty()).then(|| n.to_string()) }).collect();
                ui.set_phone(true);
                ui.set_phone_name("realme RMX3851");
                ui.set_screen(Screen::Home);
                ui.set_call(&idle);
                let ringing = state(false, Setup::Incoming, "+919845012345", Some("Alice Fernandes"), false);
                ui.set_call(&ringing);
                draw(&mut ui, &format!("{theme}-call-incoming"), w, h);
                ui.set_layout(None);
                ui.set_screen(Screen::Projection);
                ui.redraw();
                let mut buf = vec![0u8; (w * h * 4) as usize];
                assert!(ui.render_into(&mut buf), "call-incoming-aa drew nothing");
                for px in buf.as_chunks_mut::<4>().0 {
                    let a = 255 - u32::from(px[3]);
                    for (c, bg) in [(0, 0x4d), (1, 0x35), (2, 0x23)] {
                        px[c] = (u32::from(px[c]) + a * bg / 255) as u8;
                    }
                    px[3] = 255;
                }
                let path = dir.join(format!("{theme}-call-incoming-aa-{w}x{h}.png"));
                save(&path, w, h, &buf);
                println!("{}", path.display());
                ui.set_call(&idle);
                ui.set_screen(Screen::Phone);
                tab(&mut ui, 1.0);
                for (col, row) in [(1.0, 1.0), (1.0, 1.0), (1.0, 1.0), (0.0, 0.0), (1.0, 0.0), (2.0, 0.0), (0.0, 1.0)] {
                    key(&mut ui, col, row); // 5 5 5 1 2 3 4
                }
                draw(&mut ui, &format!("{theme}-call-keypad"), w, h);
                tab(&mut ui, 2.0);
                draw(&mut ui, &format!("{theme}-call-recents"), w, h);
                // The maintainer's O-6: an empty list says why, when the phone keeps its call history to itself.
                ui.set_call(&aa_wireless::PhoneState { connected: true, history: aa_wireless::History::NotShared, ..Default::default() });
                draw(&mut ui, &format!("{theme}-call-recents-not-shared"), w, h);
                ui.set_call(&state(false, Setup::Alerting, "+919845012345", Some("Alice Fernandes"), false));
                draw(&mut ui, &format!("{theme}-call-dialling"), w, h);
                let talking = state(true, Setup::None, "+919845012345", Some("Alice Fernandes"), true);
                ui.set_call(&talking);
                draw(&mut ui, &format!("{theme}-call-card"), w, h);
                ui.set_call(&aa_wireless::PhoneState { muted: true, audio: false, ..talking.clone() });
                draw(&mut ui, &format!("{theme}-call-muted-on-phone"), w, h);
                ui.set_call(&talking);
                let (bw, row1) = ((rw - 24.0 * u - 8.0 * u) / 2.0, ch - 12.0 * u - 64f32.max(64.0 * u) * 2.0 - 8.0 * u);
                tap(&mut ui, rx + 12.0 * u + bw * 1.5 + 8.0 * u, cy + row1 + 32.0 * u); // Keypad
                key(&mut ui, 0.0, 0.0);
                draw(&mut ui, &format!("{theme}-call-tones"), w, h);
                ui.set_screen(Screen::Home);
                draw(&mut ui, &format!("{theme}-home-call"), w, h);
                ui.set_call(&aa_wireless::PhoneState::default());
                ui.set_phone(false);
                ui.take_actions();
            }
            // R114: Settings, category by category (tapped on the left), and the knob's focus on a row.
            ui.set_wireless(&ready, None);
            ui.set_screen(Screen::Settings);
            let (tx, ty, tw, th) = page_rect(PageKind::Tall, w, h);
            let s = h as i32 * 4 / 480;
            let cat_h = (th - 2 * s - 5 * s) / 6;
            for (i, name) in ["display", "sound", "phone", "media", "vehicle", "system"].into_iter().enumerate() {
                let (x, y) = (tx + tw * 15 / 100, ty + s + i as i32 * (cat_h + s) + cat_h / 2);
                ui.input(UiInput::Pointer { x, y, down: true });
                ui.input(UiInput::Pointer { x, y, down: false });
                draw(&mut ui, &format!("{theme}-settings-{name}"), w, h);
            }
            for k in [UiKey::Down, UiKey::Enter, UiKey::Down] {
                ui.input(UiInput::Key(k));
            }
            ui.take_actions();
            draw(&mut ui, &format!("{theme}-settings-focus"), w, h);
            // O-18: Settings › System › About, with a Pi's details; its Check for update panel.
            {
                let storage = vec![("System", "2.1 GB, 0.4 GB free".to_string()), ("Data", "4.3 GB, 3.9 GB free".into()), ("Media", "10.6 GB, 7.2 GB free".into())];
                let about = oneauto::about::About {
                    version: "0.9.0-rc1".into(),
                    commit: "v0.9.0-rc1-14-g9f00b71".into(),
                    built: "2026-11-30".into(),
                    image: "Car".into(),
                    kernel: "6.12.25-v8".into(),
                    board: "Raspberry Pi 4 Model B Rev 1.4".into(),
                    revision: "c03114".into(),
                    memory: "4.0 GB".into(),
                    storage,
                    uptime: "1 h 12 min".into(),
                    slot: Some('A'),
                };
                ui.set_screen(Screen::About);
                ui.set_about(&about);
                draw(&mut ui, &format!("{theme}-about"), w, h);
                ui.set_screen(Screen::Settings);
            }
            // w1-dsp: Sound with the DSP on; the Equaliser (a user preset shown; the same off, dimmed; a band the knob
            // holds) and Speakers (aligned for the driver's seat; the knob's focus on a slider); the status bar's "DSP".
            // fx-dsp: Sound with the DSP off (Loudness dimmed); the Equaliser's curve, a band dragged (its callout), the
            // Presets and Reset panels, the keyboard naming a preset, the advanced view on a middle band and on the top
            // band (its type); Speakers' Reset panel.
            let mut tuned = settings.clone();
            for c in [
                Dsp::On(true),
                Dsp::Loudness(true),
                Dsp::Set(Field::LoudnessRef, 40.0 * 0.7f64.log10()),
                Dsp::Preset("Bass".into()),
                Dsp::Set(Field::Gain(6), 2.5),
                Dsp::Set(Field::Gain(9), -3.0),
                Dsp::SavePreset("Road trip".into()),
                Dsp::Set(Field::ChannelGain(0), -1.5),
                Dsp::Set(Field::Delay(0), 1.75),
                Dsp::Set(Field::Highpass(0), 80.0),
                Dsp::Set(Field::Highpass(1), 80.0),
                Dsp::Set(Field::Lowpass(1), 12_000.0),
            ] {
                tuned.dsp.apply(c);
            }
            tuned.volume = 50;
            let tap = |ui: &mut Ui, x: i32, y: i32| {
                ui.input(UiInput::Pointer { x, y, down: true });
                ui.input(UiInput::Pointer { x, y, down: false });
                ui.take_actions();
            };
            let keys = |ui: &mut Ui, keys: &[UiKey]| {
                keys.iter().for_each(|&k| ui.input(UiInput::Key(k)));
                ui.take_actions();
            };
            use UiKey as K;
            tap(&mut ui, 1, 1); // the focus off
            let mut plain = settings.clone();
            plain.dsp.loudness = true;
            ui.set_settings(&plain, false);
            tap(&mut ui, tx + tw * 15 / 100, ty + s + (cat_h + s) + cat_h / 2); // Sound
            draw(&mut ui, &format!("{theme}-settings-sound-off"), w, h);
            ui.set_settings(&tuned, false);
            ui.set_audio_line("audio: USB Audio DAC (usb) 96000 Hz S32_LE DSP");
            draw(&mut ui, &format!("{theme}-settings-sound-dsp"), w, h);
            ui.set_screen(Screen::Equaliser);
            draw(&mut ui, &format!("{theme}-equaliser"), w, h);
            let mut off = tuned.clone();
            off.dsp.on = false;
            ui.set_settings(&off, false);
            ui.set_audio_line("audio: USB Audio DAC (usb) 96000 Hz S32_LE bit-perfect");
            draw(&mut ui, &format!("{theme}-equaliser-off"), w, h);
            ui.set_settings(&tuned, false);
            ui.set_audio_line("audio: USB Audio DAC (usb) 96000 Hz S32_LE DSP");
            // Back, the preset row, Presets, Reset, Advanced, then the bands, turned through (O-14): the seventh (2 kHz)
            // pushed. After a touch, `start` shows the focus and turns it back to Back.
            let start = [K::Prev; 16];
            keys(&mut ui, &[K::Next; 12]);
            keys(&mut ui, &[K::Enter]);
            draw(&mut ui, &format!("{theme}-equaliser-held"), w, h);
            tap(&mut ui, 1, 1);
            // A finger on the 1 kHz band, held: its value over the curve.
            let (cx, cy, cw, ch) = page_rect(PageKind::Tall, w, h);
            ui.input(UiInput::Pointer { x: cx + cw * 55 / 100, y: cy + ch * 60 / 100, down: true });
            draw(&mut ui, &format!("{theme}-equaliser-drag"), w, h);
            ui.input(UiInput::Pointer { x: cx + cw * 55 / 100, y: cy + ch * 60 / 100, down: false });
            ui.take_actions();
            tap(&mut ui, 1, 1);
            keys(&mut ui, &start);
            keys(&mut ui, &[K::Next, K::Next, K::Enter]);
            draw(&mut ui, &format!("{theme}-equaliser-presets"), w, h);
            keys(&mut ui, &[K::Next, K::Enter]); // Save as new…: the keyboard
            draw(&mut ui, &format!("{theme}-equaliser-name"), w, h);
            keys(&mut ui, &[K::Back]);
            tap(&mut ui, 1, 1);
            keys(&mut ui, &start);
            keys(&mut ui, &[K::Next, K::Next, K::Next, K::Enter]);
            draw(&mut ui, &format!("{theme}-equaliser-reset"), w, h);
            keys(&mut ui, &[K::Back]);
            tap(&mut ui, 1, 1);
            keys(&mut ui, &start);
            keys(&mut ui, &[K::Next; 4]);
            keys(&mut ui, &[K::Enter]); // Advanced, on the band last touched: 1 kHz
            draw(&mut ui, &format!("{theme}-equaliser-advanced"), w, h);
            keys(&mut ui, &start);
            keys(&mut ui, &[K::Next, K::Enter, K::Right, K::Right, K::Right, K::Right, K::Enter]); // the band row held: on to 16 kHz, a high shelf or a peak
            draw(&mut ui, &format!("{theme}-equaliser-advanced-top"), w, h);
            keys(&mut ui, &[K::Back]);
            tap(&mut ui, 1, 1);
            ui.set_screen(Screen::Speakers);
            draw(&mut ui, &format!("{theme}-speakers"), w, h);
            keys(&mut ui, &[K::Next; 4]); // Back, Reset, Left's level, its distance
            draw(&mut ui, &format!("{theme}-speakers-focus"), w, h);
            tap(&mut ui, 1, 1);
            keys(&mut ui, &start);
            keys(&mut ui, &[K::Next, K::Enter]);
            draw(&mut ui, &format!("{theme}-speakers-reset"), w, h);
            keys(&mut ui, &[K::Back]);
            tap(&mut ui, 1, 1);
            ui.set_screen(Screen::Home);
            draw(&mut ui, &format!("{theme}-home-dsp"), w, h);
            ui.set_audio_line("audio: USB Audio DAC (usb) 48000 Hz S32_LE bit-perfect");
            ui.set_settings(&settings, false);
            ui.set_screen(Screen::Home);
            ui.input(UiInput::Key(UiKey::Down));
            draw(&mut ui, &format!("{theme}-home-focus"), w, h);
            ui.input(UiInput::Pointer { x: 1, y: 1, down: true });
            ui.input(UiInput::Pointer { x: 1, y: 1, down: false });
            // T7 M6: Pair phone tapped while Bluetooth isn't up, and Home's line with the launcher's reason.
            let why = Some("the Bluetooth service stopped");
            ui.set_screen(Screen::Settings);
            ui.set_wireless(&ready, None);
            // Settings' home, Phone & Android Auto (the third tile, after six stops), its Phones section: Pair phone is there.
            let mut keyed = Ui::new(w, h);
            keyed.load_shell(false);
            keyed.set_settings(&settings, false);
            keyed.set_wireless(&ready, None);
            keyed.set_screen(Screen::Settings);
            let keys = [UiKey::Next; 8].into_iter().chain([UiKey::Enter, UiKey::Enter, UiKey::Enter]);
            keys.for_each(|k| keyed.input(UiInput::Key(k)));
            let tapped = keyed.take_actions().contains(&oneauto::ui::UiAction::PairPhone);
            assert!(tapped, "no Pair phone button");
            for (name, screen, wireless, off) in [
                ("pair-starting", Screen::Settings, WirelessState::Unavailable, None),
                ("pair-unavailable", Screen::Settings, WirelessState::Unavailable, why),
                ("home-wireless-off", Screen::Home, WirelessState::Unavailable, why),
            ] {
                if screen == Screen::Home {
                    ui.set_screen(screen);
                }
                ui.set_wireless(&wireless, off);
                draw(&mut ui, &format!("{theme}-{name}"), w, h);
            }
            ui.set_wireless(&ready, None);
            // The Vehicle page: simulated mid-drive, a USB adapter on a parked car, and the codes panel.
            let now = std::time::Instant::now();
            let (sim, parked) = (sample_vehicle(ObdSource::Simulated, now), sample_vehicle(ObdSource::Usb("ttyUSB0".into()), now));
            ui.set_screen(Screen::Vehicle);
            for (name, t, codes) in [("vehicle-simulated", &sim, false), ("vehicle-usb", &parked, false), ("vehicle-codes", &sim, true)] {
                ui.set_vehicle(t, now);
                if codes {
                    for k in [UiKey::Down, UiKey::Down, UiKey::Enter] { // Drive, Codes
                        ui.input(UiInput::Key(k));
                    }
                }
                draw(&mut ui, &format!("{theme}-{name}"), w, h);
            }
            ui.input(UiInput::Key(UiKey::Back));
            ui.take_actions();
            // R114: Drive (from Vehicle), and Home's Vehicle card and status slot from the same telemetry, with the
            // phone's own name (seam(session)) and Race's shift lights.
            ui.set_screen(Screen::Drive);
            draw(&mut ui, &format!("{theme}-drive"), w, h);
            render_drive(&mut ui, &settings, &mut |ui: &mut Ui, name: &str| draw(ui, &format!("{theme}-{name}"), w, h));
            ui.set_phone(true);
            ui.set_phone_name("Google Pixel 9 Pro XL");
            ui.set_screen(Screen::Home);
            draw(&mut ui, &format!("{theme}-home-vehicle"), w, h);
            ui.set_phone(false);
            ui.set_muted(true);
            draw(&mut ui, &format!("{theme}-muted"), w, h);
            ui.set_muted(false);
            ui.set_metadata(&none.nav, &none.media);
            // R163: the media screens, with long names, an empty folder, a bad file, and Now Playing with and without art.
            let (media, folder) = sample_media();
            let empty = Folder { rel: "Music/Empty".into(), items: Vec::new(), ..folder.clone() };
            let no_art = MediaView { now: media.now.clone().map(|n| NowPlaying { art: None, ..n }), ..media.clone() };
            let paused = MediaView { now: media.now.clone().map(|n| NowPlaying { paused: true, shuffle: true, repeat: Repeat::One, ..n }), ..no_art.clone() };
            let nothing = MediaView { now: None, queue: Vec::new(), ..media.clone() };
            let last = MediaView { current: 11, ..no_art.clone() };
            // Task 20: a film with two audio tracks and subtitles, resumed (Start over), with a phone connected.
            let video = VideoView { tracks: vec!["ENG · AC-3 5.1".into(), "FRA · AAC stereo".into()], track: 0, subs: vec!["ENG · SRT".into()], sub: Some(0), start_over: true };
            let film = MediaView { video: Some(video), now: no_art.now.clone().map(|n| NowPlaying { title: "Sintel".into(), ..n }), ..no_art.clone() };
            // B-H5: the card's p4 kept (an exFAT it can't adopt): no internal storage, the helper's note beside a USB drive
            // and the phone's tile, all of it on the tile.
            let usb = no_art.sources.iter().filter(|s| s.removable).cloned().collect();
            let kept = MediaView { sources: usb, notes: vec![format!("mmcblk0p4: {}", oneauto_storage::KEPT_EXFAT)], ..no_art.clone() };
            for (name, screen, view, open) in [
                ("home-media", Screen::Home, &media, None),
                ("media", Screen::Media, &no_art, None),
                ("media-phone", Screen::Media, &no_art, None),
                ("media-kept", Screen::Media, &kept, None),
                ("media-none", Screen::Media, &MediaView::default(), None),
                ("browse", Screen::Browse, &no_art, Some(&folder)),
                ("browse-empty", Screen::Browse, &nothing, Some(&empty)),
                ("now-playing", Screen::NowPlaying, &no_art, None),
                ("now-playing-art", Screen::NowPlaying, &media, None),
                ("now-playing-paused", Screen::NowPlaying, &paused, None),
                ("now-playing-nothing", Screen::NowPlaying, &nothing, None),
                ("now-playing-drag", Screen::NowPlaying, &media, None),
                ("queue", Screen::Queue, &no_art, None),
                ("queue-end", Screen::Queue, &last, None),
                ("browse-keys", Screen::Browse, &no_art, Some(&folder)),
                ("video-subtitle", Screen::Video, &film, None),
                ("video-subtitle-ass-top", Screen::Video, &film, None),
                ("video-subtitle-ass-pos", Screen::Video, &film, None),
                ("video-subtitle-ass-right", Screen::Video, &film, None),
                ("video-controls", Screen::Video, &film, None),
                ("video-drag", Screen::Video, &film, None),
            ] {
                ui.set_screen(screen);
                ui.set_media(view);
                if let Some(f) = open {
                    ui.browse(&f.source, &f.rel);
                    ui.set_folder(f.clone());
                }
                ui.set_phone(name.starts_with("video") || name == "media-phone" || name == "media-kept");
                if name == "media-phone" {
                    ui.set_metadata(&meta.nav, &meta.media); // Android Auto's media is a source, playing
                }
                if name == "video-controls" {
                    ui.input(UiInput::Pointer { x: w as i32 / 2, y: h as i32 / 3, down: true }); // a tap on the picture
                    ui.input(UiInput::Pointer { x: w as i32 / 2, y: h as i32 / 3, down: false });
                }
                // O-13: a finger held on the seek bar, moved: the time under it shows over the knob.
                let u = h as f32 / 480.0;
                let bar = match name {
                    "video-drag" => Some(((16.0 * u) as i32, w as i32 - (16.0 * u) as i32, h as i32 - (16.0 * u + 64.0 * u * 1.5 + 8.0 * u) as i32)),
                    "now-playing-drag" => {
                        let (x, y, pw, ph) = oneauto::ui::page_rect(oneauto::ui::PageKind::Normal, w, h);
                        let art = (ph as f32 - 72.0 * u).min(pw as f32 * 0.4);
                        Some((x + (art + 16.0 * u) as i32, x + pw, y + ph - (64.0 * u * 1.5 + 8.0 * u) as i32))
                    }
                    _ => None,
                };
                if let Some((x0, x1, y)) = bar {
                    let at = |f: f32| x0 + ((x1 - x0) as f32 * f) as i32;
                    ui.input(UiInput::Pointer { x: at(0.5), y, down: true });
                    ui.input(UiInput::Move { x: at(0.62), y });
                }
                ui.set_subtitle((name == "video-subtitle").then_some("I've come to take my dragon back.\nThey call me… Sintel."));
                {
                    // Styled cues (media/ass.rs): top centre in yellow bold italic; a red cue at a \pos; right-aligned, large, faded half way.
                    use oneauto::media::ass::CueStyle;
                    let st = |f: &dyn Fn(&mut CueStyle)| {
                        let mut s = CueStyle::default();
                        f(&mut s);
                        s
                    };
                    match name {
                        "video-subtitle-ass-top" => ui.set_subtitle_styled("Top centre, yellow, bold and italic", &st(&|s| (s.color, s.bold, s.italic, s.align) = (0xFFFF00, true, true, 8)), 1.0),
                        "video-subtitle-ass-pos" => ui.set_subtitle_styled("At a position:\nthirty and sixty per cent", &st(&|s| (s.color, s.pos, s.align, s.font) = (0xFF4040, Some((0.3, 0.6)), 5, "DejaVu Serif".into())), 1.0),
                        "video-subtitle-ass-right" => ui.set_subtitle_styled("Right aligned and large, half faded", &st(&|s| (s.align, s.size) = (9, 1.6)), 0.5),
                        _ => {}
                    }
                }
                if name == "browse-keys" {
                    // Back, Play all, Now Playing, then the rows (turned through in reading order): the keyboard focus on
                    // the eighth row, scrolled into view.
                    (0..11).for_each(|_| ui.input(UiInput::Key(UiKey::Next)));
                }
                draw(&mut ui, &format!("{theme}-{name}"), w, h);
                if let Some((x0, x1, y)) = bar {
                    ui.input(UiInput::Pointer { x: x0 + (x1 - x0) * 62 / 100, y, down: false });
                    ui.take_actions();
                }
                if name == "media-phone" {
                    ui.set_metadata(&none.nav, &none.media);
                }
            }
            ui.set_phone(false);
            ui.set_subtitle(None);
            // w1-dsp: Now Playing while the DSP runs: "DSP" where its line said "bit-perfect", and in the status bar.
            ui.set_audio_line("audio: USB Audio DAC (usb) 48000 Hz S32_LE DSP");
            ui.set_screen(Screen::NowPlaying);
            ui.set_media(&no_art);
            draw(&mut ui, &format!("{theme}-now-playing-dsp"), w, h);
            ui.set_audio_line("audio: USB Audio DAC (usb) 48000 Hz S32_LE bit-perfect");
            // docs/design/power-clock.md: Home in the grace period, dimmed by the software dim, with the power banner.
            ui.set_screen(Screen::Home);
            ui.set_power(75, "Ignition off: power off in 4:59");
            draw(&mut ui, &format!("{theme}-home-grace"), w, h);
            ui.set_power(0, "");
            // b2-split: Android Auto inside the shell (the default), split and strip, mid-route and playing, and the
            // knob in the shell (Menu, then Down). The phone's video stands in as flat slate where it would be.
            ui.set_media(&MediaView::default());
            ui.set_metadata(&meta.nav, &meta.media);
            ui.set_phone(true);
            ui.set_screen(Screen::Projection);
            for (name, mode, knob) in [("aa-shell", LayoutMode::Shell, false), ("aa-split", LayoutMode::Split, false), ("aa-strip", LayoutMode::Strip, false), ("aa-shell-knob", LayoutMode::Shell, true), ("aa-split-knob", LayoutMode::Split, true), ("aa-strip-knob", LayoutMode::Strip, true)] {
                let layout = ProjectionLayout::new(mode, (w, h));
                ui.set_layout(Some(layout));
                if knob {
                    ui.input(UiInput::Key(UiKey::Menu));
                    ui.input(UiInput::Key(UiKey::Next));
                }
                ui.redraw();
                let mut buf = vec![0u8; (w * h * 4) as usize];
                assert!(ui.render_into(&mut buf), "{name} drew nothing");
                let r = layout.region;
                for i in (r.y as u32..r.y as u32 + r.h).flat_map(|y| (r.x as u32..r.x as u32 + r.w).map(move |x| ((y * w + x) * 4) as usize)) {
                    let a = 255 - u32::from(buf[i + 3]);
                    for (c, bg) in [(0, 0x4d), (1, 0x35), (2, 0x23)] {
                        buf[i + c] = (u32::from(buf[i + c]) + a * bg / 255) as u8;
                    }
                }
                let path = dir.join(format!("{theme}-{name}-{w}x{h}.png"));
                save(&path, w, h, &buf);
                println!("{}", path.display());
            }
            ui.set_layout(None);
            // O-14: the focus outline, reached with the arrows: Home's Now Playing card (Down shows the focus on the first
            // card, Right goes to Now Playing, Down onto its play key); Settings › System's Restart row (the categories
            // down to System, pushed, then down its rows); Settings › Vehicle › Controls waiting for the key for Up.
            ui.set_metadata(&none.nav, &none.media);
            ui.set_phone(false);
            ui.set_media(&media);
            ui.set_screen(Screen::Home);
            ui.input(UiInput::Pointer { x: 1, y: 1, down: true });
            ui.input(UiInput::Pointer { x: 1, y: 1, down: false });
            for k in [UiKey::Down, UiKey::Right, UiKey::Down] {
                ui.input(UiInput::Key(k));
            }
            ui.take_actions();
            draw(&mut ui, &format!("{theme}-focus-home"), w, h);
            ui.set_screen(Screen::Settings);
            ui.input(UiInput::Pointer { x: 1, y: 1, down: true });
            ui.input(UiInput::Pointer { x: 1, y: 1, down: false });
            ui.input(UiInput::Key(UiKey::Next));
            (0..5).for_each(|_| ui.input(UiInput::Key(UiKey::Down)));
            ui.input(UiInput::Key(UiKey::Enter));
            (0..4).for_each(|_| ui.input(UiInput::Key(UiKey::Down)));
            ui.take_actions();
            draw(&mut ui, &format!("{theme}-focus-settings"), w, h);
            let controls = oneauto::input::controls::Controls::new(dir.join(format!("controls-{theme}-{w}x{h}.toml")));
            controls.seen("Logitech USB Receiver");
            controls.action("Logitech USB Receiver", oneauto::input::controls::Input::Key(evdev::KeyCode::KEY_UP), std::time::Instant::now());
            ui.set_controls(controls.clone());
            ui.set_screen(Screen::Controls);
            ui.controls_tick(std::time::Instant::now());
            (0..3).for_each(|_| ui.input(UiInput::Key(UiKey::Down))); // a key opened it: the focus is on Back; down the rows
            ui.input(UiInput::Key(UiKey::Enter)); // the row for Up: waits for its key
            ui.controls_tick(std::time::Instant::now());
            draw(&mut ui, &format!("{theme}-focus-controls"), w, h);
            controls.cancel_learning();
            // O-20: Reset all, the last row, asking first.
            (0..40).for_each(|_| ui.input(UiInput::Key(UiKey::Down)));
            ui.input(UiInput::Key(UiKey::Enter));
            ui.controls_tick(std::time::Instant::now());
            draw(&mut ui, &format!("{theme}-controls-reset-all"), w, h);
            // devices: Settings › Vehicle › Devices at 800×480: the list, Detect hardware done, and the ignition's panel.
            {
                use oneauto::ui::devices::Info;
                use oneauto_sensors::chan::Chan;
                let mut sd = settings.clone();
                (sd.drive.added, sd.vehicle_connect_at_start) = (vec!["imu".into(), "power".into()], true);
                ui.set_settings(&sd, false);
                let st = |a: &str, b: &str, c: &str| (a.to_string(), b.to_string(), c.to_string());
                let f = |a: &str, b: bool, c: &str| (a.to_string(), b, c.to_string());
                let info = Info {
                    sensors: vec![st("imu", "data", "MPU-6050 at 0x69 on I2C bus 1, 100 Hz"), st("gpio", "data", "ignition GPIO 17 high, reverse GPIO 16 low, lights GPIO 20 low")],
                    found: vec![
                        f("imu", true, "MPU-6050 at 0x69 on I2C bus 1"),
                        f("gnss", true, "NMEA on /dev/ttyACM0 at 9600 baud"),
                        f("temp", true, "DS18B20 28-0316a2794bff"),
                        f("tpms", false, "no RTL-SDR (0bda:2838) on USB"),
                        f("rtc", false, "nothing answers at 0x68 on I2C bus 1"),
                        f("adc", false, "nothing answers at 0x48 on I2C bus 1 (ADDR to GND)"),
                        f("gpio", true, "ignition GPIO 17 high, reverse GPIO 16 low, lights GPIO 20 low"),
                    ],
                    detect_done: Some(std::time::Instant::now()),
                    values: vec![(Chan::Ignition, 1.0), (Chan::Reverse, 0.0), (Chan::Lights, 0.0), (Chan::GLon, 0.02), (Chan::GLat, -0.01), (Chan::Rpm, 812.0)],
                    obd: "USB adapter /dev/ttyUSB0 · ELM327 v1.5 · ISO 15765-4 (CAN 11/500)".into(),
                    obd_live: true,
                    obd_supported: (11, 15),
                    outputs: vec!["S.M.S.L PO100".into()],
                    knobs: vec!["Logitech USB Receiver".into()],
                    clock: "saved".into(),
                    ..Default::default()
                };
                ui.set_screen(Screen::Devices);
                ui.set_devices(info.clone());
                draw(&mut ui, &format!("{theme}-devices"), w, h);
                ui.set_screen(Screen::Home);
                ui.input(UiInput::Pointer { x: 1, y: 1, down: true });
                ui.input(UiInput::Pointer { x: 1, y: 1, down: false });
                ui.set_screen(Screen::Devices);
                (0..2).for_each(|_| ui.input(UiInput::Key(UiKey::Next))); // Back, then Detect hardware
                ui.input(UiInput::Key(UiKey::Enter));
                assert!(ui.take_actions().contains(&oneauto::ui::UiAction::Detect));
                ui.set_devices(Info { detect_done: Some(std::time::Instant::now()), ..info.clone() });
                draw(&mut ui, &format!("{theme}-devices-wizard"), w, h);
                ui.input(UiInput::Key(UiKey::Back));
                ui.take_actions();
                ui.set_screen(Screen::Home);
                ui.input(UiInput::Pointer { x: 1, y: 1, down: true });
                ui.input(UiInput::Pointer { x: 1, y: 1, down: false });
                ui.set_screen(Screen::Devices);
                (0..9).for_each(|_| ui.input(UiInput::Key(UiKey::Next))); // Back, Detect hardware, rows 0 to 6
                ui.input(UiInput::Key(UiKey::Enter));
                draw(&mut ui, &format!("{theme}-devices-power"), w, h);
                ui.set_settings(&settings, false);
            }
            // pre2: Settings › Sound with an External DSP output (the DSP rows dimmed, the volume's limits), its Output
            // and microphone page with the car's two cards, and the Network page waiting on a saved 2.4 GHz network.
            // One theme, 800×480.
            if theme == "oneauto" && (w, h) == (800, 480) {
                use oneauto::audio::out::Card;
                use oneauto_net::proto::Phase;
                let ext = Settings { audio_out: "card:PO100".into(), external_dsp: vec!["PO100".into()], volume: 30, wifi_internet: true, ..settings.clone() };
                let mut ui = Ui::new(w, h);
                ui.load_shell(false);
                ui.set_settings(&ext, false);
                ui.tick(NOW);
                ui.set_audio_line("audio: S.M.S.L PO100 (usb) 48000 Hz S32_LE to external DSP");
                ui.set_screen(Screen::Settings);
                let (tx, ty, tw, th) = page_rect(PageKind::Tall, w, h);
                let s = h as i32 * 4 / 480;
                let cat_h = (th - 2 * s - 5 * s) / 6;
                let (x, y) = (tx + tw * 15 / 100, ty + s + (cat_h + s) + cat_h / 2);
                ui.input(UiInput::Pointer { x, y, down: true });
                ui.input(UiInput::Pointer { x, y, down: false });
                draw(&mut ui, "pre2-settings-sound-external", w, h);
                ui.open_audio_page();
                let card = |id: &str, name: &str, play, capture| Card { id: id.into(), driver: "USB-Audio".into(), name: name.into(), play, capture };
                ui.set_cards(vec![card("PO100", "S.M.S.L PO100", true, false), card("Device", "USB Audio Device", false, true)]);
                draw(&mut ui, "pre2-settings-output-and-microphone", w, h);
                ui.set_settings(&Settings { audio_out: "card:PO100".into(), ..settings.clone() }, false);
                ui.set_audio_line("audio: bcm2835 Headphones (jack) 48000 Hz S16_LE bit-perfect");
                ui.set_cards(vec![card("Headphones", "bcm2835 Headphones", true, false)]);
                draw(&mut ui, "pre2-settings-output-away", w, h);
                let mut band24 = sample_net(Phase::Waiting, Some(oneauto_net::policy::Why::Band24));
                if let Some(st) = band24.status.as_mut() {
                    st.ssid = Some(b"Corner Caf\xc3\xa9".to_vec());
                    st.nets[2].saved = true;
                }
                ui.set_screen(Screen::Network);
                ui.set_settings(&ext, false);
                ui.set_net(&band24);
                draw(&mut ui, "pre2-network-band24", w, h);
            }
            // N-1: Settings › Phone and wireless with its Network row, then the Network page: off, the list online, a
            // passphrase on the keyboard (dots), a saved network's panel, a hidden network's security, internet paused
            // for wireless Android Auto, and the switch waiting for the next start-up.
            {
                use oneauto_net::proto::Phase;
                let on = Settings { wifi_internet: true, ..settings.clone() };
                let mut ui = Ui::new(w, h);
                ui.load_shell(false);
                ui.set_settings(&on, false);
                ui.tick(NOW);
                ui.set_net(&sample_net(Phase::Online, None));
                ui.set_screen(Screen::Settings);
                let next = |ui: &mut Ui, n: usize| (0..n).for_each(|_| ui.input(UiInput::Key(UiKey::Next)));
                ui.input(UiInput::Pointer { x: 1, y: 1, down: true });
                ui.input(UiInput::Pointer { x: 1, y: 1, down: false });
                next(&mut ui, 3);
                ui.input(UiInput::Key(UiKey::Enter)); // Phone and wireless
                draw(&mut ui, &format!("{theme}-settings-phone"), w, h);
                let mut ui = Ui::new(w, h);
                ui.load_shell(false);
                ui.set_settings(&settings, false);
                ui.tick(NOW);
                ui.set_screen(Screen::Network);
                ui.set_net(&oneauto::net::NetView { on: false, up: true, loaded: true, status: None, ..Default::default() });
                draw(&mut ui, &format!("{theme}-network-off"), w, h);
                ui.set_settings(&on, false);
                ui.set_net(&sample_net(Phase::Online, None));
                draw(&mut ui, &format!("{theme}-network-list"), w, h);
                // The WPA2/WPA3 network's row (Back, the switch, the country, then rows 0..): its passphrase (it joins
                // with WPA2), two typed.
                ui.input(UiInput::Pointer { x: 1, y: 1, down: true });
                ui.input(UiInput::Pointer { x: 1, y: 1, down: false });
                next(&mut ui, 5);
                ui.input(UiInput::Key(UiKey::Enter));
                ui.input(UiInput::Key(UiKey::Enter)); // the keyboard's first key, q
                ui.input(UiInput::Key(UiKey::Right));
                ui.input(UiInput::Key(UiKey::Enter)); // w
                draw(&mut ui, &format!("{theme}-network-join"), w, h);
                ui.input(UiInput::Key(UiKey::Back));
                ui.take_actions();
                ui.set_screen(Screen::Home);
                ui.set_screen(Screen::Network);
                next(&mut ui, 4);
                ui.input(UiInput::Key(UiKey::Enter)); // Garage Net, saved and joined
                draw(&mut ui, &format!("{theme}-network-saved"), w, h);
                ui.input(UiInput::Key(UiKey::Back));
                ui.set_screen(Screen::Home);
                ui.input(UiInput::Pointer { x: 1, y: 1, down: true });
                ui.input(UiInput::Pointer { x: 1, y: 1, down: false });
                ui.set_screen(Screen::Network);
                next(&mut ui, 10);
                ui.input(UiInput::Key(UiKey::Enter)); // Hidden network…
                for k in [UiKey::Enter, UiKey::Right, UiKey::Enter, UiKey::Enter] {
                    ui.input(UiInput::Key(k)); // q, w, e
                }
                (0..3).for_each(|_| ui.input(UiInput::Key(UiKey::Down)));
                ui.input(UiInput::Key(UiKey::Right));
                ui.input(UiInput::Key(UiKey::Right));
                ui.input(UiInput::Key(UiKey::Enter)); // Done
                draw(&mut ui, &format!("{theme}-network-hidden"), w, h);
                ui.input(UiInput::Key(UiKey::Back));
                ui.take_actions();
                ui.set_net(&sample_net(Phase::Waiting, Some(oneauto_net::policy::Why::Session)));
                draw(&mut ui, &format!("{theme}-network-paused"), w, h);
                ui.set_net(&oneauto::net::NetView { on: true, up: true, loaded: false, status: None, ..Default::default() });
                draw(&mut ui, &format!("{theme}-network-restart"), w, h);
            }
            ui.set_screen(Screen::Home);
            ui.set_media(&MediaView::default());
            ui.set_screen(Screen::Home);
            // Tasks 23, 25 and 30: the library's tabs, an album, search with the keyboard up and its results, and
            // saving the queue. Each from a new UI, reached as the maintainer would: with the arrows and taps on the keys.
            let lib = sample_library(&dir);
            use oneauto::ui::UiKey::{Down, Enter, Next, Right};
            let keys = |s: &str| sample_keys(w, h, s);
            // The knob's line: on a list Back, the search field, then the rows; on the source's page Back, the field, then
            // Continue, Artists, Albums, Songs, Videos, Playlists and Folders. `pick(n)` presses its stop n.
            let downs = |n: usize| Step::Keys(vec![Next; n].into_iter().chain([Enter]).collect());
            let pick = |n: usize| Step::Keys(vec![oneauto::ui::UiKey::Prev; 20].into_iter().chain(vec![Next; n]).chain([Enter]).collect());
            // Local music playing (the media thread gives no art): its file's own picture, fetched by the UI.
            let now = sample_media().0.now.map(|n| NowPlaying { title: "Human Behaviour".into(), artist: "Björk".into(), album: "Debut".into(), art: None, ..n });
            let local = MediaView { now, current: 0, recent: lib.queue.clone(), ..lib.clone() }; // g-batch: Recently played
            let shots: [(&str, Screen, Vec<Step>); 18] = [
                ("library-none", Screen::Library, vec![Step::View(MediaView { library: None, ..lib.clone() }), Step::Source]),
                ("media-library", Screen::Media, vec![]),
                ("source", Screen::Library, vec![Step::Source]),
                ("source-playing", Screen::Library, vec![Step::View(local.clone()), Step::Source]),
                ("library-artists", Screen::Library, vec![Step::Source, pick(3)]),
                ("library-albums", Screen::Library, vec![Step::Source, pick(4)]),
                ("library-songs", Screen::Library, vec![Step::Source, pick(5)]),
                ("library-album", Screen::Library, vec![Step::Source, pick(4), pick(2)]),
                ("library-playlists", Screen::Library, vec![Step::Source, pick(7)]),
                ("library-playlists-none", Screen::Library, vec![Step::View(MediaView { playlists: Vec::new(), ..lib.clone() }), Step::Source, pick(7)]),
                ("playlist", Screen::Library, vec![Step::Source, pick(7), pick(2)]),
                ("playlist-delete", Screen::Library, vec![Step::Source, pick(7), pick(2), pick(3)]),
                ("search-typing", Screen::Library, vec![Step::Source, pick(1), Step::Taps(keys("the"))]),
                ("search-results", Screen::Library, vec![Step::Source, pick(1), Step::Taps(keys("the\n"))]),
                // The symbols layer, reached by the knob: the bottom row's 123, then #+=.
                ("search-symbols", Screen::Library, vec![Step::Source, pick(1), Step::Keys(vec![Down, Down, Down, Down, Enter, Right, Enter])]),
                ("queue-save", Screen::Queue, vec![downs(2), Step::Taps(keys("Road trip"))]),
                ("home-local-art", Screen::Home, vec![Step::View(local.clone())]),
                ("aa-split-local-art", Screen::Projection, vec![Step::View(local.clone()), Step::Split]),
            ];
            for (name, screen, steps) in shots {
                let mut ui = Ui::new(w, h);
                ui.load_shell(false);
                ui.set_settings(&settings, false);
                ui.tick(NOW);
                ui.set_audio_line("audio: USB Audio DAC (usb) 48000 Hz S32_LE bit-perfect");
                ui.set_media(&lib);
                ui.set_screen(screen);
                for step in steps {
                    match step {
                        Step::View(v) => ui.set_media(&v),
                        Step::Split => {
                            ui.set_phone(true);
                            ui.set_layout(Some(ProjectionLayout::new(LayoutMode::Split, (w, h))));
                        }
                        Step::Keys(k) => k.into_iter().for_each(|k| ui.input(UiInput::Key(k))),
                        Step::Taps(t) => t.into_iter().for_each(|(x, y)| {
                            ui.input(UiInput::Pointer { x, y, down: true });
                            ui.input(UiInput::Pointer { x, y, down: false });
                        }),
                        Step::Source => {
                            ui.set_screen(Screen::Media);
                            // The one source's tile: the left of two columns under the header (media.slint's TileGrid).
                            let (x, y, pw, ph) = oneauto::ui::page_rect(oneauto::ui::PageKind::Normal, w, h);
                            let (tap, g) = ((64.0 * h as f32 / 480.0).max(64.0), 8.0 * h as f32 / 480.0);
                            let (tx, ty) = (x + ((pw as f32 - g) / 4.0) as i32, y + (tap + g + (ph as f32 - tap - g) / 2.0) as i32);
                            ui.input(UiInput::Pointer { x: tx, y: ty, down: true });
                            ui.input(UiInput::Pointer { x: tx, y: ty, down: false });
                            assert_eq!(ui.take_actions(), [oneauto::ui::UiAction::OpenLibrary], "{name}");
                            ui.set_screen(Screen::Library);
                            ui.input(UiInput::Pointer { x: 0, y: 0, down: true }); // a touch: no outline left
                            ui.input(UiInput::Pointer { x: 0, y: 0, down: false });
                        }
                    }
                }
                assert!(ui.take_actions().is_empty(), "{name}: only this UI's own steps");
                // Album art comes from another thread: draw until the frame stops changing.
                let mut buf = vec![0u8; (w * h * 4) as usize];
                let mut last = Vec::new();
                for _ in 0..100 {
                    ui.redraw();
                    ui.render_into(&mut buf);
                    if buf == last {
                        break;
                    }
                    last.clone_from(&buf);
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                let path = dir.join(format!("{theme}-{name}-{w}x{h}.png"));
                save(&path, w, h, &buf);
                println!("{}", path.display());
            }
        }
    }
}

/// Android Auto mid-route, playing: the next turn and the phone's track, as the session's metadata holds them.
/// N-1: the Network page's sample: joined to a 5 GHz network beside the hotspot, a dual-band network the hotspot
/// could follow (WPA2/WPA3, joined with WPA2), a 2.4 GHz café, a WPA3-only network (not yet), an 802.1X one, and a saved
/// network out of range. Invented names.
pub fn sample_net(phase: oneauto_net::proto::Phase, why: Option<oneauto_net::policy::Why>) -> oneauto::net::NetView {
    use oneauto_net::Security;
    use oneauto_net::policy::{Verdict, Why};
    use oneauto_net::proto::{Net, Radio, Status};
    let net = |name: &str, freq: u32, bands: u8, signal: Option<i32>, sec: Option<Security>, saved: bool, verdict: Verdict| Net { ssid: name.as_bytes().to_vec(), freq, bands, signal, sec, saved, verdict };
    let status = Status {
        radio: Radio::BesideAp,
        phase,
        why,
        ssid: Some(b"Garage Net".to_vec()),
        ip: (phase == oneauto_net::proto::Phase::Online).then_some((std::net::Ipv4Addr::new(192, 168, 1, 23), 24)),
        signal: Some(-52),
        freq: Some(5180),
        time: true,
        nets: vec![
            net("Garage Net", 5180, 3, Some(-52), Some(Security::Psk), true, Verdict::Join),
            net("Upstairs 5G", 5745, 2, Some(-63), Some(Security::PskSae), false, Verdict::MoveHotspot(5745)),
            net("Corner Café", 2437, 1, Some(-71), Some(Security::Open), false, Verdict::Not(Why::Band24)),
            net("Studio WPA3", 5200, 2, Some(-78), Some(Security::Sae), false, Verdict::Join),
            net("Office", 5500, 2, Some(-84), None, false, Verdict::Not(Why::Channel)),
            net("Holiday Flat", 0, 0, None, Some(Security::Psk), true, Verdict::Join),
        ],
        ..Default::default()
    };
    oneauto::net::NetView { on: true, up: true, loaded: true, status: Some(status), ..Default::default() }
}

fn sample_meta() -> oneauto::metadata::MetadataView {
    let m = Metadata::new();
    m.apply_nav(NavUpdate {
        guidance: Some(true),
        status: Some(1),
        next_turn: Some(NextTurn { road: "100 Feet Road".into(), side: Some(2), turn_type: Some(4), roundabout_exit: None, image_len: Some(2210) }),
        turn_distance: Some(TurnDistance { distance_m: 400, time_s: 30, display_e3: None, unit: Some(1) }),
        state: Some(RouteState {
            maneuver: Some(8),
            roundabout_exit: None,
            road: Some("100 Feet Road".into()),
            destination: Some("Indiranagar Metro Station".into()),
            then_maneuver: Some(7),
            then_road: Some("CMH Road".into()),
            lanes: [(vec![4], false), (vec![1], false), (vec![1, 5], true), (vec![5], true)].into_iter().map(|(shapes, highlighted)| aa_channels::Lane { shapes, highlighted }).collect(),
        }),
        position: Some(CurrentPosition { distance_m: Some(400), display_distance: Some("400 m".into()), unit: Some(1), time_s: Some(1080), eta: Some("19:42".into()), remaining_display: Some("6.2".into()), remaining_unit: Some(3), remaining_s: Some(1080), ..Default::default() }),
    });
    m.apply_media(MediaUpdate {
        playback: Some(Playback { state: Some(2), source: Some("YouTube Music".into()), position_s: Some(98), ..Default::default() }),
        track: Some(Track { song: Some("Long Way Home".into()), artist: Some("The Night Shift".into()), album: Some("Northbound".into()), duration_s: Some(245), ..Default::default() }),
    });
    m.snapshot()
}

#[allow(clippy::large_enum_variant)] // a test's list of steps, built once
enum Step {
    View(MediaView),
    /// The projection beside the side (b2-split's Split), a phone connected.
    Split,
    Keys(Vec<oneauto::ui::UiKey>),
    Taps(Vec<(i32, i32)>),
    /// O-11: the first source's page, opened as the maintainer does: Media, then its tile (the display thread's part done
    /// here: the Library screen shown).
    Source,
}

/// Taps on the keyboard's keys for `text` (capitals with Shift; `\n` is Done), as pages.slint lays the keyboard out: the
/// foot of the page, which is tall while typing, four rows of `Theme.tap`, keys in twentieths of its width.
fn sample_keys(w: u32, h: u32, text: &str) -> Vec<(i32, i32)> {
    use oneauto::ui::keyboard::{Key, Keyboard, Layout};
    let caps = Keyboard::new(Layout::Qwerty, "", 1).caps();
    let (px, py, pw, ph) = page_rect(PageKind::Tall, w, h);
    let row = (64.0 * h as f32 / 480.0).max(64.0);
    let top = (py + ph) as f32 - row * 4.0;
    let unit = pw as f32 / 20.0;
    let at = |key: Key| {
        let c = caps.iter().find(|c| c.key == key).unwrap();
        ((px as f32 + (f32::from(c.x) + f32::from(c.w) / 2.0) * unit) as i32, (top + (f32::from(c.row) + 0.5) * row) as i32)
    };
    let mut taps = Vec::new();
    for c in text.chars() {
        match c {
            '\n' => taps.push(at(Key::Done)),
            ' ' => taps.push(at(Key::Space)),
            c if c.is_uppercase() => taps.extend([at(Key::Shift), at(Key::Char(c.to_ascii_lowercase()))]),
            c => taps.push(at(Key::Char(c))),
        }
    }
    taps
}

/// A library of a few albums with long names, two of them with art in their files (written under `dir`), a song
/// with no tags, and a video.
fn sample_library(dir: &Path) -> MediaView {
    use lofty::config::WriteOptions;
    use lofty::picture::{MimeType, Picture, PictureType};
    use lofty::prelude::*;
    use lofty::tag::{Tag, TagType};
    use oneauto::media::library::{Entry, Index, Library};
    use oneauto::media::tags::Tags;
    let root = dir.join("sample-stick");
    let _ = std::fs::remove_dir_all(&root);
    let mp3: Vec<u8> = (0..40).flat_map(|_| {
        let mut f = vec![0u8; 417];
        f[..4].copy_from_slice(&[0xff, 0xfb, 0x90, 0x44]);
        f
    }).collect();
    for (rel, rgb) in [("New Order/Substance/01.mp3", [0x20, 0x60, 0xd0]), ("Björk/Debut/01.mp3", [0xd0, 0x50, 0x30])] {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &mp3).unwrap();
        let mut png = Vec::new();
        let mut e = png::Encoder::new(&mut png, 200, 200);
        e.set_color(png::ColorType::Rgb);
        e.set_depth(png::BitDepth::Eight);
        let px: Vec<u8> = (0..200u32 * 200).flat_map(|i| [rgb[0], ((i % 200) * rgb[1] as u32 / 200) as u8, ((i / 200) * rgb[2] as u32 / 200) as u8]).collect();
        e.write_header().unwrap().write_image_data(&px).unwrap();
        let mut tag = Tag::new(TagType::Id3v2);
        tag.push_picture(Picture::unchecked(png).pic_type(PictureType::CoverFront).mime_type(MimeType::Png).build());
        tag.save_to_path(&path, WriteOptions::default()).unwrap();
    }
    let song = |rel: &str, title: Option<&str>, artist: &str, album: &str, track: u32, ms: u64| Entry {
        rel: rel.into(),
        size: 1,
        mtime: 0,
        kind: Kind::Audio,
        tags: Tags { title: title.map(str::to_string), artist: Some(artist.into()).filter(|a: &String| !a.is_empty()), album: Some(album.into()).filter(|a: &String| !a.is_empty()), track: Some(track), duration_ms: Some(ms), ..Tags::default() },
    };
    let entries = vec![
        song("New Order/Substance/01.mp3", Some("Blue Monday '88 (Extended 12\" Version, Remastered)"), "New Order", "Substance 1987 (Deluxe Edition)", 1, 449_000),
        song("New Order/Substance/02.mp3", Some("True Faith"), "New Order", "Substance 1987 (Deluxe Edition)", 2, 355_000),
        song("Björk/Debut/01.mp3", Some("Human Behaviour"), "Björk", "Debut", 1, 252_000),
        song("Björk/Debut/02.mp3", Some("Crying"), "Björk", "Debut", 2, 289_000),
        song("The Beatles/Help/01.mp3", Some("Help!"), "The Beatles", "Help!", 1, 138_000),
        song("Unsorted/track07.mp3", None, "", "", 7, 0),
        Entry { rel: "Videos/Road trip.mkv".into(), size: 1, mtime: 0, kind: Kind::Video, tags: Tags { title: Some("Road trip".into()), duration_ms: Some(3_725_000), ..Tags::default() } },
    ];
    let lib = Library::new(vec![("usb-9f00".into(), std::sync::Arc::new(Index { entries }))]);
    let source = Source { id: "usb-9f00".into(), root, name: "SanDisk Ultra Fit".into(), bytes: 61_500_000_000, removable: true };
    let queue = vec![QItem { source: "usb-9f00".into(), rel: "Björk/Debut/01.mp3".into() }, QItem { source: "usb-9f00".into(), rel: "Björk/Debut/02.mp3".into() }];
    let playlists = vec!["Road trip".into(), "Sunday morning".into(), "Workout · 2026 (fast songs only, no ballads)".into()];
    MediaView { sources: vec![source], library: Some(std::sync::Arc::new(lib)), queue, playlists, ..MediaView::default() }
}

/// Two sources and a note, a track with art (a gradient), a 12-entry queue with a bad file, and a folder of long names.
fn sample_media() -> (MediaView, Folder) {
    let gb = 1_000_000_000;
    let sources = vec![
        Source { id: "internal".into(), root: "/run/media/internal".into(), name: "Internal storage".into(), bytes: 15_670 * gb / 1000, removable: false },
        Source { id: "usb-9f00".into(), root: "/run/media/usb-9f00".into(), name: "SanDisk Ultra Fit".into(), bytes: 61_500 * gb / 1000, removable: true },
    ];
    let rgba = (0..300u32 * 300).flat_map(|i| [(i % 300 * 255 / 300) as u8, 0x70, 0x20, 255]).collect();
    let now = NowPlaying {
        title: "Blue Monday '88 (Extended 12\" Version, Remastered)".into(),
        artist: "New Order".into(),
        album: "Substance 1987 (Deluxe Edition)".into(),
        format: format_line("FLAC", 24, 96_000, 96_000, false),
        position_ms: 83_000,
        duration_ms: 449_000,
        paused: false,
        shuffle: false,
        repeat: Repeat::Off,
        art: Some(Art { width: 300, height: 300, rgba }),
    };
    let names = ["Blue Monday '88 (Extended)", "True Faith", "Bizarre Love Triangle", "Temptation (7\" version, 1982)", "Age of Consent", "Ceremony", "Everything's Gone Green", "Confusion", "Thieves Like Us", "Perfect Kiss", "Sub-culture", "Shellshock"];
    let queue: Vec<QItem> = names.iter().enumerate().map(|(i, n)| QItem { source: "usb-9f00".into(), rel: format!("Music/Substance/{:02} {n}.flac", i + 1).into() }).collect();
    let bad = vec![queue[7].clone()];
    let media = MediaView { sources, notes: vec!["sdb1: APFS isn't supported. Format it as exFAT on your Mac.".into()], now: Some(now), queue, current: 5, bad: bad.clone(), video: None, error: None, library: None, playlists: Vec::new(), videos: Vec::new(), recent: Vec::new(), bluetooth: None };
    let item = |name: &str, kind| Item { name: name.into(), rel: Path::new("Music/Substance").join(name), kind };
    let items = vec![
        item("Bonus Disc — Rarities, B-sides and Unreleased Mixes (2008 Collector's Edition)", Kind::Folder),
        item("Scans", Kind::Folder),
        item("01 Blue Monday '88 (Extended).flac", Kind::Audio),
        item("02 True Faith.flac", Kind::Audio),
        item("03 A Really Quite Extraordinarily Long Track Title That Goes On And On (Extended 12'' Remix feat. Somebody Else).flac", Kind::Audio),
        item("04 Tëmptätiön — Ünïcödé Tïtlé.flac", Kind::Audio),
        item("05 Ceremony.flac", Kind::Audio),
        item("06 Everything's Gone Green.flac", Kind::Audio),
        item("07 Confusion.flac", Kind::Audio),
        item("08 Thieves Like Us.flac", Kind::Audio),
    ];
    let bad_item = QItem { source: "usb-9f00".into(), rel: Path::new("Music/Substance").join("02 True Faith.flac") };
    let media = MediaView { bad: [bad, vec![bad_item]].concat(), ..media };
    (media, Folder { source: "usb-9f00".into(), rel: "Music/Substance".into(), items, error: None })
}

/// The telemetry mid-drive on the simulator's car (fuel estimated, no fuel level), or a USB adapter's with the
/// coolant gone stale and the car not answering.
/// drive: every Drive view in the demo 95 s in (a lap timed, the car braking for a bend), then a car whose signals are
/// missing (no boost, coolant stale, no tyres), and the alerts: a caution strip, the block, the takeover and its strip.
fn render_drive(ui: &mut Ui, settings: &Settings, draw: &mut dyn FnMut(&mut Ui, &str)) {
    use oneauto::vehicle::drive::{Drive, DriveCmd};
    use oneauto_sensors::chan::{Chan, Src};
    let t0 = std::time::Instant::now();
    let ds = oneauto::settings::DriveSettings { demo: true, tyres: vec!["Toyota-1c2d3e4f".into(); 4], ..Default::default() };
    ui.set_settings(&Settings { drive: ds.clone(), ..settings.clone() }, false);
    let mut d = Drive::new(t0);
    let mut at = t0;
    while at < t0 + std::time::Duration::from_secs(95) {
        at += std::time::Duration::from_millis(50);
        d.tick(at, &ds);
    }
    let alerts = d.tick(at, &ds);
    for (view, name) in oneauto::ui::drive::VIEWS.iter().enumerate() {
        ui.set_drive_view(view);
        ui.set_drive(&d, &alerts, at);
        draw(ui, &format!("drive-{}", name.to_lowercase().replace(' ', "-")));
    }
    // g-batch: Touring at the demo's start, parked: the driver's door open and the parking sensors on.
    let mut p = Drive::new(t0);
    let mut parked = t0;
    while parked < t0 + std::time::Duration::from_secs(1) {
        parked += std::time::Duration::from_millis(50);
        p.tick(parked, &ds);
    }
    let quiet = p.tick(parked, &ds);
    ui.set_drive_view(1);
    ui.set_drive(&p, &quiet, parked);
    draw(ui, "drive-touring-parked");
    // A car on OBD-II alone: no boost, the coolant 15 s old (its timeout is 10 s), no tyre sensors, no IMU or GNSS.
    let plain = oneauto::settings::DriveSettings::default();
    let mut m = Drive::new(t0);
    for (c, v, age) in [(Chan::Rpm, 2180.0, 0), (Chan::SpeedKph, 72.0, 0), (Chan::CoolantC, 88.0, 15), (Chan::LoadPct, 38.0, 0), (Chan::BattV, 14.1, 0), (Chan::FuelLph, 3.9, 0), (Chan::PedalPct, 34.0, 0)] {
        m.store.publish(c, v, at - std::time::Duration::from_secs(age), Src::Obd);
    }
    let none = m.tick(at, &plain);
    ui.set_drive_view(0);
    ui.set_drive(&m, &none, at);
    draw(ui, "drive-missing");
    // The alerts on Main: coolant past its caution, then the test's block, takeover and acknowledged strip.
    d.tick(at, &ds); // the demo's own values first, then the hot coolant over them
    d.store.publish(Chan::CoolantC, 106.0, at, Src::Obd);
    let a = d.alerts.eval(&d.store, at, &ds);
    ui.set_drive(&d, &a, at);
    draw(ui, "drive-alert-caution");
    d.cmd(DriveCmd::TestAlert, at, &ds);
    let a = d.tick(at, &ds);
    ui.set_drive(&d, &a, at);
    draw(ui, "drive-alert-block");
    let later = at + std::time::Duration::from_secs(3);
    let a = d.tick(later, &ds);
    ui.set_drive(&d, &a, later);
    draw(ui, "drive-alert-takeover");
    d.cmd(DriveCmd::Ack, later, &ds);
    let a = d.tick(later, &ds);
    ui.set_drive(&d, &a, later);
    draw(ui, "drive-alert-strip");
    ui.set_drive(&Drive::new(t0), &(None, None, None), at);
    ui.set_settings(settings, false);
}

fn sample_vehicle(source: ObdSource, now: std::time::Instant) -> Telemetry {
    let mut t = Telemetry::new();
    t.set_supported(|ch| !matches!(ch, Ch::FuelLevel | Ch::FuelRate));
    let real = source != ObdSource::Simulated;
    (t.adapter, t.protocol) = ("ELM327 v1.5".into(), "CAN 11-bit 500 kbit/s".into());
    (t.status, t.source) = (if real { Status::NoCar } else { Status::Live }, source);
    let old = now - std::time::Duration::from_secs(20);
    for (ch, v) in [(Ch::Baro, 100.0), (Ch::Speed, 62.0), (Ch::Rpm, 1640.0), (Ch::Load, 34.0), (Ch::Throttle, 27.0), (Ch::Maf, 21.4), (Ch::Map, 131.0), (Ch::Intake, 34.0), (Ch::Voltage, 14.2), (Ch::Ambient, 29.0), (Ch::Runtime, 1520.0), (Ch::Distance, 1234.0)] {
        t.sample(ch, v, if real { old } else { now });
    }
    t.sample(Ch::Coolant, 88.0, if real { old } else { now });
    t.trip = oneauto_obd::telemetry::Trip { distance_km: 18.6, time_s: 1830.0, fuel_l: 1.02 };
    t.codes.read = true;
    t.codes.stored = vec!["P0401".into()];
    t
}

/// The radio simulator's engine (oneauto_radio::sim: invented stations, nothing opened), its lines applied to a view
/// until `done` holds of it (or 20 s pass).
fn radio_until(cmds: &[oneauto_radio::proto::Cmd], view: &mut oneauto::radio::RadioView, done: impl Fn(&oneauto::radio::RadioView) -> bool) {
    use oneauto_radio::engine::{In, Out, spawn};
    fn no_wait(_: std::time::Duration) {}
    let (tx, out) = spawn(oneauto_radio::sim::SimDongle::new(false), Some(no_wait));
    cmds.iter().for_each(|c| tx.send(In::Cmd(c.clone())).unwrap());
    let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !done(view) && std::time::Instant::now() < end {
        if let Ok(Out::Line(l)) = out.recv_timeout(std::time::Duration::from_millis(100)) {
            oneauto_radio::proto::Event::decode(&l).into_iter().for_each(|e| view.apply(&e));
        }
    }
    let _ = tx.send(In::Gone);
    assert!(done(view), "the simulator never got there: {view:?}");
}

/// N-2: the Software update page in each of its states, and Home's line after an update rolled back. Same sizes and
/// environment as render_screens_to_png.
#[test]
#[ignore = "writes PNGs to $ONEAUTO_RENDER_DIR, for a look by eye"]
fn render_update_to_png() {
    let Some(dir) = std::env::var_os("ONEAUTO_RENDER_DIR").map(PathBuf::from) else {
        return eprintln!("ONEAUTO_RENDER_DIR is not set: nothing rendered");
    };
    std::fs::create_dir_all(&dir).unwrap();
    let sizes: Vec<(u32, u32)> = match std::env::var("ONEAUTO_RENDER_SIZES") {
        Ok(list) => list.split(',').filter_map(|s| s.split_once('x')).map(|(w, h)| (w.parse().unwrap(), h.parse().unwrap())).collect(),
        Err(_) => vec![(800, 480), (1920, 1080)],
    };
    for theme in ["oneauto", "race"] {
        let settings = Settings { core: if theme == "race" { "race" } else { "main" }.into(), scheme: if theme == "race" { "race" } else { "amber" }.into(), ..Default::default() };
        for &(w, h) in &sizes {
            let mut ui = Ui::new(w, h);
            ui.load_shell(false);
            ui.set_settings(&settings, false);
            ui.tick(1_795_893_840);
            ui.set_wireless(&WirelessState::Ready, None);
            let draw = |ui: &mut Ui, name: &str| {
                ui.redraw();
                let mut buf = vec![0u8; (w * h * 4) as usize];
                assert!(ui.render_into(&mut buf), "{name} drew nothing");
                let path = dir.join(format!("{theme}-{name}-{w}x{h}.png"));
                save(&path, w, h, &buf);
                println!("{}", path.display());
            };
            for (name, model) in sample_update() {
                ui.set_screen(Screen::SoftwareUpdate);
                ui.set_update(&model.page());
                draw(&mut ui, &format!("update-{name}"));
                if name == "rolled-back" {
                    ui.set_update_notice(model.home_line());
                    ui.set_screen(Screen::Home);
                    ui.set_wireless(&WirelessState::Ready, None);
                    draw(&mut ui, "home-update-notice");
                    ui.set_update_notice(None);
                    ui.set_wireless(&WirelessState::Ready, None);
                }
            }
        }
    }
}

/// README: the screens the gallery shows that render_screens_to_png doesn't: Radio (FM with RDS, the spectrum, the
/// Emergency page) from the radio simulator, the Map with the demo drive's track, places and layers, and the reverse
/// camera's guides over a neutral test frame. Same sizes and environment as render_screens_to_png.
#[test]
#[ignore = "writes PNGs to $ONEAUTO_RENDER_DIR, for a look by eye"]
fn render_showcase_to_png() {
    use oneauto::radio::{RadioSettings, RadioView, Station};
    use oneauto::ui::map::Fix;
    use oneauto_radio::arbiter::{Demod, Mode};
    use oneauto_radio::proto::Cmd;
    let Some(dir) = std::env::var_os("ONEAUTO_RENDER_DIR").map(PathBuf::from) else {
        return eprintln!("ONEAUTO_RENDER_DIR is not set: nothing rendered");
    };
    std::fs::create_dir_all(&dir).unwrap();
    let sizes: Vec<(u32, u32)> = match std::env::var("ONEAUTO_RENDER_SIZES") {
        Ok(list) => list.split(',').filter_map(|s| s.split_once('x')).map(|(w, h)| (w.parse().unwrap(), h.parse().unwrap())).collect(),
        Err(_) => vec![(800, 480), (1920, 1080)],
    };
    // FM: a simulated station with its RDS; the spectrum around two of them; the airband's emergency channel.
    let fm = Mode::Fm { hz: 91_100_000 };
    let mut tuned = RadioView::default();
    radio_until(&[Cmd::Source(Some(fm)), Cmd::Audible(true)], &mut tuned, |v| !v.rt.is_empty() && !v.ps.is_empty() && v.pty.is_some() && v.level != 0.0);
    let mut spectrum = RadioView::default();
    radio_until(&[Cmd::View(Some(Mode::Spectrum { hz: 99_200_000 }))], &mut spectrum, |v| v.spectrum.len() >= oneauto::radio::ROWS);
    let ch16 = Mode::General { hz: 121_500_000, demod: Demod::Am };
    let mut marine = RadioView::default();
    radio_until(&[Cmd::Squelch(10.0), Cmd::Source(Some(ch16)), Cmd::Audible(true)], &mut marine, |v| v.hz == 121_500_000 && v.level != 0.0);
    marine.position = Some((12.9716, 77.5946));
    let station = |hz, name: &str| Station { mode: Mode::Fm { hz }, name: name.into() };
    let presets = vec![station(91_100_000, "SURYA FM"), station(93_500_000, "NADI 935"), station(98_300_000, "DEMO FM"), station(100_100_000, "KAVERI"), station(104_000_000, "CITY 104")];
    let radio = RadioSettings { presets, last: fm, licensed: vec!["marine".into(), "air".into()], ..RadioSettings::default() };

    // The map: synthetic grid tiles (plainly not a real map) around the drive, a saved home and two places.
    let media = std::env::temp_dir().join(format!("oneauto-showcase-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&media);
    std::fs::create_dir_all(media.join("usb-1/maps")).unwrap();
    std::fs::create_dir_all(media.join("data")).unwrap();
    let (lat0, lon0): (f64, f64) = (12.9716, 77.5946);
    let mut tiles = Vec::new();
    for z in 11..=15u8 {
        let n = f64::from(1u32 << z);
        let (cx, cy) = ((lon0 + 180.0) / 360.0 * n, (1.0 - lat0.to_radians().tan().asinh() / std::f64::consts::PI) / 2.0 * n);
        for x in cx as u32 - 4..=cx as u32 + 4 {
            for y in cy as u32 - 3..=cy as u32 + 3 {
                let img = image::RgbImage::from_raw(256, 256, oneauto_maps::synth::tile(z, x, y)).unwrap();
                let mut png = Vec::new();
                img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
                tiles.push((z, x, y, png));
            }
        }
    }
    std::fs::write(media.join("usb-1/maps/grid.pmtiles"), oneauto_mapread::fixture::pmtiles(&tiles, 2, true, "Synthetic test tiles")).unwrap();
    std::fs::write(media.join("data/places.txt"), "home 12.978400 77.640800 Home\nfav 12.963500 77.585000 Fuel stop\nfav 12.975800 77.605600 Workshop\n").unwrap();
    let reader: oneauto_maps::tiles::Connect = {
        let media = media.clone();
        Arc::new(move || {
            let (a, b) = std::os::unix::net::UnixStream::pair()?;
            let m = media.clone();
            std::thread::spawn(move || {
                use std::io::BufRead;
                let mut s = oneauto_mapread::server::Server::new(&m);
                let mut w = b.try_clone().unwrap();
                for line in std::io::BufReader::new(b).lines().map_while(Result::ok) {
                    if oneauto_maps::proto::write(&mut w, &s.handle(&line)).is_err() {
                        return;
                    }
                }
            });
            Ok(a)
        })
    };
    // The drive so far: east from the fuel stop along a gentle curve, a point every 40 m.
    let track: Vec<(f64, f64)> = (0..=120).map(|i| {
        let t = f64::from(i) / 120.0;
        (12.9635 + 0.0123 * t + 0.0025 * (t * 6.0).sin(), 77.5850 + 0.0420 * t)
    }).collect();

    for theme in ["oneauto", "race"] {
        let settings = Settings { core: if theme == "race" { "race" } else { "main" }.into(), scheme: if theme == "race" { "race" } else { "amber" }.into(), drive: oneauto::settings::DriveSettings { demo: true, ..Default::default() }, ..Default::default() };
        for &(w, h) in &sizes {
            let draw = |ui: &mut Ui, name: &str| {
                ui.redraw();
                let mut buf = vec![0u8; (w * h * 4) as usize];
                assert!(ui.render_into(&mut buf), "{name} drew nothing");
                let path = dir.join(format!("{theme}-{name}-{w}x{h}.png"));
                save(&path, w, h, &buf);
                println!("{}", path.display());
            };
            let fresh = |s: &Settings| {
                let mut ui = Ui::new(w, h);
                ui.load_shell(false);
                ui.set_modes(&[(1920, 1080), (1280, 720)]);
                ui.set_settings(s, false);
                ui.tick(1_795_893_840);
                ui.set_audio_line("audio: USB Audio DAC (usb) 48000 Hz S32_LE bit-perfect");
                ui.set_wireless(&WirelessState::Ready, None);
                ui
            };
            gallery(&fresh, &settings, &mut |ui: &mut Ui, name: &str| draw(ui, name), (w, h), &dir, theme == "oneauto");
            let mut ui = fresh(&settings);

            ui.set_screen(Screen::Radio);
            ui.set_radio(&tuned, &radio, Some(fm), true);
            draw(&mut ui, "radio-fm");
            ui.set_screen(Screen::RadioTools);
            ui.set_radio(&spectrum, &radio, None, false);
            draw(&mut ui, "radio-spectrum");
            ui.set_screen(Screen::Emergency);
            ui.set_radio(&marine, &radio, Some(ch16), true);
            draw(&mut ui, "emergency");
            ui.set_radio(&RadioView::default(), &RadioSettings::default(), None, false);

            ui.set_map_dirs(media.clone(), media.join("data"));
            ui.set_map_reader(reader.clone());
            for &(lat, lon) in &track {
                ui.set_map_fix(Some(Fix { lat, lon, heading: Some(70.0), kph: Some(46.0), acc_m: 4.0, stale: false }));
            }
            ui.set_messages_demo(10);
            ui.messages_tick(std::time::Instant::now(), 1_795_893_840, Some(*track.last().unwrap()));
            ui.set_screen(Screen::Map);
            let mut buf = vec![0u8; (w * h * 4) as usize];
            for _ in 0..400 {
                ui.render_into(&mut buf);
                ui.map_tick();
                if !ui.map().waiting() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            draw(&mut ui, "map");

            // The camera's page is transparent over the video plane: a neutral test frame (a grey ramp) stands in.
            let cam = oneauto_camera::Settings::default();
            ui.set_screen(Screen::Camera);
            ui.set_camera("Reverse", "", &oneauto_camera::guides(&cam));
            ui.redraw();
            let mut buf = vec![0u8; (w * h * 4) as usize];
            assert!(ui.render_into(&mut buf));
            for (i, px) in buf.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let (x, y) = ((i as u32 % w) as f32 / w as f32, (i as u32 / w) as f32 / h as f32);
                let g = 40.0 + 50.0 * y + 10.0 * (1.0 - (2.0 * x - 1.0).abs());
                let a = 255 - u32::from(px[3]);
                for c in &mut px[..3] {
                    *c = (u32::from(*c) + a * g as u32 / 255) as u8;
                }
                px[3] = 255;
            }
            let path = dir.join(format!("{theme}-camera-{w}x{h}.png"));
            save(&path, w, h, &buf);
            println!("{}", path.display());
        }
    }
}

/// An invented album cover, `n` x `n` RGB: a two-colour diagonal wash, a sun low on a banded horizon.
fn cover(n: u32, a: [u8; 3], b: [u8; 3]) -> Vec<u8> {
    let mut px = Vec::with_capacity((n * n * 3) as usize);
    for y in 0..n {
        for x in 0..n {
            let (fx, fy) = (x as f32 / n as f32, y as f32 / n as f32);
            let t = (fx + fy) / 2.0;
            let mut c: [f32; 3] = std::array::from_fn(|k| f32::from(a[k]) * (1.0 - t) + f32::from(b[k]) * t);
            let d = ((fx - 0.5).powi(2) + (fy - 0.58).powi(2)).sqrt();
            if d < 0.2 && fy < 0.62 {
                c = [250.0, 225.0, 170.0];
            } else if fy > 0.62 && ((fy * 40.0) as u32).is_multiple_of(3) {
                c = c.map(|v| v * 0.6);
            }
            px.extend(c.map(|v| v as u8));
        }
    }
    px
}

/// An MP3 of silence at `path` with `art` (RGB, 200 x 200) as its front cover, as a stick's file would carry it.
fn mp3_with_art(path: &Path, art: &[u8]) {
    use lofty::config::WriteOptions;
    use lofty::picture::{MimeType, Picture, PictureType};
    use lofty::prelude::*;
    use lofty::tag::{Tag, TagType};
    let mp3: Vec<u8> = (0..40).flat_map(|_| {
        let mut f = vec![0u8; 417];
        f[..4].copy_from_slice(&[0xff, 0xfb, 0x90, 0x44]);
        f
    }).collect();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, &mp3).unwrap();
    let mut png = Vec::new();
    let mut e = png::Encoder::new(&mut png, 200, 200);
    e.set_color(png::ColorType::Rgb);
    e.set_depth(png::BitDepth::Eight);
    e.write_header().unwrap().write_image_data(art).unwrap();
    let mut tag = Tag::new(TagType::Id3v2);
    tag.push_picture(Picture::unchecked(png).pic_type(PictureType::CoverFront).mime_type(MimeType::Png).build());
    tag.save_to_path(path, WriteOptions::default()).unwrap();
}

/// Draws until the frame stops changing (album art comes from another thread).
fn settled(ui: &mut Ui, w: u32, h: u32) -> Vec<u8> {
    let mut buf = vec![0u8; (w * h * 4) as usize];
    let mut last = Vec::new();
    for _ in 0..100 {
        ui.redraw();
        ui.render_into(&mut buf);
        if buf == last {
            break;
        }
        last.clone_from(&buf);
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    buf
}

/// The README's gallery: each screen from a new UI with invented, everyday data (no edge cases): Home mid-route,
/// the Drive views on the demo drive, Now Playing and the library, the equaliser, the split view, Messages, Devices and
/// Diagnostics. `all`: every shot; else only Home and the Drive views (the second theme).
fn gallery(fresh: &dyn Fn(&Settings) -> Ui, settings: &Settings, draw: &mut dyn FnMut(&mut Ui, &str), (w, h): (u32, u32), dir: &Path, all: bool) {
    use oneauto::vehicle::drive::Drive;
    let meta = sample_meta();
    let art = |a, b| {
        let rgb = cover(300, a, b);
        Art { width: 300, height: 300, rgba: rgb.as_chunks::<3>().0.iter().flat_map(|p| [p[0], p[1], p[2], 255]).collect() }
    };
    let ds = oneauto::settings::DriveSettings { demo: true, tyres: vec!["Toyota-1c2d3e4f".into(); 4], ..Default::default() };
    let driving = Settings { drive: ds.clone(), ..settings.clone() };
    let t0 = std::time::Instant::now();
    let mut d = Drive::new(t0);
    let mut at = t0;
    while at < t0 + std::time::Duration::from_secs(95) {
        at += std::time::Duration::from_millis(50);
        d.tick(at, &ds);
    }
    let alerts = d.tick(at, &ds);
    let projecting = |ui: &mut Ui| {
        ui.set_phone(true);
        ui.set_phone_link(true);
        ui.set_phone_name("Pixel 9");
        ui.set_wireless(&WirelessState::Projecting, None);
        ui.set_metadata(&meta.nav, &meta.media);
        ui.set_aa_art(Some(&Arc::new(art([0x1b, 0x2a, 0x55], [0xe0, 0x70, 0x40]))));
    };

    let mut ui = fresh(&driving);
    projecting(&mut ui);
    ui.set_drive(&d, &alerts, at);
    let now = std::time::Instant::now();
    ui.set_vehicle(&sample_vehicle(ObdSource::Simulated, now), now);
    ui.set_screen(Screen::Home);
    draw(&mut ui, "shot-home");
    for (view, name) in oneauto::ui::drive::VIEWS.iter().enumerate() {
        if !all && !matches!(*name, "Main" | "Touring") {
            continue;
        }
        let mut ui = fresh(&driving);
        projecting(&mut ui);
        ui.set_screen(Screen::Drive);
        ui.set_drive_view(view);
        ui.set_drive(&d, &alerts, at);
        draw(&mut ui, &format!("shot-drive-{}", name.to_lowercase().replace(' ', "-")));
    }
    if !all {
        return;
    }

    // Local music: an invented library on a USB stick, covers in the files; one album playing.
    let root = dir.join("showcase-stick");
    let _ = std::fs::remove_dir_all(&root);
    #[allow(clippy::type_complexity)] // a test's table of cases
    let albums: [(&str, &str, [u8; 3], [u8; 3], &[&str]); 5] = [
        ("The Night Shift", "Northbound", [0x1b, 0x2a, 0x55], [0xe0, 0x70, 0x40], &["Long Way Home", "Headlights", "Mile Marker 9", "Northbound"]),
        ("Harbour Lights", "Low Tide", [0x0d, 0x3b, 0x4f], [0x5f, 0xc8, 0xc0], &["Low Tide", "Lighthouse", "Salt Air"]),
        ("Paper Planes", "Slow Motion City", [0x3a, 0x1c, 0x4a], [0xf0, 0x5a, 0x7a], &["Neon Rain", "Slow Motion City", "Last Train"]),
        ("Monsoon Radio", "Ghat Roads", [0x16, 0x40, 0x20], [0xc8, 0xd0, 0x50], &["Ghat Roads", "Hairpin", "Mist"]),
        ("Copper Coast", "Golden Hour", [0x5a, 0x24, 0x10], [0xf8, 0xc0, 0x40], &["Golden Hour", "Dust", "Open Window"]),
    ];
    let mut entries = Vec::new();
    for (artist, album, a, b, songs) in albums {
        let small = cover(200, a, b);
        for (i, title) in songs.iter().enumerate() {
            let rel = format!("{artist}/{album}/{:02} {title}.mp3", i + 1);
            if i == 0 {
                mp3_with_art(&root.join(&rel), &small);
            }
            let tags = oneauto::media::tags::Tags { title: Some(title.to_string()), artist: Some(artist.into()), album: Some(album.into()), track: Some(i as u32 + 1), duration_ms: Some(200_000 + 17_000 * i as u64), ..Default::default() };
            entries.push(oneauto::media::library::Entry { rel: rel.into(), size: 1, mtime: 0, kind: Kind::Audio, tags });
        }
    }
    let queue: Vec<QItem> = entries.iter().take(4).map(|e| QItem { source: "usb-9f00".into(), rel: e.rel.clone() }).collect();
    let lib = oneauto::media::library::Library::new(vec![("usb-9f00".into(), Arc::new(oneauto::media::library::Index { entries }))]);
    let source = Source { id: "usb-9f00".into(), root, name: "USB drive".into(), bytes: 61_500_000_000, removable: true };
    let now = NowPlaying {
        title: "Headlights".into(),
        artist: "The Night Shift".into(),
        album: "Northbound".into(),
        format: format_line("FLAC", 24, 96_000, 96_000, false),
        position_ms: 98_000,
        duration_ms: 217_000,
        paused: false,
        shuffle: false,
        repeat: Repeat::Off,
        art: Some(art([0x1b, 0x2a, 0x55], [0xe0, 0x70, 0x40])),
    };
    let media = MediaView { sources: vec![source], library: Some(Arc::new(lib)), now: Some(now), queue, current: 1, playlists: vec!["Road trip".into(), "Sunday morning".into()], ..MediaView::default() };
    let mut ui = fresh(settings);
    ui.set_media(&media);
    ui.set_screen(Screen::NowPlaying);
    draw(&mut ui, "shot-now-playing");
    let mut ui = fresh(settings);
    ui.set_media(&media);
    ui.set_screen(Screen::Media);
    let (x, y, pw, ph) = page_rect(PageKind::Normal, w, h);
    let (tap, g) = ((64.0 * h as f32 / 480.0).max(64.0), 8.0 * h as f32 / 480.0);
    let (tx, ty) = (x + ((pw as f32 - g) / 4.0) as i32, y + (tap + g + (ph as f32 - tap - g) / 2.0) as i32);
    ui.input(UiInput::Pointer { x: tx, y: ty, down: true });
    ui.input(UiInput::Pointer { x: tx, y: ty, down: false });
    assert_eq!(ui.take_actions(), [oneauto::ui::UiAction::OpenLibrary]);
    ui.set_screen(Screen::Library);
    [UiKey::Prev; 20].into_iter().chain([UiKey::Next; 4]).chain([UiKey::Enter]).for_each(|k| ui.input(UiInput::Key(k))); // Albums
    ui.input(UiInput::Pointer { x: 0, y: 0, down: true }); // a touch: no outline left
    ui.input(UiInput::Pointer { x: 0, y: 0, down: false });
    ui.take_actions();
    let buf = settled(&mut ui, w, h);
    let path = dir.join(format!("{}-shot-library-{w}x{h}.png", settings.core));
    save(&path, w, h, &buf);
    println!("{}", path.display());

    // The equaliser and speakers, tuned for the driver's seat; the DSP on.
    let mut tuned = settings.clone();
    for c in [Dsp::On(true), Dsp::Loudness(true), Dsp::Preset("Bass".into()), Dsp::Set(Field::Gain(6), 2.5), Dsp::Set(Field::Gain(9), -3.0), Dsp::SavePreset("Road trip".into()), Dsp::Set(Field::Delay(0), 1.75), Dsp::Set(Field::Highpass(0), 80.0), Dsp::Set(Field::Highpass(1), 80.0)] {
        tuned.dsp.apply(c);
    }
    let mut ui = fresh(&tuned);
    ui.set_audio_line("audio: USB Audio DAC (usb) 96000 Hz S32_LE DSP");
    ui.set_screen(Screen::Equaliser);
    draw(&mut ui, "shot-equaliser");

    // Android Auto beside the shell (Split): a neutral test pattern where the phone's picture would be.
    let mut ui = fresh(settings);
    projecting(&mut ui);
    ui.set_screen(Screen::Projection);
    let layout = ProjectionLayout::new(LayoutMode::Split, (w, h));
    ui.set_layout(Some(layout));
    ui.redraw();
    let mut buf = vec![0u8; (w * h * 4) as usize];
    assert!(ui.render_into(&mut buf));
    let r = layout.region;
    // Grey steps, dark to mid, under a grid every 1/12 of the height.
    let cell = (r.h / 12).max(1);
    for y in r.y as u32..r.y as u32 + r.h {
        for x in r.x as u32..r.x as u32 + r.w {
            let i = ((y * w + x) * 4) as usize;
            let (dx, dy) = (x - r.x as u32, y - r.y as u32);
            let v = if dx % cell == 0 || dy % cell == 0 { 0x50 } else { 0x1c + dx * 8 / r.w * 6 };
            let a = 255 - u32::from(buf[i + 3]);
            for c in 0..3 {
                buf[i + c] = (u32::from(buf[i + c]) + a * v / 255) as u8;
            }
            buf[i + 3] = 255;
        }
    }
    let path = dir.join(format!("{}-shot-split-{w}x{h}.png", settings.core));
    save(&path, w, h, &buf);
    println!("{}", path.display());

    // Messages on the simulated mesh: a conversation open.
    let mut ui = fresh(settings);
    ui.set_messages_demo(10);
    ui.set_screen(Screen::Messages);
    draw(&mut ui, "shot-messages");
    [UiKey::Next; 5].into_iter().chain([UiKey::Enter]).for_each(|k| ui.input(UiInput::Key(k)));
    ui.input(UiInput::Pointer { x: 0, y: 0, down: true });
    ui.input(UiInput::Pointer { x: 0, y: 0, down: false });
    ui.take_actions();
    draw(&mut ui, "shot-messages-thread");

    // Diagnostics, healthy: the boot's times, the video's last minute, the log.
    let root = std::env::temp_dir().join(format!("oneauto-showcase-diag-{}", std::process::id()));
    for (d, file, text) in [("sys/class/thermal/thermal_zone0", "temp", "48312\n"), ("sys/class/hwmon/hwmon0", "name", "rpi_volt\n"), ("sys/class/hwmon/hwmon0", "in0_lcrit_alarm", "0\n"), ("sys/class/hwmon/hwmon0", "throttled", "0x0\n")] {
        std::fs::create_dir_all(root.join(d)).unwrap();
        std::fs::write(root.join(d).join(file), text).unwrap();
    }
    let s = DiagSources::new(LogRing::default(), Metadata::new(), root);
    for (slot, ms) in [(&s.boot.started, 1080), (&s.boot.first_frame, 1310), (&s.boot.phone_connected, 4020)] {
        slot.store(ms + 1, Relaxed);
    }
    *s.video.lock().unwrap() = VideoDiag { mode: "1920x1080@60".into(), last_minute: "shown 3598 repeats 1 drops 1 idle 0 (0.06% bad)".into() };
    s.metadata.apply_nav(meta.nav.clone());
    s.metadata.apply_media(meta.media.clone());
    LOG.iter().filter(|l| !l.contains("WARN") && !l.contains("after boot")).for_each(|l| s.ring.push(l));
    *oneauto::audio::out::DIAG_LINE.lock().unwrap() = "audio: USB Audio DAC (usb) 48000 Hz S32_LE bit-perfect".into();
    let mut ui = fresh(settings);
    ui.set_diag(&snapshot(&s));
    ui.set_screen(Screen::Diagnostics);
    draw(&mut ui, "shot-diagnostics");
}

/// The five cores, each with a scheme or two (Daylight's light one among them), at both sizes: Home without a phone,
/// Home mid-route with the phone's music, and pages that move with the way around (Media, Settings, Apps, the Map).
#[test]
#[ignore = "writes PNGs to $ONEAUTO_RENDER_DIR, for a look by eye"]
fn render_cores_to_png() {
    let Some(dir) = std::env::var_os("ONEAUTO_RENDER_DIR").map(PathBuf::from) else {
        return eprintln!("ONEAUTO_RENDER_DIR is not set: nothing rendered");
    };
    std::fs::create_dir_all(&dir).unwrap();
    let meta = sample_meta();
    let none = Metadata::new().snapshot();
    let looks = [("main", "glacier"), ("race", "race"), ("cockpit", "glacier"), ("cockpit", "daylight"), ("editorial", "daylight"), ("editorial", "amber"), ("mosaic", "ember"), ("mosaic", "volt")];
    for (core, scheme) in looks {
        let settings = Settings { core: core.into(), scheme: scheme.into(), ..Default::default() };
        for (w, h) in [(800, 480), (1920, 1080)] {
            let mut ui = Ui::new(w, h);
            ui.load_shell(false);
            ui.set_settings(&settings, false);
            ui.tick(1_795_893_840);
            ui.set_audio_line("audio: USB Audio DAC (usb) 48000 Hz S32_LE bit-perfect");
            ui.set_wireless(&WirelessState::Ready, None);
            let shot = |ui: &mut Ui, name: &str| {
                let buf = settled(ui, w, h);
                save(&dir.join(format!("core-{core}-{scheme}-{name}-{w}x{h}.png")), w, h, &buf);
            };
            ui.set_screen(Screen::Home);
            ui.set_metadata(&none.nav, &none.media);
            shot(&mut ui, "home");
            ui.set_phone(true);
            ui.set_phone_name("realme RMX3851");
            ui.set_metadata(&meta.nav, &meta.media);
            shot(&mut ui, "home-nav");
            for (name, screen) in [("media", Screen::Media), ("settings", Screen::Settings), ("apps", Screen::Apps), ("map", Screen::Map)] {
                ui.set_screen(screen);
                shot(&mut ui, name);
            }
            // The next turn beside Android Auto, in every core: the side column (Split) and the foot band (Strip).
            ui.set_screen(Screen::Projection);
            for (name, mode) in [("aa-split", LayoutMode::Split), ("aa-strip", LayoutMode::Strip)] {
                let layout = ProjectionLayout::new(mode, (w, h));
                ui.set_layout(Some(layout));
                ui.redraw();
                let mut buf = vec![0u8; (w * h * 4) as usize];
                assert!(ui.render_into(&mut buf), "{core} {name} drew nothing");
                let r = layout.region;
                for i in (r.y as u32..r.y as u32 + r.h).flat_map(|y| (r.x as u32..r.x as u32 + r.w).map(move |x| ((y * w + x) * 4) as usize)) {
                    let a = 255 - u32::from(buf[i + 3]);
                    for (c, bg) in [(0, 0x4d), (1, 0x35), (2, 0x23)] {
                        buf[i + c] = (u32::from(buf[i + c]) + a * bg / 255) as u8;
                    }
                }
                save(&dir.join(format!("core-{core}-{scheme}-{name}-{w}x{h}.png")), w, h, &buf);
            }
            ui.set_layout(None);
        }
    }
}

/// Settings (the redesign) at both sizes: home, a group's sections, a section's controls (sliders and a segmented
/// choice; the theme's pickers; the paired phones), a choice sheet (a short list and the time zones), and the confirm
/// sheet; the knob takes each there as a driver's would.
#[test]
#[ignore = "writes PNGs to $ONEAUTO_RENDER_DIR, for a look by eye"]
fn render_settings_to_png() {
    let Some(dir) = std::env::var_os("ONEAUTO_RENDER_DIR").map(PathBuf::from) else {
        return eprintln!("ONEAUTO_RENDER_DIR is not set: nothing rendered");
    };
    std::fs::create_dir_all(&dir).unwrap();
    use UiKey::{Enter, Next};
    // From Settings' home: the focus shown, on to group `g`'s tile, into it, on to section `s`, into it, on to row `r`.
    let path = |g: usize, s: usize, r: Option<usize>| {
        let mut k = vec![Next; 6 + g];
        k.push(Enter);
        k.extend(std::iter::repeat_n(Next, s));
        k.push(Enter);
        if let Some(r) = r {
            k.extend(std::iter::repeat_n(Next, r));
            k.push(Enter);
        }
        k
    };
    let phone = |name: &str, address: &str, connected| aa_wireless::Phone { name: name.into(), address: address.into(), connected, ..Default::default() };
    for (core, scheme) in [("main", "amber"), ("race", "race"), ("editorial", "daylight")] {
        let settings = Settings { core: core.into(), scheme: scheme.into(), night_mode: "auto".into(), ..Default::default() };
        for (w, h) in [(800, 480), (1920, 1080)] {
            for (name, keys) in [
                ("home", vec![]),
                ("display-list", { let mut k = vec![Next; 6]; k.push(Enter); k }),
                ("display", path(0, 0, None)),
                ("theme", path(0, 1, None)),
                ("phones", path(2, 0, None)),
                ("sheet", path(2, 2, Some(0))),
                ("zones", path(6, 1, Some(0))),
                ("power", path(5, 0, None)),
                ("confirm", path(5, 1, Some(1))),
            ] {
                if core != "main" && !matches!(name, "home" | "display" | "theme") {
                    continue;
                }
                let mut ui = Ui::new(w, h);
                ui.load_shell(false);
                ui.set_settings(&settings, false);
                ui.tick(1_795_893_840);
                ui.set_wireless(&WirelessState::Ready, None);
                ui.set_paired(&[aa_wireless::Phone { aa: true, ..phone("realme RMX3851", "AA:AA:AA:AA:AA:01", true) }, phone("Tablet", "AA:AA:AA:AA:AA:02", false)]);
                ui.set_screen(Screen::Settings);
                for k in keys {
                    ui.input(UiInput::Key(k));
                }
                let buf = settled(&mut ui, w, h);
                save(&dir.join(format!("settings-{core}-{name}-{w}x{h}.png")), w, h, &buf);
            }
        }
    }
}

/// Units: Settings › Display & Home › Units and the sheet of a unit, and Drive pages, in US units (mph, °F, psi), at
/// both sizes. Look at the PNGs for clipped text.
#[test]
#[ignore = "writes PNGs to $ONEAUTO_RENDER_DIR, for a look by eye"]
fn render_units_to_png() {
    let Some(dir) = std::env::var_os("ONEAUTO_RENDER_DIR").map(PathBuf::from) else {
        return eprintln!("ONEAUTO_RENDER_DIR is not set: nothing rendered");
    };
    std::fs::create_dir_all(&dir).unwrap();
    use UiKey::{Enter, Next};
    let mut settings = Settings::default();
    settings.units.set_preset("us");
    // Sections 3 and 4 of Display & Home (group 0), the Speed row's sheet opened.
    let path = |s: usize, r: Option<usize>| {
        let mut k = vec![Next; 6];
        k.push(Enter);
        k.extend(std::iter::repeat_n(Next, s));
        k.push(Enter);
        if let Some(r) = r {
            k.extend(std::iter::repeat_n(Next, r));
            k.push(Enter);
        }
        k
    };
    for (w, h) in [(800, 480), (1920, 1080)] {
        for (name, keys) in [("units", path(3, None)), ("units-more", path(4, None)), ("units-sheet", path(3, Some(1)))] {
            let mut ui = Ui::new(w, h);
            ui.load_shell(false);
            ui.set_settings(&settings, false);
            ui.tick(1_795_893_840);
            ui.set_screen(Screen::Settings);
            for k in keys {
                ui.input(UiInput::Key(k));
            }
            let buf = settled(&mut ui, w, h);
            save(&dir.join(format!("units-{name}-{w}x{h}.png")), w, h, &buf);
        }
        let mut ui = Ui::new(w, h);
        ui.load_shell(false);
        ui.tick(1_795_893_840);
        ui.set_screen(Screen::Drive);
        render_drive(&mut ui, &settings, &mut |ui: &mut Ui, name: &str| {
            if matches!(name, "drive-main" | "drive-touring" | "drive-engine" | "drive-track-day" | "drive-night" | "drive-sensors" | "drive-alert-caution") {
                let buf = settled(ui, w, h);
                save(&dir.join(format!("units-us-{name}-{w}x{h}.png")), w, h, &buf);
            }
        });
    }
}

/// tools/export-screens.sh: the screens render_screens_to_png and the others don't draw, as PNGs in
/// `$ONEAUTO_RENDER_DIR/<WxH>/<area>/<name>.png`: every Settings group and section, the confirm and choice sheets, the
/// Drive's takeovers (hot coolant, a puncture), the AM radio, Messages' SOS, the camera app, the touch calibration and
/// the overlay's toast. Main + Amber; sizes from ONEAUTO_RENDER_SIZES (default both).
#[test]
#[ignore = "writes PNGs to $ONEAUTO_RENDER_DIR, for a look by eye"]
fn render_all_screens_to_png() {
    use oneauto::radio::{RadioSettings, RadioView, Station};
    use oneauto::vehicle::drive::Drive;
    use oneauto_radio::arbiter::Mode;
    use oneauto_radio::proto::Cmd;
    use oneauto_sensors::chan::{Chan, Src};
    use UiKey::{Enter, Next};
    let Some(dir) = std::env::var_os("ONEAUTO_RENDER_DIR").map(PathBuf::from) else {
        return eprintln!("ONEAUTO_RENDER_DIR is not set: nothing rendered");
    };
    let sizes: Vec<(u32, u32)> = match std::env::var("ONEAUTO_RENDER_SIZES") {
        Ok(list) => list.split(',').filter_map(|s| s.split_once('x')).map(|(w, h)| (w.parse().unwrap(), h.parse().unwrap())).collect(),
        Err(_) => vec![(1920, 1080), (800, 480)],
    };
    const NOW: i64 = 1_795_893_840;
    let settings = Settings { core: "main".into(), scheme: "amber".into(), night_mode: "auto".into(), ..Default::default() };
    let am = Mode::Am { hz: 999_000 };
    let mut am_view = RadioView::default();
    radio_until(&[Cmd::Source(Some(am)), Cmd::Audible(true)], &mut am_view, |v| v.level != 0.0);
    let presets = vec![Station { mode: am, name: "AIR 1".into() }, Station { mode: Mode::Fm { hz: 91_100_000 }, name: "SURYA FM".into() }];
    let radio = RadioSettings { presets, last: am, ..RadioSettings::default() };
    let phone = |name: &str, address: &str, connected| aa_wireless::Phone { name: name.into(), address: address.into(), connected, ..Default::default() };
    for &(w, h) in &sizes {
        let shot = |ui: &mut Ui, area: &str, name: &str| {
            let buf = settled(ui, w, h);
            let d = dir.join(format!("{w}x{h}")).join(area);
            std::fs::create_dir_all(&d).unwrap();
            save(&d.join(format!("{name}.png")), w, h, &buf);
        };
        let fresh = |s: &Settings| {
            let mut ui = Ui::new(w, h);
            ui.load_shell(false);
            ui.set_modes(&[(1920, 1080), (1280, 720)]);
            ui.set_settings(s, false);
            ui.tick(NOW);
            ui.set_audio_line("audio: USB Audio DAC (usb) 48000 Hz S32_LE bit-perfect");
            ui.set_wireless(&WirelessState::Ready, None);
            ui.set_paired(&[aa_wireless::Phone { aa: true, ..phone("realme RMX3851", "AA:AA:AA:AA:AA:01", true) }, phone("Tablet", "AA:AA:AA:AA:AA:02", false)]);
            ui
        };
        // Settings: from its home, group `g`'s tile (six stops in), its section `s`, row `r`.
        let keys = |ui: &mut Ui, k: &[UiKey]| {
            k.iter().for_each(|&k| ui.input(UiInput::Key(k)));
            ui.take_actions();
        };
        let path = |g: usize, s: Option<usize>, r: Option<usize>| {
            let mut k = vec![Next; 6 + g];
            k.push(Enter);
            if let Some(s) = s {
                k.extend(std::iter::repeat_n(Next, s));
                k.push(Enter);
            }
            if let Some(r) = r {
                k.extend(std::iter::repeat_n(Next, r));
                k.push(Enter);
            }
            k
        };
        let open = |keys_: &[UiKey]| {
            let mut ui = fresh(&settings);
            ui.set_screen(Screen::Settings);
            keys(&mut ui, keys_);
            ui
        };
        let slug = |s: &str| s.to_lowercase().replace(" & ", "-").replace(' ', "-");
        shot(&mut open(&[]), "settings", "00-home");
        for (g, (_, gname, sections)) in oneauto::ui::GROUPS.iter().enumerate() {
            shot(&mut open(&path(g, None, None)), "settings", &format!("{g}0-{}-group", slug(gname)));
            for (s, (sname, _)) in sections.iter().enumerate() {
                shot(&mut open(&path(g, Some(s), None)), "settings", &format!("{g}{}-{}-{}", s + 1, slug(gname), slug(sname)));
            }
        }
        shot(&mut open(&path(2, Some(2), Some(0))), "settings", "80-choice-sheet-android-auto-tier");
        shot(&mut open(&path(0, Some(3), Some(1))), "settings", "81-choice-sheet-units-speed");
        shot(&mut open(&path(5, Some(1), Some(0))), "settings", "82-confirm-restart");
        shot(&mut open(&path(5, Some(1), Some(1))), "settings", "83-confirm-power-off");
        let mut ui = open(&path(6, Some(4), None));
        ui.say("Support bundle saved to the card: oneauto-support-2026-11-28.tar", false);
        shot(&mut ui, "overlays", "10-toast-support-bundle-saved");
        ui.say("Couldn't save the support bundle: the card is full", true);
        shot(&mut ui, "overlays", "11-toast-warning");

        // Drive: the takeovers a hot engine and a flat tyre make, on Main.
        let ds = oneauto::settings::DriveSettings { demo: true, tyres: vec!["Toyota-1c2d3e4f".into(); 4], ..Default::default() };
        let driving = Settings { drive: ds.clone(), ..settings.clone() };
        let t0 = std::time::Instant::now();
        let mut d = Drive::new(t0);
        let mut at = t0;
        while at < t0 + std::time::Duration::from_secs(95) {
            at += std::time::Duration::from_millis(50);
            d.tick(at, &ds);
        }
        let mut ui = fresh(&driving);
        ui.set_screen(Screen::Drive);
        ui.set_drive_view(0);
        d.store.publish(Chan::CoolantC, 120.0, at, Src::Obd);
        let a = d.alerts.eval(&d.store, at, &ds);
        ui.set_drive(&d, &a, at);
        shot(&mut ui, "vehicle", "60-drive-alert-coolant-takeover");
        // A flat front-right tyre, reported twice 31 s apart (the takeover waits for the second), on a car without the demo.
        let plain = oneauto::settings::DriveSettings { tyres: ds.tyres.clone(), ..Default::default() };
        let mut p = Drive::new(t0);
        for i in 0..2u64 {
            let t = at + std::time::Duration::from_secs(31 * i);
            for (c, kpa) in [(0, 230.0), (1, 80.0), (2, 230.0), (3, 230.0)] {
                p.store.publish(Chan::tyre_kpa(c), kpa, t, Src::Tpms);
            }
            let a = p.tick(t, &plain);
            ui.set_drive(&p, &a, t);
        }
        shot(&mut ui, "vehicle", "61-drive-alert-puncture-takeover");

        // Radio on AM, with its presets.
        let mut ui = fresh(&settings);
        ui.set_screen(Screen::Radio);
        ui.set_radio(&am_view, &radio, Some(am), true);
        shot(&mut ui, "radio", "10-radio-am");

        // Messages: the SOS row opened.
        let mut ui = fresh(&settings);
        ui.set_messages_demo(10);
        ui.set_screen(Screen::Messages);
        keys(&mut ui, &[Next, Enter]);
        shot(&mut ui, "radio", "30-messages-sos");

        // The camera app (no guides, a note), and the touch calibration's first cross.
        let mut ui = fresh(&settings);
        ui.set_screen(Screen::Camera);
        ui.set_camera("Front camera", "Opened from Apps", &[]);
        let mut buf = settled(&mut ui, w, h);
        for (i, px) in buf.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let g = 40 + (i as u32 / w) * 50 / h;
            let a = 255 - u32::from(px[3]);
            (0..3).for_each(|c| px[c] = (u32::from(px[c]) + a * g / 255) as u8);
            px[3] = 255;
        }
        let d = dir.join(format!("{w}x{h}/camera"));
        std::fs::create_dir_all(&d).unwrap();
        save(&d.join("20-camera-app.png"), w, h, &buf);
        let mut ui = fresh(&settings);
        ui.set_screen(Screen::TouchCal);
        shot(&mut ui, "settings", "90-touch-calibration");
    }
}

/// A Settings slider dragged: brightness applies while the finger moves, a volume when it is let go, and a tap beside
/// the thumb still steps once; the same at both sizes. With ONEAUTO_RENDER_DIR, a PNG of each slider mid-drag.
#[test]
fn settings_slider_drags() {
    use oneauto::settings::SettingChange;
    use oneauto::ui::UiAction;
    use UiKey::{Enter, Next};
    let dir = std::env::var_os("ONEAUTO_RENDER_DIR").map(PathBuf::from);
    for (w, h) in [(800u32, 480u32), (1920, 1080)] {
        // Display & Home › Brightness & night, and Sound › Volume.
        for (g, name) in [(0, "brightness"), (1, "volume")] {
            let mut ui = Ui::new(w, h);
            ui.load_shell(false);
            ui.set_settings(&Settings { brightness_day: 100, volume: 20, ..Settings::default() }, false);
            ui.tick(1_795_893_840);
            ui.set_screen(Screen::Settings);
            for k in std::iter::repeat_n(Next, 6 + g).chain([Enter, Enter]) {
                ui.input(UiInput::Key(k));
            }
            ui.take_actions();
            let (x0, x1) = (w as i32 * 55 / 100, w as i32 * 80 / 100);
            // Find the slider's row: the drag that makes a slide.
            let mut found = None;
            for y in (h as i32 / 6..h as i32).step_by(3) {
                ui.input(UiInput::Pointer { x: x0, y, down: true });
                ui.input(UiInput::Move { x: x1, y });
                let moving = ui.take_actions();
                ui.input(UiInput::Pointer { x: x1, y, down: false });
                let released = ui.take_actions();
                let step = |a: &[UiAction]| a.iter().any(|a| matches!(a, UiAction::SetSetting(SettingChange::BrightnessStep { .. } | SettingChange::VolumeStep(_))));
                if step(&moving) || step(&released) {
                    found = Some((y, moving, released));
                    break;
                }
            }
            let (y, moving, released) = found.unwrap_or_else(|| panic!("{name} at {w}x{h}: no drag moved a slider"));
            if g == 0 {
                assert!(!moving.is_empty(), "brightness applies while the finger moves");
                assert!(moving.iter().chain(&released).all(|a| matches!(a, UiAction::SetSetting(SettingChange::BrightnessStep { by, .. }) if *by < 0 && by % 5 == 0)), "{moving:?} {released:?}");
            } else {
                assert!(moving.is_empty(), "a volume waits for the release: {moving:?}");
                assert!(matches!(released[..], [UiAction::SetSetting(SettingChange::VolumeStep(by))] if by > 0 && by % 5 == 0), "{released:?}");
            }
            // A tap on the track, not a drag, is still one step.
            ui.input(UiInput::Pointer { x: x1, y, down: true });
            ui.input(UiInput::Pointer { x: x1, y, down: false });
            let tapped = ui.take_actions();
            assert!(matches!(tapped[..], [UiAction::SetSetting(SettingChange::BrightnessStep { by: -5, .. } | SettingChange::VolumeStep(5))]), "{name} tap: {tapped:?}");
            // Mid-drag, for a look by eye.
            if let Some(dir) = &dir {
                std::fs::create_dir_all(dir).unwrap();
                ui.input(UiInput::Pointer { x: x0, y, down: true });
                ui.input(UiInput::Move { x: x1, y });
                let buf = settled(&mut ui, w, h);
                save(&dir.join(format!("slider-drag-{name}-{w}x{h}.png")), w, h, &buf);
                ui.input(UiInput::Pointer { x: x1, y, down: false });
            }
        }
    }
}

/// Android Auto inside the shell, in each core's way around (rail, dock, tabs, column); the video's region is filled
/// grey. Look at the PNGs.
#[test]
#[ignore = "writes PNGs to $ONEAUTO_RENDER_DIR, for a look by eye"]
fn render_aa_nav_to_png() {
    use oneauto::display::geometry::LayoutMode;
    use oneauto::ui::Nav;
    let Some(dir) = std::env::var_os("ONEAUTO_RENDER_DIR").map(PathBuf::from) else {
        return eprintln!("ONEAUTO_RENDER_DIR is not set: nothing rendered");
    };
    std::fs::create_dir_all(&dir).unwrap();
    for core in ["main", "race", "cockpit", "editorial", "mosaic"] {
        for (w, h) in [(800, 480), (1920, 1080)] {
            let mut ui = Ui::new(w, h);
            ui.load_shell(false);
            ui.set_settings(&Settings { core: core.into(), ..Default::default() }, false);
            ui.tick(1_795_893_840);
            ui.set_phone(true);
            ui.set_screen(Screen::Projection);
            let layout = ProjectionLayout::with_nav(Nav::of(core), LayoutMode::Shell, (w, h));
            ui.set_layout(Some(layout));
            let mut buf = settled(&mut ui, w, h);
            let r = layout.region;
            for y in r.y..r.y + r.h as i32 {
                for x in r.x..r.x + r.w as i32 {
                    let i = (y as usize * w as usize + x as usize) * 4;
                    buf[i..i + 4].copy_from_slice(&[90, 90, 90, 255]);
                }
            }
            save(&dir.join(format!("aa-nav-{core}-{w}x{h}.png")), w, h, &buf);
        }
    }
}

/// Vehicle parts: the Climate page (read-only, and with a sendable bus) and the Vehicle page with its Climate key, in three
/// looks, from a synthetic CAN status and channels (no car).
#[test]
#[ignore = "writes PNGs to $ONEAUTO_RENDER_DIR, for a look by eye"]
fn render_vehicle_parts_to_png() {
    use oneauto::ui::devices::Info;
    use oneauto_sensors::chan::Chan;
    let Some(dir) = std::env::var_os("ONEAUTO_RENDER_DIR").map(PathBuf::from) else {
        return eprintln!("ONEAUTO_RENDER_DIR is not set: nothing rendered");
    };
    std::fs::create_dir_all(&dir).unwrap();
    let (w, h) = (800, 480);
    let status = |state: &str, text: &str| {
        let mut i = Info { values: vec![(Chan::ClimTemp, 21.5), (Chan::ClimFan, 3.0), (Chan::ClimMode, 1.0), (Chan::ClimAc, 1.0), (Chan::ClimRecirc, 0.0), (Chan::ClimDefrost, 0.0)], ..Default::default() };
        i.can.status = vec![("climate".into(), state.into(), text.into())];
        i
    };
    let sends = "temp:16:30:0.5,fan:0:8:1,mode:0:4:1,ac:0:1:1,recirc:0:1:1,defrost:0:1:1";
    for core in ["main", "race", "cockpit"] {
        let settings = Settings { core: core.into(), scheme: "amber".into(), ..Default::default() };
        let mut ui = Ui::new(w, h);
        ui.load_shell(false);
        ui.set_settings(&settings, false);
        ui.tick(1_795_893_840);
        for (name, info) in [("readonly", status("readonly", &format!("Example climate unit (example, not a real vehicle);1;{sends};-"))), ("sendable", status("ready", &format!("Example climate unit;1;{sends};can1")))] {
            ui.set_screen(Screen::Vehicle);
            ui.set_climate(&info);
            let mut buf = settled(&mut ui, w, h);
            save(&dir.join(format!("{core}-vehicle-{name}-{w}x{h}.png")), w, h, &buf);
            ui.set_screen(Screen::Climate);
            ui.set_climate(&info);
            buf = settled(&mut ui, w, h);
            save(&dir.join(format!("{core}-climate-{name}-{w}x{h}.png")), w, h, &buf);
        }
    }
}

/// Settings › Vehicle › Devices › Hardware options with a change on trial: ready (a display change, to be kept), waiting for
/// the helper, and undone, in Main, Race and Cockpit at 800x480.
#[test]
#[ignore = "writes PNGs to $ONEAUTO_RENDER_DIR, for a look by eye"]
fn render_hardware_options_to_png() {
    use oneauto::hardware::Hw;
    use oneauto::ui::devices::{Info, KINDS};
    use oneauto_update::bootopts::{OptState, OptStatus, Options};
    let Some(dir) = std::env::var_os("ONEAUTO_RENDER_DIR").map(PathBuf::from) else {
        return eprintln!("ONEAUTO_RENDER_DIR is not set: nothing rendered");
    };
    std::fs::create_dir_all(&dir).unwrap();
    let dsi = Options { display: "dsi-official-7".into(), ..Options::default() };
    let states = [
        ("ready", OptState::Ready { confirm: true }, "", dsi.clone()),
        ("waiting", OptState::Idle, "", dsi.clone()),
        ("undone", OptState::Idle, "The new hardware setting was undone: no picture on the screen within 90 s.", Options::default()),
    ];
    for core in ["main", "race", "cockpit"] {
        let (w, h) = (800, 480);
        for (name, state, reason, file) in &states {
            let mut ui = Ui::new(w, h);
            ui.load_shell(false);
            ui.set_settings(&Settings { core: core.into(), ..Default::default() }, false);
            ui.tick(1_795_893_840);
            ui.set_screen(Screen::Devices);
            let hw = Hw { options: file.clone(), opt: Some(OptStatus { state: *state, now: Options::default(), reason: (*reason).into(), tried: None }), booted_from: "SD card".into(), data_dev: "/dev/mmcblk0p5".into(), root: "slot A (partition 6)".into(), ..Default::default() };
            ui.set_devices(Info { hw, ..Default::default() });
            // Back, Detect hardware, the kinds, then Hardware options: open it, and go to its last row.
            (0..KINDS.len() + 3).for_each(|_| ui.input(UiInput::Key(UiKey::Next)));
            ui.input(UiInput::Key(UiKey::Enter));
            (0..80).for_each(|_| ui.input(UiInput::Key(UiKey::Down)));
            let buf = settled(&mut ui, w, h);
            save(&dir.join(format!("hw-options-{core}-{name}-{w}x{h}.png")), w, h, &buf);
        }
    }
}


/// A TLE line pair with its checksums made: number, inclination, node, eccentricity, argument of perigee, mean anomaly,
/// revolutions a day.
fn tle(norad: u32, inc: f64, raan: f64, ecc: u32, argp: f64, m: f64, revs: f64) -> String {
    fn sum(l: &str) -> String {
        let s: u32 = l.bytes().map(|c| if c.is_ascii_digit() { u32::from(c - b'0') } else { u32::from(c == b'-') }).sum();
        format!("{l}{}", s % 10)
    }
    let l1 = format!("1 {norad:05}U 98067A   26338.51782528 -.00002182  00000-0 -11606-4 0  292");
    let l2 = format!("2 {norad:05} {inc:8.4} {raan:8.4} {ecc:07} {argp:8.4} {m:8.4} {revs:11.8}56353");
    format!("{}\n{}\n", sum(&l1), sum(&l2))
}

/// f-radio hobby modes: the Hobby page's tabs in the five cores, from the radio simulator's APRS stations and radiosonde,
/// a TLE folder on a fake media partition and DRM statuses.
#[test]
#[ignore = "writes PNGs to $ONEAUTO_RENDER_DIR, for a look by eye"]
fn render_hobby_to_png() {
    use oneauto::radio::{RadioSettings, RadioView};
    use oneauto::ui::hobby::Tab;
    use oneauto_radio::arbiter::Mode;
    use oneauto_radio::proto::Cmd;
    let Some(dir) = std::env::var_os("ONEAUTO_RENDER_DIR").map(PathBuf::from) else {
        return eprintln!("ONEAUTO_RENDER_DIR is not set: nothing rendered");
    };
    std::fs::create_dir_all(&dir).unwrap();
    let sizes: Vec<(u32, u32)> = match std::env::var("ONEAUTO_RENDER_SIZES") {
        Ok(list) => list.split(',').filter_map(|s| s.split_once('x')).map(|(w, h)| (w.parse().unwrap(), h.parse().unwrap())).collect(),
        Err(_) => vec![(800, 480)],
    };
    let mut heard = RadioView::default();
    radio_until(&[Cmd::Squelch(0.0), Cmd::Source(Some(Mode::Aprs { hz: 145_825_000 })), Cmd::Audible(true)], &mut heard, |v| v.aprs.len() >= 3);
    let mut sonde = RadioView::default();
    radio_until(&[Cmd::Source(Some(Mode::Sonde { hz: 403_000_000 }))], &mut sonde, |v| !v.sondes.is_empty());
    heard.sondes = sonde.sondes.clone();
    heard.frames = (sonde.frames.0.max(6), sonde.frames.1.max(5));
    heard.position = Some((12.9716, 80.2200));
    let media = std::env::temp_dir().join(format!("oneauto-hobby-render-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&media);
    std::fs::create_dir_all(media.join("sd1/tle")).unwrap();
    let sats = [("ISS (ZARYA)", tle(25544, 51.6416, 247.4627, 6703, 130.5360, 325.0288, 15.72125391)), ("NOAA 19", tle(33591, 99.1, 40.0, 13_000, 90.0, 270.0, 14.12)), ("FOX-1D", tle(43770, 97.5, 150.0, 20_000, 10.0, 60.0, 14.9)), ("AO-91", tle(43017, 97.6, 300.0, 25_000, 200.0, 100.0, 14.9)), ("METEOR-M2", tle(40069, 98.5, 210.0, 5_000, 45.0, 330.0, 14.2))];
    let text: String = sats.iter().map(|(n, t)| format!("{n}\n{t}")).collect();
    std::fs::write(media.join("sd1/tle/weather.txt"), text).unwrap();
    let empty = std::env::temp_dir().join(format!("oneauto-hobby-render-empty-{}", std::process::id()));
    std::fs::create_dir_all(&empty).unwrap();
    // 4 December 2026, 12:25 UTC: the element sets' own epoch.
    let clock = 1796387140.0;
    let radio = RadioSettings::default();
    let drm = |label: &str, text: &str, snr: Option<f32>, codec: &str| oneauto_radio::drm::Status { snr, fac: true, sdc: true, msc: true, mode: "B / 10 kHz".into(), label: label.into(), text: text.into(), codec: codec.into() };
    for (core, scheme) in [("main", "amber"), ("race", "race"), ("cockpit", "amber"), ("editorial", "amber"), ("mosaic", "amber")] {
        let settings = Settings { core: core.into(), scheme: scheme.into(), time_zone: "UTC".into(), ..Default::default() };
        for &(w, h) in &sizes {
            let mut ui = Ui::new(w, h);
            ui.load_shell(false);
            ui.set_settings(&settings, false);
            ui.tick(1_795_893_840);
            let draw = |ui: &mut Ui, name: &str| {
                ui.redraw();
                let mut buf = vec![0u8; (w * h * 4) as usize];
                assert!(ui.render_into(&mut buf), "{name} drew nothing");
                let path = dir.join(format!("{core}-{name}-{w}x{h}.png"));
                save(&path, w, h, &buf);
                println!("{}", path.display());
            };
            ui.set_screen(Screen::Hobby);
            ui.set_hobby_demo(media.clone(), clock, Tab::Aprs);
            ui.set_radio(&heard, &radio, Some(Mode::Aprs { hz: 145_825_000 }), true);
            draw(&mut ui, "hobby-aprs");
            ui.set_hobby_demo(media.clone(), clock, Tab::Sonde);
            ui.set_radio(&heard, &radio, Some(Mode::Sonde { hz: 403_000_000 }), true);
            draw(&mut ui, "hobby-sonde");
            ui.set_hobby_demo(media.clone(), clock, Tab::Passes);
            ui.set_radio(&heard, &radio, None, false);
            ui.hobby_settle();
            draw(&mut ui, "hobby-passes");
            ui.set_hobby_demo(empty.clone(), clock, Tab::Passes);
            ui.set_radio(&RadioView { position: heard.position, ..Default::default() }, &radio, None, false);
            ui.hobby_settle();
            draw(&mut ui, "hobby-passes-no-tle");
            ui.set_hobby_demo(media.clone(), clock, Tab::Drm);
            ui.set_radio(&RadioView { drm: Some(drm("AIR Delhi", "News at nine: the national bulletin", Some(17.0), "EEP Audio 18 kbps")), ..Default::default() }, &radio, Some(Mode::Drm { hz: 1_368_000 }), true);
            draw(&mut ui, "hobby-drm");
            ui.set_radio(&RadioView { drm: Some(drm("AIR Mumbai", "", Some(11.0), "Audio xHE-AAC 24 kbps")), ..Default::default() }, &radio, Some(Mode::Drm { hz: 1_368_000 }), true);
            draw(&mut ui, "hobby-drm-xhe");
            ui.set_radio(&RadioView::default(), &radio, None, false);
            draw(&mut ui, "hobby-drm-idle");
        }
    }
    let _ = std::fs::remove_dir_all(&media);
    let _ = std::fs::remove_dir_all(&empty);
}

/// Settings > Sound > Phone calls > Calibrate microphone: each state of the page in every layout (core) at 800x480 (and the
/// big screen in Main), as PNGs in $ONEAUTO_RENDER_DIR/miccal for a look by eye; always checked to draw something.
#[test]
fn render_the_microphone_calibration_page() {
    use oneauto::ui::miccal::{Cal, Page, Phase};
    let dir = std::env::var_os("ONEAUTO_RENDER_DIR").map(|d| PathBuf::from(d).join("miccal"));
    if let Some(d) = &dir {
        std::fs::create_dir_all(d).unwrap();
    }
    let idle = Cal::default().page("");
    let rec = Page { status: "Talk now".into(), hint: "Keep talking until the time bar is full. The level bar should move well past the first third but never reach the end.".into(), percent: 55, level: 62, action: "Cancel", current: "none (flat)".into(), ..Default::default() };
    let mut done = Cal::default();
    done.set_phase_for_render(Phase::Saved("0,2,0,-2,-4,-6,0".into()));
    let saved = done.page("0,2,0,-2,-4,-6,0");
    let mut quiet = Cal::default();
    quiet.set_phase_for_render(Phase::Refused(oneauto_dsp::MicEqRefused::Quiet));
    let refused = quiet.page("");
    let mut nomic = Cal::default();
    nomic.set_phase_for_render(Phase::NoMic);
    let none = nomic.page("");
    for (core, w, h) in [("main", 800u32, 480u32), ("race", 800, 480), ("cockpit", 800, 480), ("editorial", 800, 480), ("mosaic", 800, 480), ("main", 1920, 1080)] {
        let settings = Settings { core: core.into(), scheme: if core == "race" { "race" } else { "amber" }.into(), ..Default::default() };
        for (name, page) in [("idle", &idle), ("recording", &rec), ("saved", &saved), ("refused", &refused), ("nomic", &none)] {
            let mut ui = Ui::new(w, h);
            ui.load_shell(false);
            ui.set_settings(&settings, false);
            ui.tick(1_795_893_840);
            ui.set_screen(Screen::MicCal);
            ui.set_miccal(page);
            ui.redraw();
            let mut buf = vec![0u8; (w * h * 4) as usize];
            assert!(ui.render_into(&mut buf), "{core} {name} drew nothing");
            assert!(buf.chunks(4).any(|p| p[..3] != buf[..3]), "{core} {name}: one flat colour");
            if let Some(d) = &dir {
                save(&d.join(format!("{core}-{name}-{w}x{h}.png")), w, h, &buf);
            }
        }
    }
}
