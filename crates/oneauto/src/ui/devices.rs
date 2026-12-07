// SPDX-License-Identifier: GPL-3.0-or-later
//! devices: Settings › Vehicle › Devices (load tier 3: nothing here runs until the page opens). One row a kind of
//! device OneAuto supports, with its state and why; Detect hardware, the wizard that probes each in turn and adds what
//! it found; and each device's panel: its live values, its settings and its calibration. Pure: the display thread
//! fills `Info`, the page's rows come from it and the settings, and each row says what a tap does (`Go`).
//!
//! The probes themselves are the sensor process's (oneauto-sensors' `detect`, reads alone) and the OBD broker's
//! (only the standard identification once an adapter is added); root's oneauto-power brings up what needs root (the
//! clock module's driver, the GNSS UART, the GPIO pins) from the settings OneAuto writes (`vehicle::hw_line`).

use std::time::{Duration, Instant};

use oneauto_sensors::chan::Chan;

use crate::settings::{Analog, DriveChange, SettingChange, Settings};
use crate::vehicle::drive::DriveCmd;

/// Each kind: its id (the settings' and the sensor process's), its name, and what the wizard says while it looks.
pub const KINDS: [(&str, &str, &str); 20] = [
    ("obd", "OBD-II adapter", "an OBD-II adapter"),
    ("imu", "Motion sensor", "a motion sensor"),
    ("gnss", "GNSS receiver", "a GNSS receiver"),
    ("temp", "Temperature probes", "temperature probes"),
    ("tpms", "Tyre sensors (RTL-SDR)", "an RTL-SDR for the tyre sensors"),
    ("rtc", "Clock module", "a clock module"),
    ("power", "Ignition and power latch", "the ignition input"),
    ("body", "Reverse and lights inputs", "the reverse and lights inputs"),
    ("sound", "Sound devices", "sound cards"),
    ("knob", "Control knob or keypad", "a knob or keypad"),
    ("adc", "Analogue inputs (ADS1115)", "an ADS1115"),
    // f-install: the reverse camera (oneauto-camera): a USB camera or composite-video capture stick, or the test pattern.
    ("camera", "Reverse camera", "a camera"),
    // The dashcam: the same cameras (a CSI one too) and the drive labelled OneAutoCam; set up on its panel.
    ("dashcam", "Dashcam", "a dashcam camera and drive"),
    // f-install: the display itself: touch calibration, night by the clock.
    ("screen", "Display and touch", "the display"),
    // vehnet (ui::vehnet): the CAN interfaces, the maintainer's sensor bus and the canbox.
    ("can", "CAN interfaces", "CAN interfaces"),
    ("sensorbus", "Sensor bus nodes", "sensor-bus nodes"),
    ("canbox", "Canbox (steering keys, doors)", "a canbox"),
    // f-mesh: the Meshtastic LoRa board (the Messages app); set up on its page.
    ("mesh", "Mesh radio (Meshtastic)", "a mesh radio board"),
    // The monitor's own brightness (DDC/CI) and power (CEC) over its HDMI cable, through the display helper.
    ("hdmi", "HDMI display control", "an HDMI monitor that takes DDC/CI or CEC"),
    // Vehicle parts (ui::parts): a fan on a GPIO and a WS2812 LED ring on SPI0; the knob's second one is on the knob's panel.
    ("parts", "Fan and LED ring", "a fan or an LED ring"),
];

/// How long the wizard waits for the sensor process's answers (GNSS listens at three speeds on each port).
pub const DETECT_FOR: Duration = Duration::from_secs(30);

/// What the display thread gathers for the page, about twice a second while it is shown.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Info {
    /// Each sensor loop's state and line (oneauto-sensors), and Detect's answers: found, and the sentence.
    pub sensors: Vec<(String, String, String)>,
    pub found: Vec<(String, bool, String)>,
    /// The sensor process's last `@detect` came at.
    pub detect_done: Option<Instant>,
    /// The link to the sensor process, in words.
    pub link: String,
    /// Fresh values by channel.
    pub values: Vec<(Chan, f64)>,
    /// The ADS1115's inputs in volts, before the maintainer's scale.
    pub volts: [Option<f64>; 4],
    /// DS18B20s heard: id and °C.
    pub probes: Vec<(String, f64)>,
    /// Tyre sensors heard: id, kPa, °C, seconds ago.
    pub heard: Vec<(String, f64, Option<f64>, u64)>,
    /// The IMU's calibration, in words, and the forward axis chosen.
    pub cal: String,
    pub axis: String,
    /// OBD: the status line, the supported values of all, live, the USB serial ports, the trip's fuel.
    pub obd: String,
    pub obd_supported: (usize, usize),
    pub obd_live: bool,
    pub ports: Vec<String>,
    pub trip_fuel_l: f64,
    /// Sound: the cards for output and the microphone; the knob: the input devices seen.
    pub outputs: Vec<String>,
    pub mics: Vec<String>,
    pub knobs: Vec<String>,
    /// What set the clock (root's /run/oneauto-clock): rtc, network, gnss, saved or none.
    pub clock: String,
    /// f-install: the V4L2 nodes that can capture (sysfs, oneauto_camera::capture_devices): path and name.
    pub cameras: Vec<(String, String)>,
    /// A CSI camera (the Unicam node is in sysfs) and the dashcam drive (labelled OneAutoCam) are there.
    pub csi: bool,
    pub dash_drive: bool,
    /// f-install: the display's mode as opened ("1024x600@60").
    pub display: String,
    /// Today's sunrise and sunset in local minutes at the last known position; `None` without one, or where the sun does not set.
    pub sun: Option<(u32, u32)>,
    /// vehnet: the CAN process's model; the gear ratios learnt (each cluster: ratio and samples) and the proposal.
    pub can: crate::vehicle::can::Model,
    pub gears: (Vec<(f64, usize)>, Option<Vec<f64>>),
    /// f-mesh: the mesh radio's Detect answer, from the Messages page's process; `None` before the page is opened.
    pub mesh: Option<(bool, String)>,
    /// What the HDMI monitor answered to the display helper's last look; `None` before any.
    pub hdmi: Option<oneauto_screen::hdmi::Caps>,
    /// f-radio: the radio's health (the noise floor by frequency: MHz, dBFS a bin), its simulator, its link.
    pub radio_noise: Vec<(u32, f32)>,
    pub radio_sim: bool,
    pub radio_link: String,
    /// Vehicle parts: the Bluetooth OBD adapter, BLE tyre sensors, fan, second knob and ring.
    pub parts: super::parts::Info,
    /// Boot options, booted-from, USB drive mode's state and the second screen's connectors (crate::hardware).
    pub hw: crate::hardware::Hw,
}

impl Info {
    fn value(&self, c: Chan) -> Option<f64> {
        self.values.iter().find(|v| v.0 == c).map(|v| v.1)
    }

    fn sensor(&self, s: &str) -> Option<(&str, &str)> {
        self.sensors.iter().find(|x| x.0 == s).map(|x| (x.1.as_str(), x.2.as_str()))
    }

    fn detected(&self, s: &str) -> Option<(bool, &str)> {
        self.found.iter().find(|x| x.0 == s).map(|x| (x.1, x.2.as_str()))
    }
}

/// The sensor process's name for a kind's loop and Detect answer.
fn sensor_of(id: &str) -> Option<&'static str> {
    Some(match id {
        "imu" => "imu",
        "gnss" => "gnss",
        "temp" => "temp",
        "tpms" => "tpms",
        "rtc" => "rtc",
        "power" | "body" => "gpio",
        "adc" => "adc",
        _ => return None,
    })
}

/// A device's state on its row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    NotFitted,
    Found,
    Working,
    NoData,
}

impl State {
    pub fn words(self) -> &'static str {
        match self {
            State::NotFitted => "Not fitted",
            State::Found => "Found, not added",
            State::Working => "Added, working",
            State::NoData => "Added, no data",
        }
    }
}

/// Added: the OBD adapter's is "connect at start", the tyres' the radio; sound and the knob are always there.
pub fn added(s: &Settings, id: &str) -> bool {
    match id {
        "obd" => s.vehicle_connect_at_start,
        "sound" | "knob" | "screen" | "sensorbus" | "mesh" => true,
        "parts" => s.parts.fan || s.parts.ring,
        "camera" => s.camera.added(),
        "dashcam" => s.dashcam.enabled,
        _ => s.drive.has(id),
    }
}

/// Detect's answer for a kind: found, and the sentence; `None` before any Detect.
pub fn detected(i: &Info, id: &str) -> Option<(bool, String)> {
    match id {
        "obd" if i.obd_live => Some((true, i.obd.clone())),
        "obd" if !i.ports.is_empty() => Some((true, format!("USB serial port {}: an ELM327-type adapter, once added", i.ports.join(", ")))),
        "obd" => Some((false, "no USB serial adapter plugged in; a Bluetooth one is used once it is paired (Settings › Phone and wireless; a BLE one is found by its serial service, untested)".into())),
        "sound" if !i.outputs.is_empty() => Some((true, format!("Output: {}; microphone: {}", i.outputs.join(", "), if i.mics.is_empty() { "none".into() } else { i.mics.join(", ") }))),
        "sound" => Some((false, "no sound card".into())),
        "mesh" => i.mesh.clone(),
        "hdmi" => i.hdmi.map(|c| (c.ddc || c.cec, if c.ddc || c.cec { c.words().to_string() } else { "Not supported: the monitor answers neither DDC/CI nor CEC (some monitors, docks and adapters hide them)".into() })),
        "parts" => Some((i.parts.fan.is_some() || (!i.parts.ring.is_empty() && !i.parts.ring.contains("cannot")), "optional: turn the fan or the ring on in its panel; neither can be detected by looking".into())),
        "knob" if !i.knobs.is_empty() => Some((true, format!("Seen: {}", i.knobs.join(", ")))),
        "knob" => Some((false, "no key pressed on a knob or keypad yet: press one".into())),
        "screen" => Some((true, if i.display.is_empty() { "the display is starting".into() } else { format!("{}, the shell at its own size", i.display) })),
        "camera" | "dashcam" if i.csi || !i.cameras.is_empty() => {
            let mut found: Vec<String> = i.cameras.iter().map(|c| format!("{} at {}", c.1, c.0)).collect();
            if i.csi {
                found.insert(0, "CSI camera on the ribbon cable".into());
            }
            Some((true, found.join(", ")))
        }
        "camera" | "dashcam" => Some((false, "no CSI or USB camera or composite-video capture stick that can capture (a CSI camera needs its overlay line in config.txt); the test pattern is on its panel".into())),
        "can" | "sensorbus" | "canbox" => super::vehnet::detected(i, id),
        _ => i.detected(sensor_of(id)?).map(|(f, t)| (f, t.to_string())),
    }
}

/// A kind's state and the reason, in plain words.
pub fn state(i: &Info, s: &Settings, id: &str) -> (State, String) {
    let found = detected(i, id);
    if !added(s, id) {
        return match found {
            Some((true, t)) => (State::Found, t),
            Some((false, t)) => (State::NotFitted, t),
            None => (State::NotFitted, "press Detect to look for it".into()),
        };
    }
    let fresh = |c| i.value(c).is_some();
    let (ok, why) = match id {
        "obd" => (i.obd_live, i.obd.clone()),
        "parts" => (i.parts.fan.as_ref().is_some_and(|f| f.error.is_none()) || (s.parts.ring && !i.parts.ring.is_empty() && !i.parts.ring.contains("cannot")), if s.parts.fan { super::parts::fan_words_for(&i.parts, s) } else { i.parts.ring.clone() }),
        "sound" | "knob" | "screen" | "mesh" | "hdmi" => (found.as_ref().is_some_and(|f| f.0), found.map(|f| f.1).unwrap_or_default()),
        "dashcam" => match (found.as_ref().is_some_and(|f| f.0), i.dash_drive) {
            (true, true) => (true, "camera and drive found".into()),
            (true, false) => (false, "camera found; no drive labelled OneAutoCam (ext4 or FAT32) is plugged in".into()),
            (false, _) => (false, "no camera found".into()),
        },
        "camera" if s.camera.device == oneauto_camera::TEST => (true, "the test pattern (the simulator)".into()),
        // The CSI camera is no V4L2 capture node in `cameras` (that list is the USB ones): `csi` says it is fitted.
        "camera" => {
            let here = match s.camera.device.as_str() {
                oneauto_camera::CSI => i.csi,
                oneauto_camera::AUTO => i.csi || !i.cameras.is_empty(),
                d => i.cameras.iter().any(|c| c.0 == d),
            };
            (here, format!("{}: {}", s.camera.device, if here { "plugged in" } else { "not plugged in" }))
        }
        "can" | "sensorbus" | "canbox" => return super::vehnet::state(i, s, id),
        "power" => (fresh(Chan::Ignition), i.sensor("gpio").map(|x| x.1.to_string()).unwrap_or_default()),
        "body" => (fresh(Chan::Reverse) || fresh(Chan::Lights), i.sensor("gpio").map(|x| x.1.to_string()).unwrap_or_default()),
        "rtc" => (i.clock == "rtc" || found.as_ref().is_some_and(|f| f.0), if i.clock == "rtc" { "the clock was set from it at start".into() } else { found.map(|f| f.1).unwrap_or_else(|| "root starts its driver after the first frame".into()) }),
        _ => match sensor_of(id).and_then(|n| i.sensor(n)) {
            Some((st, t)) => (st == "data", t.to_string()),
            None if i.link.is_empty() => (false, "the sensor process is starting".into()),
            None => (false, i.link.clone()),
        },
    };
    (if ok { State::Working } else { State::NoData }, if why.is_empty() { "no data yet".into() } else { why })
}

/// What a row does when tapped.
#[derive(Clone, Debug, PartialEq)]
pub enum Go {
    Nothing,
    /// The list: open a kind's panel.
    Open(usize),
    Add(usize),
    Remove(usize),
    Set(SettingChange),
    Drive(DriveCmd),
    OpenAudio,
    OpenControls,
    /// f-install: the camera's picture, as the Camera tile opens it.
    Preview,
    /// f-install: "Stay on" (power::STAY_MINUTES past the ignition off).
    StayOn,
    /// f-install (L1): the maintainer confirms the time shown.
    ConfirmClock,
    /// f-install: the touch calibration's page.
    OpenTouchCal,
    /// vehnet: the live CAN sniffer on an interface, and a command for the CAN process.
    Sniff(String),
    Can(oneauto_can::proto::Cmd),
    OpenMessages,
    /// Vehicle parts: a Bluetooth scan, pair or forget, or a tyre sensor's wheel being learnt.
    Parts(super::parts::PartsCmd),
    /// f-radio: the radio's own (the simulator, its tools).
    Ui(Box<super::UiAction>),
}

/// One row: text, the right-hand note, text only (never tapped), shown as a problem, and its tap.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub text: String,
    pub note: String,
    pub info: bool,
    pub bad: bool,
    pub go: Go,
}

pub(super) fn row(text: impl Into<String>, note: impl Into<String>, go: Go) -> Row {
    Row { text: text.into(), note: note.into(), info: false, bad: false, go }
}

pub(super) fn info(text: impl Into<String>, note: impl Into<String>) -> Row {
    Row { text: text.into(), note: note.into(), info: true, bad: false, go: Go::Nothing }
}

/// Where the page is.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Mode {
    #[default]
    List,
    /// Detect hardware ran from `since`; `added` once Add all found was pressed.
    Wizard { since: Instant, added: bool },
    Panel(usize),
    /// vehnet: the live CAN sniffer (ui::vehnet::sniffer).
    Sniffer,
}

/// The page: its rows, the line beside Back, and the top button's label ("" none).
pub fn page(mode: Mode, i: &Info, s: &Settings, now: Instant) -> (Vec<Row>, String, &'static str) {
    match mode {
        Mode::List => {
            let mut rows: Vec<Row> = KINDS
                .iter()
                .enumerate()
                .map(|(k, (id, name, _))| {
                    let (st, why) = state(i, s, id);
                    Row { text: format!("{name}: {}. {why}", st.words()), note: String::new(), info: false, bad: st == State::NoData, go: Go::Open(k) }
                })
                .collect();
            // Storage and hardware: the pages after the device kinds (ui::hardware).
            rows.extend((0..super::hardware::PANELS.len()).map(|n| Row { text: super::hardware::list_line(n, &i.hw), note: String::new(), info: false, bad: false, go: Go::Open(KINDS.len() + n) }));
            (rows, "Plug a part in, then Detect hardware: what it finds is added with one tap.".into(), "Detect hardware")
        }
        Mode::Wizard { since, added } => wizard(i, s, since, added, now),
        Mode::Panel(k) if k >= KINDS.len() => super::hardware::panel((k - KINDS.len()).min(super::hardware::PANELS.len() - 1), &i.hw, s),
        Mode::Panel(k) => panel(k.min(KINDS.len() - 1), i, s),
        Mode::Sniffer => super::vehnet::sniffer(i),
    }
}

/// The wizard's line for a kind: still looking, or found or not and why.
fn step(i: &Info, k: usize, since: Instant, now: Instant) -> (Option<bool>, String) {
    let (id, name, looking) = KINDS[k];
    // Detect's answers are cleared when a run starts (vehicle::Vehicle::detect), so any here are this run's.
    let done = i.detect_done.is_some_and(|t| t >= since);
    match detected(i, id) {
        Some((f, t)) => (Some(f), format!("{name}: {t}")),
        None if done && id == "hdmi" => (Some(false), format!("{name}: no answer yet from the display helper (it starts a few seconds after Detect)")),
        None if done => (Some(false), format!("{name}: the sensor process gave no answer")),
        None if now.saturating_duration_since(since) >= DETECT_FOR => (Some(false), format!("{name}: no answer from the sensor process ({})", if i.link.is_empty() { "not started" } else { &i.link })),
        None => (None, format!("Looking for {looking}…")),
    }
}

/// Add all found adds these when found: not the GPIO roles (a pin always reads something: the maintainer checks the level
/// changes with the key first), and not what is always there.
fn auto_add(id: &str) -> bool {
    !matches!(id, "power" | "body" | "sound" | "knob" | "camera" | "screen" | "sensorbus" | "mesh" | "hdmi" | "parts" | "dashcam")
}

/// The changes Add all found makes: each device found and not yet added; nothing already added is touched.
pub fn add_all(i: &Info, s: &Settings) -> Vec<SettingChange> {
    KINDS.iter().filter(|(id, ..)| auto_add(id) && !added(s, id) && detected(i, id).is_some_and(|f| f.0)).map(|(id, ..)| add_change(id, true)).collect()
}

pub fn add_change(id: &str, on: bool) -> SettingChange {
    if id == "obd" { SettingChange::VehicleConnectAtStart(on) } else { SettingChange::Drive(DriveChange::Added(id.into(), on)) }
}

/// The one more step each added device may need.
fn next_step(id: &str, s: &Settings) -> Option<&'static str> {
    Some(match id {
        "imu" if s.drive.imu_mount.is_empty() => "Motion sensor: works now; calibrate it for accurate values (its panel)",
        "tpms" if s.drive.tyres.iter().all(String::is_empty) => "Tyre sensors: drive off or wait, then give each sensor heard its corner (its panel)",
        "temp" if s.drive.probes.is_empty() => "Temperature probes: name each one Outside or Cabin (its panel)",
        "adc" if s.drive.analog.iter().all(|a| a.name.is_empty()) => "Analogue inputs: name and scale each input (its panel)",
        "gnss" => "GNSS: the antenna needs the sky; the clock is set from the first good fix",
        _ => return None,
    })
}

fn wizard(i: &Info, s: &Settings, since: Instant, did_add: bool, now: Instant) -> (Vec<Row>, String, &'static str) {
    let steps: Vec<(Option<bool>, String)> = (0..KINDS.len()).map(|k| step(i, k, since, now)).collect();
    let running = steps.iter().any(|x| x.0.is_none());
    let mut rows: Vec<Row> = steps.iter().map(|(f, t)| Row { text: t.clone(), note: match f { None => "…", Some(true) => "Found", Some(false) => "Not found" }.into(), info: true, bad: false, go: Go::Nothing }).collect();
    let found = steps.iter().filter(|x| x.0 == Some(true)).count();
    if running {
        return (rows, "Detect hardware: looking for each device in turn (reads only; nothing is sent to the car).".into(), "");
    }
    if !did_add {
        let n = add_all(i, s).len();
        let note = if n == 0 { format!("Done: {found} found, nothing new to add.") } else { format!("Done: {found} found; {n} to add.") };
        return (rows, note, if n == 0 { "" } else { "Add all found" });
    }
    // The summary: what is live, and what needs one more step.
    let live: Vec<&str> = KINDS.iter().filter(|(id, ..)| added(s, id) && auto_add(id) && detected(i, id).is_some_and(|f| f.0)).map(|k| k.1).collect();
    rows.insert(0, info(if live.is_empty() { "Nothing new is live".to_string() } else { format!("Now live: {}", live.join(", ")) }, ""));
    let mut at = 1;
    for (id, ..) in KINDS.iter().filter(|(id, ..)| added(s, id)) {
        if let Some(t) = next_step(id, s) {
            rows.insert(at, info(t, "One more step"));
            at += 1;
        }
    }
    for (id, name, _) in KINDS.iter().filter(|(id, ..)| matches!(*id, "power" | "body" | "camera") && !added(s, id)) {
        if detected(i, id).is_some_and(|f| f.0) {
            let how = if *id == "camera" { "choose it on its panel and check the picture" } else { "watch the level change with the key or the switch, then Add" };
            rows.insert(at, info(format!("{name}: {how} (its panel)"), "One more step"));
            at += 1;
        }
    }
    (rows, "Added. Each one starts by itself at every start, after the first frame.".into(), "")
}

fn pin(p: u8) -> String {
    // BCM GPIO to the header's pin number.
    const HEADER: [(u8, u8); 28] = [(0, 27), (1, 28), (2, 3), (3, 5), (4, 7), (5, 29), (6, 31), (7, 26), (8, 24), (9, 21), (10, 19), (11, 23), (12, 32), (13, 33), (14, 8), (15, 10), (16, 36), (17, 11), (18, 12), (19, 35), (20, 38), (21, 40), (22, 15), (23, 16), (24, 18), (25, 22), (26, 37), (27, 13)];
    match HEADER.iter().find(|h| h.0 == p) {
        Some((g, h)) => format!("GPIO {g} (pin {h})"),
        None => "none".into(),
    }
}

fn level(i: &Info, c: Chan, high: bool) -> String {
    match i.value(c) {
        None => "no reading".into(),
        Some(v) => {
            let hi = v > 0.5;
            format!("{} ({})", if hi { "high" } else { "low" }, if hi == high { "on" } else { "off" })
        }
    }
}

fn panel(k: usize, i: &Info, s: &Settings) -> (Vec<Row>, String, &'static str) {
    let (id, name, _) = KINDS[k];
    let d = &s.drive;
    let u = s.units();
    let (st, why) = state(i, s, id);
    let note = format!("{name}: {}. {why}", st.words());
    let mut rows = Vec::new();
    match id {
        "sound" => rows.push(row("Open Output and microphone", "", Go::OpenAudio)),
        "knob" => rows.push(row("Open Controls: learn its keys", "", Go::OpenControls)),
        "camera" => rows.extend(camera_choice(i, s)),
        "dashcam" => rows.extend(dashcam_rows(i, s)),
        "screen" => rows.extend(screen_rows(s, i)),
        "sensorbus" => {}
        "mesh" => rows.push(row("Open Messages: the radio's set-up, name and region", "", Go::OpenMessages)),
        "parts" => {}
        _ if added(s, id) => rows.push(row(format!("Remove {name}"), if matches!(id, "rtc" | "power" | "body" | "gnss") { "Stops at the next start" } else { "" }, Go::Remove(k))),
        _ => rows.push(row(format!("Add {name}"), "", Go::Add(k))),
    }
    if let Some((f, t)) = detected(i, id) {
        rows.push(info(format!("Detect: {t}"), if f { "Found" } else { "Not found" }));
    }
    let v = |c| i.value(c);
    match id {
        "obd" => {
            rows.push(info(format!("Supported values: {} of {}", i.obd_supported.0, i.obd_supported.1), ""));
            rows.push(info(format!("Engine speed: {}", v(Chan::Rpm).map_or("no reading".into(), |r| format!("{r:.0} rpm"))), ""));
            if let Some(f) = v(Chan::FuelPct) {
                rows.push(info(format!("Fuel level (from the car): {f:.0} %"), ""));
            }
            rows.push(info(format!("Fuel left: {}", v(Chan::FuelLeftL).map_or("press Fill-up at the next full tank".into(), |l| format!("{} (estimate)", u.fmt_fuel(l)))), ""));
            rows.push(row(format!("Tank: {} L", d.tank_l), "Change", Go::Set(SettingChange::Drive(DriveChange::TankStep(1)))));
            rows.push(row("Fill-up: the tank is full now", "", Go::Set(SettingChange::Drive(DriveChange::FillUp(i.trip_fuel_l)))));
            rows.extend(super::vehnet::gear_rows(i, s)); // vehnet 7
            rows.extend(port_rows(i, s));
            rows.extend(super::parts::obd_rows(&i.parts, s));
        }
        "mesh" => rows.extend(port_rows(i, s)),
        "hdmi" => {
            rows.push(info("Night mode dims the monitor itself over DDC/CI where it can, else the picture is dimmed in software; on any error it stays in software for ten minutes.", ""));
            rows.push(row(format!("Turn the screen off with the ignition: {}", if s.screen.hdmi_off_with_ignition { "on" } else { "off" }), "Change (also in Settings › Display & Home › Advanced)", Go::Set(SettingChange::Screen(oneauto_screen::Change::HdmiOffWithIgnition(!s.screen.hdmi_off_with_ignition)))));
        }
        "imu" => {
            let g = |c| v(c).map_or("–".into(), |x| format!("{x:+.2}"));
            rows.push(info(format!("G: forward {} g, side {} g; yaw {} °/s", g(Chan::GLon), g(Chan::GLat), g(Chan::YawRate)), ""));
            rows.push(info(format!("Pitch {} °, roll {} °", g(Chan::PitchDeg), g(Chan::RollDeg)), ""));
            let cal = if !i.cal.is_empty() { i.cal.clone() } else if d.imu_mount.is_empty() { "Not calibrated: calibrate for accurate values".into() } else { "Calibrated".into() };
            rows.push(info(cal, ""));
            rows.push(row("Calibrate: park level, tap, then accelerate straight", "", Go::Drive(DriveCmd::Calibrate)));
            rows.push(row(format!("Or choose the forward axis: {}", if i.axis.is_empty() { "+X" } else { &i.axis }), "Next axis", Go::Drive(DriveCmd::Axis)));
        }
        "gnss" => {
            let fix = match v(Chan::Fix) {
                Some(f) if f > 0.0 => "fix",
                Some(_) => "no fix",
                None => "no data",
            };
            rows.push(info(format!("Sky: {fix}, {} satellites in use", v(Chan::Sats).map_or("no".into(), |n| format!("{n:.0}"))), ""));
            if let (Some(la), Some(lo)) = (v(Chan::Lat), v(Chan::Lon)) {
                rows.push(info(format!("Position {}; {}", u.fmt_coords(la, lo), v(Chan::PosSpeed).map_or("– ".to_string() + u.speed_unit(), |x| u.fmt_speed(x))), ""));
            }
            rows.push(info(format!("Clock: set from {}", if i.clock.is_empty() { "nothing yet" } else { &i.clock }), "GNSS sets it from the first good fix"));
            rows.push(info("A USB receiver works in any port; a module on UART5 (pins 32, 33) is turned on when added", ""));
        }
        "temp" => {
            for (pid, c) in &i.probes {
                let named = d.probes.get(pid).map_or("not used", |n| if n == "outside" { "Outside" } else { "Cabin" });
                let next = match d.probes.get(pid).map(String::as_str) {
                    None => "outside",
                    Some("outside") => "cabin",
                    _ => "",
                };
                rows.push(row(format!("{pid}: {:.1} {}", u.temp(*c), u.temp_unit()), named, Go::Set(SettingChange::Drive(DriveChange::Probe(pid.clone(), next.into())))));
            }
            if i.probes.is_empty() {
                rows.push(info("No probe heard yet", ""));
            }
        }
        "tpms" => {
            const CORNERS: [&str; 4] = ["Front left", "Front right", "Rear left", "Rear right"];
            for (tid, kpa, c, ago) in &i.heard {
                let at = d.tyres.iter().position(|t| t == tid);
                let (proto, short) = tid.split_once('-').unwrap_or(("tpms", tid));
                let go = match at {
                    Some(3) => DriveChange::Tyre(3, String::new()),
                    Some(n) => DriveChange::Tyre(n + 1, tid.clone()),
                    None => DriveChange::Tyre(0, tid.clone()),
                };
                let temp = c.map_or(String::new(), |c| format!(", {}", u.fmt_temp(c)));
                rows.push(row(format!("{proto} {short}: {}{temp}, {ago} s ago", u.fmt_press(*kpa)), at.map_or("Tap: a corner", |n| CORNERS[n]), Go::Set(SettingChange::Drive(go))));
            }
            if i.heard.is_empty() {
                rows.push(info("No tyre sensor heard yet: they send when the wheels turn, or every few minutes", ""));
            }
            if let Some((st, t)) = i.sensor("radio") {
                rows.insert(1, info(format!("Radio: {st}, {t}"), ""));
            }
            // f-radio: the RTL-SDR is the radio's too: its health, its simulator, its tools.
            if !i.radio_link.is_empty() {
                rows.push(info(i.radio_link.clone(), ""));
            }
            let floor: Vec<String> = i.radio_noise.iter().map(|(mhz, db)| format!("{mhz} MHz {db:.0} dB")).collect();
            rows.push(info(
                if floor.is_empty() { "Radio health: no noise readings yet (Radio › Tools › Calibrate)".to_string() } else { format!("Radio health, the noise floor: {}", floor.join(" · ")) },
                "",
            ));
            rows.push(row(format!("Radio simulator: {}", if i.radio_sim { "on" } else { "off" }), "Change", Go::Ui(Box::new(super::UiAction::Radio(crate::radio::RadioCmd::Sim(!i.radio_sim))))));
            rows.push(row("Radio spectrum and calibration", "Open", Go::Ui(Box::new(super::UiAction::OpenRadioTools(98_300_000)))));
            let next = crate::units::Press::KEYS[(crate::units::Press::KEYS.iter().position(|&k| k == u.press.key()).unwrap_or(0) + 1) % crate::units::Press::KEYS.len()];
            rows.push(row(format!("Units: {}", u.press_unit()), "Change (every pressure)", Go::Set(SettingChange::Unit("pressure", next.into()))));
            rows.extend(super::parts::tyre_rows(&i.parts, s, &i.heard.iter().map(|h| (h.0.clone(), h.1)).collect::<Vec<_>>()));
            rows.push(row(format!("Band: {}", if d.tpms_315 { "315 MHz" } else { "433.92 MHz" }), "Change", Go::Set(SettingChange::Drive(DriveChange::Tpms315(!d.tpms_315)))));
            let up = if d.tyre_low_kpa >= crate::settings::TYRE_LOW_KPA.1 { -((crate::settings::TYRE_LOW_KPA.1 - crate::settings::TYRE_LOW_KPA.0) as i32) } else { 10 };
            rows.push(row(format!("Warn below: {}", u.fmt_press(f64::from(d.tyre_low_kpa))), "Puncture below 70 %", Go::Set(SettingChange::Drive(DriveChange::TyreStep(up)))));
        }
        "rtc" => {
            rows.push(info(format!("The clock was set from: {}", if i.clock.is_empty() { "nothing yet" } else { &i.clock }), ""));
            // L1: a joined network's time stays a guess (the status bar marks it) until GNSS agrees or the maintainer does.
            rows.push(row("The time in the status bar is right: confirm it", "A network's time is a guess until then", Go::ConfirmClock));
            rows.push(info("Read at each start before the saved time; written when GNSS or the network sets the clock", ""));
        }
        "power" => {
            rows.push(info(format!("Ignition now: {}", level(i, Chan::Ignition, d.inputs_high)), ""));
            rows.push(row(format!("Ignition input: {}", pin(d.pin_ignition)), "Change", Go::Set(SettingChange::Drive(DriveChange::PinStep(0, 1)))));
            rows.push(row(format!("Keep-power output: {}", pin(d.pin_latch)), "Change", Go::Set(SettingChange::Drive(DriveChange::PinStep(1, 1)))));
            rows.push(row(format!("Amplifier remote-on: {}", pin(d.pin_remote)), "Change", Go::Set(SettingChange::Drive(DriveChange::PinStep(2, 1)))));
            rows.push(row(format!("Inputs are on when: {}", if d.inputs_high { "high" } else { "low" }), "Change", Go::Set(SettingChange::Drive(DriveChange::InputsHigh(!d.inputs_high)))));
            rows.push(row(format!("Grace period after ignition off: {}:{:02}", s.grace_s / 60, s.grace_s % 60), "Tap: 30 s more", Go::Set(SettingChange::GraceStep(if s.grace_s >= 1800 { -(s.grace_s as i32) } else { 30 }))));
            let cut = if s.low_battery_dv == 0 { "off".to_string() } else { format!("below {:.1} V for 30 s", f64::from(s.low_battery_dv) / 10.0) };
            rows.push(row(format!("Car battery cut-off: {cut}"), "Change", Go::Set(SettingChange::LowBatteryNext)));
            rows.push(row(format!("Stay on for {} minutes after the ignition", crate::power::STAY_MINUTES), "Now", Go::StayOn));
            rows.push(info("Ignition off: the grace period, a clean shutdown, then the keep-power output is released", ""));
            rows.push(info("A call, an update or a recording keeps it on past the grace period, each for a while; an update's write until it ends", ""));
            rows.push(info("The battery cut-off needs the OBD-II adapter's battery reading (a real adapter, not the simulator); docs/user/power-wiring.md", ""));
        }
        "body" => {
            rows.push(info(format!("Reverse now: {}; lights now: {}", level(i, Chan::Reverse, d.inputs_high), level(i, Chan::Lights, d.inputs_high)), ""));
            rows.push(row(format!("Reverse input: {}", pin(d.pin_reverse)), "Change", Go::Set(SettingChange::Drive(DriveChange::PinStep(3, 1)))));
            rows.push(row(format!("Lights input: {}", pin(d.pin_lights)), "Change", Go::Set(SettingChange::Drive(DriveChange::PinStep(4, 1)))));
            rows.push(row(format!("Lights switch to night brightness: {}", if d.lights_night { "on" } else { "off" }), "Change", Go::Set(SettingChange::Drive(DriveChange::LightsNight(!d.lights_night)))));
            rows.push(info("body.reverse is published for the reverse camera, a later milestone", ""));
        }
        "sound" => {
            rows.push(info(format!("Outputs: {}", if i.outputs.is_empty() { "none".into() } else { i.outputs.join(", ") }), ""));
            rows.push(info(format!("Microphones: {}", if i.mics.is_empty() { "none".into() } else { i.mics.join(", ") }), ""));
        }
        "knob" => {
            rows.push(info("A Raspberry Pi Pico knob: hardware/knob-pico in the source (untested)", ""));
            rows.extend(super::parts::knob_rows(&i.parts, s));
        }
        "parts" => rows.extend(super::parts::parts_rows(&i.parts, s, u)),
        "camera" => rows.extend(camera_rows(s, d)),
        "adc" => {
            for (n, a) in d.analog.iter().enumerate().take(4) {
                rows.extend(analog_rows(n, a, i.volts[n], u));
            }
        }
        "can" | "sensorbus" | "canbox" => rows.extend(super::vehnet::panel(id, i, s)),
        _ => {}
    }
    (rows, note, if matches!(id, "sound" | "knob" | "screen" | "parts") { "" } else { "Detect" })
}

/// g-batch 7: each USB serial port plugged in or with a role saved, and its role: a tap steps auto, mesh radio, OBD-II
/// adapter. Root gives the port to that process when it next appears (oneauto-ttyperm).
fn port_rows(i: &Info, s: &Settings) -> Vec<Row> {
    let mut ports: Vec<&String> = i.ports.iter().chain(s.drive.serial.keys()).collect();
    ports.sort();
    ports.dedup();
    let mut rows: Vec<Row> = ports
        .into_iter()
        .map(|p| {
            let role = match s.drive.serial.get(p).map(String::as_str) {
                Some("mesh") => "the mesh radio",
                Some("obd") => "the OBD-II adapter",
                _ => "auto (by its chip)",
            };
            let note = if i.ports.contains(p) { "Change" } else { "Not plugged in · Change" };
            row(format!("USB serial port {p}: {role}"), note, Go::Set(SettingChange::Drive(DriveChange::Serial(p.clone()))))
        })
        .collect();
    rows.push(info("Auto gives a CH340 or FTDI chip to the OBD-II adapter: set a CH340 mesh board's port to the mesh radio. A change applies when it is next plugged in", ""));
    rows
}

/// f-install: the display's setup: the touch calibration, night by the clock, and what the shell does by itself.
fn screen_rows(s: &Settings, i: &Info) -> Vec<Row> {
    use oneauto_screen::Change;
    let c = &s.screen;
    let set = |x| Go::Set(SettingChange::Screen(x));
    let mut rows = vec![row("Calibrate the touch screen: tap four crosses", if c.touch_cal.is_empty() { "None set" } else { "Set" }, Go::OpenTouchCal)];
    if !c.touch_cal.is_empty() {
        rows.push(row("Remove the touch calibration", "The panel as it reports itself", set(Change::TouchCal(Vec::new()))));
    }
    use oneauto_screen::NightBy;
    // The three modes as choices, the one in use marked (as the camera's list does): Devices rows have no segments.
    for (by, name) in [(NightBy::Off, "Off"), (NightBy::Hours, "By hours"), (NightBy::Sun, "By sun")] {
        rows.push(row(format!("Night brightness: {name}"), if c.night_by == by { "In use" } else { "" }, set(Change::NightBy(by))));
    }
    if c.night_by != NightBy::Off {
        let sun = c.night_by == NightBy::Sun;
        let (night, day, note) = if sun { ("Fallback night", "Fallback day", "Tap: an hour later (used where the sun is not known)") } else { ("Night", "Day", "Tap: an hour later") };
        rows.push(row(format!("{night} from {:02}:00", c.night_from_h), note, set(Change::NightFromStep(1))));
        rows.push(row(format!("{day} from {:02}:00", c.night_to_h), note, set(Change::NightToStep(1))));
    }
    if c.night_by == NightBy::Sun {
        let u = s.units();
        rows.push(info(
            match i.sun {
                Some((rise, set)) => format!("Today at the last known position: sunrise {}, sunset {}", u.fmt_clock(rise / 60, rise % 60), u.fmt_clock(set / 60, set % 60)),
                None => "No sunrise and sunset to show: no position known yet, or the sun does not rise or set there today. The hours are used".into(),
            },
            "",
        ));
    }
    rows.push(info("The display mode, brightness and backlight: Settings › Display (a new mode asks to be kept within 10 s)", ""));
    rows.push(info("The lights input switches night too: Reverse and lights inputs", ""));
    rows.push(info("The shell scales with the screen's height: 800×480, 1024×600, 1280×720 and 1920×1080 each have their own size", ""));
    rows.push(info("Turned 180°: not offered (every plane's place and the touch regions would need mirroring); use the panel's own flip", ""));
    rows
}

/// f-install: the camera's choice: each capture device found, the test pattern, or none.
fn camera_choice(i: &Info, s: &Settings) -> Vec<Row> {
    use oneauto_camera::{AUTO, CSI, Change, TEST};
    let set = |d: &str| Go::Set(SettingChange::Camera(Change::Device(d.into())));
    let mut rows: Vec<Row> = i.cameras.iter().map(|(p, n)| row(format!("Use {n} ({p})"), if s.camera.device == *p { "In use" } else { "" }, set(p))).collect();
    rows.push(row(format!("Use the CSI camera{}", if i.csi { "" } else { " (none found)" }), if s.camera.device == CSI { "In use" } else { "" }, set(CSI)));
    rows.push(row("Use automatic: the CSI camera, else the first USB one", if s.camera.device == AUTO { "In use" } else { "" }, set(AUTO)));
    rows.push(row("Use the test pattern (the simulator)", if s.camera.device == TEST { "In use" } else { "" }, set(TEST)));
    if s.camera.added() {
        rows.push(row("Remove the camera", "Reverse shows nothing then", set("")));
        rows.push(row("Preview: the picture with its guides", "", Go::Preview));
    }
    rows
}

/// The dashcam's panel: on or off, its camera (CSI, automatic or USB), and the page.
fn dashcam_rows(i: &Info, s: &Settings) -> Vec<Row> {
    use oneauto_dashcam::Change;
    let d = &s.dashcam;
    let set = |c| Go::Set(SettingChange::Dashcam(c));
    let mut rows = vec![
        row(format!("Record with the ignition: {}", if d.enabled { "on" } else { "off" }), "Change", set(Change::Enabled(!d.enabled))),
        row("Open the Dashcam page: clips and free space", "", Go::Ui(Box::new(super::UiAction::OpenDashcam))),
        row(format!("Camera: {}", d.camera), "In use", Go::Nothing),
    ];
    rows.push(row(format!("Use the CSI camera{}", if i.csi { "" } else { " (none found)" }), if d.camera == oneauto_camera::CSI { "In use" } else { "" }, set(Change::Camera(oneauto_camera::CSI.into()))));
    rows.push(row("Use automatic: the CSI camera, else the first USB one", if d.camera == oneauto_camera::AUTO { "In use" } else { "" }, set(Change::Camera(oneauto_camera::AUTO.into()))));
    rows.extend(i.cameras.iter().map(|(p, n)| row(format!("Use {n} ({p})"), if d.camera == *p { "In use" } else { "" }, set(Change::Camera(p.clone())))));
    rows.push(info(if i.dash_drive { "Drive: labelled OneAutoCam, plugged in" } else { "Drive: none. Plug in a USB drive or SSD named OneAutoCam, ext4 or FAT32; nothing is formatted or erased" }, ""));
    rows.push(info("Clip length, storage cap, incident sensitivity and sound: Settings › Vehicle › Dashcam recording", ""));
    rows
}

/// f-install: the camera's settings: the guides, mirror and flip, how long it stays; and what shows it.
fn camera_rows(s: &Settings, d: &crate::settings::DriveSettings) -> Vec<Row> {
    use oneauto_camera::{Change, KEEP_MAX_S, REACH, WIDTH};
    let c = &s.camera;
    let set = |x| Go::Set(SettingChange::Camera(x));
    let on = |b: bool| if b { "on" } else { "off" };
    let wrap = |v: u32, (lo, hi): (u32, u32), by: i32| if v >= hi { -((hi - lo) as i32) } else { by };
    let mut rows = vec![
        row(format!("Guide lines: {}", on(c.guides)), "Change", set(Change::Guides(!c.guides))),
        row(format!("Guide width: {} % of the screen", c.guide_width), "Tap: wider", set(Change::WidthStep(wrap(c.guide_width, WIDTH, 5)))),
        row(format!("Guide reach: {} % up the screen", c.guide_reach), "Tap: farther", set(Change::ReachStep(wrap(c.guide_reach, REACH, 5)))),
        row(format!("Distance marks: {}", on(c.marks)), "Change", set(Change::Marks(!c.marks))),
        row(format!("Mirror (left and right swapped): {}", on(c.mirror)), "Change", set(Change::Mirror(!c.mirror))),
        row(format!("Upside down: {}", on(c.flip)), "Change", set(Change::Flip(!c.flip))),
        row(format!("Keep after reverse: {} s", c.keep_s), if c.keep_s == KEEP_MAX_S { "Tap: 0 s" } else { "Tap: 1 s more" }, set(Change::KeepStep(1))),
    ];
    let reverse = if d.has("body") { format!("Reverse shows it within 200 ms, over every screen (input {})", pin(d.pin_reverse)) } else { "Reverse needs \"Reverse and lights inputs\" added: until then, the Camera app only".into() };
    rows.push(info(reverse, ""));
    rows
}

fn analog_rows(n: usize, a: &Analog, volts: Option<f64>, u: crate::units::Units) -> Vec<Row> {
    let set = |c| Go::Set(SettingChange::Drive(c));
    let now = volts.map_or("no reading".into(), |v| {
        let (shown, unit, _) = u.localise(&a.unit, a.value(v), 2);
        format!("{v:.3} V = {shown:.2} {unit}")
    });
    let mut rows = vec![
        info(format!("A{n}: {now}"), if a.name.is_empty() { "Not shown" } else { "On the Drive tiles" }),
        row(format!("A{n} name: {}", if a.name.is_empty() { "none" } else { &a.name }), "Change", set(DriveChange::AnalogName(n, 1))),
        row(format!("A{n} unit: {}", a.unit), "Change", set(DriveChange::AnalogUnit(n, 1))),
        row(format!("A{n} scale: {} {} a volt", a.scale, a.unit), "Change", set(DriveChange::AnalogScale(n, 1))),
    ];
    if let Some(v) = volts {
        rows.push(row(format!("A{n}: make this reading zero (offset {:.3} V)", a.zero_v), "", set(DriveChange::AnalogZero(n, v))));
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(i: &mut Info, s: &str, f: bool, t: &str) {
        i.found.push((s.into(), f, t.into()));
    }

    #[test]
    fn night_modes_are_three_choices_and_the_hours_are_fallbacks_by_sun() {
        let mut s = Settings::default();
        let texts = |s: &Settings| screen_rows(s, &Info::default()).into_iter().map(|r| (r.text, r.note)).collect::<Vec<_>>();
        let has = |t: &[(String, String)], text: &str| t.iter().any(|r| r.0.starts_with(text));
        let t = texts(&s);
        assert!(t.contains(&("Night brightness: Off".into(), "In use".into())) && has(&t, "Night brightness: By sun") && !has(&t, "Night from"));
        s.screen.night_by = oneauto_screen::NightBy::Sun;
        let t = texts(&s);
        assert!(t.contains(&("Night brightness: By sun".into(), "In use".into())));
        assert!(has(&t, "Fallback night from") && has(&t, "Fallback day from") && !has(&t, "Night from"));
        s.screen.night_by = oneauto_screen::NightBy::Hours;
        assert!(has(&texts(&s), "Night from"));
    }

    #[test]
    fn states_say_why_and_nothing_added_is_not_fitted() {
        let (s, mut i) = (Settings::default(), Info::default());
        assert_eq!(state(&i, &s, "imu"), (State::NotFitted, "press Detect to look for it".into()));
        found(&mut i, "imu", true, "MPU-6050 at 0x69 on I2C bus 1");
        found(&mut i, "gnss", false, "no NMEA at 9600, 38400 or 115200 baud on /dev/ttyACM0");
        assert_eq!(state(&i, &s, "imu").0, State::Found);
        assert_eq!(state(&i, &s, "gnss"), (State::NotFitted, "no NMEA at 9600, 38400 or 115200 baud on /dev/ttyACM0".into()));
        let mut s2 = s.clone();
        s2.drive.added = vec!["imu".into()];
        assert_eq!(state(&i, &s2, "imu"), (State::NoData, "the sensor process is starting".into()));
        i.sensors.push(("imu".into(), "data".into(), "MPU-6050 at 0x69 on I2C bus 1, 100 Hz".into()));
        assert_eq!(state(&i, &s2, "imu").0, State::Working);
        // Power reads its pin; with no reading it is added, no data, with the GPIO loop's reason.
        s2.drive.added.push("power".into());
        i.sensors.push(("gpio".into(), "absent".into(), "no GPIO input is set up".into()));
        assert_eq!(state(&i, &s2, "power"), (State::NoData, "no GPIO input is set up".into()));
        i.values.push((Chan::Ignition, 1.0));
        assert_eq!(state(&i, &s2, "power").0, State::Working);
    }

    #[test]
    fn wizard_looks_then_adds_what_it_found_and_never_removes() {
        let t0 = Instant::now();
        let mut s = Settings::default();
        s.drive.added = vec!["temp".into()]; // added before: kept
        let mut i = Info { outputs: vec!["Headphones".into()], ..Default::default() };
        let mode = Mode::Wizard { since: t0, added: false };
        let (rows, _, action) = page(mode, &i, &s, t0);
        assert_eq!(rows.len(), KINDS.len());
        assert_eq!(rows[1].text, "Looking for a motion sensor…");
        assert_eq!(action, "", "nothing to add while looking");
        found(&mut i, "imu", true, "MPU-6050 at 0x68. A clock module needs 0x68 too: move the motion sensor to 0x69 (tie AD0 to 3.3 V)");
        found(&mut i, "rtc", false, "0x68 is a motion sensor, not a clock: move the motion sensor to 0x69 (tie AD0 to 3.3 V)");
        found(&mut i, "gpio", true, "ignition GPIO 17 high");
        found(&mut i, "temp", false, "no DS18B20 on the 1-Wire bus (GPIO 4, pin 7)");
        i.detect_done = Some(t0 + Duration::from_secs(4));
        let (rows, note, action) = page(mode, &i, &s, t0 + Duration::from_secs(5));
        assert!(rows.iter().all(|r| !r.text.starts_with("Looking")), "{rows:?}");
        assert_eq!(rows[5].text, "Clock module: 0x68 is a motion sensor, not a clock: move the motion sensor to 0x69 (tie AD0 to 3.3 V)");
        // f-install: the display (Display and touch) is always found too.
        assert_eq!((note.as_str(), action), ("Done: 5 found; 1 to add.", "Add all found"));
        // Only the motion sensor: the ignition pin needs the maintainer's check, and the probe that was added stays so.
        let changes = add_all(&i, &s);
        assert_eq!(changes, [SettingChange::Drive(DriveChange::Added("imu".into(), true))]);
        for c in changes {
            if let SettingChange::Drive(d) = c {
                s.drive.apply(d);
            }
        }
        assert_eq!(s.drive.added, ["imu", "temp"]);
        assert!(add_all(&i, &s).is_empty(), "running it again adds nothing more and removes nothing");
        let (rows, ..) = page(Mode::Wizard { since: t0, added: true }, &i, &s, t0 + Duration::from_secs(6));
        assert_eq!(rows[0].text, "Now live: Motion sensor");
        assert!(rows.iter().any(|r| r.text.starts_with("Motion sensor: works now; calibrate")), "{rows:?}");
        assert!(rows.iter().any(|r| r.text.starts_with("Ignition and power latch: watch the level")), "{rows:?}");
    }

    /// The HDMI monitor: found (or not supported) by Detect, added only by hand, and its panel has the opt-in switch.
    #[test]
    fn the_hdmi_monitor_says_what_it_supports_and_is_never_added_by_add_all() {
        use oneauto_screen::hdmi::Caps;
        let (mut i, mut s) = (Info::default(), Settings::default());
        assert_eq!(state(&i, &s, "hdmi"), (State::NotFitted, "press Detect to look for it".into()));
        i.hdmi = Some(Caps { ddc: true, cec: false });
        assert_eq!(state(&i, &s, "hdmi"), (State::Found, "DDC/CI brightness".into()));
        assert!(add_all(&i, &s).iter().all(|c| *c != add_change("hdmi", true)), "it changes the screen: only added by hand");
        i.hdmi = Some(Caps::default());
        assert!(state(&i, &s, "hdmi").1.starts_with("Not supported"));
        s.drive.added.push("hdmi".into());
        i.hdmi = Some(Caps { ddc: false, cec: true });
        assert_eq!(state(&i, &s, "hdmi"), (State::Working, "CEC power".into()));
        let k = KINDS.iter().position(|k| k.0 == "hdmi").unwrap();
        let (rows, ..) = page(Mode::Panel(k), &i, &s, Instant::now());
        let sw = rows.iter().find(|r| r.text.starts_with("Turn the screen off with the ignition: off")).expect("the switch");
        assert_eq!(sw.go, Go::Set(SettingChange::Screen(oneauto_screen::Change::HdmiOffWithIgnition(true))));
    }

    #[test]
    fn wizard_gives_up_on_a_silent_sensor_process() {
        let t0 = Instant::now();
        let i = Info { link: "No sensor process (No such file or directory): the sensors are off".into(), ..Default::default() };
        let (rows, ..) = page(Mode::Wizard { since: t0, added: false }, &i, &Settings::default(), t0 + DETECT_FOR);
        assert!(rows[1].text.starts_with("Motion sensor: no answer from the sensor process (No sensor process"), "{}", rows[1].text);
    }

    #[test]
    fn panels_act_on_their_device() {
        let mut s = Settings::default();
        let mut i = Info { probes: vec![("28-0316a2794bff".into(), 21.5)], heard: vec![("Toyota-1c2d3e4f".into(), 224.1, Some(31.0), 5)], volts: [Some(0.5), None, None, None], ..Default::default() };
        i.values.push((Chan::Ignition, 1.0));
        let (rows, note, action) = page(Mode::Panel(3), &i, &s, Instant::now());
        assert_eq!((rows[0].go.clone(), action), (Go::Add(3), "Detect"));
        assert!(note.starts_with("Temperature probes: Not fitted."));
        assert_eq!(rows[1].go, Go::Set(SettingChange::Drive(DriveChange::Probe("28-0316a2794bff".into(), "outside".into()))));
        let (rows, ..) = page(Mode::Panel(4), &i, &s, Instant::now());
        assert_eq!(rows[1].text, "Toyota 1c2d3e4f: 2.24 bar, 31 °C, 5 s ago");
        assert_eq!(rows[1].go, Go::Set(SettingChange::Drive(DriveChange::Tyre(0, "Toyota-1c2d3e4f".into()))));
        s.drive.tyres[3] = "Toyota-1c2d3e4f".into();
        s.drive.tyre_unit = "psi".into();
        let (rows, ..) = page(Mode::Panel(4), &i, &s, Instant::now());
        assert_eq!((rows[1].note.as_str(), rows[1].go.clone()), ("Rear right", Go::Set(SettingChange::Drive(DriveChange::Tyre(3, String::new())))));
        assert!(rows[1].text.contains("32.5 psi"));
        let (rows, ..) = page(Mode::Panel(6), &i, &s, Instant::now());
        assert_eq!(rows[1].text, "Ignition now: high (on)");
        assert_eq!(rows[2].text, "Ignition input: GPIO 17 (pin 11)");
        let (rows, ..) = page(Mode::Panel(10), &i, &s, Instant::now());
        assert!(rows.iter().any(|r| r.go == Go::Set(SettingChange::Drive(DriveChange::AnalogZero(0, 0.5)))));
        assert_eq!(page(Mode::Panel(8), &i, &s, Instant::now()).0[0].go, Go::OpenAudio);
    }

    /// g-batch 7: a CH340 board's port, auto by default (the OBD adapter's), set to the mesh radio, then OBD, then
    /// auto again on the mesh panel; the role saved is what root reads, and a bad one is dropped.
    #[test]
    fn a_ports_role_steps_and_is_saved() {
        let mesh = KINDS.iter().position(|k| k.0 == "mesh").unwrap();
        let (mut s, i) = (Settings::default(), Info { ports: vec!["ttyUSB0".into()], ..Default::default() });
        let role = |s: &Settings| page(Mode::Panel(mesh), &i, s, Instant::now()).0.into_iter().find(|r| r.text.starts_with("USB serial port ttyUSB0")).unwrap();
        assert_eq!(role(&s).text, "USB serial port ttyUSB0: auto (by its chip)");
        let tap = role(&s).go;
        assert_eq!(tap, Go::Set(SettingChange::Drive(DriveChange::Serial("ttyUSB0".into()))));
        for want in ["the mesh radio", "the OBD-II adapter", "auto (by its chip)"] {
            s.drive.apply(DriveChange::Serial("ttyUSB0".into()));
            assert_eq!(role(&s).text, format!("USB serial port ttyUSB0: {want}"));
        }
        s.drive.apply(DriveChange::Serial("ttyUSB0".into()));
        assert_eq!(crate::vehicle::serial_line(&s.drive), "ttyUSB0=mesh\n");
        s.drive.apply(DriveChange::Serial("../sda".into()));
        s.drive.serial.insert("ttyACM1".into(), "radio".into());
        assert!(s.drive.sanitize());
        assert_eq!(s.drive.serial.len(), 1, "{:?}", s.drive.serial);
    }
}
