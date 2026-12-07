// SPDX-License-Identifier: GPL-3.0-or-later
//! Vehicle parts on the Devices page (docs/user/vehicle-bluetooth-and-climate.md, knobs-and-rings.md): the Bluetooth OBD-II
//! adapter's scan, pair and forget, the BLE tyre sensors' wheel learning, the second knob, the ring and the fan. Pure: the
//! display thread fills `Info` from the runtime (`vehicle::btobd`, `vehicle::blescan`, `parts`); the rows say what a tap does.

use oneauto_ctl::fan;

use super::devices::{Go, Row};
use crate::settings::{DriveChange, SettingChange, Settings};
use crate::parts::{FAN_PIN, PartsChange};
use crate::units::Units;
use crate::vehicle::{blescan, btobd};

/// What a part's tap asks of the runtime, besides a setting.
#[derive(Clone, Debug, PartialEq)]
pub enum PartsCmd {
    BtScan,
    BtPair(String),
    BtForget,
    /// The BLE tyre sensor learning for a wheel, and its cancel.
    Learn(usize),
    LearnCancel,
}

/// What the display thread gathers, with the rest of the Devices page's `Info`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Info {
    pub bt: btobd::View,
    pub ble: blescan::View,
    pub fan: Option<fan::Status>,
    /// The second knob's and the ring's own words ("" none yet), from their threads.
    pub knob: String,
    pub ring: String,
    /// root's pins file has the knob's and the fan's pins.
    pub pins: crate::parts::Pins,
    /// A BLE tyre sensor's wheel being learnt (the UI's own state, copied here so the page shows it).
    pub learn: Option<Learn>,
}

pub const CORNERS: [&str; 4] = ["Front left", "Front right", "Rear left", "Rear right"];

fn row(text: impl Into<String>, note: impl Into<String>, go: Go) -> Row {
    Row { text: text.into(), note: note.into(), info: false, bad: false, go }
}

fn info(text: impl Into<String>) -> Row {
    Row { text: text.into(), note: String::new(), info: true, bad: false, go: Go::Nothing }
}

fn set(c: PartsChange) -> Go {
    Go::Set(SettingChange::Parts(c))
}

/// "Pin 19 (GPIO 19, header pin 35)": the header's physical pin for the free GPIOs.
pub fn pin(p: u8) -> String {
    let header = match p {
        5 => 29,
        19 => 35,
        21 => 40,
        24 => 18,
        26 => 37,
        _ => 0,
    };
    format!("GPIO {p} (pin {header})")
}

/// The reconnect loop says "connected" when the broker has the link; if the car's telemetry is "no answer" (ignition off, a
/// wrong protocol) the page says that instead.
pub fn with_car(st: Option<oneauto_obd::btdev::Status>, car_silent: bool) -> Option<oneauto_obd::btdev::Status> {
    match st {
        Some(oneauto_obd::btdev::Status::Connected { name }) if car_silent => Some(oneauto_obd::btdev::Status::NoCar { name }),
        other => other,
    }
}

/// The Bluetooth OBD-II adapter's rows, under the OBD panel's own.
pub fn obd_rows(i: &Info, s: &Settings) -> Vec<Row> {
    let p = &s.parts;
    let mut rows = Vec::new();
    rows.push(info("Bluetooth adapter"));
    if p.obd_bt.is_empty() {
        rows.push(info(oneauto_obd::btdev::Status::None.words()));
    } else {
        let name = if p.obd_bt_name.is_empty() { p.obd_bt.clone() } else { p.obd_bt_name.clone() };
        let st = i.bt.status.clone().unwrap_or(oneauto_obd::btdev::Status::Connecting { name: name.clone(), attempt: 0 });
        rows.push(Row { bad: matches!(st, oneauto_obd::btdev::Status::NoCar { .. }), ..info(st.words()) });
        rows.push(row(format!("Forget {name}"), "Removes the pairing", Go::Parts(PartsCmd::BtForget)));
    }
    rows.push(row(if i.bt.scanning { "Scanning…".to_string() } else { "Scan for adapters".to_string() }, "About ten seconds", if i.bt.scanning { Go::Nothing } else { Go::Parts(PartsCmd::BtScan) }));
    if !i.bt.message.is_empty() {
        rows.push(info(i.bt.message.clone()));
    }
    for f in i.bt.found.iter().take(8) {
        let kind = match (f.spp, f.ble) {
            (_, true) if !f.spp => "Bluetooth LE",
            _ => "classic",
        };
        let signal = f.rssi.map_or(String::new(), |r| format!(", signal {r}"));
        let note = if i.bt.pairing.as_deref() == Some(f.addr.as_str()) { "Pairing…".to_string() } else if f.addr == p.obd_bt { "Remembered".to_string() } else { "Tap to pair".to_string() };
        rows.push(row(format!("{} ({kind}{signal})", if f.name.is_empty() { &f.addr } else { &f.name }), note, if i.bt.pairing.is_some() { Go::Nothing } else { Go::Parts(PartsCmd::BtPair(f.addr.clone())) }));
    }
    rows
}

/// Learning which BLE sensor is on which wheel: the first one whose pressure moves by `MOVE_KPA` after "Learn" is pressed
/// (let a little air out, or press the valve), not already on another wheel.
#[derive(Clone, Debug, PartialEq)]
pub struct Learn {
    pub corner: usize,
    base: Vec<(String, f64)>,
}

pub const MOVE_KPA: f64 = 15.0;

impl Learn {
    pub fn new(corner: usize, heard: &[(String, f64)]) -> Learn {
        Learn { corner: corner.min(3), base: heard.iter().filter(|h| h.0.starts_with("BLE-")).cloned().collect() }
    }

    /// The sensor found, from the heard list (id, kPa) and the ids already on other wheels.
    pub fn feed(&self, heard: &[(String, f64)], taken: &[String]) -> Option<String> {
        heard.iter().filter(|h| h.0.starts_with("BLE-") && !taken.contains(&h.0)).find(|h| self.base.iter().find(|b| b.0 == h.0).is_some_and(|b| (h.1 - b.1).abs() >= MOVE_KPA)).map(|h| h.0.clone())
    }
}

/// The BLE tyre sensors' rows, under the tyre panel's own: the switch, the scan's words, the four wheels.
pub fn tyre_rows(i: &Info, s: &Settings, heard: &[(String, f64)]) -> Vec<Row> {
    let learn = i.learn.as_ref();
    let on = s.parts.ble_tpms;
    let mut rows = vec![row(format!("Bluetooth tyre sensors: {}", if on { "on" } else { "off" }), "Change", set(PartsChange::BleTpms(!on)))];
    if !on {
        rows.push(info("Off: nothing scans. On, the adapter looks for the sensors' Bluetooth readings (the phone's wireless link shares it)"));
        return rows;
    }
    rows.push(info(if i.ble.line.is_empty() { "Starting the scan…".to_string() } else { i.ble.line.clone() }));
    let ids = &s.drive.tyres;
    for (c, name) in CORNERS.iter().enumerate() {
        let id = ids.get(c).filter(|t| !t.is_empty());
        let text = format!("{name}: {}", id.map_or("not learnt".to_string(), |t| t.clone()));
        match learn {
            Some(l) if l.corner == c => rows.push(Row { bad: false, ..row(format!("{name}: learning… let a little air out of this tyre"), "Cancel", Go::Parts(PartsCmd::LearnCancel)) }),
            _ => rows.push(row(text, if id.is_some() { "Learn again" } else { "Learn" }, Go::Parts(PartsCmd::Learn(c)))),
        }
    }
    if learn.is_some() && heard.iter().all(|h| !h.0.starts_with("BLE-")) {
        rows.push(info("No Bluetooth sensor heard yet: is the scan on and the sensor in range?"));
    }
    rows
}

/// The second knob, under the knob panel's own.
pub fn knob_rows(i: &Info, s: &Settings) -> Vec<Row> {
    let p = &s.parts;
    let mut rows = vec![info("Second knob on three GPIO pins (docs/user/knobs-and-rings.md)")];
    rows.push(row(format!("Second knob: {}", if p.knob2 { "on" } else { "off" }), "Change", set(PartsChange::Knob2(!p.knob2))));
    for (n, name) in ["A", "B", "Switch"].iter().enumerate() {
        rows.push(row(format!("Pin {name}: {}", pin(p.knob2_pins[n])), "Change", set(PartsChange::KnobPin(n, 1))));
    }
    if p.knob2 {
        let text = if i.pins.knob.is_none() { "Waiting for the pins: root sets them up when the knob is turned on (or restart)".to_string() } else if i.knob.is_empty() { "Reading the pins: turn the knob".to_string() } else { i.knob.clone() };
        rows.push(info(text));
    }
    let map = p.map();
    for (c, name, _) in oneauto_ctl::knobmap::CONTEXTS {
        rows.push(info(format!("A turn on {}: {}", name.to_lowercase(), map.turn(c).words())));
    }
    rows
}

/// The fan and the ring (one Devices entry, "Fan and LED ring").
pub fn parts_rows(i: &Info, s: &Settings, u: Units) -> Vec<Row> {
    let p = &s.parts;
    let mut rows = vec![row(format!("Fan: {}", if p.fan { "on" } else { "off" }), "Change", set(PartsChange::Fan(!p.fan)))];
    if p.fan {
        let st = match (&i.fan, i.pins.fan) {
            (Some(f), _) => fan_words(f, u),
            (None, None) => "Fan: waiting for root to set up the pin (restart if this stays)".into(),
            (None, Some(_)) => "Fan: starting".into(),
        };
        rows.push(Row { bad: i.fan.as_ref().is_some_and(|f| f.error.is_some()), ..info(st) });
    }
    rows.push(row(format!("Off below: {}", u.fmt_temp(f64::from(p.fan_off_c))), "Change", set(PartsChange::FanOffStep(1))));
    rows.push(row(format!("Full speed at: {}", u.fmt_temp(f64::from(p.fan_full_c))), "Change", set(PartsChange::FanFullStep(1))));
    rows.push(info(format!("The fan's switch is {} (docs/user/fan-wiring.md); with no CPU reading it runs at full speed", pin(FAN_PIN))));
    rows.push(row(format!("LED ring: {}", if p.ring { "on" } else { "off" }), "Change", set(PartsChange::Ring(!p.ring))));
    rows.push(row(format!("LEDs: {}", p.ring_leds), "More", set(PartsChange::RingLedsStep(1))));
    rows.push(row(format!("Brightness: {} %", p.ring_brightness), "More", set(PartsChange::RingBrightnessStep(1))));
    if p.ring {
        rows.push(Row { bad: i.ring.contains("cannot"), ..info(if i.ring.is_empty() { "Ring: starting".to_string() } else { i.ring.clone() }) });
    }
    rows.push(info("The ring shares SPI0 (GPIO 10) with a CAN HAT: use one or the other; config.txt needs dtparam=spi=on"));
    rows
}

/// The fan's words for the device list's line.
pub fn fan_words_for(i: &Info, s: &Settings) -> String {
    i.fan.as_ref().map_or_else(|| "Fan: starting".to_string(), |f| fan_words(f, s.units()))
}

/// A fan's status in the user's units.
pub fn fan_words(f: &fan::Status, u: Units) -> String {
    if let Some(e) = &f.error {
        return format!("Fan: cannot be driven ({e}); check the wiring and the pin set-up");
    }
    match f.temp_c {
        None => "Fan: full speed, the CPU temperature cannot be read".into(),
        Some(t) if f.percent == 0 => format!("Fan: off, CPU {}", u.fmt_temp(t)),
        Some(t) => format!("Fan: {} %, CPU {}", f.percent, u.fmt_temp(t)),
    }
}

/// A fan curve's two numbers and the three Settings rows' text.
pub fn settings_text(b: super::app::ButtonId, s: &Settings) -> Option<(String, &'static str, bool)> {
    use super::app::ButtonId as B;
    let on = |b: bool| if b { "on" } else { "off" };
    let p = &s.parts;
    let u = s.units();
    Some(match b {
        B::BtObd => (
            if p.obd_bt.is_empty() { "Bluetooth OBD-II adapter".to_string() } else { format!("Bluetooth OBD-II adapter: {}", if p.obd_bt_name.is_empty() { &p.obd_bt } else { &p.obd_bt_name }) },
            "scan, pair and forget under Devices",
            true,
        ),
        B::BleTpms => (format!("Bluetooth tyre sensors: {}", on(p.ble_tpms)), "looks for sensors over Bluetooth; learn their wheels under Devices", false),
        B::FanSwitch => (format!("Fan: {}", on(p.fan)), "a fan on GPIO 24 by the CPU's temperature", false),
        B::FanOff => (format!("Fan off below: {}", u.fmt_temp(f64::from(p.fan_off_c))), "", false),
        B::FanFull => (format!("Fan full at: {}", u.fmt_temp(f64::from(p.fan_full_c))), "", false),
        B::Knob2 => (format!("Second knob: {}", on(p.knob2)), "three GPIO pins; set under Devices", false),
        B::KnobMap => (format!("Knob turn: {}", crate::parts::KNOB_MAPS.iter().find(|m| m.0 == p.knob_map).map_or("Custom table", |m| m.1)), "what a turn does on each kind of page", false),
        B::RingSwitch => (format!("LED ring: {}", on(p.ring)), "WS2812 on SPI0; needs dtparam=spi=on in config.txt", false),
        B::RingBright => (format!("Ring brightness: {} %", p.ring_brightness), "", false),
        B::ClimateProfile => (format!("Climate profile: {}", if p.climate.is_empty() { "none" } else { &p.climate }), "a file in dbc/ on the data partition", false),
        _ => return None,
    })
}

/// The change a Settings step of a parts row asks for.
pub fn change(b: super::app::ButtonId, s: &Settings, by: i32, profiles: &[String]) -> Option<SettingChange> {
    use super::app::ButtonId as B;
    let p = &s.parts;
    let c = match b {
        B::BleTpms => PartsChange::BleTpms(!p.ble_tpms),
        B::FanSwitch => PartsChange::Fan(!p.fan),
        B::FanOff => PartsChange::FanOffStep(by),
        B::FanFull => PartsChange::FanFullStep(by),
        B::Knob2 => PartsChange::Knob2(!p.knob2),
        B::KnobMap => {
            let names: Vec<&str> = crate::parts::KNOB_MAPS.iter().map(|m| m.0).collect();
            let i = names.iter().position(|n| *n == p.knob_map).unwrap_or(0) as i32;
            PartsChange::KnobMap(names[(i + by).rem_euclid(names.len() as i32) as usize].into())
        }
        B::RingSwitch => PartsChange::Ring(!p.ring),
        B::RingBright => PartsChange::RingBrightnessStep(by),
        B::ClimateProfile => {
            let mut list = vec![String::new()];
            list.extend(profiles.iter().cloned());
            let i = list.iter().position(|n| *n == p.climate).unwrap_or(0) as i32;
            PartsChange::Climate(list[(i + by).rem_euclid(list.len() as i32) as usize].clone())
        }
        _ => return None,
    };
    Some(SettingChange::Parts(c))
}

/// The wheel learnt: the setting that puts `id` on `corner` (the same as the 433 MHz pairing page's).
pub fn learnt(corner: usize, id: &str) -> SettingChange {
    SettingChange::Drive(DriveChange::Tyre(corner, id.to_string()))
}

/// The `*.profile` files in `dir` (stems, sorted, at most 16): the Climate profile row's choices.
pub fn profiles(dir: &std::path::Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok()?.strip_suffix(".profile").map(str::to_string))
        .filter(|s| crate::parts::stem_ok(s))
        .take(16)
        .collect();
    v.sort();
    v
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_connected_adapter_with_a_silent_car_says_so() {
        use oneauto_obd::btdev::Status as S;
        let c = Some(S::Connected { name: "OBDII".into() });
        assert_eq!(super::with_car(c.clone(), true), Some(S::NoCar { name: "OBDII".into() }));
        assert_eq!(super::with_car(c.clone(), false), c);
        let t = Some(S::Connecting { name: "OBDII".into(), attempt: 1 });
        assert_eq!(super::with_car(t.clone(), true), t, "only a connected link can be 'no answer'");
        assert_eq!(super::with_car(None, true), None);
    }

    use super::*;

    fn heard(v: &[(&str, f64)]) -> Vec<(String, f64)> {
        v.iter().map(|(i, k)| (i.to_string(), *k)).collect()
    }

    #[test]
    fn learning_picks_the_sensor_whose_pressure_moves_and_not_one_already_placed() {
        let start = heard(&[("BLE-a", 230.0), ("BLE-b", 231.0), ("Toyota-1", 220.0)]);
        let l = Learn::new(1, &start);
        assert_eq!(l.feed(&start, &[]), None, "nothing moved");
        assert_eq!(l.feed(&heard(&[("BLE-a", 229.0), ("BLE-b", 214.0)]), &[]), Some("BLE-b".into()));
        assert_eq!(l.feed(&heard(&[("BLE-a", 229.0), ("BLE-b", 214.0)]), &["BLE-b".into()]), None, "b is on another wheel");
        assert_eq!(l.feed(&heard(&[("Toyota-1", 100.0)]), &[]), None, "a 433 MHz sensor is the other page's");
        assert_eq!(l.feed(&heard(&[("BLE-new", 100.0)]), &[]), None, "a sensor first heard now has no start to compare with");
    }

    #[test]
    fn the_obd_rows_say_what_to_do_in_plain_words() {
        let s = Settings::default();
        let mut i = Info::default();
        let r = obd_rows(&i, &s);
        assert!(r.iter().any(|r| r.text.contains("No Bluetooth adapter yet")), "{r:?}");
        assert!(r.iter().any(|r| r.text == "Scan for adapters" && r.go == Go::Parts(PartsCmd::BtScan)));
        i.bt.found = vec![oneauto_obd::btdev::Found { addr: "AA:BB:CC:DD:EE:01".into(), name: "OBDII".into(), rssi: Some(-60), paired: false, spp: true, ble: false, phone: false }];
        i.bt.message = "1 found: tap one to pair".into();
        let r = obd_rows(&i, &s);
        assert!(r.iter().any(|r| r.text == "OBDII (classic, signal -60)" && r.go == Go::Parts(PartsCmd::BtPair("AA:BB:CC:DD:EE:01".into()))));
        let mut s = Settings::default();
        s.parts.obd_bt = "AA:BB:CC:DD:EE:01".into();
        s.parts.obd_bt_name = "OBDII".into();
        i.bt.status = Some(oneauto_obd::btdev::Status::Connecting { name: "OBDII".into(), attempt: 3 });
        let r = obd_rows(&i, &s);
        assert!(r.iter().any(|r| r.text.contains("is not answering (try 3)")), "{r:?}");
        assert!(r.iter().any(|r| r.text == "Forget OBDII"));
        i.bt.pairing = Some("AA:BB:CC:DD:EE:01".into());
        assert!(obd_rows(&i, &s).iter().filter(|r| r.text.starts_with("OBDII (")).all(|r| r.go == Go::Nothing), "no second pairing meanwhile");
    }

    #[test]
    fn the_tyre_rows_learn_each_wheel() {
        let mut s = Settings::default();
        let i = Info::default();
        let r = tyre_rows(&i, &s, &[]);
        assert_eq!(r.len(), 2, "off: the switch and why");
        s.parts.ble_tpms = true;
        s.drive.tyres = vec!["BLE-aa".into(), String::new(), String::new(), String::new()];
        let r = tyre_rows(&i, &s, &[]);
        assert!(r.iter().any(|r| r.text == "Front left: BLE-aa" && r.note == "Learn again"));
        assert!(r.iter().any(|r| r.text == "Rear right: not learnt" && r.go == Go::Parts(PartsCmd::Learn(3))));
        let l = Learn::new(1, &[]);
        let r = tyre_rows(&Info { learn: Some(l), ..Info::default() }, &s, &[]);
        assert!(r.iter().any(|r| r.text.starts_with("Front right: learning")));
    }

    #[test]
    fn the_parts_rows_follow_the_units_and_the_fan_failure_words() {
        let mut s = Settings::default();
        let mut i = Info::default();
        s.parts.fan = true;
        assert!(parts_rows(&i, &s, s.units()).iter().any(|r| r.text.contains("waiting for root")));
        i.fan = Some(fan::Status { percent: 60, temp_c: Some(68.0), error: None });
        let r = parts_rows(&i, &s, s.units());
        assert!(r.iter().any(|r| r.text == "Fan: 60 %, CPU 68 °C"), "{:?}", r.iter().map(|r| &r.text).collect::<Vec<_>>());
        assert!(r.iter().any(|r| r.text == "Off below: 55 °C"));
        s.units.set_preset("us");
        assert!(parts_rows(&i, &s, s.units()).iter().any(|r| r.text == "Off below: 131 °F"));
        i.fan = Some(fan::Status { percent: 100, temp_c: None, error: None });
        assert!(parts_rows(&i, &s, s.units()).iter().any(|r| r.text.contains("full speed, the CPU temperature cannot be read")));
        i.fan = Some(fan::Status { percent: 0, temp_c: Some(40.0), error: Some("permission denied".into()) });
        assert!(parts_rows(&i, &s, s.units()).iter().any(|r| r.bad && r.text.contains("cannot be driven")));
    }

    #[test]
    fn settings_steps_cycle_and_the_profile_row_walks_the_files() {
        use super::super::app::ButtonId as B;
        let mut s = Settings::default();
        assert_eq!(change(B::FanFull, &s, 1, &[]), Some(SettingChange::Parts(PartsChange::FanFullStep(1))));
        assert_eq!(change(B::KnobMap, &s, 1, &[]), Some(SettingChange::Parts(PartsChange::KnobMap("scroll".into()))));
        let files = vec!["mycar".to_string(), "other".to_string()];
        assert_eq!(change(B::ClimateProfile, &s, 1, &files), Some(SettingChange::Parts(PartsChange::Climate("mycar".into()))));
        s.parts.climate = "other".into();
        assert_eq!(change(B::ClimateProfile, &s, 1, &files), Some(SettingChange::Parts(PartsChange::Climate(String::new()))), "back to none");
        assert_eq!(change(B::Wireless, &s, 1, &[]), None);
        assert_eq!(settings_text(B::ClimateProfile, &s).unwrap().0, "Climate profile: other");
    }

    #[test]
    fn profiles_are_the_safe_stems_only() {
        let d = std::env::temp_dir().join(format!("oneauto-prof-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        for n in ["b.profile", "a.profile", "bad name.profile", "x.dbc", ".profile"] {
            std::fs::write(d.join(n), "").unwrap();
        }
        assert_eq!(profiles(&d), ["a", "b"]);
        assert!(profiles(&d.join("none")).is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }
}
