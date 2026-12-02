// SPDX-License-Identifier: GPL-3.0-or-later
//! What the Vehicle screen shows: each channel's value with its freshness, min and max and a short trace for graphs,
//! the derived boost and fuel figures, the trip, the trouble codes and where the data comes from.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::pid::{CHANNELS, Ch};

/// Samples kept per channel for its graph: about 30 s of a fast channel.
pub const TRACE: usize = 120;
/// A gap longer than this between two samples is not integrated (the adapter stalled, or reconnected).
const MAX_STEP: Duration = Duration::from_secs(5);

/// shortcut: the maintainer's 1.5 TDCi (four cylinders, about 40 mg of diesel an injection at full load, so 0.5 L/h at
/// idle and about 17 kg/h at full power); a per-car setting when OneAuto meets another engine.
const CYLINDERS: f32 = 4.0;
const FULL_LOAD_MG: f32 = 40.0;
/// A diesel runs lean, from about 18:1 at full load to over 60:1 at idle: 30:1 is a coarse mean for MAF alone.
const DIESEL_AFR: f32 = 30.0;
const DIESEL_G_PER_L: f32 = 832.0;

/// Fuel use in L/h from the load, which a diesel ECU reports as injected fuel against full load at that speed. An estimate.
pub fn fuel_from_load(rpm: f32, load_pct: f32) -> f32 {
    let injections_per_s = rpm / 60.0 * CYLINDERS / 2.0;
    load_pct.clamp(0.0, 100.0) / 100.0 * FULL_LOAD_MG / 1000.0 * injections_per_s * 3600.0 / DIESEL_G_PER_L
}

/// Fuel use in L/h from the air mass flow at a mean diesel air-fuel ratio: coarser than the load's. An estimate.
pub fn fuel_from_maf(maf_g_s: f32) -> f32 {
    maf_g_s.max(0.0) / DIESEL_AFR * 3600.0 / DIESEL_G_PER_L
}

/// Where the values come from. `Simulated` is always shown as such.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Source {
    /// Not started: the Vehicle screen was never opened.
    #[default]
    Off,
    /// A USB serial adapter, by its device name.
    Usb(String),
    /// A bonded Bluetooth adapter, by its address.
    Bluetooth(String),
    Simulated,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Status {
    #[default]
    Idle,
    /// Talking to the adapter, or the car's protocol search.
    Connecting,
    /// The adapter answers and the car does not: the ignition is off.
    NoCar,
    Live,
}

/// One channel's state.
#[derive(Clone, Debug, Default)]
pub struct Reading {
    pub value: Option<f32>,
    pub at: Option<Instant>,
    pub min: Option<f32>,
    pub max: Option<f32>,
    /// The latest samples, oldest first, at most `TRACE`.
    pub trace: VecDeque<f32>,
    /// The car gives it (or it can be derived from what it gives); `None` until known.
    pub supported: Option<bool>,
    /// Worked out by OneAuto from other values, not measured: shown as an estimate.
    pub estimate: bool,
}

impl Reading {
    fn set(&mut self, v: f32, at: Instant) {
        if !v.is_finite() {
            return;
        }
        (self.value, self.at) = (Some(v), Some(at));
        self.min = Some(self.min.map_or(v, |m| m.min(v)));
        self.max = Some(self.max.map_or(v, |m| m.max(v)));
        if self.trace.len() == TRACE {
            self.trace.pop_front();
        }
        self.trace.push_back(v);
    }
}

/// Distance and time with the engine running, and fuel (estimated unless PID 5E is there), since the last reset.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Trip {
    pub distance_km: f64,
    pub time_s: f64,
    pub fuel_l: f64,
}

impl Trip {
    /// km/h over the time the engine ran, once there is a minute of it.
    pub fn avg_speed(&self) -> Option<f64> {
        (self.time_s >= 60.0).then(|| self.distance_km / self.time_s * 3600.0)
    }

    /// L/100 km, once there is a kilometre.
    pub fn avg_economy(&self) -> Option<f64> {
        (self.distance_km >= 1.0).then(|| self.fuel_l / self.distance_km * 100.0)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Codes {
    pub stored: Vec<String>,
    pub pending: Vec<String>,
    /// They have been read since the adapter connected.
    pub read: bool,
    /// The last read's or clear's outcome, for the screen ("cleared", "the car did not answer").
    pub note: String,
    /// vehnet 6: the freeze frame (mode 02) of the first stored code: the code that froze it, and each value read
    /// (name, value with its unit).
    pub freeze_code: Option<String>,
    pub freeze: Vec<(String, String)>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Logging {
    #[default]
    Off,
    /// To this file.
    On(String),
    /// Stopped: the log space is used up, or a write failed.
    Stopped(String),
}

#[derive(Clone, Debug)]
pub struct Telemetry {
    pub source: Source,
    pub status: Status,
    /// The adapter's ATI line and the car's protocol, once known.
    pub adapter: String,
    pub protocol: String,
    readings: Vec<Reading>,
    pub trip: Trip,
    pub codes: Codes,
    pub logging: Logging,
    /// vehnet 6: the table's manufacturer values as last read: name, value, unit, channel ("" none), when.
    pub dids: Vec<(String, f64, String, String, Instant)>,
    /// PID 5E is there: fuel is measured, not estimated.
    fuel_measured: bool,
    last_speed: Option<(f32, Instant)>,
    last_fuel: Option<(f32, Instant)>,
}

impl Default for Telemetry {
    fn default() -> Self {
        Telemetry {
            source: Source::Off,
            status: Status::Idle,
            adapter: String::new(),
            protocol: String::new(),
            readings: vec![Reading::default(); CHANNELS.len()],
            trip: Trip::default(),
            codes: Codes::default(),
            logging: Logging::Off,
            dids: Vec::new(),
            fuel_measured: false,
            last_speed: None,
            last_fuel: None,
        }
    }
}

impl Telemetry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, ch: Ch) -> &Reading {
        &self.readings[ch as usize]
    }

    /// The value is recent enough to show as current: three of its periods and a second.
    pub fn fresh(&self, ch: Ch, now: Instant) -> bool {
        let limit = Duration::from_millis(3 * ch.info().period_ms + 1000);
        self.get(ch).at.is_some_and(|at| now.saturating_duration_since(at) <= limit)
    }

    fn fresh_value(&self, ch: Ch, now: Instant) -> Option<f32> {
        self.get(ch).value.filter(|_| self.fresh(ch, now))
    }

    /// A new adapter or car: every value, min, max and trace cleared, and support unknown.
    pub fn reset_readings(&mut self) {
        self.readings = vec![Reading::default(); CHANNELS.len()];
        (self.last_speed, self.last_fuel, self.fuel_measured) = (None, None, false);
        self.codes = Codes::default();
    }

    /// Which channels the car gives, from its support list (`has(ch)`), with the derived ones worked out from them.
    pub fn set_supported(&mut self, has: impl Fn(Ch) -> bool) {
        for i in &CHANNELS {
            self.readings[i.ch as usize].supported = Some(i.pid.is_some() && has(i.ch));
        }
        self.fuel_measured = has(Ch::FuelRate);
        let fuel = self.fuel_measured || has(Ch::Rpm) && has(Ch::Load) || has(Ch::Maf);
        let derived = [(Ch::Boost, has(Ch::Map) && has(Ch::Baro)), (Ch::FuelRate, fuel), (Ch::Economy, fuel && has(Ch::Speed))];
        for (ch, ok) in derived {
            self.readings[ch as usize].supported = Some(ok);
        }
        for ch in [Ch::FuelRate, Ch::Economy] {
            self.readings[ch as usize].estimate = !self.fuel_measured;
        }
        // The adapter measures the battery itself (ATRV) when the car has no PID 42.
        self.readings[Ch::Voltage as usize].supported = Some(true);
    }

    /// The car stopped answering a PID it listed.
    pub fn unsupported(&mut self, ch: Ch) {
        self.readings[ch as usize].supported = Some(false);
    }

    /// A sample of `ch` at `now`, and what follows from it: boost, fuel rate and economy, and the trip.
    pub fn sample(&mut self, ch: Ch, v: f32, now: Instant) {
        self.readings[ch as usize].set(v, now);
        match ch {
            Ch::Map | Ch::Baro => {
                if let (Some(map), Some(baro)) = (self.fresh_value(Ch::Map, now), self.get(Ch::Baro).value) {
                    self.readings[Ch::Boost as usize].set(((map - baro) / 100.0).max(0.0), now);
                }
            }
            Ch::Speed => self.drive(v, now),
            _ => {}
        }
        let estimate = !self.fuel_measured && matches!(ch, Ch::Rpm | Ch::Load | Ch::Maf);
        if estimate || self.fuel_measured && ch == Ch::FuelRate {
            self.fuel(now);
        }
    }

    /// The trip's distance and running time from two speed samples.
    fn drive(&mut self, kmh: f32, now: Instant) {
        if let Some((before, at)) = self.last_speed.replace((kmh, now)) {
            let dt = now.saturating_duration_since(at);
            if dt <= MAX_STEP {
                self.trip.distance_km += f64::from(before + kmh) / 2.0 * dt.as_secs_f64() / 3600.0;
                if self.fresh_value(Ch::Rpm, now).is_some_and(|r| r > 0.0) {
                    self.trip.time_s += dt.as_secs_f64();
                }
            }
        }
    }

    /// The fuel rate (measured, or estimated from the load, else the air flow), the economy, and the trip's fuel.
    fn fuel(&mut self, now: Instant) {
        let rate = if self.fuel_measured {
            self.get(Ch::FuelRate).value
        } else {
            let (rpm, load, maf) = (self.fresh_value(Ch::Rpm, now), self.fresh_value(Ch::Load, now), self.fresh_value(Ch::Maf, now));
            let r = match (rpm, load, maf) {
                (Some(rpm), Some(load), _) => fuel_from_load(rpm, load),
                (_, _, Some(maf)) => fuel_from_maf(maf),
                _ => return,
            };
            self.readings[Ch::FuelRate as usize].set(r, now);
            Some(r)
        };
        let Some(rate) = rate else { return };
        if let Some(kmh) = self.fresh_value(Ch::Speed, now).filter(|&s| s >= 5.0) {
            self.readings[Ch::Economy as usize].set(rate / kmh * 100.0, now);
        }
        if let Some((before, at)) = self.last_fuel.replace((rate, now)) {
            let dt = now.saturating_duration_since(at);
            if dt <= MAX_STEP {
                self.trip.fuel_l += f64::from(before + rate) / 2.0 * dt.as_secs_f64() / 3600.0;
            }
        }
    }
}

/// The telemetry the polling thread writes and the UI reads, with a version that changes on every write.
#[derive(Default)]
pub struct Shared {
    t: Mutex<Telemetry>,
    version: AtomicU64,
}

impl Shared {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn read<R>(&self, f: impl FnOnce(&Telemetry) -> R) -> R {
        f(&self.t.lock().unwrap_or_else(PoisonError::into_inner))
    }

    pub fn update<R>(&self, f: impl FnOnce(&mut Telemetry) -> R) -> R {
        let r = f(&mut self.t.lock().unwrap_or_else(PoisonError::into_inner));
        self.version.fetch_add(1, Ordering::Relaxed);
        r
    }

    pub fn version(&self) -> u64 {
        self.version.load(Ordering::Relaxed)
    }
}
