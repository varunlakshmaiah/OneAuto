// SPDX-License-Identifier: GPL-3.0-or-later
//! vehnet: the Devices page's rows for the vehicle networks: the CAN interfaces (the car's, listen-only, and the
//! maintainer's sensor bus), the sensor bus's nodes and the canbox. Pure, as devices.rs: from its `Info` and the settings.

use super::devices::{Go, Info, Row, State};
use crate::settings::{SettingChange, Settings};
use crate::vehicle::can::{CanChange, CanSettings};

fn row(text: impl Into<String>, note: impl Into<String>, go: Go) -> Row {
    Row { text: text.into(), note: note.into(), info: false, bad: false, go }
}

fn info(text: impl Into<String>, note: impl Into<String>) -> Row {
    Row { text: text.into(), note: note.into(), info: true, bad: false, go: Go::Nothing }
}

/// Detect's answer for one of this module's kinds.
pub fn detected(i: &Info, id: &str) -> Option<(bool, String)> {
    let what = if id == "sensorbus" { "bus" } else { id };
    match i.can.found.iter().find(|f| f.0 == what) {
        Some(f) => Some((f.1, f.2.clone())),
        None if i.can.detect_done.is_some() => Some((false, "the CAN process gave no answer".into())),
        None => None,
    }
}

/// An added kind's state: working or not, and why.
pub fn state(i: &Info, s: &Settings, id: &str) -> (State, String) {
    let m = &i.can;
    let why = |what: &str| m.status(what).map(|x| x.1.to_string());
    let (ok, text) = match id {
        "can" => {
            let real: Vec<_> = m.ifaces.iter().filter(|x| !x.name.starts_with("sim")).collect();
            let ok = real.iter().any(|x| x.state != "down" && x.rx > 0);
            let text = real.iter().map(|x| format!("{} {}", x.name, x.state)).collect::<Vec<_>>().join(", ");
            let text = if !text.is_empty() { text } else { s.can.ifaces.first().and_then(|x| why(&x.name)).unwrap_or_else(|| m.link.clone()) };
            (ok, text)
        }
        "canbox" => (m.status("canbox").is_some_and(|x| x.0 == "data" && !x.1.contains(": 0 frames")), why("canbox").unwrap_or_else(|| m.link.clone())),
        "sensorbus" => {
            let online = m.nodes.iter().filter(|n| n.state == "online").count();
            let text = if !bus_wired(s) { "no interface is the sensor bus: CAN interfaces, tap can1 twice (only if it is wired to the sensor bus)".to_string() } else if online > 0 { format!("{online} node(s) online") } else { why("bus").unwrap_or_else(|| "no node heard yet".into()) };
            (online > 0, text)
        }
        _ => (false, why(id).unwrap_or_else(|| m.link.clone())),
    };
    (if ok { State::Working } else { State::NoData }, if text.is_empty() { "the CAN process is starting".into() } else { text })
}

/// A sensor bus to listen on: an interface confirmed as one (with CAN interfaces added), or the simulator's.
fn bus_wired(s: &Settings) -> bool {
    s.can.sim || (s.drive.has("can") && s.can.ifaces.iter().any(|i| i.role == "bus"))
}

/// A value's unit as a channel's (the sensor bus says "deg" and "-" where the channels say "°" and "").
fn same_unit(chan: &str, unit: &str) -> bool {
    chan == unit || (unit == "deg" && chan == "°") || (unit == "-" && chan.is_empty())
}

/// The next choice for a value's channel: the suggestion, each channel of its unit, then not published.
fn next_channel(cur: &str, unit: &str, suggested: &str) -> String {
    // M2: "" (not shown, the start) first offers the node's own suggestion, which only the maintainer's tap makes a channel.
    let mut opts: Vec<String> = vec![String::new()];
    opts.extend(oneauto_sensors::chan::Chan::by_name(suggested).map(|c| c.name().to_string()));
    opts.extend(oneauto_sensors::chan::CHANS.iter().filter(|c| same_unit(c.2, unit) && c.1 != suggested).map(|c| c.1.to_string()));
    opts.push("-".into());
    let at = opts.iter().position(|o| o == cur).unwrap_or(0);
    opts[(at + 1) % opts.len()].clone()
}

fn role_words(role: &str) -> &'static str {
    match role {
        "bus" => "OneAuto's sensor bus",
        "confirm" => "the car's bus (listen-only); tap again to make it the sensor bus",
        _ => "the car's bus, listen-only",
    }
}

/// The panel's rows for one of this module's kinds (after its Add or Remove and Detect rows).
pub fn panel(id: &str, i: &Info, s: &Settings) -> Vec<Row> {
    let set = |c| Go::Set(SettingChange::Can(c));
    let c: &CanSettings = &s.can;
    let mut rows = Vec::new();
    if id == "can" {
        for (n, x) in c.ifaces.iter().enumerate() {
            let note = if x.role == "confirm" { "Only if wired to the sensor bus" } else { "Change" };
            rows.push(row(format!("{}: {}", x.name, role_words(&x.role)), note, set(CanChange::Role(n))));
            rows.push(row(format!("{} bit rate: {} kbit/s", x.name, x.bitrate / 1000), "Change", set(CanChange::Bitrate(n))));
        }
        for x in &i.can.ifaces {
            let mut r = info(format!("{}: {}, {} frames, {} receive errors, {} bus-offs, load {:.1} %", x.name, x.state, x.rx, x.rx_err, x.bus_off, x.load), if x.role == oneauto_can::proto::Role::Car { "Listen-only" } else { "Sensor bus" });
            r.bad = x.state == "busoff" || x.state == "passive";
            rows.push(r);
        }
        for (what, state, text) in i.can.status.iter().filter(|s| oneauto_can::frame::iface_ok(&s.0)) {
            if state == "absent" {
                rows.push(info(format!("{what}: {text}"), "Not there"));
            }
        }
        // vehnet 3: the live sniffer, on each interface that runs.
        for x in &i.can.ifaces {
            rows.push(row(format!("Open the live CAN sniffer on {}", x.name), "Read-only", Go::Sniff(x.name.clone())));
        }
        // vehnet 2: the signal database: what the DBC files decode, or where to put one.
        match i.can.status("dbc") {
            Some((st, text)) => rows.push(info(format!("Signal database: {text}"), if st == "data" { "Decoding" } else { "Nothing decoded" })),
            None => rows.push(info("Signal database: a car's DBC and its .map go in dbc/ on the data partition (CHANGELOG.md)", "")),
        }
        rows.push(row(format!("Simulator: {}", if c.sim { "on (sim0 the invented car, sim1 the sensor bus)" } else { "off" }), "Change", set(CanChange::Sim(!c.sim))));
        rows.push(info("The car's buses are only listened to: root brings them up listen-only, and OneAuto opens them with no way to send", ""));
    }
    if id == "canbox" {
        let profile = if c.canbox == "hiworld" { "HiWorld" } else { "Raise (38400 baud)" };
        rows.push(row(format!("Protocol: {profile}"), "Change", set(CanChange::CanboxProfile)));
        rows.push(row(format!("Port: {}", if c.canbox_port == "auto" { "automatic (the header's UART, then USB)" } else { &c.canbox_port }), "Change", set(CanChange::CanboxPort)));
        rows.push(row(format!("Logging raw frames to the media partition: {}", if c.canbox_log { "on, for a day" } else { "off" }), "Change", set(CanChange::CanboxLog(!c.canbox_log))));
        // M2: off until the maintainer has checked the canbox's reverse against the car (a day's log).
        rows.push(row(format!("Reverse camera on the canbox's reverse: {}", if c.reverse { "on" } else { "off" }), "Only once its reverse is checked", set(CanChange::Reverse(!c.reverse))));
        let v = |ch| i.values.iter().find(|x| x.0 == ch).map(|x| x.1);
        let on = |ch| v(ch).map_or("–", |x| if x > 0.5 { "on" } else { "off" });
        use oneauto_sensors::chan::Chan;
        rows.push(info(format!("ACC {}, reverse {}, lights {}", on(Chan::Acc), on(Chan::Reverse), on(Chan::Lights)), ""));
        let doors: Vec<&str> = [(Chan::Door0, "front left"), (Chan::Door1, "front right"), (Chan::Door2, "rear left"), (Chan::Door3, "rear right"), (Chan::Boot, "boot")].into_iter().filter(|(ch, _)| v(*ch).is_some_and(|x| x > 0.5)).map(|d| d.1).collect();
        if v(Chan::Door0).is_some() {
            rows.push(info(if doors.is_empty() { "Doors: all closed".to_string() } else { format!("Open: {}", doors.join(", ")) }, ""));
        }
        if let Some(p) = v(Chan::ParkRear) {
            rows.push(info(format!("Rear sensors: {}", if p >= 100.0 { "clear".to_string() } else { format!("{p:.0} % of the way to clear") }), ""));
        }
        if !i.can.keys.is_empty() {
            let k: Vec<String> = i.can.keys.iter().filter(|k| k.1).map(|k| k.0.replace('_', " ")).collect();
            rows.push(info(format!("Keys pressed: {}", k.join(", ")), "Controls can teach them"));
        }
        rows.push(row("Open Controls: give a steering-wheel key another action", "", Go::OpenControls));
        rows.push(info("Frame types for Ford boxes are to be confirmed with a real box: log for a day, then compare with what was pressed", ""));
    }
    if id == "sensorbus" {
        if !bus_wired(s) {
            rows.push(info("No interface is the sensor bus yet: CAN interfaces, tap can1 twice (only if it is wired to the sensor bus, never the car's), or switch the simulator on", ""));
        }
        if let Some((st, text)) = i.can.status("bus").filter(|x| x.0 != "data") {
            let mut r = info(text.to_string(), if st == "conflict" { "Conflict" } else { "Not sending" });
            r.bad = true;
            rows.push(r);
        }
        for n in &i.can.nodes {
            let named = c.nodes.iter().find(|x| x.uid == format!("{:08x}", n.uid)).map(|x| x.name.clone()).filter(|x| !x.is_empty());
            let name = match (&named, n.name.is_empty()) {
                (Some(o), _) => format!("{o} ({})", if n.name.is_empty() { "not announced" } else { &n.name }),
                (None, false) => n.name.clone(),
                (None, true) => "not announced yet".into(),
            };
            let mut r = row(format!("Node {}: {name}, firmware {}, {}", n.id, n.fw, n.state), "Rename", set(CanChange::NodeName(n.uid)));
            r.bad = n.state != "online";
            rows.push(r);
            for (k, v) in n.values.iter().enumerate() {
                let decimals = (-i32::from(v.exp)).clamp(0, 3) as usize;
                let reading = v.last.map_or("no reading".into(), |(x, _)| {
                    let (shown, unit, decimals) = s.units().localise(&v.unit, x, decimals);
                    format!("{shown:.decimals$} {}", if unit == "-" { "" } else { &unit })
                });
                let chosen = c.nodes.iter().find(|x| x.uid == format!("{:08x}", n.uid)).and_then(|x| x.map.get(k)).cloned().unwrap_or_default();
                let to = match chosen.as_str() {
                    "-" => "not shown".to_string(),
                    "" if oneauto_sensors::chan::Chan::by_name(&v.chan).is_none() => "not shown (no suggestion)".to_string(),
                    "" => format!("not shown (it suggests {}: Change to use it)", v.chan),
                    ch => ch.to_string(),
                };
                rows.push(row(format!("   {}: {} → {to}", if v.name.is_empty() { "value" } else { &v.name }, reading.trim_end()), "Change", set(CanChange::NodeMap(n.uid, k as u8, next_channel(&chosen, &v.unit, &v.chan)))));
            }
        }
        if i.can.nodes.is_empty() && bus_wired(s) {
            rows.push(info("No node heard yet: a node announces itself when it starts (docs/design/sensor-bus.md)", ""));
        }
        rows.push(row("Ask every node to announce again", "", Go::Can(oneauto_can::proto::Cmd::Announce)));
    }
    rows
}

/// vehnet 7: the gear ratios learnt while driving, and the table to confirm once all five gears are known.
pub fn gear_rows(i: &Info, s: &Settings) -> Vec<Row> {
    let (clusters, proposal) = &i.gears;
    let u = s.units();
    let list = |g: &[f64]| g.iter().map(|x| format!("{:.1}", u.speed(*x))).collect::<Vec<_>>().join(", ");
    let mut rows = Vec::new();
    if clusters.is_empty() {
        rows.push(info(format!("Gear ratios: learnt while you drive steadily in each gear ({} per 1000 rpm)", u.speed_unit()), ""));
    } else {
        let seen: Vec<f64> = clusters.iter().map(|c| c.0).collect();
        rows.push(info(format!("Gear ratios learnt: {} ({} of 5 gears)", list(&seen), clusters.len()), ""));
    }
    if let Some(p) = proposal.as_ref().filter(|p| **p != s.drive.gears) {
        rows.push(row(format!("Use the learnt ratios {} (now {})", list(p), list(&s.drive.gears)), "Confirm", Go::Set(SettingChange::Can(CanChange::Gears(p.clone())))));
    }
    rows
}

/// The bytes in hex, those that changed in the last two seconds in brackets.
fn bytes(hex: &str, changed: u8) -> String {
    (0..hex.len() / 2).map(|b| if changed >> b & 1 == 1 { format!("[{}]", &hex[2 * b..2 * b + 2]) } else { hex[2 * b..2 * b + 2].to_string() }).collect::<Vec<_>>().join(" ")
}

/// vehnet 3: the live CAN sniffer: each identifier with its length, rate and bytes (the changing ones in brackets);
/// after "Mark event", the identifiers whose bytes changed around the mark first. Read-only: it only shows what the
/// process heard. The top button marks; the first row captures to the media partition.
pub fn sniffer(i: &Info) -> (Vec<Row>, String, &'static str) {
    use oneauto_can::proto::Cmd;
    let m = &i.can;
    let iface = m.status("sniff").filter(|s| s.0 == "on").map(|s| s.1.to_string());
    let capturing = m.status("capture").filter(|s| s.0 == "on").map(|s| s.1.to_string());
    let mut rows = vec![match &capturing {
        Some(path) => row(format!("Capturing to {path}"), "Stop", Go::Can(Cmd::Capture(false))),
        None => row("Capture to a file on the media partition (candump format)", "Start", Go::Can(Cmd::Capture(true))),
    }];
    if let Some(("error", why)) = m.status("capture") {
        let mut r = info(format!("Capture: {why}"), "");
        r.bad = true;
        rows.push(r);
    }
    for (pos, id, score, b) in &m.ranks {
        let which: Vec<String> = (0..8).filter(|k| b >> k & 1 == 1).map(|k| k.to_string()).collect();
        rows.push(info(format!("Mark: {pos}. {id}, bytes {} changed {score:.0} times more than usual", which.join(", ")), "Ranked"));
    }
    for (id, len, rate, hex, changed) in &m.sniff {
        let mut r = info(format!("{id}  {len} B  {rate:.1}/s  {}", bytes(hex, *changed)), if *changed != 0 { "Changing" } else { "" });
        r.bad = m.ranks.first().is_some_and(|x| x.1 == *id);
        rows.push(r);
    }
    let note = match &iface {
        Some(n) if m.sniff.is_empty() => format!("Sniffing {n}: nothing heard yet"),
        Some(n) => format!("Sniffing {n}: {} identifiers. Press Mark event while you press a car button", m.sniff.len()),
        None => "Starting the sniffer…".into(),
    };
    (rows, note, "Mark event")
}

#[cfg(test)]
mod tests {
    use super::*;
    use oneauto_can::proto::Line;
    use std::time::Instant;

    #[test]
    fn the_can_panel_shows_each_interface_and_asks_before_a_sensor_bus() {
        let mut s = Settings::default();
        let mut i = Info::default();
        for l in ["if can0 car up 500000 1200 0 0 0 12.5", "@can1 absent no such interface (is the CAN HAT's overlay loaded and the interface up?)"] {
            i.can.line(Line::decode(l).unwrap(), Instant::now(), &mut |_, _, _| {});
        }
        let rows = panel("can", &i, &s);
        assert_eq!(rows[0].text, "can0: the car's bus, listen-only");
        assert_eq!(rows[0].go, Go::Set(SettingChange::Can(CanChange::Role(0))));
        assert!(rows.iter().any(|r| r.text == "can0: up, 1200 frames, 0 receive errors, 0 bus-offs, load 12.5 %"), "{rows:?}");
        assert!(rows.iter().any(|r| r.text.starts_with("can1: no such interface")), "{rows:?}");
        s.can.apply(CanChange::Role(1));
        assert_eq!(panel("can", &i, &s)[2].note, "Only if wired to the sensor bus");
        s.drive.added.push("can".into());
        assert_eq!(state(&i, &s, "can"), (State::Working, "can0 up".into()));
        assert!(panel("can", &i, &s).iter().any(|r| r.go == Go::Sniff("can0".into())));
    }

    #[test]
    fn sensor_bus_nodes_are_listed_renamed_and_mapped() {
        let mut s = Settings::default();
        s.can.sim = true;
        let mut i = Info::default();
        let mut got = Vec::new();
        for l in ["node 12 online 5ea50012 1.2 Oil sender", "nval 12 0 °C -1 500 engine.oil_temp_c Oil temp", "nval 12 1 % 0 5000 - Humidity", "nv 12 0 93.5", "nv 12 1 40"] {
            i.can.line(Line::decode(l).unwrap(), Instant::now(), &mut |c, v, _| got.push((c, v)));
        }
        assert!(got.is_empty(), "M2: a node's suggestion is never published before the maintainer picks it: {got:?}");
        let rows = panel("sensorbus", &i, &s);
        assert_eq!(rows[0].text, "Node 12: Oil sender, firmware 1.2, online");
        assert_eq!(rows[1].text, "   Oil temp: 93.5 °C → not shown (it suggests engine.oil_temp_c: Change to use it)");
        assert_eq!(rows[1].go, Go::Set(SettingChange::Can(CanChange::NodeMap(0x5EA5_0012, 0, "engine.oil_temp_c".into()))), "the first tap takes it");
        assert_eq!(rows[2].text, "   Humidity: 40 % → not shown (no suggestion)");
        // Rename, then map the humidity to the first channel in % and the temperature off.
        s.can.apply(CanChange::NodeName(0x5EA5_0012));
        let Go::Set(SettingChange::Can(CanChange::NodeMap(uid, 1, to))) = rows[2].go.clone() else { panic!("{:?}", rows[2].go) };
        assert_eq!(to, "driver.pedal_pct");
        s.can.apply(CanChange::NodeMap(uid, 1, to));
        s.can.apply(CanChange::NodeMap(uid, 0, "-".into()));
        i.can.cfg = s.can.clone();
        got.clear();
        for l in ["nv 12 0 94", "nv 12 1 41"] {
            i.can.line(Line::decode(l).unwrap(), Instant::now(), &mut |c, v, _| got.push((c, v)));
        }
        assert_eq!(got, [(oneauto_sensors::chan::Chan::PedalPct, 41.0)]);
        let rows = panel("sensorbus", &i, &s);
        assert_eq!(rows[0].text, "Node 12: Engine bay (Oil sender), firmware 1.2, online");
        assert_eq!(rows[1].text, "   Oil temp: 94.0 °C → not shown");
        assert_eq!(state(&i, &s, "sensorbus"), (State::Working, "1 node(s) online".into()));
        assert_eq!(rows.last().unwrap().go, Go::Can(oneauto_can::proto::Cmd::Announce));
    }

    #[test]
    fn the_canbox_panel_shows_its_settings_state_and_keys() {
        let mut s = Settings::default();
        s.drive.added.push("canbox".into());
        let mut i = Info::default();
        let mut got = Vec::new();
        for l in ["@canbox data Raise on /dev/ttyUSB0: 12 frames, 0 refused", "v box body.reverse 1", "v box body.door.0 1", "v box body.door.1 0", "key next 1", "key next 0"] {
            i.can.line(Line::decode(l).unwrap(), Instant::now(), &mut |c, v, _| got.push((c, v)));
        }
        i.values = got.clone();
        assert_eq!(state(&i, &s, "canbox"), (State::Working, "Raise on /dev/ttyUSB0: 12 frames, 0 refused".into()));
        let rows = panel("canbox", &i, &s);
        assert_eq!(rows[0].go, Go::Set(SettingChange::Can(CanChange::CanboxProfile)));
        assert_eq!(rows[2].go, Go::Set(SettingChange::Can(CanChange::CanboxLog(true))));
        assert!(rows.iter().any(|r| r.text == "ACC –, reverse on, lights –"), "{rows:?}");
        assert!(rows.iter().any(|r| r.text == "Open: front left"), "{rows:?}");
        assert!(rows.iter().any(|r| r.text == "Keys pressed: next"), "{rows:?}");
    }

    #[test]
    fn learnt_gears_are_proposed_and_confirmed() {
        let mut s = Settings::default();
        let mut i = Info::default();
        assert_eq!(gear_rows(&i, &s).len(), 1);
        let p = vec![9.1, 16.9, 25.4, 34.0, 42.8];
        i.gears = (p.iter().map(|x| (*x, 20)).collect(), Some(p.clone()));
        let rows = gear_rows(&i, &s);
        assert_eq!(rows[0].text, "Gear ratios learnt: 9.1, 16.9, 25.4, 34.0, 42.8 (5 of 5 gears)");
        let Go::Set(c) = rows[1].go.clone() else { panic!() };
        let SettingChange::Can(c) = c else { panic!() };
        crate::vehicle::can::apply(&mut s, c);
        assert_eq!(s.drive.gears, p);
        assert_eq!(gear_rows(&i, &s).len(), 1, "nothing more to confirm");
        crate::vehicle::can::apply(&mut s, CanChange::Gears(vec![5.0, 4.0, 3.0, 2.0, 1.0]));
        assert_eq!(s.drive.gears, p, "a falling table is refused");
    }

    #[test]
    fn the_sniffer_lists_identifiers_and_the_ranking() {
        let mut i = Info::default();
        for l in ["@sniff on can0", "sn can0 310 2 5.0 0100 01", "sn can0 0F0 3 10.0 0A55AF 05", "rank 1 can0 310 4.0 01"] {
            i.can.line(Line::decode(l).unwrap(), Instant::now(), &mut |_, _, _| {});
        }
        let (rows, note, action) = sniffer(&i);
        assert_eq!(action, "Mark event");
        assert!(note.starts_with("Sniffing can0: 2 identifiers"), "{note}");
        assert_eq!(rows[0].go, Go::Can(oneauto_can::proto::Cmd::Capture(true)));
        assert_eq!(rows[1].text, "Mark: 1. 310, bytes 0 changed 4 times more than usual");
        assert_eq!(rows[2].text, "0F0  3 B  10.0/s  [0A] 55 [AF]");
        assert_eq!((rows[3].text.as_str(), rows[3].bad), ("310  2 B  5.0/s  [01] 00", true));
    }
}
