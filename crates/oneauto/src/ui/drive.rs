// SPDX-License-Identifier: GPL-3.0-or-later
//! drive: the Drive views' text and bars from the Drive model (tier 3: nothing here runs before a Drive view or an
//! alert needs it). The missing-signal rule lives here: a fresh value shows; a stale one is dimmed with its age; an
//! absent one is never a zero: its tile collapses (the rest grow) and the Main view says what is hidden and why, or
//! a substitute takes its place, outlined, with the reason. Every property is set only when it changed, so a frame
//! redraws only the values that moved.

use std::time::Instant;

use oneauto_sensors::chan::{Chan, State};
use slint::{ComponentHandle, SharedString};

use super::app::{App, ButtonId, DriveData, DriveFig, DriveTile, SensorRow, TyreCell};
use super::put_rows;
use crate::settings::DriveSettings;
use crate::units::{Press, Units};
use crate::vehicle::drag;
use crate::vehicle::drive::{Cal, Drive, SENSORS, Shown};

pub const VIEWS: [&str; 8] = ["Main", "Touring", "Engine", "Diagnostics", "Track day", "Night", "Sensors", "Drag runs"];
pub const SENSORS_VIEW: usize = 6;

/// The view's own buttons for the knob's line, before the strip's two keys.
pub fn controls(view: usize) -> Vec<ButtonId> {
    let own: &[ButtonId] = match view {
        3 => &[ButtonId::ReadCodes, ButtonId::ClearCodes],
        4 => &[ButtonId::LapMark],
        7 => &[ButtonId::DragArm, ButtonId::DragClear],
        6 => &[ButtonId::ImuCal, ButtonId::ImuAxis, ButtonId::Devices, ButtonId::TyreFl, ButtonId::TyreFr, ButtonId::TyreRl, ButtonId::TyreRr],
        _ => &[],
    };
    own.iter().copied().chain([ButtonId::DrivePrev, ButtonId::DriveNext]).collect()
}

/// A number with `d` decimals and thousands separated ("2,180").
pub fn num(v: f64, d: usize) -> String {
    let s = format!("{:.*}", d, v.abs());
    let (int, frac) = s.split_once('.').map_or((s.as_str(), ""), |(i, f)| (i, f));
    let mut out = String::new();
    for (i, c) in int.chars().enumerate() {
        if i > 0 && (int.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    let sign = if v < 0.0 && s.bytes().any(|b| b.is_ascii_digit() && b != b'0') { "−" } else { "" };
    if frac.is_empty() { format!("{sign}{out}") } else { format!("{sign}{out}.{frac}") }
}

/// m:ss.mmm for a lap.
pub fn lap_time(s: f64) -> String {
    let ms = (s.max(0.0) * 1000.0).round() as u64;
    format!("{}:{:02}.{:03}", ms / 60_000, ms / 1000 % 60, ms % 1000)
}

fn age(st: State) -> String {
    match st {
        State::Stale(_, a) if a.as_secs() >= 120 => format!("{} min old", a.as_secs() / 60),
        State::Stale(_, a) => format!("{} s old", a.as_secs()),
        _ => String::new(),
    }
}

fn tile(label: &str, value: String, unit: &str, foot: &str) -> DriveTile {
    DriveTile { label: label.to_uppercase().into(), value: value.into(), unit: unit.into(), foot: foot.into(), fill: -1.0, ..Default::default() }
}

/// A channel's tile, or `None` when it is absent: fresh, stale (dimmed, its age), or the caution or critical fill.
/// `unit` is the one the value is in (metric); the tile shows it in `u`'s, the thresholds `warn` stay metric.
#[allow(clippy::too_many_arguments)]
fn chan_tile(u: Units, st: State, label: &str, d: usize, unit: &str, foot: &str, scale: f64, warn: Option<(f64, f64, bool)>) -> Option<DriveTile> {
    let v = st.value()? * scale;
    let (shown, unit, dec) = u.localise(unit, v, d);
    let mut t = tile(label, if shown.is_finite() { num(shown, dec) } else { "–".into() }, &unit, foot);
    if let State::Stale(..) = st {
        (t.kind, t.tag) = (2, age(st).into());
    } else if let Some((caution, critical, below)) = warn {
        let past = |lim: f64| if below { v < lim } else { v >= lim };
        if past(critical) {
            (t.kind, t.tag) = (4, "CRITICAL".into());
        } else if past(caution) {
            (t.kind, t.tag) = (3, "▲ CAUTION".into());
        }
    }
    Some(t)
}

fn fig(label: &str, value: String) -> DriveFig {
    DriveFig { label: label.to_uppercase().into(), value: value.into() }
}

fn clock(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    format!("{}:{:02}", s / 3600, s / 60 % 60)
}

/// devices: a pressure in the user's unit (Settings › Units), the unit itself on the tile's tag: tyres show whole psi.
fn tyre_value(kpa: f64, u: Units) -> String {
    format!("{:.*}", if u.press == Press::Psi { 0 } else { u.press_dec() }, u.press(kpa))
}

/// Each corner's cell, and how many have a value.
fn tyres(d: &Drive, s: &DriveSettings, u: Units, now: Instant) -> (Vec<TyreCell>, usize) {
    let low = s.tyre_low_kpa as f64;
    let mut n = 0;
    let cells = (0..4)
        .map(|c| {
            let st = d.state(Chan::tyre_kpa(c), now);
            let Some(kpa) = st.value() else {
                // devices: the last reading kept from before, until a fresh one comes.
                return match d.known[c] {
                    Some((kpa, ..)) => {
                        n += 1;
                        TyreCell { value: tyre_value(kpa, u).into(), note: "last known".into(), kind: 4 }
                    }
                    None => TyreCell { value: "–".into(), note: "no signal".into(), kind: 5 },
                };
            };
            n += 1;
            let value = tyre_value(kpa, u).into();
            let temp = d.state(Chan::tyre_c(c), now).value();
            let (kind, note) = match st {
                State::Stale(..) => (4, age(st)),
                _ if kpa < low * 0.7 => (3, "puncture".into()),
                _ if kpa < low => (2, "▲ low".into()),
                _ if temp.is_some_and(|t| t < 15.0) => (1, "cold".into()),
                _ => (0, temp.map_or(String::new(), |t| u.fmt_temp(t))),
            };
            TyreCell { value, note: note.into(), kind }
        })
        .collect();
    (cells, n)
}

fn tyre_tile(n: usize, u: Units) -> DriveTile {
    let unit = u.press_unit().to_uppercase();
    DriveTile { kind: 5, tag: if n == 4 { unit.into() } else { format!("{n} OF 4 · {unit}").into() }, ..tile("Tyres", String::new(), "", "") }
}

fn coolant(d: &Drive, s: &DriveSettings, u: Units, now: Instant, foot: &str) -> Option<DriveTile> {
    let c = s.coolant_c as f64;
    chan_tile(u, d.state(Chan::CoolantC, now), "Coolant", 0, "°C", foot, 1.0, Some((c, c + 7.0, false))).map(|mut t| {
        if t.kind >= 3 {
            t.foot = format!("Above the alert's {}", u.fmt_temp(c)).into();
        }
        t
    })
}

fn battery(d: &Drive, s: &DriveSettings, u: Units, now: Instant) -> Option<DriveTile> {
    let st = d.state(Chan::BattV, now);
    let foot = if st.value().is_some_and(|v| v > 13.2) { "Charging" } else { "Not charging (engine off?)" };
    let low = s.battery_low_dv as f64 / 10.0;
    chan_tile(u, st, "Battery", 1, "V", foot, 1.0, Some((low, low - 0.6, true)))
}

fn economy(d: &Drive, u: Units, now: Instant) -> Option<DriveTile> {
    let rate = d.state(Chan::FuelLph, now);
    let kph = d.state(Chan::SpeedKph, now).value()?;
    let est = "estimated from the load";
    match (rate, kph) {
        (State::Absent, _) => None,
        (r, k) if k >= 5.0 => chan_tile(u, r, "Economy", 1, "L/100 km", est, 100.0 / k, None),
        (r, _) => chan_tile(u, r, "Fuel use", 1, "L/h", "Standing: per hour", 1.0, None),
    }
}

/// g-batch: the doors and the boot from vehnet's channels, for the car outline (kind 6): front left, front right, rear
/// left, rear right, boot, each 1 open, 0 shut, -1 no signal. `None` while none has a value: the tile collapses.
fn doors(d: &Drive, now: Instant) -> Option<(DriveTile, Vec<i32>)> {
    const NAMES: [&str; 5] = ["front left", "front right", "rear left", "rear right", "boot"];
    let st = [Chan::Door0, Chan::Door1, Chan::Door2, Chan::Door3, Chan::Boot].map(|c| d.state(c, now));
    let marks: Vec<i32> = st.iter().map(|s| s.value().map_or(-1, |v| i32::from(v >= 0.5))).collect();
    if marks.iter().all(|&m| m < 0) {
        return None;
    }
    let open: Vec<&str> = NAMES.iter().zip(&marks).filter(|(_, m)| **m == 1).map(|(n, _)| *n).collect();
    let (value, foot) = if open.is_empty() { ("Shut".to_string(), "Every door and the boot".to_string()) } else { (format!("{} open", open.len()), open.join(", ")) };
    let mut t = tile("Doors", value, "", &foot);
    t.kind = 6;
    t.tag = st.iter().map(|&s| age(s)).find(|a| !a.is_empty()).unwrap_or_default().into();
    Some((t, marks))
}

/// g-batch: the parking sensors' nearest obstacle (0 touching, 100 clear), the nearer end's figure large and a bar
/// that fills as it closes; `None` without either sensor.
fn parking(d: &Drive, now: Instant) -> Option<DriveTile> {
    let (f, r) = (d.state(Chan::ParkFront, now), d.state(Chan::ParkRear, now));
    let near = if r.value().unwrap_or(f64::MAX) <= f.value().unwrap_or(f64::MAX) { r } else { f };
    let end = |s: State| s.value().map_or("–".to_string(), |v| if v >= 100.0 { "clear".into() } else { format!("{v:.0}") });
    let mut t = chan_tile(Units::default(), near, "Parking", 0, "", &format!("Front {} · rear {}", end(f), end(r)), 1.0, Some((30.0, 10.0, true)))?;
    t.fill = (1.0 - near.value()? / 100.0).clamp(0.0, 1.0) as f32;
    Some(t)
}

/// g-batch: Track day's chassis line: the steering angle and the four wheel speeds where they come (a car's CAN
/// bus), "–" for a wheel without one; what is missing said instead when none comes.
fn chassis(d: &Drive, u: Units, now: Instant) -> String {
    let steer = d.state(Chan::SteeringDeg, now).value().map(|a| format!("Steering {}°", num(a, 0)));
    let wheels = [Chan::WheelSpd0, Chan::WheelSpd1, Chan::WheelSpd2, Chan::WheelSpd3].map(|c| d.state(c, now).value());
    let wheels = wheels.iter().any(Option::is_some).then(|| format!("Wheels {} {}", wheels.map(|w| w.map_or("–".into(), |v| num(u.speed(v), 0))).join(" · "), u.speed_unit()));
    match (steer, wheels) {
        (None, None) => "Steering, wheel speeds, brakes: need CAN".into(),
        (s, w) => [s, w].into_iter().flatten().collect::<Vec<_>>().join("\n"),
    }
}

fn trip_figs(d: &Drive, u: Units, now: Instant) -> Vec<DriveFig> {
    let t = &d.trip;
    let avg = t.avg_speed().map_or("–".into(), |v| u.fmt_speed(v));
    let outside = d.state(Chan::AmbientC, now).value().map_or("–".into(), |v| u.fmt_temp(v));
    vec![fig("Trip", u.fmt_dist(t.distance_km, 1)), fig("Time", clock(t.time_s)), fig("Average", avg), fig("Outside", outside)]
}

/// Settings › Vehicle › Drive displays › Sensors: what the IMU's calibration is doing.
pub fn cal_text(d: &Drive, s: &DriveSettings) -> String {
    match &d.cal {
        Cal::Level { .. } => "IMU: hold still, reading gravity (2 s)".into(),
        Cal::Forward { .. } => "IMU: level stored. Now drive straight and accelerate briskly for a second, or choose the forward axis".into(),
        Cal::Failed(why) => format!("IMU: {why}"),
        Cal::Idle if s.imu_mount.is_empty() => "IMU: not calibrated. Park level, then press Calibrate level".into(),
        Cal::Idle => format!("IMU: calibrated (forward: the chip's {})", d.axis_name()),
    }
}

/// The next sensor for a corner: the heard ids in turn, then none.
pub fn next_tyre(current: &str, heard: &[String]) -> String {
    let at = heard.iter().position(|h| h == current);
    match at {
        Some(i) if i + 1 < heard.len() => heard[i + 1].clone(),
        Some(_) => String::new(),
        None => heard.first().cloned().unwrap_or_default(),
    }
}

/// Every Drive property for `view` at `now`, and the alerts; each set only when it changed.
pub fn show(app: &App, d: &Drive, s: &DriveSettings, u: Units, view: usize, alerts: &(Option<Shown>, Option<Shown>, Option<Shown>), now: Instant) {
    let g = app.global::<DriveData>();
    macro_rules! set {
        ($get:ident, $set:ident, $v:expr) => {{
            let v = $v;
            if g.$get() != v {
                g.$set(v);
            }
        }};
    }
    let st = |c| d.state(c, now);
    let simulated = d.demo() || d.simulated;
    let title = match (d.demo(), d.simulated) {
        (true, _) => format!("{} · demo", VIEWS[view]),
        (_, true) => format!("{} · simulated", VIEWS[view]),
        _ => format!("Drive · {}", VIEWS[view]),
    };
    set!(get_view, set_view, view as i32);
    set!(get_title, set_title, SharedString::from(title));
    set!(get_simulated, set_simulated, simulated);

    // The alerts, over every view.
    let (take, block, strip) = alerts;
    set!(get_take_on, set_take_on, take.is_some());
    if let Some(t) = take {
        let head = match t.alert {
            crate::vehicle::drive::Alert::Puncture(_) => "CRITICAL · TYRE",
            crate::vehicle::drive::Alert::Test => "CRITICAL · TEST",
            _ => "CRITICAL · ENGINE",
        };
        set!(get_take_head, set_take_head, SharedString::from(head));
        set!(get_take_title, set_take_title, SharedString::from(t.title.as_str()));
        set!(get_take_text, set_take_text, SharedString::from(t.text.as_str()));
        set!(get_take_note, set_take_note, SharedString::from(t.note.as_str()));
    }
    set!(get_block_on, set_block_on, block.is_some());
    if let Some(b) = block {
        set!(get_block_title, set_block_title, SharedString::from(b.title.as_str()));
        set!(get_block_text, set_block_text, SharedString::from(b.text.as_str()));
        set!(get_block_note, set_block_note, SharedString::from(b.note.as_str()));
    }
    set!(get_strip_on, set_strip_on, strip.is_some());
    if let Some(t) = strip {
        set!(get_strip_critical, set_strip_critical, t.critical);
        set!(get_strip_title, set_strip_title, SharedString::from(t.title.as_str()));
        set!(get_strip_text, set_strip_text, SharedString::from(t.text.as_str()));
        set!(get_strip_note, set_strip_note, SharedString::from(t.note.as_str()));
    }

    // The speed, the gear and the engine speed: Main, Touring and Night.
    let rpm = st(Chan::Rpm);
    set!(get_rpm_fill, set_rpm_fill, rpm.value().map_or(0.0, |r| (r / 5000.0) as f32));
    set!(get_rpm_fresh, set_rpm_fresh, rpm.fresh().is_some());
    set!(get_rpm, set_rpm, SharedString::from(rpm.value().map_or(String::new(), |r| format!("{} rpm", num(r, 0)))));
    set!(get_gear, set_gear, SharedString::from(st(Chan::Gear).fresh().map_or("–".into(), |g| format!("{g:.0}"))));
    let speed = st(Chan::SpeedKph);
    set!(get_speed, set_speed, SharedString::from(speed.value().map_or("–".into(), |v| num(u.speed(v), 0))));
    set!(get_speed_unit, set_speed_unit, SharedString::from(u.speed_unit()));
    set!(get_speed_fresh, set_speed_fresh, speed.fresh().is_some());
    set!(get_speed_fill, set_speed_fill, speed.value().map_or(0.0, |v| (v / 160.0).clamp(0.0, 1.0) as f32));
    set!(get_pedal, set_pedal, st(Chan::PedalPct).value().map_or(-1.0, |p| (p / 100.0) as f32));

    let (cells, heard) = tyres(d, s, u, now);
    put_rows(g.get_tyres(), cells, |m| g.set_tyres(m));
    let tyre = (heard > 0).then(|| tyre_tile(heard, u));
    let mut hidden: Vec<&str> = Vec::new();
    let figs: Vec<DriveFig> = match view {
        0 => {
            let boost = chan_tile(u, st(Chan::BoostKpa), "Boost", 2, "bar", "Manifold less outside air", 0.01, None).or_else(|| {
                hidden.push("boost");
                chan_tile(u, st(Chan::LoadPct), "Engine load", 0, "%", "Boost isn't reported by this ECU", 1.0, None).map(|t| DriveTile { kind: if t.kind == 2 { 2 } else { 1 }, tag: if t.kind == 2 { t.tag.clone() } else { "SUBSTITUTE".into() }, ..t })
            });
            let iat = chan_tile(u, st(Chan::IatC), "Intake air", 0, "°C", "After the intercooler", 1.0, None);
            if iat.is_none() {
                hidden.push("intake air");
            }
            if tyre.is_none() {
                hidden.push(if s.tyres.iter().all(String::is_empty) { "tyres: no sensors paired" } else { "tyres: no signal" });
            }
            let left: Vec<DriveTile> = [boost, coolant(d, s, u, now, &format!("Normal {:.0}–{:.0}", u.temp(80.0), u.temp(100.0))), iat].into_iter().flatten().collect();
            let right: Vec<DriveTile> = [battery(d, s, u, now), tyre.clone(), economy(d, u, now)].into_iter().flatten().collect();
            put_rows(g.get_left(), left, |m| g.set_left(m));
            put_rows(g.get_right(), right, |m| g.set_right(m));
            trip_figs(d, u, now)
        }
        1 => {
            let outside = st(Chan::AmbientC).value().is_some().then(|| {
                let src = match d.store.get(Chan::AmbientC).map(|x| x.src) {
                    Some(oneauto_sensors::chan::Src::Temp) => "DS18B20 probe",
                    // vehnet: the car's own sensor through its bus or the canbox, or a sensor-bus node.
                    Some(oneauto_sensors::chan::Src::Can | oneauto_sensors::chan::Src::Canbox) => "The car's sensor (CAN)",
                    Some(oneauto_sensors::chan::Src::Bus) => "Sensor-bus node",
                    _ => "Outside air sensor",
                };
                chan_tile(u, st(Chan::AmbientC), "Outside", 0, "°C", src, 1.0, None)
            });
            let cool = coolant(d, s, u, now, "").map(|mut t| {
                let c = st(Chan::CoolantC).value().unwrap_or(40.0);
                t.fill = ((c - 40.0) / 90.0).clamp(0.0, 1.0) as f32;
                t.foot = format!("C to H · {}", u.fmt_temp(c)).into();
                t
            });
            let trip = Some(tile("Trip", format!("{:.1}", u.dist(d.trip.distance_km)), u.dist_unit(), &format!("{} · {}", clock(d.trip.time_s), d.trip.avg_economy().map_or("–".into(), |e| u.fmt_econ(e)))));
            // g-batch: the doors' outline and the parking sensors, where a car's bus gives them; none, no tile.
            let (door, marks) = doors(d, now).unzip();
            put_rows(g.get_doors(), marks.unwrap_or_else(|| vec![-1; 5]), |m| g.set_doors(m));
            let tiles: Vec<DriveTile> = [tyre.clone(), outside.flatten(), cool, trip, door, parking(d, now)].into_iter().flatten().collect();
            put_rows(g.get_touring(), tiles, |m| g.set_touring(m));
            trip_figs(d, u, now)
        }
        2 => {
            let load = st(Chan::LoadPct).value();
            let foot = format!("Load {} · engine {}", load.map_or("–".into(), |l| format!("{l:.0} %")), rpm.value().map_or("–".into(), |r| format!("{} rpm", num(r, 0))));
            let boost = chan_tile(u, st(Chan::BoostKpa), "Boost", 2, "bar", &foot, 0.01, None)
                .map(|mut t| {
                    t.fill = (st(Chan::BoostKpa).value().unwrap_or(0.0) / 200.0) as f32;
                    t
                })
                .unwrap_or_else(|| DriveTile { kind: 1, tag: "NOT REPORTED".into(), ..tile("Boost", "–".into(), "", "This ECU gives no manifold pressure") });
            set!(get_boost, set_boost, boost);
            let tiles: Vec<DriveTile> = [
                coolant(d, s, u, now, "01·05"),
                chan_tile(u, st(Chan::IatC), "Intake air", 0, "°C", "01·0F", 1.0, None),
                chan_tile(u, st(Chan::FuelLph), "Fuel rate", 1, "L/h", "Estimated from the load", 1.0, None),
                chan_tile(u, st(Chan::LoadPct), "Load", 0, "%", "01·04", 1.0, None),
                chan_tile(u, st(Chan::PedalPct), "Pedal", 0, "%", "01·11", 1.0, None),
                battery(d, s, u, now),
                // vehnet: from the sensor bus or a car's CAN bus, where they come; none, no tile.
                chan_tile(u, st(Chan::OilC), "Oil", 0, "°C", "Oil temperature", 1.0, Some((130.0, 145.0, false))),
                chan_tile(u, st(Chan::OilBar), "Oil pressure", 1, "bar", "", 1.0, None),
                chan_tile(u, st(Chan::EgtC), "EGT", 0, "°C", "Exhaust gas", 1.0, Some((750.0, 850.0, false))),
            ]
            .into_iter()
            .flatten()
            // devices: each named analogue input (an oil pressure or fuel sender), in the maintainer's unit.
            .chain(s.analog.iter().enumerate().filter(|(_, a)| !a.name.is_empty()).filter_map(|(n, a)| chan_tile(u, st(Chan::analog(n)), &a.name, 1, &a.unit, &format!("Analogue input A{n}"), 1.0, None)))
            .collect();
            put_rows(g.get_engine(), tiles, |m| g.set_engine(m));
            let v = |c, d: usize, u: &str| st(c).value().map_or("–".into(), |x| format!("{} {u}", num(x, d)));
            vec![fig("Load", v(Chan::LoadPct, 0, "%")), fig("Pedal", v(Chan::PedalPct, 0, "%")), fig("Engine", v(Chan::Rpm, 0, "rpm")), fig("Battery", v(Chan::BattV, 1, "V"))]
        }
        3 => {
            let v = |c, d: usize, u: &str| st(c).value().map_or("–".into(), |x| format!("{} {u}", num(x, d)).trim().to_string());
            vec![fig("Codes", v(Chan::DtcActive, 0, "")), fig("Engine", v(Chan::Rpm, 0, "rpm")), fig("Coolant", st(Chan::CoolantC).value().map_or("–".into(), |c| u.fmt_temp(c))), fig("Battery", v(Chan::BattV, 1, "V"))]
        }
        4 => {
            let (lat, lon) = (st(Chan::GLat).value(), st(Chan::GLon).value());
            set!(get_g_fresh, set_g_fresh, st(Chan::GLat).fresh().is_some());
            set!(get_g_x, set_g_x, lat.map_or(0.0, |v| -v as f32));
            set!(get_g_y, set_g_y, lon.map_or(0.0, |v| v as f32));
            set!(get_g_now, set_g_now, SharedString::from(lat.zip(lon).map_or("–".into(), |(a, b)| format!("{:.2} g", (a * a + b * b).sqrt()))));
            let p = d.peaks;
            put_rows(g.get_peaks(), p.iter().map(|&x| x as f32).collect(), |m| g.set_peaks(m));
            let pf: Vec<DriveFig> = ["Brake", "Accel", "Left", "Right"].iter().zip(p).map(|(n, x)| DriveFig { label: (*n).into(), value: format!("{:.2}", x.max(0.0)).into() }).collect();
            put_rows(g.get_peak_figs(), pf, |m| g.set_peak_figs(m));
            let gnss = st(Chan::Lat).fresh().is_some();
            let lap = &d.lap;
            set!(get_lap_title, set_lap_title, SharedString::from(if lap.marked() { format!("LAP {} · GNSS TIMING LINE", lap.laps.len() + 1) } else { "LAP TIMER · GNSS".into() }));
            set!(get_lap_time, set_lap_time, SharedString::from(d.lap_now(now).map_or("–".into(), lap_time)));
            let note = match (lap.marked(), gnss) {
                (_, false) => "Needs a GNSS fix: see the Sensors view",
                (false, true) => "Mark here sets the start/finish line where the car is now",
                (true, true) => "",
            };
            set!(get_lap_note, set_lap_note, SharedString::from(note));
            let delta = lap.delta();
            set!(get_delta, set_delta, delta.map_or(0.0, |x| (x / 2.0).clamp(-1.0, 1.0) as f32));
            set!(get_delta_text, set_delta_text, SharedString::from(delta.map_or(String::new(), |x| format!("{}{:.2} s to best", if x < 0.0 { "−" } else { "+" }, x.abs()))));
            set!(get_best, set_best, SharedString::from(lap.best().map_or("–".into(), lap_time)));
            set!(get_last, set_last, SharedString::from(lap.last().map_or("–".into(), lap_time)));
            let obd = st(Chan::SpeedKph).value().map_or(String::new(), |v| format!("OBD says {:.0}", u.speed(v)));
            let gear = st(Chan::Gear).fresh().map_or(String::new(), |g| format!(" · gear {g:.0}"));
            let ps = chan_tile(u, st(Chan::PosSpeed), "GNSS speed", 0, "km/h", &format!("{obd}{gear}"), 1.0, None).unwrap_or_else(|| DriveTile { kind: 1, tag: "NO FIX".into(), ..tile("GNSS speed", "–".into(), "", "No GNSS receiver or no fix") });
            set!(get_pos_speed, set_pos_speed, ps);
            let level = match (st(Chan::PitchDeg).value(), st(Chan::RollDeg).value()) {
                (Some(p), Some(r)) => format!("Pitch {p:.0}°\nRoll {:.0}° {}", r.abs(), if r > 0.5 { "R" } else if r < -0.5 { "L" } else { "" }),
                _ => "No IMU data (Sensors view)".into(),
            };
            set!(get_level, set_level, SharedString::from(level));
            set!(get_track_hidden, set_track_hidden, SharedString::from(chassis(d, u, now)));
            let since = now.saturating_duration_since(d.session).as_secs_f64();
            let cool = st(Chan::CoolantC).value().map_or("–".into(), |c| u.fmt_temp(c));
            vec![fig("Session", format!("{}:{:02}", since as u64 / 60, since as u64 % 60)), fig("Laps", lap.laps.len().to_string()), fig("Top speed", u.fmt_speed(d.top_kph)), fig("Coolant", cool)]
        }
        5 => {
            let c = st(Chan::CoolantC).value();
            set!(get_night_a, set_night_a, c.map_or(0.0, |c| ((c - 40.0) / 90.0).clamp(0.0, 1.0) as f32));
            set!(get_night_a_text, set_night_a_text, SharedString::from(c.map_or(String::new(), |c| u.fmt_temp(c))));
            set!(get_night_b_text, set_night_b_text, SharedString::from(u.fmt_dist(d.trip.distance_km, 1)));
            Vec::new()
        }
        7 => {
            let (title, time, note, label, armed, ok) = drag_text(d, u, now);
            set!(get_drag_title, set_drag_title, SharedString::from(title));
            set!(get_drag_time, set_drag_time, SharedString::from(time));
            set!(get_drag_note, set_drag_note, SharedString::from(note));
            set!(get_drag_arm, set_drag_arm, SharedString::from(label));
            set!(get_drag_armed, set_drag_armed, armed);
            set!(get_drag_ok, set_drag_ok, ok);
            let sec = |t: Option<f64>| t.map_or("–".into(), |t| format!("{t:.2} s"));
            let rows: Vec<DriveFig> = d
                .drag_log
                .run
                .iter()
                .rev()
                .take(7)
                .map(|e| fig(&format!("0 to {} {}", u.fmt_speed(drag::target_kph(e.mph)), sec(e.t_target)), format!("{:.2} s · {}", e.t_quarter, u.fmt_speed(e.trap_kph))))
                .collect();
            put_rows(g.get_drag_rows(), rows, |m| g.set_drag_rows(m));
            let mph = u.speed == crate::units::Speed::Mph;
            vec![fig("Best target", sec(d.drag_log.best_target(mph))), fig("Best quarter", sec(d.drag_log.best_quarter())), fig("Runs", d.drag_log.run.len().to_string()), fig("Speed from", d.drag_source(now).into())]
        }
        _ => {
            let rows: Vec<SensorRow> = SENSORS
                .iter()
                .zip(&d.sensors)
                .map(|((_, name), (state, text))| SensorRow {
                    name: (*name).into(),
                    state: match state.as_str() {
                        "data" => 2,
                        "detected" => 1,
                        _ => 0,
                    },
                    text: if text.is_empty() { if d.link.is_empty() { "Waiting for the sensor process".into() } else { d.link.as_str().into() } } else { text.as_str().into() },
                })
                .collect();
            put_rows(g.get_sensors(), rows, |m| g.set_sensors(m));
            set!(get_cal, set_cal, SharedString::from(cal_text(d, s)));
            set!(get_radio, set_radio, SharedString::from(format!("Devices: detect and add{}", if s.tpms { "" } else { " (tyres not added)" })));
            let corners: Vec<SharedString> = (0..4)
                .map(|c| {
                    let id = s.tyres.get(c).map_or("", String::as_str);
                    let short = ["FL", "FR", "RL", "RR"][c];
                    if id.is_empty() { format!("{short}: none") } else { format!("{short}: {id}") }.into()
                })
                .collect();
            put_rows(g.get_corners(), corners, |m| g.set_corners(m));
            let heard = if d.heard.is_empty() {
                format!("No tyre sensors heard yet{}. A corner's key gives it the next sensor heard.", if s.tpms { "" } else { " (the radio is off)" })
            } else {
                let list: Vec<String> = d.heard.iter().map(|h| format!("{} {}{} ({} s ago)", h.id, u.fmt_press(h.kpa), h.temp_c.map_or(String::new(), |t| format!(" {}", u.fmt_temp(t))), now.saturating_duration_since(h.at).as_secs())).collect();
                format!("Heard: {}. A corner's key gives it the next one.", list.join("; "))
            };
            set!(get_heard, set_heard, SharedString::from(heard));
            vec![fig("Front", corner_pair(d, u, now, 0)), fig("Rear", corner_pair(d, u, now, 2)), fig("Link", if d.link.starts_with("Sensor process connected") { "connected".into() } else { "–".into() })]
        }
    };
    // "Not reported: boost, intake air; tyres: no sensors paired"
    let (reported, other): (Vec<&str>, Vec<&str>) = hidden.iter().partition(|h| !h.contains(':'));
    let hidden = [(!reported.is_empty()).then(|| format!("Not reported: {}", reported.join(", "))), other.first().map(|o| o.to_string())].into_iter().flatten().collect::<Vec<_>>().join("; ");
    set!(get_hidden, set_hidden, SharedString::from(hidden));
    put_rows(g.get_strip(), figs, |m| g.set_strip(m));
}

/// Track day's drag page: title, the big time, the note, the arm key's label, armed or running, and whether the time
/// is a result (not a void).
fn drag_text(d: &Drive, u: Units, now: Instant) -> (String, String, String, &'static str, bool, bool) {
    use drag::Phase;
    let target = drag::target_kph(u.speed == crate::units::Speed::Mph);
    let title = format!("0 TO {} · QUARTER MILE", u.fmt_speed(target).to_uppercase());
    let (time, note, label, armed, ok) = match d.drag.phase {
        Phase::Idle => ("–".into(), "Arm, then stop. Timing starts when the car moves off.".into(), "Arm", false, true),
        Phase::Arming { .. } if d.drag.false_starts > 0 => ("–".into(), "False start: stop for a second to be ready again.".into(), "Cancel", true, true),
        Phase::Arming { .. } => ("–".into(), "Stop and stay still for a second. A rolling start is not timed.".into(), "Cancel", true, true),
        Phase::Armed { .. } => ("0.00".into(), "Ready: go when you like.".into(), "Cancel", true, true),
        Phase::Running => (format!("{:.2}", d.drag.elapsed(d.drag_now(now)).unwrap_or(0.0)), "Running".into(), "Cancel", true, true),
        Phase::Done(r) => (
            format!("{:.2}", r.t_quarter),
            format!("Quarter mile at {}. 0 to {}: {}. Saved.", u.fmt_speed(r.trap_kph), u.fmt_speed(r.target_kph), r.t_target.map_or("not reached".into(), |t| format!("{t:.2} s"))),
            "Arm again",
            false,
            true,
        ),
        Phase::Invalid(w) => ("–".into(), w.text().into(), "Arm again", false, false),
    };
    (title, time, note, label, armed, ok)
}

fn corner_pair(d: &Drive, u: Units, now: Instant, first: usize) -> String {
    let v = |c| d.state(Chan::tyre_kpa(c), now).value().map_or("–".into(), |k| tyre_value(k, u));
    format!("{} · {}", v(first), v(first + 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_laps_and_tyre_cycling() {
        assert_eq!((num(2180.0, 0), num(1.125, 2), num(-0.42, 2), num(-0.001, 0), num(1234567.0, 0)), ("2,180".into(), "1.12".into(), "−0.42".into(), "0".into(), "1,234,567".into()));
        assert_eq!(lap_time(102.318), "1:42.318");
        let heard = vec!["a".to_string(), "b".to_string()];
        assert_eq!((next_tyre("", &heard), next_tyre("a", &heard), next_tyre("b", &heard), next_tyre("x", &[])), ("a".into(), "b".into(), String::new(), String::new()));
        assert_eq!(controls(4), [ButtonId::LapMark, ButtonId::DrivePrev, ButtonId::DriveNext]);
        assert_eq!(controls(7), [ButtonId::DragArm, ButtonId::DragClear, ButtonId::DrivePrev, ButtonId::DriveNext]);
    }

    #[test]
    fn missing_signals_collapse_stale_ones_age_and_thresholds_fill() {
        use oneauto_sensors::chan::Src;
        let now = Instant::now();
        let s = DriveSettings::default();
        let u = Units::default();
        let mut d = Drive::new(now);
        assert_eq!(coolant(&d, &s, u, now, ""), None, "absent: no tile, never a zero");
        d.store.publish(Chan::CoolantC, 113.0, now, Src::Obd);
        assert_eq!(coolant(&d, &s, u, now, "").map(|t| t.kind), Some(4));
        d.store.publish(Chan::CoolantC, 106.0, now, Src::Obd);
        assert_eq!(coolant(&d, &s, u, now, "").map(|t| (t.kind, t.tag.to_string())), Some((3, "▲ CAUTION".into())));
        let later = now + std::time::Duration::from_secs(12);
        assert_eq!(coolant(&d, &s, u, later, "").map(|t| (t.kind, t.tag.to_string())), Some((2, "12 s old".into())));
        d.store.publish(Chan::TyreKpa0, 240.0, now, Src::Tpms);
        d.store.publish(Chan::TyreKpa1, 180.0, now, Src::Tpms);
        d.store.publish(Chan::TyreKpa2, 120.0, now, Src::Tpms);
        let (cells, n) = tyres(&d, &s, u, now);
        assert_eq!(n, 3);
        assert_eq!(cells.iter().map(|c| c.kind).collect::<Vec<_>>(), [0, 2, 3, 5]);
        assert_eq!(cells[3].value.as_str(), "–");
    }

    /// Units: the tiles show the user's units while the thresholds stay metric.
    #[test]
    fn tiles_follow_the_units_and_thresholds_stay_metric() {
        use crate::units::{Temp, Speed, Dist};
        use oneauto_sensors::chan::Src;
        let us = Units { temp: Temp::F, press: Press::Psi, speed: Speed::Mph, dist: Dist::Mi, ..Units::default() };
        let (now, s) = (Instant::now(), DriveSettings::default());
        let mut d = Drive::new(now);
        d.store.publish(Chan::CoolantC, 106.0, now, Src::Obd);
        let t = coolant(&d, &s, us, now, "").unwrap();
        assert_eq!((t.value.as_str(), t.unit.as_str(), t.kind), ("223", "°F", 3), "106 °C is caution (alert at 105 °C) and shows as 223 °F");
        d.store.publish(Chan::TyreKpa0, 220.0, now, Src::Tpms);
        assert_eq!(tyres(&d, &s, us, now).0[0].value.as_str(), "32");
        assert_eq!(tyre_tile(1, us).tag.as_str(), "1 OF 4 · PSI");
        d.store.publish(Chan::SpeedKph, 100.0, now, Src::Obd);
        assert_eq!(trip_figs(&d, us, now)[0].value.as_str(), "0.0 mi");
        d.store.publish(Chan::WheelSpd0, 100.0, now, Src::Can);
        assert_eq!(chassis(&d, us, now), "Wheels 62 · – · – · – mph");
        d.store.publish(Chan::FuelLph, 5.0, now, Src::Obd);
        let mpg = Units { econ: crate::units::Econ::MpgUs, ..us };
        assert_eq!(economy(&d, mpg, now).map(|t| (t.value.to_string(), t.unit.to_string())), Some(("47.0".into(), "MPG (US)".into())), "5 L/h at 100 km/h is 5 L/100 km");
    }

    /// g-batch: the doors' outline, the parking tile and Track day's chassis line, each gone without its channels.
    #[test]
    fn doors_parking_and_chassis_collapse_without_their_channels() {
        use oneauto_sensors::chan::Src;
        let now = Instant::now();
        let mut d = Drive::new(now);
        assert!(doors(&d, now).is_none() && parking(&d, now).is_none());
        assert_eq!(chassis(&d, Units::default(), now), "Steering, wheel speeds, brakes: need CAN");
        d.store.publish(Chan::Door1, 1.0, now, Src::Can);
        d.store.publish(Chan::Boot, 0.0, now, Src::Can);
        let (t, marks) = doors(&d, now).unwrap();
        assert_eq!((t.kind, t.value.as_str(), t.foot.as_str(), marks), (6, "1 open", "front right", vec![-1, 1, -1, -1, 0]));
        d.store.publish(Chan::ParkRear, 25.0, now, Src::Canbox);
        let p = parking(&d, now).unwrap();
        assert_eq!((p.value.as_str(), p.foot.as_str(), p.kind), ("25", "Front – · rear 25", 3), "caution below 30");
        d.store.publish(Chan::ParkFront, 8.0, now, Src::Canbox);
        assert_eq!(parking(&d, now).map(|p| (p.value.to_string(), p.kind)), Some(("8".into(), 4)), "the nearer end, critical");
        d.store.publish(Chan::SteeringDeg, -12.4, now, Src::Can);
        d.store.publish(Chan::WheelSpd0, 52.0, now, Src::Can);
        assert_eq!(chassis(&d, Units::default(), now), "Steering −12°\nWheels 52 · – · – · – km/h");
    }
}
