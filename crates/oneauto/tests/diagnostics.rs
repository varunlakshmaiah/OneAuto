// SPDX-License-Identifier: GPL-3.0-or-later
//! The diagnostics page's data (R44): sysfs parsing and the snapshot's text.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use aa_channels::{CurrentPosition, MediaUpdate, NavUpdate, NextTurn, Playback, RouteState, Track, TurnDistance};
use oneauto::diagnostics::*;
use oneauto::logging::LogRing;
use oneauto::metadata::Metadata;

fn sources(root: PathBuf) -> DiagSources {
    DiagSources::new(LogRing::default(), Metadata::new(), root)
}

fn temp_root(name: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("oneauto-diag-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    p
}

#[test]
fn parse_temp_and_throttled() {
    assert!((parse_temp("48312\n").unwrap() - 48.3).abs() < 0.05);
    assert_eq!(parse_temp("garbage"), None);
    assert_eq!(parse_throttled("0x0\n"), Some(0));
    assert_eq!(parse_throttled("0x50005"), Some(0x50005));
    assert_eq!(parse_throttled("327685"), Some(327685));
    assert_eq!(parse_throttled("0xzz"), None);
    assert_eq!(parse_throttled(""), None);
}

#[test]
fn maneuver_label_examples() {
    assert_eq!(maneuver_label(7), "turn left");
    assert_eq!(maneuver_label(30), "roundabout enter");
    assert_eq!(maneuver_label(31), "roundabout exit");
    assert_eq!(maneuver_label(50), "ferry train right");
    assert_eq!(maneuver_label(51), "?");
    assert_eq!(maneuver_label(-1), "?");
}

#[test]
fn throttled_words_decode() {
    assert_eq!(throttled_words(0), "none");
    // The hwmon driver clears the sticky bits at each 2 s poll, so they say "in the last 2 s", not "since boot".
    assert_eq!(throttled_words(0x50005), "under-voltage now, throttled now, under-voltage in the last 2 s, throttled in the last 2 s");
    assert_eq!(throttled_words(1 << 20), "none"); // bits not decoded
}

#[test]
fn snapshot_with_missing_sysfs_shows_na() {
    let d = snapshot(&sources(temp_root("missing")));
    assert!(d.temp.contains("n/a"));
    assert!(d.throttled.contains("n/a"));
    assert!(d.boot.contains("n/a"), "{}", d.boot);
}

#[test]
fn snapshot_reads_sysfs() {
    let root = temp_root("sysfs");
    let (t, f) = (root.join("sys/class/thermal/thermal_zone0"), root.join("sys/class/hwmon/hwmon0"));
    std::fs::create_dir_all(&t).unwrap();
    std::fs::create_dir_all(&f).unwrap();
    std::fs::write(t.join("temp"), "48312\n").unwrap();
    std::fs::write(f.join("name"), "rpi_volt\n").unwrap();
    std::fs::write(f.join("in0_lcrit_alarm"), "1\n").unwrap();
    std::fs::create_dir_all(root.join("proc")).unwrap();
    std::fs::write(root.join("proc/uptime"), "3723.10 1.00\n").unwrap();
    std::fs::write(root.join("proc/meminfo"), "MemTotal:  3885056 kB\nMemAvailable: 626688 kB\n").unwrap();
    let d = snapshot(&sources(root));
    assert!(d.temp.contains("48.3"), "{}", d.temp);
    assert!(d.throttled.contains("under-voltage in the last 2 s"), "{}", d.throttled);
    // The health block (health::Health::lines), in the page's left column.
    assert!(d.health.starts_with("health: up 1:02:03, memory 612/3794 MB free, watchdog "), "{}", d.health);
    assert!(d.info().contains("\nrestarts: process "), "{}", d.info());
}

/// S-M3: the flags come from the kernel's hwmon driver, which polls the firmware itself: our patch's `throttled`
/// attribute, never the firmware mailbox (OneAuto has no /dev/vcio). An unpatched kernel has only the alarm.
#[test]
fn throttled_reads_the_kernels_flags() {
    let root = temp_root("hwmon-flags");
    let (other, f) = (root.join("sys/class/hwmon/hwmon0"), root.join("sys/class/hwmon/hwmon1"));
    std::fs::create_dir_all(&other).unwrap();
    std::fs::create_dir_all(&f).unwrap();
    std::fs::write(other.join("name"), "cpu_thermal\n").unwrap();
    std::fs::write(other.join("throttled"), "0x1\n").unwrap();
    std::fs::write(f.join("name"), "rpi_volt\n").unwrap();
    std::fs::write(f.join("in0_lcrit_alarm"), "1\n").unwrap();
    std::fs::write(f.join("throttled"), "0x50005\n").unwrap();
    assert_eq!(read_throttled(&root), Some((0x50005, true)));
    assert_eq!(throttled_line(&root), "throttled: 0x50005 under-voltage now, throttled now, under-voltage in the last 2 s, throttled in the last 2 s");
    std::fs::write(f.join("throttled"), "0\n").unwrap();
    assert_eq!(throttled_line(&root), "throttled: 0x0 none");
    std::fs::write(f.join("throttled"), "junk\n").unwrap();
    assert_eq!(read_throttled(&root), Some((1 << 16, false)), "a bad value: the alarm instead");
}

#[test]
fn throttled_falls_back_to_hwmon() {
    let root = temp_root("hwmon");
    let f = root.join("sys/class/hwmon/hwmon0");
    std::fs::create_dir_all(&f).unwrap();
    std::fs::write(f.join("name"), "rpi_volt\n").unwrap();
    std::fs::write(f.join("in0_lcrit_alarm"), "0\n").unwrap();
    assert_eq!(read_throttled(&root), Some((0, false)));
    assert_eq!(throttled_line(&root), "throttled: ok (under-voltage only)");
    std::fs::write(f.join("in0_lcrit_alarm"), "1\n").unwrap();
    assert_eq!(throttled_line(&root), "throttled: under-voltage in the last 2 s (under-voltage only)");
}

#[test]
fn throttled_na_without_sources() {
    let root = temp_root("nosrc");
    std::fs::create_dir_all(root.join("sys/class/hwmon/hwmon0")).unwrap();
    std::fs::write(root.join("sys/class/hwmon/hwmon0/name"), "cpu_thermal\n").unwrap();
    assert_eq!(throttled_line(&root), "throttled: n/a");
}

/// Plain values on the page, None fields left out (no Rust `Some(`/`None`).
fn no_debug_text(d: &Diag) {
    for line in d.info().lines().chain(d.log.lines()) {
        assert!(!line.contains("Some(") && !line.contains("None"), "{line:?}");
    }
}

#[test]
fn snapshot_shows_metadata_and_g2() {
    let mut s = sources(temp_root("meta"));
    s.metadata.apply_nav(NavUpdate {
        next_turn: Some(NextTurn { road: "Elm Street".into(), turn_type: Some(7), ..Default::default() }),
        state: Some(RouteState { maneuver: Some(8), ..Default::default() }),
        ..Default::default()
    });
    s.metadata.apply_media(MediaUpdate {
        playback: Some(Playback { state: Some(2), source: Some("Spotify".into()), ..Default::default() }),
        track: Some(Track { song: Some("Blue Monday".into()), artist: Some("New Order".into()), ..Default::default() }),
    });
    s.video = Arc::new(Mutex::new(VideoDiag { mode: "1920x1080@60".into(), last_minute: "shown 3593 repeats 2 drops 8 idle 400 (0.28% bad)".into() }));
    s.ring.push("a log line");
    let d = snapshot(&s);
    assert_eq!(d.nav, "nav: no status\n0x8004 turn: Elm Street, on-ramp (7)\n0x8006 turn right (8)");
    assert_eq!(d.media, "media: playing, Spotify\ntrack: Blue Monday / New Order");
    assert!(d.g2.contains("0.28% bad"), "{}", d.g2);
    assert!(d.mode.contains("1920x1080@60"));
    assert_eq!(d.audio, "audio: n/a", "no device opened in this process");
    assert_eq!(d.log, "a log line");
    no_debug_text(&d);

    // Every field: words for the enums, units on the distances, m:ss for the position.
    s.metadata.apply_nav(NavUpdate {
        guidance: Some(true),
        status: Some(1),
        next_turn: Some(NextTurn { road: "Elm Street".into(), side: Some(2), turn_type: Some(4), roundabout_exit: None, image_len: Some(2210) }),
        turn_distance: Some(TurnDistance { distance_m: 250, time_s: 18, display_e3: Some(250_000), unit: Some(1) }),
        state: Some(RouteState { maneuver: Some(7), roundabout_exit: Some(2), road: Some("Elm Street".into()), destination: Some("10th Ave".into()), ..Default::default() }),
        position: Some(CurrentPosition { distance_m: Some(250), display_distance: Some("250 m".into()), unit: Some(1), time_s: Some(18), eta: Some("09:42".into()), ..Default::default() }),
    });
    s.metadata.apply_media(MediaUpdate {
        playback: Some(Playback { state: Some(3), source: Some("Spotify".into()), position_s: Some(83), ..Default::default() }),
        track: Some(Track { song: Some("Blue Monday".into()), album: Some("Power, Corruption & Lies".into()), ..Default::default() }),
    });
    let d = snapshot(&s);
    let nav = [
        "nav: guidance on, active",
        "0x8004 turn: Elm Street, turn (4), right",
        "0x8005 250 m, 18 s, shown 250000 m (e3)",
        "0x8006 turn left (7), exit 2, Elm Street \u{2192} 10th Ave",
        "0x8007 250 m, 18 s, ETA 09:42",
    ];
    assert_eq!(d.nav, nav.join("\n"));
    assert_eq!(d.media, "media: paused, Spotify, 1:23\ntrack: Blue Monday / Power, Corruption & Lies");
    no_debug_text(&d);
    // Unknown enum values show as numbers.
    s.metadata.apply_nav(NavUpdate { status: Some(9), next_turn: Some(NextTurn { road: "X".into(), side: Some(5), turn_type: Some(15), ..Default::default() }), ..Default::default() });
    s.metadata.apply_media(MediaUpdate { playback: Some(Playback { state: Some(7), ..Default::default() }), track: None });
    let d = snapshot(&s);
    assert!(d.nav.starts_with("nav: guidance on, status 9\n0x8004 turn: X, type 15, side 5\n"), "{}", d.nav);
    assert!(d.media.starts_with("media: state 7\n"), "{}", d.media);
    no_debug_text(&d);
}

/// The page's log column: the time, W or E for a warning or an error (nothing for info), the target only
/// when it is not OneAuto's own, then the message. The ring keeps the full lines.
#[test]
fn log_lines_are_compact() {
    let s = sources(temp_root("log"));
    let lines = [
        "[2026-11-28T09:14:02Z INFO  oneauto::display::run] first frame on screen 2.95s after boot",
        "[2026-11-28T09:14:03Z INFO  oneauto] settings loaded in 1 ms",
        "[2026-11-28T09:14:04Z WARN  oneauto::display::mode] display: no 60 Hz 1280x720 mode",
        "[2026-11-28T09:14:05Z ERROR oneauto::panics] audio thread panicked: boom at src/a.rs:1:2",
        "[2026-11-28T09:14:06Z INFO  aa_transport::usb] 1:4 (22d9:2765) speaks AOAP v2",
        "[2026-11-28T09:14:07Z WARN  aa_transport::usb] gone",
        "not a log line",
    ];
    lines.iter().for_each(|l| s.ring.push(l));
    let d = snapshot(&s);
    let want = [
        "09:14:02 first frame on screen 2.95s after boot",
        "09:14:03 settings loaded in 1 ms",
        "09:14:04 W display: no 60 Hz 1280x720 mode",
        "09:14:05 E audio thread panicked: boom at src/a.rs:1:2",
        "09:14:06 aa_transport: 1:4 (22d9:2765) speaks AOAP v2",
        "09:14:07 W aa_transport: gone",
        "not a log line",
    ];
    assert_eq!(d.log, want.join("\n"));
    assert_eq!(s.ring.tail(1), ["not a log line"]);
    assert_eq!(s.ring.tail(7)[0], lines[0], "the ring keeps the full line");
}

#[test]
fn next_turn_label_examples() {
    assert_eq!(next_turn_label(7), "on-ramp");
    assert_eq!(next_turn_label(4), "turn");
    assert_eq!(next_turn_label(11), "roundabout enter");
    assert_eq!(next_turn_label(14), "straight");
    assert_eq!(next_turn_label(19), "destination");
    assert_eq!(next_turn_label(15), "?");
}

/// The snapshot (and so the sysfs reads) is built by the helper thread, and only while the page is shown.
#[test]
fn helper_builds_snapshots_only_while_active() {
    use std::sync::atomic::Ordering::Relaxed;
    let s = sources(temp_root("helper"));
    spawn_helper(s.clone());
    std::thread::sleep(std::time::Duration::from_millis(350));
    assert_eq!(s.version.load(Relaxed), 0, "idle while the page is not shown");
    s.active.store(true, Relaxed);
    std::thread::sleep(std::time::Duration::from_millis(350));
    assert!(s.version.load(Relaxed) >= 1);
    assert!(s.latest.lock().unwrap().boot.starts_with("boot:"));
}

/// The page's log tail shows a log file that cannot be opened: the writer starts after the global
/// logger is installed, so its error is not lost (the only test here that installs it).
#[test]
fn log_file_that_cannot_open_reaches_the_ring() {
    let path = temp_root("nolog").join("no/such/dir/oneauto.log");
    let ring = oneauto::logging::init(Some(path.clone()));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let want = format!("log file {}: ", path.display());
    // B-L1: it says so once, and tries the file again later.
    while !ring.tail(10).iter().any(|l| l.contains(&want) && l.contains("; logging to stderr only; trying the file again every")) {
        assert!(std::time::Instant::now() < deadline, "{:?}", ring.tail(10));
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[test]
fn snapshot_shows_the_dev_image_address() {
    // The dev image's Wi-Fi helper writes run/oneauto-ip (buildroot/board/oneauto/oneauto-wifi); the car has none.
    let root = temp_root("ip");
    let d = snapshot(&sources(root.clone()));
    assert_eq!(d.net, "");
    assert!(!d.info().contains("ip:") && !d.info().contains("\n\n"), "{}", d.info());
    std::fs::create_dir_all(root.join("run")).unwrap();
    std::fs::write(root.join("run/oneauto-ip"), "wlan0 192.168.1.23\n").unwrap();
    let d = snapshot(&sources(root));
    assert_eq!(d.net, "ip: wlan0 192.168.1.23");
    assert!(d.info().contains("\nip: wlan0 192.168.1.23"), "{}", d.info());
}

#[test]
fn snapshot_shows_the_wifi_status() {
    // R104: oneauto-wifi's one-line status, under the address; none without it (the car, or no wifi.txt yet).
    let root = temp_root("wifi");
    assert_eq!(snapshot(&sources(root.clone())).wifi, "");
    std::fs::create_dir_all(root.join("run")).unwrap();
    std::fs::write(root.join("run/oneauto-wifi-status"), "wrong password\n").unwrap();
    let d = snapshot(&sources(root.clone()));
    assert_eq!(d.wifi, "wifi: wrong password");
    std::fs::write(root.join("run/oneauto-ip"), "wlan0 192.168.1.23\n").unwrap();
    std::fs::write(root.join("run/oneauto-wifi-status"), "connected 192.168.1.23\n").unwrap();
    let d = snapshot(&sources(root));
    assert!(d.info().contains("ip: wlan0 192.168.1.23\nwifi: connected 192.168.1.23"), "{}", d.info());
}

#[test]
fn snapshot_shows_power_and_clock() {
    // The power thread's two lines (power::PowerView::line), as they are.
    let src = sources(temp_root("power"));
    assert_eq!(snapshot(&src).power, "");
    src.power.set(oneauto::power::PowerView { line: "power: ignition on (sim), running\nclock: 14:05 Asia/Kolkata, unverified (saved)".into(), ..Default::default() });
    let d = snapshot(&src);
    assert!(d.info().contains("power: ignition on (sim), running\nclock: 14:05 Asia/Kolkata"), "{}", d.info());
}
