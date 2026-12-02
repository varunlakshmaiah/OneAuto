// SPDX-License-Identifier: GPL-3.0-or-later
//! The diagnostics page's data (R44, spec 7.5, 7.8b, 7.11): boot times, display mode, the last G2
//! minute, the audio output, temperature, throttling, navigation, media and the log's tail, as text for the page.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::boot::since_boot;
use crate::logging::LogRing;
use crate::metadata::Metadata;
use crate::panics::restarting;

pub(crate) const TEMP_PATH: &str = "sys/class/thermal/thermal_zone0/temp";
/// The dev image's address, "wlan0 192.168.1.23", written by its Wi-Fi helper (buildroot/board/oneauto/oneauto-wifi).
const IP_PATH: &str = "run/oneauto-ip";
/// The dev image's Wi-Fi status (R104), such as "scanning" or "wrong password", from the same helper.
const WIFI_PATH: &str = "run/oneauto-wifi-status";
/// Log lines shown, newest at the bottom; the page wraps each and drops the oldest that do not
/// fit. A line is cut at LOG_CHARS (about four wrapped lines at 800 px), so one cannot fill the column.
const LOG_LINES: usize = 30;
const LOG_CHARS: usize = 240;
/// A line built from the phone's strings is cut here: the page wraps it, to two lines at most.
const INFO_CHARS: usize = 100;

/// Time since boot of three events, in ms + 1 (0: not yet). Cheap to clone; the first mark stays.
#[derive(Clone, Default)]
pub struct BootTimes {
    pub started: Arc<AtomicU64>,
    pub first_frame: Arc<AtomicU64>,
    pub phone_connected: Arc<AtomicU64>,
}

impl BootTimes {
    /// Records now (since boot) in `slot`, unless it already has a time or the uptime is unknown.
    pub fn mark(slot: &AtomicU64) {
        if let Some(t) = since_boot() {
            let _ = slot.compare_exchange(0, t.as_millis() as u64 + 1, Relaxed, Relaxed);
        }
    }

    fn show(slot: &AtomicU64) -> String {
        match slot.load(Relaxed) {
            0 => "n/a".to_string(),
            ms => format!("{:.2}s", (ms - 1) as f64 / 1000.0),
        }
    }
}

/// What the display thread tells the page.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct VideoDiag {
    /// The open display's size, "WIDTHxHEIGHT"; empty before one opened.
    pub mode: String,
    /// The last G2 line without its "video: " prefix.
    pub last_minute: String,
}

/// Everything `snapshot` reads. `sysfs_root` is "/" in production and a temp dir in tests.
#[derive(Clone)]
pub struct DiagSources {
    pub boot: BootTimes,
    pub ring: LogRing,
    pub metadata: Metadata,
    pub video: Arc<Mutex<VideoDiag>>,
    pub sysfs_root: PathBuf,
    /// Set by the display thread while the page is shown; the helper builds snapshots only then.
    pub active: Arc<AtomicBool>,
    /// The helper's latest snapshot, and a counter that grows with each one.
    pub latest: Arc<Mutex<Diag>>,
    pub version: Arc<AtomicU64>,
    /// Set by the session loop at each head-unit certificate load, one of the `CERT_` values; Home says so (R88).
    pub cert: Arc<AtomicU8>,
    /// The power thread's view (docs/design/power-clock.md): its lines here; the dim and the banner for the display thread.
    pub power: crate::power::PowerShared,
}

/// `DiagSources::cert`: the certificate and key loaded, did not (missing or invalid), or do not match.
pub const CERT_OK: u8 = 0;
pub const CERT_BAD: u8 = 1;
pub const CERT_MISMATCH: u8 = 2;

impl DiagSources {
    pub fn new(ring: LogRing, metadata: Metadata, sysfs_root: PathBuf) -> Self {
        Self { boot: BootTimes::default(), ring, metadata, video: Arc::default(), sysfs_root, active: Arc::default(), latest: Arc::default(), version: Arc::default(), cert: Arc::default(), power: Default::default() }
    }
}

/// The page's text, each field already formatted (lines separated by `\n`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Diag {
    pub boot: String,
    pub mode: String,
    /// The audio output (R97), as the audio thread last opened it.
    pub audio: String,
    pub g2: String,
    pub temp: String,
    pub throttled: String,
    pub nav: String,
    pub media: String,
    /// "ip: wlan0 192.168.1.23" on the dev image once it has one; empty otherwise, and then not shown.
    pub net: String,
    /// "wifi: scanning" and so on, on the dev image with wifi.txt; empty otherwise, and then not shown.
    pub wifi: String,
    /// The health model's lines (health::Health::lines): uptime, memory, the watchdog, the counts, the tiers.
    pub health: String,
    /// The power and clock lines; empty until the power thread's first pass (tier 2).
    pub power: String,
    /// drive: the sensor process's self-test lines (vehicle::drive::sensor_lines).
    pub sensors: String,
    pub log: String,
}

impl Diag {
    /// The left column: everything but the log.
    pub fn info(&self) -> String {
        [&self.boot, &self.mode, &self.audio, &self.g2, &self.temp, &self.throttled, &self.power, &self.sensors, &self.health, &self.net, &self.wifi, &self.nav, &self.media].into_iter().filter(|s| !s.is_empty()).map(String::as_str).collect::<Vec<_>>().join("\n")
    }
}

/// The helper thread: builds a snapshot about once a second while `active`, so the display thread
/// never reads sysfs.
/// A panic restarts it after 1 s: the snapshot formats strings the phone sent.
pub fn spawn_helper(src: DiagSources) {
    let run = move || {
        restarting("diagnostics", || {
            let mut last: Option<Instant> = None;
            loop {
                std::thread::sleep(Duration::from_millis(100));
                if !src.active.load(Relaxed) {
                    last = None; // a fresh snapshot as soon as the page is shown again
                } else if last.is_none_or(|t| t.elapsed() >= Duration::from_secs(1)) {
                    last = Some(Instant::now());
                    *src.latest.lock().unwrap_or_else(PoisonError::into_inner) = snapshot(&src);
                    src.version.fetch_add(1, Relaxed);
                }
            }
        })
    };
    std::thread::Builder::new().name("diagnostics".into()).spawn(run).expect("start the diagnostics thread");
}

/// "48312" (millidegrees C, as the thermal zone prints it) is 48.3.
pub fn parse_temp(s: &str) -> Option<f32> {
    s.trim().parse::<i32>().ok().map(|m| m as f32 / 1000.0)
}

/// The firmware's flags, "0x50005" or decimal.
pub fn parse_throttled(s: &str) -> Option<u32> {
    let s = s.trim();
    match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Some(h) => u32::from_str_radix(h, 16).ok(),
        None => s.parse().ok(),
    }
}

/// The main bits of the flags: 0 to 3 are now, 16 to 19 have happened since the hwmon driver's last poll, which
/// clears them every 2 s.
pub fn throttled_words(flags: u32) -> String {
    const BITS: [(u32, &str); 8] = [
        (0, "under-voltage now"),
        (1, "freq capped now"),
        (2, "throttled now"),
        (3, "soft temp limit now"),
        (16, "under-voltage in the last 2 s"),
        (17, "freq capped in the last 2 s"),
        (18, "throttled in the last 2 s"),
        (19, "soft temp limit in the last 2 s"),
    ];
    let words: Vec<&str> = BITS.iter().filter(|(b, _)| flags >> b & 1 == 1).map(|&(_, w)| w).collect();
    if words.is_empty() { "none".to_string() } else { words.join(", ") }
}

/// The 0x8004 next-turn type's name (m3-protocol 3.3: its own enum, not the maneuver one).
pub fn next_turn_label(t: i32) -> &'static str {
    match t {
        0 => "unknown",
        1 => "depart",
        2 => "name change",
        3 => "slight turn",
        4 => "turn",
        5 => "sharp turn",
        6 => "U-turn",
        7 => "on-ramp",
        8 => "off-ramp",
        9 => "fork",
        10 => "merge",
        11 => "roundabout enter",
        12 => "roundabout exit",
        13 => "roundabout enter and exit",
        14 => "straight",
        16 => "ferry boat",
        17 => "ferry train",
        19 => "destination",
        _ => "?",
    }
}

/// The maneuver type's name (m3-protocol 3.3 and 8; 30 and 31 from aasdk, 43 to 50 from LIVI).
pub fn maneuver_label(t: i32) -> &'static str {
    const RAMP_ON: [&str; 8] = ["on-ramp slight left", "on-ramp slight right", "on-ramp left", "on-ramp right", "on-ramp sharp left", "on-ramp sharp right", "on-ramp U-turn left", "on-ramp U-turn right"];
    match t {
        0 => "unknown",
        1 => "depart",
        2 => "name change",
        3 => "keep left",
        4 => "keep right",
        5 => "slight left",
        6 => "slight right",
        7 => "turn left",
        8 => "turn right",
        9 => "sharp left",
        10 => "sharp right",
        11 => "U-turn left",
        12 => "U-turn right",
        13..=20 => RAMP_ON[(t - 13) as usize],
        21 => "off-ramp slight left",
        22 => "off-ramp slight right",
        23 => "off-ramp left",
        24 => "off-ramp right",
        25 => "fork left",
        26 => "fork right",
        27 => "merge left",
        28 => "merge right",
        29 => "merge",
        30 => "roundabout enter",
        31 => "roundabout exit",
        // 32 to 35 and 43 to 50: unverified against LIVI
        32 => "roundabout cw",
        33 => "roundabout cw angle",
        34 => "roundabout ccw",
        35 => "roundabout ccw angle",
        36 => "straight",
        37 => "ferry boat",
        38 => "ferry train",
        39 => "destination",
        40 => "destination straight",
        41 => "destination left",
        42 => "destination right",
        43 => "roundabout enter cw",
        44 => "roundabout exit cw",
        45 => "roundabout enter ccw",
        46 => "roundabout exit ccw",
        47 => "ferry boat left",
        48 => "ferry boat right",
        49 => "ferry train left",
        50 => "ferry train right",
        _ => "?",
    }
}

fn clip(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// "turn (4)", or "type 15" for a value the label does not know.
fn named(t: i32, label: fn(i32) -> &'static str) -> String {
    match label(t) {
        "?" => format!("type {t}"),
        l => format!("{l} ({t})"),
    }
}

/// An enum's word (m3-protocol 3.3, 4.2), or "<what> <n>" for a value not in `words`.
fn word(v: i32, words: &[(i32, &str)], what: &str) -> String {
    words.iter().find(|w| w.0 == v).map_or_else(|| format!("{what} {v}"), |w| w.1.to_string())
}

/// The distance unit's symbol, with a leading space (m3-protocol 3.3).
fn unit(u: Option<i32>) -> String {
    match u {
        None | Some(0) => String::new(),
        Some(1) => " m".into(),
        Some(2 | 3) => " km".into(),
        Some(4 | 5) => " mi".into(),
        Some(6) => " ft".into(),
        Some(7) => " yd".into(),
        Some(n) => format!(" unit {n}"),
    }
}

/// The parts present, joined with ", ".
fn join(parts: impl IntoIterator<Item = Option<String>>) -> String {
    parts.into_iter().flatten().collect::<Vec<_>>().join(", ")
}

fn nav_text(n: &aa_channels::NavUpdate) -> String {
    const STATUS: [(i32, &str); 4] = [(0, "unavailable"), (1, "active"), (2, "inactive"), (3, "rerouting")];
    let head = join([n.guidance.map(|g| format!("guidance {}", if g { "on" } else { "off" })), n.status.map(|s| word(s, &STATUS, "status"))]);
    let mut l = vec![format!("nav: {}", if head.is_empty() { "no status" } else { head.as_str() })];
    let exit = |e: Option<i32>| e.map(|e| format!("exit {e}"));
    if let Some(t) = &n.next_turn {
        let side = t.side.filter(|&s| s != 3).map(|s| word(s, &[(1, "left"), (2, "right")], "side"));
        let road = Some(t.road.clone()).filter(|r| !r.is_empty());
        l.push(format!("0x8004 turn: {}", join([road, t.turn_type.map(|t| named(t, next_turn_label)), side, exit(t.roundabout_exit)])));
    }
    if let Some(d) = &n.turn_distance {
        let shown = d.display_e3.map(|v| format!("shown {v}{} (e3)", unit(d.unit)));
        l.push(format!("0x8005 {}", join([Some(format!("{} m", d.distance_m)), Some(format!("{} s", d.time_s)), shown])));
    }
    if let Some(s) = &n.state {
        let to = s.destination.as_ref().map_or(String::new(), |d| format!(" \u{2192} {d}"));
        l.push(format!("0x8006 {}{to}", join([s.maneuver.map(|t| named(t, maneuver_label)), exit(s.roundabout_exit), s.road.clone()])));
    }
    if let Some(p) = &n.position {
        let distance = p.display_distance.clone().or(p.distance_m.map(|m| format!("{m} m")));
        l.push(format!("0x8007 {}", join([distance, p.time_s.map(|t| format!("{t} s")), p.eta.as_ref().map(|e| format!("ETA {e}"))])));
    }
    l.iter().map(|s| clip(s, INFO_CHARS)).collect::<Vec<_>>().join("\n")
}

fn media_text(m: &aa_channels::MediaUpdate) -> String {
    const STATE: [(i32, &str); 3] = [(1, "stopped"), (2, "playing"), (3, "paused")];
    let mut l = Vec::new();
    match &m.playback {
        Some(p) => {
            let at = p.position_s.map(|s| format!("{}:{:02}", s / 60, s % 60));
            let head = join([p.state.map(|s| word(s, &STATE, "state")), p.source.clone(), at]);
            l.push(format!("media: {}", if head.is_empty() { "no status" } else { head.as_str() }));
        }
        None => l.push("media: no status".to_string()),
    }
    if let Some(t) = &m.track {
        let parts: Vec<&str> = [&t.song, &t.artist, &t.album].into_iter().flatten().map(String::as_str).collect();
        l.push(format!("track: {}", parts.join(" / ")));
    }
    l.iter().map(|s| clip(s, INFO_CHARS)).collect::<Vec<_>>().join("\n")
}

/// `[2026-11-28T09:14:01Z WARN  aa_transport::usb] text` is `09:14:01 W aa_transport: text`: the time, W or E
/// for a warning or an error (D and T for debug and trace, nothing for info), and the target's crate only
/// when it is not OneAuto. Anything else is shown as it is.
pub fn compact_log_line(line: &str) -> String {
    let parsed = line.strip_prefix('[').and_then(|l| l.split_once("] ")).and_then(|(head, msg)| {
        let mut f = head.split_whitespace();
        let (stamp, level, target) = (f.next()?, f.next()?, f.next()?);
        Some((stamp.get(11..19)?, level, target, msg))
    });
    let Some((time, level, target, msg)) = parsed else { return line.to_string() };
    let mark = match level {
        "WARN" => "W ",
        "ERROR" => "E ",
        "DEBUG" => "D ",
        "TRACE" => "T ",
        _ => "",
    };
    let from = target.split("::").next().filter(|&c| c != "oneauto").map_or(String::new(), |c| format!("{c}: "));
    format!("{time} {mark}{from}{msg}")
}

/// R80, S-M3: the firmware's throttling flags as the kernel's hwmon driver (`rpi_volt`) last polled them, every 2 s:
/// the board's kernel patch shows them all as `throttled` (true), an unpatched kernel only its under-voltage alarm,
/// the sticky bit 16 (false). No firmware mailbox: OneAuto has no /dev/vcio. `root` is "/" on the Pi.
pub fn read_throttled(root: &std::path::Path) -> Option<(u32, bool)> {
    let read = |p: std::path::PathBuf| std::fs::read_to_string(p).ok();
    let dir = std::fs::read_dir(root.join("sys/class/hwmon")).ok()?.flatten().map(|e| e.path()).find(|d| read(d.join("name")).is_some_and(|n| n.trim() == "rpi_volt"))?;
    if let Some(f) = read(dir.join("throttled")).as_deref().and_then(parse_throttled) {
        return Some((f, true));
    }
    Some((if read(dir.join("in0_lcrit_alarm"))?.trim() == "1" { 1 << 16 } else { 0 }, false))
}

/// The Diagnostics page's line.
pub fn throttled_line(root: &std::path::Path) -> String {
    match read_throttled(root) {
        Some((f, true)) => format!("throttled: {f:#x} {}", throttled_words(f)),
        Some((f, false)) => format!("throttled: {} (under-voltage only)", if f == 0 { "ok" } else { "under-voltage in the last 2 s" }),
        None => "throttled: n/a".into(),
    }
}

/// The current values. Reads a few small sysfs files: call it about once a second.
pub fn snapshot(src: &DiagSources) -> Diag {
    let read = |p: &str| std::fs::read_to_string(src.sysfs_root.join(p)).ok();
    let video = src.video.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let b = &src.boot;
    let m = src.metadata.snapshot();
    let or_na = |s: &str| if s.is_empty() { "n/a".to_string() } else { s.to_string() };
    let health = crate::health::snapshot(&src.sysfs_root);
    Diag {
        boot: format!("boot: start {} frame {} phone {}", BootTimes::show(&b.started), BootTimes::show(&b.first_frame), BootTimes::show(&b.phone_connected)),
        mode: format!("display: {}", or_na(&video.mode)),
        audio: Some(crate::audio::out::status_line()).filter(|l| !l.is_empty()).unwrap_or_else(|| "audio: n/a".into()),
        g2: format!("G2: {}", or_na(&video.last_minute)),
        temp: health.temp_c.map_or("temp: n/a".into(), |t| { let u = crate::units::cur(); format!("temp: {:.1} {}", u.temp(f64::from(t)), u.temp_unit().trim_start_matches('°')) }),
        throttled: health.throttled.clone(),
        health: health.lines(),
        power: src.power.get().line,
        sensors: String::new(), // the display thread's, from the Drive model
        nav: nav_text(&m.nav),
        media: media_text(&m.media),
        net: read(IP_PATH).map(|s| clip(s.trim(), INFO_CHARS)).filter(|s| !s.is_empty()).map_or(String::new(), |s| format!("ip: {s}")),
        wifi: read(WIFI_PATH).map(|s| clip(s.lines().next().unwrap_or("").trim(), INFO_CHARS)).filter(|s| !s.is_empty()).map_or(String::new(), |s| format!("wifi: {s}")),
        log: src.ring.tail(LOG_LINES).iter().map(|l| clip(&compact_log_line(l), LOG_CHARS)).collect::<Vec<_>>().join("\n"),
    }
}
