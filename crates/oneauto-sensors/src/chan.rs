// SPDX-License-Identifier: GPL-3.0-or-later
//! The normalised channels (tier 3): one name, unit and timeout each, and the store sources publish to and the Drive
//! views read. A channel is fresh, stale (older than its own timeout) or absent (never seen, or five timeouts old).
//! The names are also the sensor process's line protocol (`<name> <value>`), so they never change.

use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Chan {
    Rpm,
    SpeedKph,
    Gear,
    CoolantC,
    BoostKpa,
    IatC,
    PedalPct,
    LoadPct,
    BattV,
    FuelLph,
    /// Front left, front right, rear left, rear right.
    TyreKpa0,
    TyreKpa1,
    TyreKpa2,
    TyreKpa3,
    TyreC0,
    TyreC1,
    TyreC2,
    TyreC3,
    GLat,
    GLon,
    PitchDeg,
    RollDeg,
    YawRate,
    Lat,
    Lon,
    Alt,
    Heading,
    PosSpeed,
    Fix,
    Sats,
    TimeUtc,
    AmbientC,
    DtcActive,
    // devices: the GPIO inputs (1 on, 0 off), a second temperature probe, the ADS1115's four inputs (in the unit
    // the maintainer gave each), the fuel level (OBD PID 0x2F) and the fuel left (estimated).
    Ignition,
    Reverse,
    Lights,
    // The power button's pin (1 high, 0 low; pressed is low).
    Button,
    CabinC,
    Analog0,
    Analog1,
    Analog2,
    Analog3,
    FuelPct,
    FuelLeftL,
    // vehnet: from a car's CAN bus (a DBC), the canbox or the maintainer's sensor bus: the steering angle, the four wheel
    // speeds (front left, front right, rear left, rear right), the four doors and the boot (1 open), the accessory
    // position, the parking sensors' nearest obstacle (0 touching to 100 clear), oil temperature and pressure, EGT.
    SteeringDeg,
    WheelSpd0,
    WheelSpd1,
    WheelSpd2,
    WheelSpd3,
    Door0,
    Door1,
    Door2,
    Door3,
    Boot,
    Acc,
    ParkFront,
    ParkRear,
    OilC,
    OilBar,
    EgtC,
    // climate (oneauto-can's climate profile): the set temperature, the fan step, the air distribution mode, and the
    // air conditioning, recirculation and rear defrost switches (1 on).
    ClimTemp,
    ClimFan,
    ClimMode,
    ClimAc,
    ClimRecirc,
    ClimDefrost,
}

/// Name, unit, and how long a value stays fresh: the fast OBD and GNSS channels 2 s (the canvas's stale mark), the IMU
/// half a second, temperatures 30 s, tyres 6 min (a parked TPMS sensor sends every few minutes at best).
pub const CHANS: [(Chan, &str, &str, u64); 66] = [
    (Chan::Rpm, "engine.rpm", "rpm", 2_000),
    (Chan::SpeedKph, "vehicle.speed_kph", "km/h", 2_000),
    (Chan::Gear, "trans.gear", "", 2_000),
    (Chan::CoolantC, "engine.coolant_temp_c", "°C", 10_000),
    (Chan::BoostKpa, "engine.boost_kpa", "kPa", 2_000),
    (Chan::IatC, "engine.iat_c", "°C", 10_000),
    (Chan::PedalPct, "driver.pedal_pct", "%", 2_000),
    (Chan::LoadPct, "engine.load_pct", "%", 2_000),
    (Chan::BattV, "elec.batt_volts", "V", 10_000),
    (Chan::FuelLph, "fuel.rate_lph", "L/h", 2_000),
    (Chan::TyreKpa0, "tires.press_kpa.0", "kPa", 360_000),
    (Chan::TyreKpa1, "tires.press_kpa.1", "kPa", 360_000),
    (Chan::TyreKpa2, "tires.press_kpa.2", "kPa", 360_000),
    (Chan::TyreKpa3, "tires.press_kpa.3", "kPa", 360_000),
    (Chan::TyreC0, "tires.temp_c.0", "°C", 360_000),
    (Chan::TyreC1, "tires.temp_c.1", "°C", 360_000),
    (Chan::TyreC2, "tires.temp_c.2", "°C", 360_000),
    (Chan::TyreC3, "tires.temp_c.3", "°C", 360_000),
    (Chan::GLat, "chassis.g_lat", "g", 500),
    (Chan::GLon, "chassis.g_lon", "g", 500),
    (Chan::PitchDeg, "chassis.pitch_deg", "°", 500),
    (Chan::RollDeg, "chassis.roll_deg", "°", 500),
    (Chan::YawRate, "chassis.yaw_rate", "°/s", 500),
    (Chan::Lat, "pos.lat", "°", 2_000),
    (Chan::Lon, "pos.lon", "°", 2_000),
    (Chan::Alt, "pos.alt", "m", 2_000),
    (Chan::Heading, "pos.heading", "°", 2_000),
    (Chan::PosSpeed, "pos.speed", "km/h", 2_000),
    (Chan::Fix, "pos.fix", "", 2_000),
    (Chan::Sats, "pos.sats", "", 5_000),
    (Chan::TimeUtc, "time.utc", "s", 2_000),
    (Chan::AmbientC, "ambient.temp_c", "°C", 30_000),
    (Chan::DtcActive, "diag.dtc_active", "", 3_600_000),
    (Chan::Ignition, "body.ignition", "", 2_000),
    (Chan::Reverse, "body.reverse", "", 2_000),
    (Chan::Lights, "body.lights", "", 2_000),
    (Chan::Button, "body.button", "", 2_000),
    (Chan::CabinC, "cabin.temp_c", "°C", 30_000),
    (Chan::Analog0, "analog.0", "", 2_000),
    (Chan::Analog1, "analog.1", "", 2_000),
    (Chan::Analog2, "analog.2", "", 2_000),
    (Chan::Analog3, "analog.3", "", 2_000),
    (Chan::FuelPct, "fuel.level_pct", "%", 30_000),
    (Chan::FuelLeftL, "fuel.left_l", "L", 60_000),
    (Chan::SteeringDeg, "chassis.steering_deg", "°", 500),
    (Chan::WheelSpd0, "chassis.wheel_spd.0", "km/h", 500),
    (Chan::WheelSpd1, "chassis.wheel_spd.1", "km/h", 500),
    (Chan::WheelSpd2, "chassis.wheel_spd.2", "km/h", 500),
    (Chan::WheelSpd3, "chassis.wheel_spd.3", "km/h", 500),
    (Chan::Door0, "body.door.0", "", 5_000),
    (Chan::Door1, "body.door.1", "", 5_000),
    (Chan::Door2, "body.door.2", "", 5_000),
    (Chan::Door3, "body.door.3", "", 5_000),
    (Chan::Boot, "body.boot", "", 5_000),
    (Chan::Acc, "body.acc", "", 2_000),
    (Chan::ParkFront, "aids.park_front", "", 1_000),
    (Chan::ParkRear, "aids.park_rear", "", 1_000),
    (Chan::OilC, "engine.oil_temp_c", "°C", 10_000),
    (Chan::OilBar, "engine.oil_press_bar", "bar", 2_000),
    (Chan::EgtC, "engine.egt_c", "°C", 2_000),
    (Chan::ClimTemp, "climate.temp_c", "°C", 5_000),
    (Chan::ClimFan, "climate.fan", "", 5_000),
    (Chan::ClimMode, "climate.mode", "", 5_000),
    (Chan::ClimAc, "climate.ac", "", 5_000),
    (Chan::ClimRecirc, "climate.recirc", "", 5_000),
    (Chan::ClimDefrost, "climate.defrost", "", 5_000),
];

/// A stale value is absent after this many of its timeouts (the canvas: 2 s dims it, 10 s removes the tile).
pub const ABSENT_AFTER: u32 = 5;

impl Chan {
    pub fn name(self) -> &'static str {
        CHANS[self as usize].1
    }
    pub fn unit(self) -> &'static str {
        CHANS[self as usize].2
    }
    pub fn stale_after(self) -> Duration {
        Duration::from_millis(CHANS[self as usize].3)
    }
    pub fn by_name(name: &str) -> Option<Chan> {
        CHANS.iter().find(|c| c.1 == name).map(|c| c.0)
    }
    pub fn tyre_kpa(corner: usize) -> Chan {
        [Chan::TyreKpa0, Chan::TyreKpa1, Chan::TyreKpa2, Chan::TyreKpa3][corner & 3]
    }
    pub fn tyre_c(corner: usize) -> Chan {
        [Chan::TyreC0, Chan::TyreC1, Chan::TyreC2, Chan::TyreC3][corner & 3]
    }
    pub fn analog(i: usize) -> Chan {
        [Chan::Analog0, Chan::Analog1, Chan::Analog2, Chan::Analog3][i & 3]
    }
}

/// Who published a value. `Sim` (the OBD simulator) and `Demo` are always shown as simulated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Src {
    Obd,
    Sim,
    Demo,
    Imu,
    Gnss,
    Temp,
    Tpms,
    Derived,
    Gpio,
    Adc,
    // vehnet: oneauto-can's: a car's CAN bus (a DBC), the canbox, the maintainer's sensor bus.
    Can,
    Canbox,
    Bus,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample {
    pub v: f64,
    pub at: Instant,
    pub src: Src,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum State {
    Fresh(Sample),
    /// Older than the channel's timeout: shown dimmed, with its age.
    Stale(Sample, Duration),
    /// Never published, or `ABSENT_AFTER` timeouts old: its tile collapses, never a zero.
    Absent,
}

impl State {
    pub fn value(self) -> Option<f64> {
        match self {
            State::Fresh(s) | State::Stale(s, _) => Some(s.v),
            State::Absent => None,
        }
    }
    pub fn fresh(self) -> Option<f64> {
        if let State::Fresh(s) = self { Some(s.v) } else { None }
    }
}

/// The in-process store: one slot a channel. Sources publish; views read.
#[derive(Clone, Debug)]
pub struct Store {
    slots: [Option<Sample>; CHANS.len()],
    /// Bumped by every publish: a view redraws only when it moved.
    pub version: u64,
}

impl Default for Store {
    fn default() -> Self {
        Store { slots: [None; CHANS.len()], version: 0 }
    }
}

impl Store {
    pub fn publish(&mut self, c: Chan, v: f64, at: Instant, src: Src) {
        if v.is_finite() {
            self.slots[c as usize] = Some(Sample { v, at, src });
            self.version += 1;
        }
    }

    pub fn clear(&mut self, c: Chan) {
        self.slots[c as usize] = None;
    }

    /// Drops every value `src` published (a source switched off: its values must not linger as stale).
    pub fn forget(&mut self, src: Src) {
        for s in &mut self.slots {
            if s.is_some_and(|s| s.src == src) {
                *s = None;
            }
        }
        self.version += 1;
    }

    pub fn state(&self, c: Chan, now: Instant) -> State {
        let Some(s) = self.slots[c as usize] else { return State::Absent };
        let age = now.saturating_duration_since(s.at);
        if age <= c.stale_after() {
            State::Fresh(s)
        } else if age <= c.stale_after() * ABSENT_AFTER {
            State::Stale(s, age)
        } else {
            State::Absent
        }
    }

    pub fn get(&self, c: Chan) -> Option<Sample> {
        self.slots[c as usize]
    }
}

/// The sensor process's lines to OneAuto, at most `LINE` bytes: a channel value, a TPMS sensor heard (its id, kPa
/// and °C; OneAuto maps ids to corners), a raw IMU sample (OneAuto applies the stored mounting), or a sensor's state for
/// the self-test page.
pub const LINE: usize = 160;

#[derive(Clone, Debug, PartialEq)]
pub enum Line {
    Value(Chan, f64),
    Tpms { id: String, kpa: f64, temp_c: Option<f64> },
    /// m/s² and °/s in the sensor's own axes, low-pass filtered.
    Imu([f64; 6]),
    /// `@<sensor> <state> <text>`: one of `STATUS_SENSORS`, one of `STATUS_STATES`.
    Status { sensor: String, state: String, text: String },
    /// devices: one DS18B20 by its id (each one is named on the Devices page).
    Probe { id: String, c: f64 },
}

/// The sensors a status line may name: each loop's, and the Devices page's Detect (`detect` ends a run).
pub const STATUS_SENSORS: [&str; 9] = ["imu", "gnss", "temp", "tpms", "rtc", "adc", "gpio", "detect", "radio"];
/// A loop's states, Detect's two (found, and none: not found, the text says why), and the radio arbiter's three.
pub const STATUS_STATES: [&str; 8] = ["absent", "detected", "data", "found", "none", "switching", "active", "off"];

fn num(s: &str) -> Option<f64> {
    s.parse::<f64>().ok().filter(|v| v.is_finite())
}

fn token_ok(s: &str, max: usize) -> bool {
    !s.is_empty() && s.len() <= max && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b':')
}

impl Line {
    pub fn encode(&self) -> String {
        match self {
            Line::Value(c, v) => format!("{} {v}", c.name()),
            Line::Tpms { id, kpa, temp_c } => format!("tpms {id} {kpa:.1} {}", temp_c.map_or("-".into(), |t| format!("{t:.1}"))),
            Line::Imu(a) => format!("imu {:.4} {:.4} {:.4} {:.3} {:.3} {:.3}", a[0], a[1], a[2], a[3], a[4], a[5]),
            Line::Status { sensor, state, text } => format!("@{sensor} {state} {text}"),
            Line::Probe { id, c } => format!("w1 {id} {c:.2}"),
        }
    }

    /// A line from the sensor process: untrusted, so anything malformed, too long or unknown is `None`.
    pub fn decode(line: &str) -> Option<Line> {
        if line.len() > LINE || line.bytes().any(|b| b.is_ascii_control()) {
            return None;
        }
        if let Some(rest) = line.strip_prefix('@') {
            let mut p = rest.splitn(3, ' ');
            let (sensor, state) = (p.next()?, p.next()?);
            let ok = STATUS_SENSORS.contains(&sensor) && STATUS_STATES.contains(&state);
            return ok.then(|| Line::Status { sensor: sensor.into(), state: state.into(), text: p.next().unwrap_or("").into() });
        }
        let mut p = line.split(' ');
        let head = p.next()?;
        let out = match head {
            "tpms" => {
                let id = p.next().filter(|id| token_ok(id, 24))?.to_string();
                let kpa = num(p.next()?).filter(|k| (0.0..=1000.0).contains(k))?;
                let temp_c = match p.next()? {
                    "-" => None,
                    t => Some(num(t).filter(|t| (-60.0..=200.0).contains(t))?),
                };
                Line::Tpms { id, kpa, temp_c }
            }
            "w1" => {
                let id = p.next().filter(|id| crate::w1::is_probe(id))?.to_string();
                Line::Probe { id, c: num(p.next()?).filter(|t| (-60.0..=130.0).contains(t))? }
            }
            "imu" => {
                let mut a = [0.0; 6];
                for x in &mut a {
                    *x = num(p.next()?).filter(|v| v.abs() < 1e4)?;
                }
                Line::Imu(a)
            }
            name => Line::Value(Chan::by_name(name)?, num(p.next()?)?),
        };
        p.next().is_none().then_some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_is_in_enum_order_and_names_are_unique() {
        for (i, c) in CHANS.iter().enumerate() {
            assert_eq!(c.0 as usize, i, "{}", c.1);
            assert_eq!(Chan::by_name(c.1), Some(c.0));
        }
    }

    #[test]
    fn fresh_then_stale_then_absent_never_zero() {
        let t0 = Instant::now();
        let mut s = Store::default();
        assert_eq!(s.state(Chan::CoolantC, t0), State::Absent);
        s.publish(Chan::CoolantC, 88.0, t0, Src::Obd);
        assert_eq!(s.state(Chan::CoolantC, t0).fresh(), Some(88.0));
        let later = t0 + Duration::from_secs(12);
        assert!(matches!(s.state(Chan::CoolantC, later), State::Stale(_, age) if age == Duration::from_secs(12)));
        assert_eq!(s.state(Chan::CoolantC, t0 + Duration::from_secs(51)), State::Absent);
        s.publish(Chan::CoolantC, f64::NAN, t0, Src::Obd);
        assert_eq!(s.get(Chan::CoolantC).map(|x| x.v), Some(88.0), "a NaN is not a value");
        s.forget(Src::Obd);
        assert_eq!(s.state(Chan::CoolantC, t0), State::Absent);
    }

    #[test]
    fn lines_round_trip_and_junk_is_refused() {
        for l in [
            Line::Value(Chan::GLat, 0.42),
            Line::Tpms { id: "1a2b3c4d".into(), kpa: 231.5, temp_c: Some(31.0) },
            Line::Tpms { id: "Abarth-7f".into(), kpa: 200.0, temp_c: None },
            Line::Imu([0.1, -9.8, 0.2, 1.5, -2.0, 0.0]),
            Line::Status { sensor: "gnss".into(), state: "data".into(), text: "NMEA at 9600 baud, 3D fix, 9 satellites".into() },
            Line::Status { sensor: "rtc".into(), state: "found".into(), text: "DS3231 at 0x68".into() },
            Line::Probe { id: "28-0316a2794bff".into(), c: -3.25 },
            Line::Value(Chan::Analog2, 1.5),
        ] {
            assert_eq!(Line::decode(&l.encode()), Some(l.clone()), "{}", l.encode());
        }
        for bad in ["", "engine.rpm", "engine.rpm x", "engine.rpm 1 2", "nope 1", "engine.rpm NaN", "engine.rpm inf", "tpms a/b 200 -", "tpms id 5000 -", "imu 1 2 3", "@root data x", "@imu up x", "engine.rpm\t1", "w1 28-xx 20", "w1 28-0316a2794bff 900", "@rtc lost x"] {
            assert_eq!(Line::decode(bad), None, "{bad:?}");
        }
        assert_eq!(Line::decode(&format!("@imu data {}", "x".repeat(200))), None, "too long");
    }
}
