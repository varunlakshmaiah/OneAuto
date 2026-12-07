// SPDX-License-Identifier: GPL-3.0-or-later
//! drive: the Drive displays' data (tier 3: made when a Drive view, the demo or an alert first needs it, never before
//! ui-up). One store of normalised channels (`oneauto_sensors::chan`) fed by the OBD-II telemetry, the sensor
//! process's lines and the demo; and what follows from them: the gear from speed and engine speed, the friction
//! circle's peaks, the lap timer, the IMU's calibration and the alerts.

use std::time::{Duration, Instant};

use oneauto_obd::pid::Ch;
use oneauto_obd::telemetry::{Source, Telemetry, Trip};
use oneauto_sensors::chan::{Chan, Line, Src, State, Store};
use oneauto_sensors::{imu, sim};

use crate::settings::DriveSettings;

/// The sensor process's sensors, in the self-test page's order.
pub const SENSORS: [(&str, &str); 4] = [("imu", "IMU"), ("gnss", "GNSS"), ("temp", "Temperature"), ("tpms", "Tyres")];
/// A heard tyre sensor is listed this long after its last message.
pub const HEARD_FOR: Duration = Duration::from_secs(1800);
/// The tier 2 block's time on screen.
pub const BLOCK_FOR: Duration = Duration::from_millis(2500);

/// The gear from road and engine speed: the nearest of the ratio table's within 10 %, else none (the clutch down,
/// coasting, or a standstill).
pub fn gear(kph: f64, rpm: f64, gears: &[f64]) -> Option<u8> {
    if kph < 4.0 || rpm < 600.0 {
        return None;
    }
    let ratio = kph / (rpm / 1000.0);
    let (i, err) = gears.iter().enumerate().map(|(i, g)| (i, (ratio - g).abs() / g)).min_by(|a, b| a.1.total_cmp(&b.1))?;
    (err <= 0.10).then_some(i as u8 + 1)
}

/// devices: the fuel left, litres: the car's own level (PID 0x2F) where it gives one, else the tank less the trip's
/// fuel since Fill-up; none before a Fill-up, or once the trip was reset after it.
pub fn fuel_left(level_pct: Option<f64>, trip_l: f64, s: &DriveSettings) -> Option<f64> {
    let tank = f64::from(s.tank_l);
    match level_pct {
        Some(p) => Some(p.clamp(0.0, 100.0) * tank / 100.0),
        None if s.fill_at_l >= 0.0 && trip_l >= s.fill_at_l => Some((tank - (trip_l - s.fill_at_l)).max(0.0)),
        None => None,
    }
}

/// A tyre sensor heard on 433 MHz.
#[derive(Clone, Debug, PartialEq)]
pub struct Heard {
    pub id: String,
    pub kpa: f64,
    pub temp_c: Option<f64>,
    pub at: Instant,
}

/// The Diagnostics page's sensor lines: each sensor detected, data arriving, or why not; one line before the sensor
/// process was ever asked for (no Drive view opened yet).
pub fn sensor_lines(d: Option<&std::sync::Arc<std::sync::Mutex<Drive>>>) -> String {
    let Some(d) = d else { return "sensors: not started (they start with the first Drive view)".into() };
    let d = d.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let lines: Vec<String> = SENSORS
        .iter()
        .zip(&d.sensors)
        .map(|((_, name), (state, text))| {
            let state = match state.as_str() {
                "data" => "data arriving",
                "detected" => "detected, no data yet",
                "absent" => "not detected",
                _ => "not reported yet",
            };
            if text.is_empty() { format!("sensor {name}: {state}") } else { format!("sensor {name}: {state}: {text}") }
        })
        .collect();
    let link = if d.link.is_empty() { String::new() } else { format!("sensors: {}\n", d.link) };
    format!("{link}{}", lines.join("\n"))
}

/// Commands from the Drive views.
#[derive(Clone, Debug, PartialEq)]
pub enum DriveCmd {
    /// Track day: the start/finish line where the car is now, across its heading; timing starts.
    MarkLap,
    /// Track day's standing-start timer: arm it, or cancel what is armed or running.
    DragArm,
    /// Drag runs: forget every saved result (the UI asks twice first).
    DragClear,
    /// The takeover's Acknowledge.
    Ack,
    /// Settings' "Test alert": the tier 2 block, then the takeover, then (acknowledged) the strip.
    TestAlert,
    /// The IMU: park level and press: two seconds of gravity, then the forward axis from a straight acceleration.
    Calibrate,
    /// The IMU's forward axis chosen by hand instead: the chip's next axis.
    Axis,
}

/// The IMU's calibration.
#[derive(Clone, Debug, PartialEq)]
pub enum Cal {
    Idle,
    Level { since: Instant, sum: [f64; 3], n: u32 },
    Forward { rest: [f64; 3], since: Instant, run: Option<Instant>, sum: [f64; 3], n: u32 },
    Failed(&'static str),
}

/// The lap timer: a start/finish line set by "Mark here", crossings found between GNSS fixes and interpolated.
#[derive(Clone, Debug, Default)]
pub struct Lap {
    line: Option<(f64, f64, f64)>,
    start: Option<f64>,
    pub laps: Vec<f64>,
    prev: Option<(f64, f64, f64)>,
    dist: f64,
    cur: Vec<(f64, f64)>,
    best: Vec<(f64, f64)>,
}

/// Metres east and north of `origin`.
fn local(origin: (f64, f64), lat: f64, lon: f64) -> (f64, f64) {
    let m = 111_320.0;
    ((lon - origin.1) * m * origin.0.to_radians().cos(), (lat - origin.0) * m)
}

impl Lap {
    /// The half-width of the line, and the shortest lap that counts.
    const WIDTH: f64 = 20.0;
    const MIN_LAP: f64 = 15.0;

    pub fn mark(&mut self, lat: f64, lon: f64, heading: f64, t: f64) {
        *self = Lap { line: Some((lat, lon, heading)), start: Some(t), prev: Some((0.0, 0.0, t)), ..Default::default() };
    }

    pub fn marked(&self) -> bool {
        self.line.is_some()
    }

    pub fn feed(&mut self, lat: f64, lon: f64, t: f64) {
        let Some((la, lo, hdg)) = self.line else { return };
        let (x, y) = local((la, lo), lat, lon);
        let (hx, hy) = (hdg.to_radians().sin(), hdg.to_radians().cos());
        let along = x * hx + y * hy;
        if let Some((px, py, pt)) = self.prev {
            self.dist += ((x - px).powi(2) + (y - py).powi(2)).sqrt();
            let pa = px * hx + py * hy;
            let across = (x * hy - y * hx).abs();
            if pa < 0.0 && along >= 0.0 && across < Self::WIDTH && t > pt {
                let tc = pt + (t - pt) * -pa / (along - pa);
                if let Some(s) = self.start.filter(|s| tc - s >= Self::MIN_LAP) {
                    let lap = tc - s;
                    if self.best().is_none_or(|b| lap < b) {
                        self.best = std::mem::take(&mut self.cur);
                    }
                    self.laps.push(lap);
                }
                if self.start.is_none_or(|s| tc - s >= Self::MIN_LAP) {
                    (self.start, self.dist) = (Some(tc), along.max(0.0));
                    self.cur.clear();
                }
            }
        }
        if let Some(s) = self.start
            && self.cur.len() < 50_000
        {
            self.cur.push((self.dist, t - s));
        }
        self.prev = Some((x, y, t));
    }

    pub fn current(&self, t: f64) -> Option<f64> {
        self.start.map(|s| (t - s).max(0.0))
    }
    pub fn best(&self) -> Option<f64> {
        self.laps.iter().copied().reduce(f64::min)
    }
    pub fn last(&self) -> Option<f64> {
        self.laps.last().copied()
    }

    /// This lap against the best at the same distance: negative is faster.
    pub fn delta(&self) -> Option<f64> {
        let &(d, t) = self.cur.last()?;
        let i = self.best.partition_point(|p| p.0 < d);
        let (a, b) = (self.best.get(i.checked_sub(1)?)?, self.best.get(i)?);
        let f = if b.0 > a.0 { (d - a.0) / (b.0 - a.0) } else { 0.0 };
        Some(t - (a.1 + f * (b.1 - a.1)))
    }
}

/// One alert condition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Alert {
    CoolantHot,
    CoolantCritical,
    BatteryLow,
    BatteryHigh,
    TyreLow(u8),
    Puncture(u8),
    NewFault,
    /// f-mesh: a message came in over the mesh radio (tier 1, the strip).
    Message,
    Test,
}

/// What an alert shows: its tier (1 the strip, 2 the timed block, 3 the takeover), red or amber, and its words.
#[derive(Clone, Debug, PartialEq)]
pub struct Shown {
    pub alert: Alert,
    pub tier: u8,
    pub critical: bool,
    pub title: String,
    pub text: String,
    pub note: String,
}

/// M3 (security review 0.12.0): a tyre's puncture takes the screen only after `PUNCTURE_READINGS` low packets at least
/// `PUNCTURE_SPAN` apart (one packet, a stranger's transmitter on 433 MHz say, is a caution strip and the tile); once
/// acknowledged it stays acknowledged for `TYRE_ACK_FOR`, whatever readings come between.
pub const PUNCTURE_READINGS: u32 = 2;
pub const PUNCTURE_SPAN: Duration = Duration::from_secs(30);
pub const TYRE_ACK_FOR: Duration = Duration::from_secs(600);

#[derive(Clone, Debug, Default)]
pub struct Alerts {
    active: Vec<Alert>,
    acked: Vec<Alert>,
    /// M3: each corner's run of puncture-low packets (the first's time, the last's, how many), and its acknowledgement.
    tyre_low: [Option<(Instant, Instant, u32)>; 4],
    tyre_acked: [Option<Instant>; 4],
    block: Option<(Shown, Instant)>,
    dtc: Option<f64>,
    test: Option<Instant>,
    test_acked: Option<Instant>,
}

pub const CORNERS: [&str; 4] = ["front left", "front right", "rear left", "rear right"];

impl Alerts {
    /// The conditions true now, each with what it shows. Hysteresis: a condition stays until it is clearly gone.
    fn conditions(&self, store: &Store, now: Instant, s: &DriveSettings) -> Vec<Shown> {
        let was = |a| self.active.contains(&a);
        let mut out = Vec::new();
        let mut add = |alert, tier, critical, title: &str, text: String, note: String| out.push(Shown { alert, tier, critical, title: title.into(), text, note });
        let cool = s.coolant_c as f64;
        let u = crate::units::cur();
        if let Some(c) = store.state(Chan::CoolantC, now).value() {
            if c >= cool + 7.0 || was(Alert::CoolantCritical) && c >= cool + 3.0 {
                add(Alert::CoolantCritical, 3, true, "Engine too hot", format!("Coolant {}", u.fmt_temp(c)), format!("Pull over when it is safe and switch the engine off. Don’t open the coolant cap while it is hot. A red strip stays until it is below {}.", u.fmt_temp(cool - 4.0)));
            } else if c >= cool || was(Alert::CoolantHot) && c >= cool - 4.0 {
                add(Alert::CoolantHot, 1, false, "Caution", format!("Coolant {} and rising. Ease off and watch it.", u.fmt_temp(c)), format!("Stays until below {}", u.fmt_temp(cool - 4.0)));
            }
        }
        if let Some(v) = store.state(Chan::BattV, now).value() {
            let low = s.battery_low_dv as f64 / 10.0;
            if v < low || was(Alert::BatteryLow) && v < low + 0.3 {
                add(Alert::BatteryLow, 1, false, "Caution", format!("Battery {v:.1} V: low. The alternator may not be charging."), format!("Stays until above {:.1} V", low + 0.3));
            } else if v > 15.2 || was(Alert::BatteryHigh) && v > 14.9 {
                add(Alert::BatteryHigh, 1, false, "Caution", format!("Battery {v:.1} V: too high. The regulator may be failing."), "Stays until below 14.9 V".into());
            }
        }
        let low = s.tyre_low_kpa as f64;
        for c in 0..4u8 {
            let Some(p) = store.state(Chan::tyre_kpa(c as usize), now).value() else { continue };
            let corner = CORNERS[c as usize];
            let confirmed = self.tyre_low[c as usize].is_some_and(|(a, b, n)| n >= PUNCTURE_READINGS && b.saturating_duration_since(a) >= PUNCTURE_SPAN);
            if (p < low * 0.7 || was(Alert::Puncture(c)) && p < low * 0.7 + 10.0) && confirmed {
                add(Alert::Puncture(c), 3, true, "Puncture", format!("Tyre {corner} {}", u.fmt_press_d(p, 1)), "Slow down gently, avoid hard braking and stop where it is safe. Check the tyre before driving on.".into());
            } else if p < low || was(Alert::TyreLow(c)) && p < low + 10.0 {
                add(Alert::TyreLow(c), 1, false, "Caution", format!("Tyre {corner} {}: low. Check it at the next stop.", u.fmt_press_d(p, 1)), format!("Stays until above {}", u.fmt_press_d(low + 10.0, 1)));
            }
        }
        if let Some(t) = self.test {
            let (age, acked) = (now.saturating_duration_since(t), self.test_acked);
            if age < BLOCK_FOR {
                add(Alert::Test, 2, false, "Test alert", "This is how a warning looks for a moment.".into(), "Next: the takeover".into());
            } else if acked.is_none() {
                add(Alert::Test, 3, true, "Test alert", "This is the full takeover".into(), "It stays over every screen until you acknowledge it; then a red strip stays for a while.".into());
            } else if acked.is_some_and(|a| now.saturating_duration_since(a) < Duration::from_secs(8)) {
                add(Alert::Test, 1, true, "Test", "The takeover, acknowledged: its strip".into(), "Gone in a few seconds".into());
            }
        }
        out
    }

    /// What to show now: the takeover (tier 3, not yet acknowledged), the timed block (tier 2), and the strip
    /// (tier 1: an acknowledged critical first, then a caution).
    pub fn eval(&mut self, store: &Store, now: Instant, s: &DriveSettings) -> (Option<Shown>, Option<Shown>, Option<Shown>) {
        // M3: each tyre packet counted once: a run of puncture-low ones, broken by a reading clearly above it.
        for (c, run) in self.tyre_low.iter_mut().enumerate() {
            let Some(x) = store.get(Chan::tyre_kpa(c)) else { continue };
            if x.v < s.tyre_low_kpa as f64 * 0.7 {
                *run = Some(match *run {
                    Some((a, b, n)) if x.at > b => (a, x.at, n + 1),
                    Some(r) => r,
                    None => (x.at, x.at, 1),
                });
            } else if x.v >= s.tyre_low_kpa as f64 * 0.7 + 10.0 {
                *run = None;
            }
        }
        let mut conds = self.conditions(store, now, s);
        // A new trouble code: the block, once.
        let dtc = store.state(Chan::DtcActive, now).value();
        if let (Some(new), Some(old)) = (dtc, self.dtc)
            && new > old
        {
            let shown = Shown { alert: Alert::NewFault, tier: 2, critical: false, title: "New fault code".into(), text: format!("{new:.0} stored now"), note: "See Drive › Diagnostics".into() };
            self.block = Some((shown, now));
        }
        if dtc.is_some() {
            self.dtc = dtc;
        }
        self.active = conds.iter().map(|c| c.alert).collect();
        let tyre_acked = self.tyre_acked;
        self.acked.retain(|a| self.active.contains(a) || matches!(a, Alert::Puncture(c) if tyre_acked[*c as usize].is_some_and(|t| now.saturating_duration_since(t) < TYRE_ACK_FOR)));
        if self.test.is_some_and(|t| now.saturating_duration_since(t) > Duration::from_secs(600)) || self.test_acked.is_some_and(|a| now.saturating_duration_since(a) >= Duration::from_secs(8)) {
            (self.test, self.test_acked) = (None, None);
        }
        let takeover = conds.iter().find(|c| c.tier == 3 && !self.acked.contains(&c.alert)).cloned();
        if let Some(b) = conds.iter().find(|c| c.tier == 2) {
            self.block = Some((b.clone(), self.block.as_ref().filter(|x| x.0.alert == b.alert).map_or(now, |x| x.1)));
        }
        let block = self.block.as_ref().filter(|b| now.saturating_duration_since(b.1) < BLOCK_FOR).map(|b| b.0.clone());
        conds.retain(|c| c.tier == 1 || c.tier == 3 && self.acked.contains(&c.alert));
        conds.sort_by_key(|c| !c.critical);
        let strip = conds.into_iter().next().map(|mut c| {
            if c.tier == 3 {
                (c.tier, c.title) = (1, "Critical".into());
            }
            c
        });
        (takeover, block, strip)
    }

    pub fn ack(&mut self, now: Instant) {
        let new: Vec<Alert> = self.active.iter().copied().filter(|a| !self.acked.contains(a)).collect();
        for a in &new {
            if let Alert::Puncture(c) = a {
                self.tyre_acked[*c as usize] = Some(now);
            }
        }
        self.acked.extend(new);
        if self.test.is_some() && self.test_acked.is_none() {
            self.test_acked = Some(now);
        }
    }

    pub fn test(&mut self, now: Instant) {
        (self.test, self.test_acked) = (Some(now), None);
        self.acked.retain(|a| *a != Alert::Test);
    }
}

/// The Drive displays' model, shared by the UI and the sensor link.
#[derive(Clone, Debug)]
pub struct Drive {
    pub store: Store,
    epoch: Instant,
    demo: Option<(Instant, sim::Drive)>,
    /// Each sensor's state (absent, detected, data) and line, from the sensor process; empty before it says.
    pub sensors: [(String, String); 4],
    pub link: String,
    pub heard: Vec<Heard>,
    pub lap: Lap,
    /// Track day's 0 to target and quarter-mile timer, and its saved results.
    pub drag: super::drag::Timer,
    pub drag_log: super::drag::Log,
    drag_path: Option<std::path::PathBuf>,
    /// The friction circle's peak hold: braking, accelerating, left, right (g).
    pub peaks: [f64; 4],
    pub top_kph: f64,
    pub trip: Trip,
    pub simulated: bool,
    pub alerts: Alerts,
    pub cal: Cal,
    axis: usize,
    motion: Option<(Vec<f64>, imu::Motion)>,
    last_imu: Option<(Instant, [f64; 6])>,
    /// The raw accelerometer samples (m/s²) since the dashcam last took them, bounded.
    accel: Vec<(Instant, [f64; 3])>,
    last_pos: Option<Instant>,
    last_tick: Option<Instant>,
    /// A finished IMU calibration, for the settings.
    pub mount_done: Option<Vec<f64>>,
    pub session: Instant,
    /// devices: every loop's last state and line (`sensors` has the Sensors view's four); Detect's answers this run
    /// and when it ended; each DS18B20's last reading; the ADS1115's inputs in volts.
    pub loops: Vec<(String, String, String)>,
    pub found: Vec<(String, bool, String)>,
    pub detect_done: Option<Instant>,
    pub probes: Vec<(String, f64, Instant)>,
    pub volts: [Option<(f64, Instant)>; 4],
    /// devices: each corner's last known tyre reading (kPa, °C, Unix time), kept across restarts in `known_path`
    /// (written at most once a minute), and shown as "last known" until a fresh one comes.
    pub known: [Option<(f64, Option<f64>, i64)>; 4],
    known_path: Option<std::path::PathBuf>,
    known_saved: Option<Instant>,
    /// vehnet 7: the gear ratios learnt while driving (proposed on the Devices page, confirmed by the maintainer).
    pub gears_learnt: super::gears::Learner,
}

/// devices: where the tyres' last known readings are kept (the data partition, written atomically).
pub const TYRES_PATH: &str = "/var/lib/oneauto/tyres.txt";

/// The tyres file's lines, "<corner> <kPa> <°C or -> <Unix time>": untrusted, so anything else is skipped.
pub fn parse_known(text: &str) -> [Option<(f64, Option<f64>, i64)>; 4] {
    let mut k = [None; 4];
    for l in text.lines().take(8) {
        let p: Vec<&str> = l.split(' ').collect();
        let [c, kpa, t, at] = p[..] else { continue };
        let (Ok(c), Ok(kpa), Ok(at)) = (c.parse::<usize>(), kpa.parse::<f64>(), at.parse::<i64>()) else { continue };
        let t = if t == "-" { None } else { t.parse::<f64>().ok().filter(|t| (-60.0..=200.0).contains(t)) };
        if c < 4 && (0.0..=1000.0).contains(&kpa) && at > 0 {
            k[c] = Some((kpa, t, at));
        }
    }
    k
}

impl Drive {
    pub fn new(now: Instant) -> Self {
        Drive {
            store: Store::default(),
            epoch: now,
            demo: None,
            sensors: Default::default(),
            link: String::new(),
            heard: Vec::new(),
            lap: Lap::default(),
            drag: Default::default(),
            drag_log: Default::default(),
            drag_path: None,
            peaks: [0.0; 4],
            top_kph: 0.0,
            trip: Trip::default(),
            simulated: false,
            alerts: Alerts::default(),
            cal: Cal::Idle,
            axis: 0,
            motion: None,
            last_imu: None,
            accel: Vec::new(),
            last_pos: None,
            last_tick: None,
            mount_done: None,
            session: now,
            loops: Vec::new(),
            found: Vec::new(),
            detect_done: None,
            probes: Vec::new(),
            volts: [None; 4],
            known: [None; 4],
            known_path: None,
            known_saved: None,
            gears_learnt: Default::default(),
        }
    }

    /// devices: the tyres' last known readings from `path`, kept there from now on.
    pub fn with_known(mut self, path: std::path::PathBuf) -> Self {
        if let Ok(t) = crate::data::read_text(&path, 512) {
            self.known = parse_known(&t);
        }
        self.known_path = Some(path);
        self
    }

    /// Track day's saved results from `path`, kept there from now on.
    pub fn with_drag_log(mut self, path: std::path::PathBuf) -> Self {
        self.drag_log = super::drag::Log::load(&path);
        self.drag_path = Some(path);
        self
    }

    fn secs(&self, at: Instant) -> f64 {
        at.saturating_duration_since(self.epoch).as_secs_f64()
    }

    pub fn demo(&self) -> bool {
        self.demo.is_some()
    }

    /// The OBD-II telemetry's values, with their own timestamps (so a stale value stays stale). The demo wins.
    pub fn obd(&mut self, t: &Telemetry, now: Instant) {
        if self.demo.is_some() || t.source == Source::Off {
            return;
        }
        let src = if t.source == Source::Simulated { Src::Sim } else { Src::Obd };
        self.simulated = src == Src::Sim;
        const MAP: [(Ch, Chan, f64); 11] = [
            (Ch::Rpm, Chan::Rpm, 1.0),
            (Ch::Speed, Chan::SpeedKph, 1.0),
            (Ch::Coolant, Chan::CoolantC, 1.0),
            (Ch::Boost, Chan::BoostKpa, 100.0),
            (Ch::Intake, Chan::IatC, 1.0),
            (Ch::Throttle, Chan::PedalPct, 1.0),
            (Ch::Load, Chan::LoadPct, 1.0),
            (Ch::Voltage, Chan::BattV, 1.0),
            (Ch::FuelRate, Chan::FuelLph, 1.0),
            (Ch::FuelLevel, Chan::FuelPct, 1.0),
            (Ch::Ambient, Chan::AmbientC, 1.0),
        ];
        for (ch, c, k) in MAP {
            let r = t.get(ch);
            if r.supported == Some(false) {
                continue;
            }
            if let (Some(v), Some(at)) = (r.value, r.at)
                && self.store.get(c).is_none_or(|s| s.at != at)
            {
                self.store.publish(c, f64::from(v) * k, at, src);
            }
        }
        // vehnet 7: road and engine speed, both fresh, teach the gear ratios.
        if let (Some(k), Some(r)) = (self.store.state(Chan::SpeedKph, now).fresh(), self.store.state(Chan::Rpm, now).fresh()) {
            self.gears_learnt.feed(k, r, now);
        }
        // vehnet 6: the maintainer's manufacturer values that name a channel.
        for (_, v, _, ch, at) in &t.dids {
            if let Some(c) = Chan::by_name(ch)
                && self.store.get(c).is_none_or(|s| s.at != *at)
            {
                self.store.publish(c, *v, *at, src);
            }
        }
        if t.codes.read {
            let n = t.codes.stored.len() as f64;
            if self.store.get(Chan::DtcActive).is_none_or(|s| s.v != n) {
                self.store.publish(Chan::DtcActive, n, now, src);
            }
        }
        self.trip = t.trip;
    }

    /// A line from the sensor process.
    pub fn line(&mut self, l: Line, now: Instant, s: &DriveSettings) {
        if self.demo.is_some() && !matches!(l, Line::Status { .. }) {
            return;
        }
        match l {
            Line::Value(c @ (Chan::Analog0 | Chan::Analog1 | Chan::Analog2 | Chan::Analog3), v) => {
                // In volts from the process; in the maintainer's unit in the store.
                let n = c as usize - Chan::Analog0 as usize;
                self.volts[n] = Some((v, now));
                let a = s.analog.get(n).cloned().unwrap_or_default();
                self.store.publish(c, a.value(v), now, Src::Adc);
            }
            Line::Value(c, v) => {
                let src = match c {
                    Chan::AmbientC => Src::Temp,
                    Chan::GLat | Chan::GLon | Chan::PitchDeg | Chan::RollDeg | Chan::YawRate => Src::Imu,
                    Chan::Ignition | Chan::Reverse | Chan::Lights | Chan::Button => Src::Gpio,
                    _ => Src::Gnss,
                };
                self.store.publish(c, v, now, src);
            }
            Line::Probe { id, c } => {
                // Named Outside or Cabin on the Devices page; one probe and no names: outside, as before.
                let place = s.probes.get(&id).map(String::as_str).or((s.probes.is_empty() && self.probes.iter().all(|p| p.0 == id)).then_some("outside"));
                match place {
                    Some("outside") => self.store.publish(Chan::AmbientC, c, now, Src::Temp),
                    Some("cabin") => self.store.publish(Chan::CabinC, c, now, Src::Temp),
                    _ => {}
                }
                self.probes.retain(|p| p.0 != id && now.saturating_duration_since(p.2) < Duration::from_secs(60));
                self.probes.push((id, c, now));
                self.probes.sort_by(|a, b| a.0.cmp(&b.0));
            }
            Line::Tpms { id, kpa, temp_c } => {
                if let Some(k) = s.tyres.iter().position(|t| *t == id) {
                    self.store.publish(Chan::tyre_kpa(k), kpa, now, Src::Tpms);
                    if let Some(t) = temp_c {
                        self.store.publish(Chan::tyre_c(k), t, now, Src::Tpms);
                    }
                    let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
                    self.known[k] = Some((kpa, temp_c, unix));
                    if let Some(p) = self.known_path.as_ref().filter(|_| self.known_saved.is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_secs(60))) {
                        let body: String = self.known.iter().enumerate().filter_map(|(c, k)| k.map(|(kpa, t, at)| format!("{c} {kpa:.1} {} {at}\n", t.map_or("-".into(), |t| format!("{t:.1}"))))).collect();
                        if let Err(e) = crate::data::write_atomic(p, body.as_bytes()) {
                            log::warn!("drive: {}: {e}", p.display());
                        }
                        self.known_saved = Some(now);
                    }
                }
                self.heard.retain(|h| h.id != id && now.saturating_duration_since(h.at) < HEARD_FOR);
                self.heard.insert(0, Heard { id, kpa, temp_c, at: now });
                self.heard.truncate(8);
            }
            Line::Imu(x) => self.imu(x, now, s),
            Line::Status { sensor, .. } if sensor == "detect" => self.detect_done = Some(now),
            Line::Status { sensor, state, text } if state == "found" || state == "none" => {
                self.found.retain(|f| f.0 != sensor);
                self.found.push((sensor, state == "found", text));
            }
            Line::Status { sensor, state, text } => {
                if let Some(i) = SENSORS.iter().position(|s| s.0 == sensor) {
                    self.sensors[i] = (state.clone(), text.clone());
                }
                self.loops.retain(|l| l.0 != sensor);
                self.loops.push((sensor, state, text));
            }
        }
    }

    fn imu(&mut self, x: [f64; 6], now: Instant, s: &DriveSettings) {
        let dt = self.last_imu.map_or(0.02, |(t, _)| now.saturating_duration_since(t).as_secs_f64().clamp(0.001, 0.2));
        self.last_imu = Some((now, x));
        let a = [x[0], x[1], x[2]];
        if self.accel.len() < 1024 {
            self.accel.push((now, a)); // with its own time: the dashcam's detector must not assume a rate
        }
        self.cal = match std::mem::replace(&mut self.cal, Cal::Idle) {
            Cal::Level { since, mut sum, n } => {
                (0..3).for_each(|i| sum[i] += a[i]);
                if now.saturating_duration_since(since) < Duration::from_secs(2) {
                    Cal::Level { since, sum, n: n + 1 }
                } else {
                    let rest = sum.map(|v| v / (n + 1) as f64);
                    Cal::Forward { rest, since: now, run: None, sum: [0.0; 3], n: 0 }
                }
            }
            Cal::Forward { rest, since, run, mut sum, mut n } => {
                let h = [a[0] - rest[0], a[1] - rest[1], a[2] - rest[2]];
                let strong = (h[0] * h[0] + h[1] * h[1] + h[2] * h[2]).sqrt() > 0.12 * 9.81;
                let run = if strong { run.or(Some(now)) } else { None };
                if strong {
                    (0..3).for_each(|i| sum[i] += h[i]);
                    n += 1;
                } else {
                    (sum, n) = ([0.0; 3], 0);
                }
                match run {
                    Some(r) if now.saturating_duration_since(r) >= Duration::from_secs(1) => match imu::Mount::calibrate(rest, sum) {
                        Some(m) => {
                            self.mount_done = Some(m.to_vec());
                            Cal::Idle
                        }
                        None => Cal::Failed("The acceleration was along gravity: choose the forward axis instead"),
                    },
                    _ if now.saturating_duration_since(since) > Duration::from_secs(120) => Cal::Failed("No straight acceleration in two minutes: choose the forward axis instead"),
                    _ => Cal::Forward { rest, since, run, sum, n },
                }
            }
            other => other,
        };
        if self.motion.as_ref().is_none_or(|m| m.0 != s.imu_mount) {
            // devices: uncalibrated, it still works: the gravity now as up and the chip's X (else Y) as forward, until
            // Calibrate (the Devices panel says so).
            let mount = imu::Mount::from_slice(&s.imu_mount).or_else(|| [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0]].into_iter().find_map(|h| imu::Mount::calibrate(a, h)));
            self.motion = mount.map(|m| (s.imu_mount.clone(), imu::Motion::new(m)));
        }
        if let Some((_, m)) = self.motion.as_mut() {
            let c = m.feed(x, dt);
            for (ch, v) in [(Chan::GLon, c.g_lon), (Chan::GLat, c.g_lat), (Chan::PitchDeg, c.pitch), (Chan::RollDeg, c.roll), (Chan::YawRate, c.yaw_rate)] {
                self.store.publish(ch, v, now, Src::Imu);
            }
        }
    }

    /// The raw accelerometer samples, each with the time it arrived, since the last call (the dashcam's incident trigger).
    pub fn take_accel(&mut self) -> Vec<(Instant, [f64; 3])> {
        std::mem::take(&mut self.accel)
    }

    pub fn cmd(&mut self, c: DriveCmd, now: Instant, s: &DriveSettings) {
        match c {
            DriveCmd::MarkLap => {
                let v = |c| self.store.state(c, now).fresh();
                if let (Some(lat), Some(lon), Some(h)) = (v(Chan::Lat), v(Chan::Lon), v(Chan::Heading)) {
                    let t = self.secs(now);
                    self.lap.mark(lat, lon, h, t);
                    self.last_pos = self.store.get(Chan::Lat).map(|s| s.at);
                    (self.peaks, self.top_kph, self.session) = ([0.0; 4], 0.0, now);
                }
            }
            DriveCmd::DragArm if self.drag.active() => self.drag.cancel(),
            DriveCmd::DragArm => self.drag.arm(super::drag::target_kph(crate::units::cur().speed == crate::units::Speed::Mph)),
            DriveCmd::DragClear => {
                self.drag_log.run.clear();
                if let Some(p) = &self.drag_path {
                    let _ = self.drag_log.save(p);
                }
            }
            DriveCmd::Ack => self.alerts.ack(now),
            DriveCmd::TestAlert => self.alerts.test(now),
            DriveCmd::Calibrate => self.cal = Cal::Level { since: now, sum: [0.0; 3], n: 0 },
            DriveCmd::Axis => {
                // The car's up: the stored mounting's, else the last sample's (the car parked level).
                let up = imu::Mount::from_slice(&s.imu_mount).map(|m| m.up).or_else(|| self.last_imu.map(|(_, x)| [x[0], x[1], x[2]]));
                let Some(up) = up else {
                    self.cal = Cal::Failed("No IMU data yet");
                    return;
                };
                for _ in 0..6 {
                    self.axis = (self.axis + 1) % 6;
                    let mut hint = [0.0; 3];
                    hint[self.axis / 2] = if self.axis.is_multiple_of(2) { 1.0 } else { -1.0 };
                    if let Some(m) = imu::Mount::calibrate(up, hint) {
                        self.mount_done = Some(m.to_vec());
                        self.cal = Cal::Idle;
                        return;
                    }
                }
            }
        }
    }

    /// The chip's axis the forward hint uses (for the Sensors view): +X, -X, +Y, -Y, +Z, -Z.
    pub fn axis_name(&self) -> &'static str {
        ["+X", "−X", "+Y", "−Y", "+Z", "−Z"][self.axis]
    }

    /// Each frame: the demo's values, the gear, the peaks, the lap timer, the trip while in the demo, and the alerts.
    pub fn tick(&mut self, now: Instant, s: &DriveSettings) -> (Option<Shown>, Option<Shown>, Option<Shown>) {
        match (self.demo.is_some(), s.demo) {
            (false, true) => {
                self.demo = Some((now, sim::Drive::new()));
                (self.lap, self.peaks, self.top_kph, self.trip, self.session) = (Lap::default(), [0.0; 4], 0.0, Trip::default(), now);
                self.store = Store::default();
            }
            (true, false) => {
                self.demo = None;
                self.store.forget(Src::Demo);
                self.store.forget(Src::Derived);
                self.lap = Lap::default();
            }
            _ => {}
        }
        if let Some((start, d)) = self.demo.as_mut() {
            let want = now.saturating_duration_since(*start).as_secs_f64();
            let before = d.s;
            while d.t + 0.05 <= want {
                d.step(0.05);
            }
            let moved_km = (d.s - before) / 1000.0;
            let values = d.values();
            for (c, v) in values {
                self.store.publish(c, v, now, Src::Demo);
            }
            let dt = self.last_tick.map_or(0.0, |t| now.saturating_duration_since(t).as_secs_f64());
            self.trip.distance_km += moved_km;
            self.trip.time_s += dt;
            self.trip.fuel_l += self.store.get(Chan::FuelLph).map_or(0.0, |f| f.v) * dt / 3600.0;
        }
        // The demo marks the line early in its first lap, as the maintainer would.
        if self.demo.as_ref().is_some_and(|(_, d)| d.s >= 50.0) && !self.lap.marked() {
            self.cmd(DriveCmd::MarkLap, now, s);
        }
        self.last_tick = Some(now);
        let fresh = |c| self.store.state(c, now).fresh();
        let g = fresh(Chan::SpeedKph).zip(fresh(Chan::Rpm)).and_then(|(k, r)| gear(k, r, &s.gears));
        match g {
            Some(g) => self.store.publish(Chan::Gear, g as f64, now, Src::Derived),
            None => self.store.clear(Chan::Gear),
        }
        let fresh = |c| self.store.state(c, now).fresh();
        if let (Some(lon), Some(lat)) = (fresh(Chan::GLon), fresh(Chan::GLat)) {
            let p = &mut self.peaks;
            (p[0], p[1], p[2], p[3]) = (p[0].max(-lon), p[1].max(lon), p[2].max(lat), p[3].max(-lat));
        }
        if let Some(k) = fresh(Chan::PosSpeed).or(fresh(Chan::SpeedKph)) {
            self.top_kph = self.top_kph.max(k);
        }
        let pos = (fresh(Chan::Lat), fresh(Chan::Lon));
        if let Some(at) = self.store.get(Chan::Lat).map(|s| s.at)
            && self.last_pos != Some(at)
            && let (Some(lat), Some(lon)) = pos
        {
            self.last_pos = Some(at);
            let t = self.secs(at);
            self.lap.feed(lat, lon, t);
        }
        self.drag_feed(now);
        if let Some(l) = fuel_left(self.store.state(Chan::FuelPct, now).fresh(), self.trip.fuel_l, s) {
            self.store.publish(Chan::FuelLeftL, l, now, Src::Derived);
        }
        self.alerts.eval(&self.store, now, s)
    }

    /// The best speed there is: the car's, else the GNSS's, with its time; a demo or simulated one is marked so.
    fn drag_speed(&self, now: Instant) -> Option<(f64, f64, super::drag::SpeedSrc)> {
        use super::drag::SpeedSrc;
        let pick = |c| self.store.state(c, now).fresh().and_then(|_| self.store.get(c));
        let (smp, gps) = (pick(Chan::SpeedKph), pick(Chan::PosSpeed));
        let smp = smp.or(gps)?;
        let src = match smp.src {
            Src::Sim | Src::Demo => SpeedSrc::Simulated,
            Src::Gnss => SpeedSrc::Gps,
            _ => SpeedSrc::Car,
        };
        Some((self.secs(smp.at), smp.v, src))
    }

    /// The clock the timer runs on, now.
    pub fn drag_now(&self, now: Instant) -> f64 {
        self.secs(now)
    }

    /// Where the timer's speed comes from, for the page's strip.
    pub fn drag_source(&self, now: Instant) -> &'static str {
        self.drag_speed(now).map_or("–", |(.., s)| s.name())
    }

    fn drag_feed(&mut self, now: Instant) {
        if !self.drag.active() {
            return;
        }
        let run = match self.drag_speed(now) {
            Some((t, k, src)) => self.drag.feed(t, Some((k, src))),
            None => self.drag.feed(self.secs(now), None),
        };
        if let Some(r) = run {
            let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
            self.drag_log.push(super::drag::Entry::new(&r, at));
            if let Some(p) = &self.drag_path {
                let _ = self.drag_log.save(p);
            }
        }
    }

    /// f-mesh: the unit's position (degrees) while the GNSS fix is fresh.
    pub fn fix(&self, now: Instant) -> Option<(f64, f64)> {
        Some((self.store.state(Chan::Lat, now).fresh()?, self.store.state(Chan::Lon, now).fresh()?))
    }

    /// Seconds into the current lap, now.
    pub fn lap_now(&self, now: Instant) -> Option<f64> {
        self.lap.current(self.secs(now))
    }

    pub fn state(&self, c: Chan, now: Instant) -> State {
        self.store.state(c, now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fuel_left_from_the_car_or_from_the_fill_up() {
        let mut s = DriveSettings::default();
        assert_eq!(fuel_left(None, 3.0, &s), None, "no Fill-up yet");
        assert_eq!(fuel_left(Some(50.0), 3.0, &s), Some(21.0), "half of 42 L");
        s.fill_at_l = 2.0;
        assert_eq!(fuel_left(None, 7.5, &s), Some(36.5));
        assert_eq!(fuel_left(None, 1.0, &s), None, "the trip was reset after the fill-up");
        assert_eq!(fuel_left(None, 99.0, &s), Some(0.0));
    }

    #[test]
    fn devices_lines_feed_the_store_detect_and_probes() {
        let t0 = Instant::now();
        let mut s = DriveSettings::default();
        let mut d = Drive::new(t0);
        d.line(Line::Probe { id: "28-0316a2794bff".into(), c: 12.5 }, t0, &s);
        assert_eq!(d.store.state(Chan::AmbientC, t0).fresh(), Some(12.5), "one probe, no names: outside");
        s.probes.insert("28-0316a2794bff".into(), "cabin".into());
        d.line(Line::Probe { id: "28-0316a2794bff".into(), c: 24.0 }, t0, &s);
        assert_eq!(d.store.state(Chan::CabinC, t0).fresh(), Some(24.0));
        s.analog[0] = crate::settings::Analog { name: "Oil pressure".into(), unit: "bar".into(), zero_v: 0.5, scale: 2.5 };
        d.line(Line::Value(Chan::Analog0, 2.5), t0, &s);
        assert_eq!((d.store.state(Chan::Analog0, t0).fresh(), d.volts[0].map(|v| v.0)), (Some(5.0), Some(2.5)));
        // A paired tyre's reading is kept, and read back by the next start.
        let path = std::env::temp_dir().join(format!("oneauto-tyres-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut k = Drive::new(t0).with_known(path.clone());
        s.tyres[2] = "Toyota-1c2d3e4f".into();
        k.line(Line::Tpms { id: "Toyota-1c2d3e4f".into(), kpa: 221.5, temp_c: None }, t0, &s);
        let again = Drive::new(t0).with_known(path.clone());
        assert_eq!(again.known[2].map(|x| (x.0, x.1)), Some((221.5, None)));
        assert!(again.known[0].is_none());
        std::fs::remove_file(&path).unwrap();
        assert_eq!(parse_known("9 200 - 5\n0 99999 - 5\n1 200.5 21.0 0\nx\n2 210 x 7\n"), [None, None, Some((210.0, None, 7)), None], "junk is skipped");
        d.line(Line::Imu([0.0, 0.0, 9.81, 0.0, 0.0, 0.0]), t0, &s);
        assert!(d.store.state(Chan::GLon, t0).fresh().is_some(), "uncalibrated, the motion sensor still gives values");
        d.line(Line::Status { sensor: "imu".into(), state: "none".into(), text: "nothing at 0x69".into() }, t0, &s);
        d.line(Line::Status { sensor: "adc".into(), state: "data".into(), text: "ADS1115".into() }, t0, &s);
        d.line(Line::Status { sensor: "detect".into(), state: "data".into(), text: String::new() }, t0, &s);
        assert_eq!(d.found, [("imu".to_string(), false, "nothing at 0x69".to_string())]);
        assert_eq!((d.loops.len(), d.detect_done), (1, Some(t0)));
        assert!(d.sensors.iter().all(|x| x.0.is_empty()), "Detect's answers are not the Sensors view's states");
    }

    fn settings() -> DriveSettings {
        DriveSettings::default()
    }

    #[test]
    fn gear_from_speed_and_rpm() {
        let g = &settings().gears;
        assert_eq!(gear(50.0, 2000.0, g), Some(3), "25 km/h a thousand: third");
        assert_eq!(gear(100.0, 2370.0, g), Some(5));
        assert_eq!(gear(20.0, 2250.0, g), Some(1));
        assert_eq!(gear(50.0, 2600.0, g), None, "between gears: the clutch is down");
        assert_eq!(gear(0.0, 800.0, g), None, "standing");
        assert_eq!(gear(30.0, 0.0, g), None, "coasting with the engine off");
    }

    #[test]
    fn obd_values_keep_their_time_and_sim_is_marked() {
        let t0 = Instant::now();
        let mut d = Drive::new(t0);
        let mut t = Telemetry::new();
        t.set_supported(|ch| ch != Ch::Intake);
        t.source = Source::Simulated;
        t.sample(Ch::Coolant, 91.0, t0);
        t.sample(Ch::Map, 210.0, t0);
        t.sample(Ch::Baro, 100.0, t0);
        d.obd(&t, t0);
        assert!(d.simulated);
        assert_eq!(d.store.get(Chan::CoolantC).map(|s| (s.v, s.at, s.src)), Some((91.0, t0, Src::Sim)));
        assert!((d.store.get(Chan::BoostKpa).unwrap().v - 110.0).abs() < 1e-3, "boost in kPa");
        assert_eq!(d.state(Chan::IatC, t0), State::Absent, "unsupported: absent, never zero");
        let v = d.store.version;
        d.obd(&t, t0 + Duration::from_secs(1));
        assert_eq!(d.store.version, v, "nothing new: nothing published");
        assert!(matches!(d.state(Chan::CoolantC, t0 + Duration::from_secs(20)), State::Stale(..)));
    }

    #[test]
    fn the_demo_drives_every_view() {
        let t0 = Instant::now();
        let mut d = Drive::new(t0);
        let s = DriveSettings { demo: true, ..settings() };
        let mut now = t0;
        let mut gears = std::collections::BTreeSet::new();
        while now < t0 + Duration::from_secs(200) {
            now += Duration::from_millis(50);
            d.tick(now, &s);
            if let Some(g) = d.state(Chan::Gear, now).fresh() {
                gears.insert(g as u8);
            }
        }
        assert!(gears.len() >= 4, "{gears:?}");
        assert!(d.lap.laps.len() >= 2, "{:?}", d.lap.laps);
        assert!(d.lap.laps.iter().all(|l| (40.0..90.0).contains(l)), "{:?}", d.lap.laps);
        assert!(d.lap.delta().is_some());
        assert!(d.peaks[0] > 0.5 && d.peaks[2] > 0.4, "{:?}", d.peaks);
        assert!(d.trip.distance_km > 3.0, "{:?}", d.trip);
        for c in [Chan::TyreKpa3, Chan::TyreC0, Chan::AmbientC, Chan::PitchDeg] {
            assert!(d.state(c, now).fresh().is_some(), "{c:?}");
        }
        d.tick(now, &DriveSettings { demo: false, ..s });
        assert_eq!(d.state(Chan::SpeedKph, now), State::Absent, "demo off: its values go");
    }

    #[test]
    fn laps_cross_the_line_and_delta_compares_with_best() {
        let mut l = Lap::default();
        // A 1 km circle at constant speed: 50 s, then 48 s laps.
        let (lat0, lon0) = (13.0, 80.0);
        let pos = |a: f64| {
            let r = 1000.0 / std::f64::consts::TAU;
            ((r * a.sin()) / 111_320.0 + lat0, (r * (1.0 - a.cos())) / (111_320.0 * lat0.to_radians().cos()) + lon0)
        };
        l.mark(lat0, lon0, 0.0, 0.0); // heading north at the bottom of the circle, turning right
        let mut t = 0.0;
        for (lap_s, n) in [(50.0, 500), (48.0, 480)] {
            for i in 1..=n {
                let (la, lo) = pos(std::f64::consts::TAU * i as f64 / n as f64 + 1e-6);
                t += lap_s / n as f64;
                l.feed(la, lo, t);
            }
        }
        assert_eq!(l.laps.len(), 2, "{:?}", l.laps);
        assert!((l.laps[0] - 50.0).abs() < 0.2 && (l.laps[1] - 48.0).abs() < 0.2, "{:?}", l.laps);
        assert_eq!(l.best(), Some(l.laps[1]));
        for i in 1..=250 {
            let (la, lo) = pos(std::f64::consts::PI * i as f64 / 250.0);
            l.feed(la, lo, t + 26.0 * i as f64 / 250.0); // half a lap in 26 s: 2 s slower than the best's 24
        }
        assert!((l.delta().unwrap() - 2.0).abs() < 0.3, "{:?}", l.delta());
    }

    #[test]
    fn alerts_tiers_hysteresis_and_ack() {
        let t0 = Instant::now();
        let s = settings();
        let mut st = Store::default();
        let mut a = Alerts::default();
        st.publish(Chan::CoolantC, 104.0, t0, Src::Obd);
        assert_eq!(a.eval(&st, t0, &s), (None, None, None));
        st.publish(Chan::CoolantC, 106.0, t0, Src::Obd);
        let (t3, t2, t1) = a.eval(&st, t0, &s);
        assert!(t3.is_none() && t2.is_none());
        assert_eq!(t1.map(|x| (x.alert, x.critical)), Some((Alert::CoolantHot, false)));
        st.publish(Chan::CoolantC, 102.0, t0, Src::Obd);
        assert!(a.eval(&st, t0, &s).2.is_some(), "hysteresis: still caution at 102");
        st.publish(Chan::CoolantC, 113.0, t0, Src::Obd);
        let (t3, _, _) = a.eval(&st, t0, &s);
        assert_eq!(t3.map(|x| x.tier), Some(3));
        a.ack(t0);
        let (t3, _, t1) = a.eval(&st, t0, &s);
        assert!(t3.is_none());
        assert_eq!(t1.map(|x| (x.tier, x.critical)), Some((1, true)), "acknowledged: a red strip");
        st.publish(Chan::CoolantC, 90.0, t0, Src::Obd);
        assert_eq!(a.eval(&st, t0, &s), (None, None, None));
        // Tyres: low is a caution, a puncture the takeover; an absent tyre says nothing.
        st.publish(Chan::TyreKpa2, 180.0, t0, Src::Tpms);
        assert_eq!(a.eval(&st, t0, &s).2.map(|x| x.alert), Some(Alert::TyreLow(2)));
        // M3: one very low packet is a caution and the tile, not the takeover; a second one 30 s later is.
        st.publish(Chan::TyreKpa2, 120.0, t0, Src::Tpms);
        let (t3, _, t1) = a.eval(&st, t0, &s);
        assert!(t3.is_none(), "one packet never takes the screen");
        assert_eq!(t1.map(|x| x.alert), Some(Alert::TyreLow(2)));
        let t40 = t0 + Duration::from_secs(40);
        st.publish(Chan::TyreKpa2, 121.0, t40, Src::Tpms);
        assert_eq!(a.eval(&st, t40, &s).0.map(|x| x.alert), Some(Alert::Puncture(2)));
        // Acknowledged: it stays so for ten minutes, however the readings alternate.
        a.ack(t40);
        for k in 1..10u64 {
            let t = t40 + Duration::from_secs(30 * k);
            st.publish(Chan::TyreKpa2, if k % 3 == 2 { 230.0 } else { 120.0 }, t, Src::Tpms);
            assert!(a.eval(&st, t, &s).0.is_none(), "{k}: acknowledged");
        }
        // A new fault code: the block for 2.5 s.
        let mut a = Alerts::default();
        let mut st = Store::default();
        st.publish(Chan::DtcActive, 0.0, t0, Src::Obd);
        a.eval(&st, t0, &s);
        st.publish(Chan::DtcActive, 1.0, t0, Src::Obd);
        assert_eq!(a.eval(&st, t0, &s).1.map(|x| x.tier), Some(2));
        assert_eq!(a.eval(&st, t0 + Duration::from_secs(3), &s).1, None);
        // The test: block, takeover, then the strip once acknowledged.
        a.test(t0);
        assert_eq!(a.eval(&st, t0, &s).1.map(|x| x.alert), Some(Alert::Test));
        let later = t0 + Duration::from_secs(3);
        assert_eq!(a.eval(&st, later, &s).0.map(|x| x.alert), Some(Alert::Test));
        a.ack(later);
        let (t3, _, t1) = a.eval(&st, later, &s);
        assert!(t3.is_none() && t1.is_some());
        assert_eq!(a.eval(&st, later + Duration::from_secs(9), &s), (None, None, None));
    }

    #[test]
    fn imu_calibration_level_then_forward_and_tyre_pairing() {
        let t0 = Instant::now();
        let mut d = Drive::new(t0);
        let mut s = settings();
        d.cmd(DriveCmd::Calibrate, t0, &s);
        // The chip upside down (-Z up), its +Y forward.
        let mut now = t0;
        for _ in 0..150 {
            now += Duration::from_millis(20);
            d.line(Line::Imu([0.0, 0.0, -9.81, 0.0, 0.0, 0.0]), now, &s);
        }
        assert!(matches!(d.cal, Cal::Forward { .. }), "{:?}", d.cal);
        for _ in 0..60 {
            now += Duration::from_millis(20);
            d.line(Line::Imu([0.0, 2.5, -9.81, 0.0, 0.0, 0.0]), now, &s);
        }
        let m = imu::Mount::from_slice(d.mount_done.as_ref().unwrap()).unwrap();
        assert!((m.up[2] + 1.0).abs() < 1e-6 && (m.fwd[1] - 1.0).abs() < 1e-6, "{m:?}");
        s.imu_mount = m.to_vec();
        d.line(Line::Imu([0.0, 2.5, -9.81, 0.0, 0.0, 0.0]), now, &s);
        assert!((d.state(Chan::GLon, now).fresh().unwrap() - 2.5 / 9.81).abs() < 1e-3);
        // Tyres: heard ids listed; an assigned one fills its corner.
        s.tyres[1] = "Toyota-1c2d3e4f".into();
        for id in ["PMV107J-5a6b7c", "Toyota-1c2d3e4f"] {
            d.line(Line::Tpms { id: id.into(), kpa: 231.0, temp_c: Some(30.0) }, now, &s);
        }
        assert_eq!(d.heard.iter().map(|h| h.id.as_str()).collect::<Vec<_>>(), ["Toyota-1c2d3e4f", "PMV107J-5a6b7c"]);
        assert_eq!(d.state(Chan::TyreKpa1, now).fresh(), Some(231.0));
        assert_eq!(d.state(Chan::TyreKpa0, now), State::Absent);
        d.line(Line::Status { sensor: "gnss".into(), state: "data".into(), text: "fix".into() }, now, &s);
        assert_eq!(d.sensors[1].0, "data");
    }
}

#[cfg(test)]
mod drag_tests {
    use super::*;
    use crate::vehicle::drag::Phase;

    /// One speed sample from `src` at `secs` after `t0`, and a tick at that moment.
    fn step(d: &mut Drive, t0: Instant, secs: f64, kph: f64, src: Src) {
        let at = t0 + Duration::from_secs_f64(secs);
        d.store.publish(Chan::SpeedKph, kph, at, src);
        d.tick(at, &DriveSettings::default());
    }

    fn run(d: &mut Drive, t0: Instant, src: Src) {
        for i in 0..=15 {
            step(d, t0, f64::from(i) * 0.1, 0.0, src);
        }
        for i in 1..=200 {
            let t = f64::from(i) * 0.1;
            step(d, t0, 1.5 + t, 4.0 * t * 3.6, src);
        }
    }

    #[test]
    fn the_cars_speed_times_and_saves_a_run_and_a_simulated_one_is_refused() {
        let t0 = Instant::now();
        let mut d = Drive::new(t0);
        d.cmd(DriveCmd::DragArm, t0, &DriveSettings::default());
        assert!(d.drag.active());
        run(&mut d, t0, Src::Obd);
        assert!(matches!(d.drag.phase, Phase::Done(_)), "{:?}", d.drag.phase);
        assert_eq!(d.drag_log.run.len(), 1);
        assert!((d.drag_log.run[0].t_quarter - 14.18).abs() < 0.3);
        // Arm again on the OBD simulator's speed: nothing is timed or saved.
        d.cmd(DriveCmd::DragArm, t0, &DriveSettings::default());
        run(&mut d, t0 + Duration::from_secs(100), Src::Sim);
        assert_eq!(d.drag.phase, Phase::Invalid(crate::vehicle::drag::Why::Simulated));
        assert_eq!(d.drag_log.run.len(), 1);
        // The button cancels an armed timer.
        d.cmd(DriveCmd::DragArm, t0, &DriveSettings::default());
        d.cmd(DriveCmd::DragArm, t0, &DriveSettings::default());
        assert_eq!(d.drag.phase, Phase::Idle);
        // Clear results forgets the saved runs, in memory and in the file.
        let dir = std::env::temp_dir().join(format!("oneauto-drag-clear-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let p = dir.join("drag-runs.toml");
        d.drag_path = Some(p.clone());
        d.cmd(DriveCmd::DragClear, t0, &DriveSettings::default());
        assert!(d.drag_log.run.is_empty());
        assert!(crate::vehicle::drag::Log::load(&p).run.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
