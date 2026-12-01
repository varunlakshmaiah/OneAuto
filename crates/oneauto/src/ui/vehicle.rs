//! The Vehicle screen's text, from the telemetry (tier 3: nothing here runs before the screen is opened). Numbers and
//! bars, dimmed when stale; "n/a" where the car has no such value; fuel figures marked as estimates; and the source
//! named, with simulated data badged as such.

use std::time::Instant;

use oneauto_obd::pid::Ch;
use oneauto_obd::telemetry::{Logging, Source, Status, Telemetry};

use super::app::Gauge;

/// The tiles, four to a row: the road and engine first, then air, then electrics and fuel.
pub const GAUGES: [Ch; 12] = [Ch::Speed, Ch::Rpm, Ch::Boost, Ch::Coolant, Ch::Load, Ch::Throttle, Ch::Maf, Ch::Intake, Ch::Voltage, Ch::FuelLevel, Ch::FuelRate, Ch::Economy];

pub fn gauge(t: &Telemetry, ch: Ch, now: Instant) -> Gauge {
    let (i, r) = (ch.info(), t.get(ch));
    let unit = if r.estimate { format!("{} est.", i.unit) } else { i.unit.to_string() };
    let (value, fill, fresh) = match (r.supported, r.value) {
        (Some(false), _) => ("n/a".to_string(), 0.0, false),
        (_, Some(v)) => (format!("{v:.*}", i.decimals), ((v - i.range.0) / (i.range.1 - i.range.0)).clamp(0.0, 1.0), t.fresh(ch, now)),
        _ => ("–".to_string(), 0.0, false),
    };
    Gauge { name: i.name.into(), value: value.into(), unit: unit.into(), fill, fresh }
}

pub fn gauges(t: &Telemetry, now: Instant) -> Vec<Gauge> {
    GAUGES.iter().map(|&ch| gauge(t, ch, now)).collect()
}

/// Where the data comes from, and how that is going.
pub fn status_line(t: &Telemetry) -> String {
    let src = match &t.source {
        Source::Off => return "Starting".into(),
        Source::Simulated => return "No OBD-II adapter found: simulated data".into(),
        Source::Usb(port) => format!("USB adapter {port}"),
        Source::Bluetooth(address) => format!("Bluetooth adapter {address}"),
    };
    match t.status {
        Status::NoCar => format!("{src}: the car is not answering (ignition off?)"),
        Status::Live => format!("{src} · {} · {}", t.adapter, t.protocol),
        Status::Idle | Status::Connecting => format!("{src}: connecting"),
    }
}

fn clock(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    format!("{}:{:02}", s / 3600, s / 60 % 60)
}

/// The slow values that get no tile, where the car gives them.
pub fn info_line(t: &Telemetry) -> String {
    let v = |ch| t.get(ch).value.filter(|_| t.get(ch).supported != Some(false));
    let mut parts = Vec::new();
    if let Some(a) = v(Ch::Ambient) {
        parts.push(format!("Outside {a:.0} °C"));
    }
    if let Some(m) = v(Ch::Map) {
        parts.push(format!("Manifold {m:.0} kPa"));
    }
    if let Some(r) = v(Ch::Runtime) {
        parts.push(format!("Engine running {}", clock(f64::from(r))));
    }
    if let Some(d) = v(Ch::Distance) {
        parts.push(format!("{d:.0} km since codes cleared"));
    }
    parts.join(" · ")
}

/// The trip: distance, driving time, average speed and economy (an estimate unless the car measures fuel).
pub fn trip_line(t: &Telemetry) -> String {
    let trip = &t.trip;
    let mut s = format!("{} {:.1} km · {}", if t.source == Source::Simulated { "Simulated trip" } else { "Trip" }, trip.distance_km, clock(trip.time_s));
    if let Some(v) = trip.avg_speed() {
        s.push_str(&format!(" · avg {v:.0} km/h"));
    }
    if let Some(e) = trip.avg_economy() {
        s.push_str(&format!(" · {e:.1} L/100 km{}", if t.get(Ch::FuelRate).estimate { " est." } else { "" }));
    }
    s
}

pub fn codes_text(t: &Telemetry) -> String {
    let c = &t.codes;
    if !c.read {
        return if t.status == Status::Live { "Reading the codes".into() } else { format!("No codes read yet. {}", c.note).trim().into() };
    }
    let list = |v: &[String]| if v.is_empty() { "none".to_string() } else { v.join(", ") };
    let mut s = format!("Stored: {}\nPending: {}", list(&c.stored), list(&c.pending));
    // vehnet 6: the freeze frame, the car's values when the code was stored.
    if let Some(code) = &c.freeze_code {
        let v: Vec<String> = c.freeze.iter().map(|(n, v)| format!("{n} {v}")).collect();
        s.push_str(&format!("\nFreeze frame ({code}): {}", if v.is_empty() { "no values".into() } else { v.join(", ") }));
    }
    if !c.note.is_empty() {
        s.push_str(&format!("\n{}", c.note));
    }
    s
}

pub fn log_label(l: &Logging) -> &'static str {
    match l {
        Logging::Off => "Log: off",
        Logging::On(_) => "Log: on",
        Logging::Stopped(_) => "Log: stopped",
    }
}

/// R114, Home's Vehicle card (was `seam(obd)`), compact since O-19: a note (none: the phone's card has its battery
/// there), whether the news is good, the one headline value (the speed) and a short line of state. Before the polling
/// starts (the Vehicle page never opened, no connect at start): how to start it.
pub fn card(t: &Telemetry, now: Instant) -> (String, bool, String, String) {
    let (line, ok) = match (&t.source, t.status) {
        (Source::Off, _) => return card_off(),
        (Source::Simulated, _) => ("Simulated", false),
        (_, Status::NoCar) => ("No answer", false),
        (_, Status::Connecting) => ("Connecting", false),
        (_, Status::Live) => ("OBD-II", true),
        (_, Status::Idle) => ("OBD-II", false),
    };
    let speed = gauge(t, Ch::Speed, now);
    let value = if speed.value == "–" || speed.value == "n/a" { "–".to_string() } else { format!("{} {}", speed.value, speed.unit) };
    (String::new(), ok, value, line.into())
}

/// The card before any telemetry: the polling starts when Vehicle (or Drive) is first opened (tier 3).
pub fn card_off() -> (String, bool, String, String) {
    (String::new(), true, "No data".into(), "Tap to read".into())
}

/// R114, the status bar's vehicle-data slot: none until the polling starts; "SIM" for the simulator; "OBD", good
/// while the car answers.
pub fn slot(t: &Telemetry) -> Option<(&'static str, bool)> {
    match &t.source {
        Source::Off => None,
        Source::Simulated => Some(("SIM", false)),
        _ => Some(("OBD", t.status == Status::Live)),
    }
}

/// The shift lights: the engine speed's bar in twelfths while it is current, dark otherwise.
pub fn rpm_lights(t: &Telemetry, now: Instant) -> i32 {
    let g = gauge(t, Ch::Rpm, now);
    if g.fresh { (g.fill * 12.0).round() as i32 } else { 0 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oneauto_obd::telemetry::Trip;

    fn car() -> Telemetry {
        let mut t = Telemetry::new();
        t.set_supported(|ch| !matches!(ch, Ch::FuelLevel | Ch::FuelRate));
        t
    }

    #[test]
    fn gauges_show_value_unit_bar_and_freshness() {
        let now = Instant::now();
        let mut t = car();
        t.sample(Ch::Speed, 90.0, now);
        t.sample(Ch::Coolant, 88.4, now);
        let g = gauge(&t, Ch::Speed, now);
        assert_eq!((g.name.as_str(), g.value.as_str(), g.unit.as_str(), g.fill, g.fresh), ("Speed", "90", "km/h", 0.5, true));
        assert_eq!(gauge(&t, Ch::Coolant, now).value.as_str(), "88");
        let g = gauge(&t, Ch::Speed, now + std::time::Duration::from_secs(5));
        assert_eq!((g.value.as_str(), g.fresh), ("90", false), "stale: kept, dimmed");
        assert_eq!(gauge(&t, Ch::FuelLevel, now).value.as_str(), "n/a", "the car has no fuel level PID");
        assert_eq!(gauge(&t, Ch::Rpm, now).value.as_str(), "–", "not read yet");
        assert_eq!(gauge(&t, Ch::FuelRate, now).unit.as_str(), "L/h est.", "estimated from the load");
        t.sample(Ch::Speed, 400.0, now);
        assert_eq!(gauge(&t, Ch::Speed, now).fill, 1.0);
        assert_eq!(gauges(&t, now).len(), 12);
    }

    #[test]
    fn status_names_the_source_and_simulated_says_so() {
        let mut t = car();
        t.source = Source::Simulated;
        t.status = Status::Live;
        assert_eq!(status_line(&t), "No OBD-II adapter found: simulated data");
        t.source = Source::Usb("ttyUSB0".into());
        (t.adapter, t.protocol) = ("ELM327 v1.5".into(), "CAN 11-bit 500 kbit/s".into());
        assert_eq!(status_line(&t), "USB adapter ttyUSB0 · ELM327 v1.5 · CAN 11-bit 500 kbit/s");
        t.status = Status::NoCar;
        assert_eq!(status_line(&t), "USB adapter ttyUSB0: the car is not answering (ignition off?)");
        t.source = Source::Bluetooth("11:22:33:44:55:66".into());
        t.status = Status::Connecting;
        assert_eq!(status_line(&t), "Bluetooth adapter 11:22:33:44:55:66: connecting");
    }

    #[test]
    fn trip_info_codes_and_log_text() {
        let now = Instant::now();
        let mut t = car();
        t.trip = Trip { distance_km: 12.34, time_s: 1500.0, fuel_l: 0.7 };
        assert_eq!(trip_line(&t), "Trip 12.3 km · 0:25 · avg 30 km/h · 5.7 L/100 km est.");
        t.source = Source::Simulated;
        assert!(trip_line(&t).starts_with("Simulated trip"));
        assert_eq!(info_line(&t), "");
        t.sample(Ch::Ambient, 29.0, now);
        t.sample(Ch::Runtime, 3725.0, now);
        t.sample(Ch::Distance, 1234.0, now);
        assert_eq!(info_line(&t), "Outside 29 °C · Engine running 1:02 · 1234 km since codes cleared");
        t.status = Status::Live;
        assert_eq!(codes_text(&t), "Reading the codes");
        t.codes.read = true;
        t.codes.stored = vec!["P0401".into(), "P2002".into()];
        assert_eq!(codes_text(&t), "Stored: P0401, P2002\nPending: none");
        t.codes.note = "Codes cleared".into();
        assert!(codes_text(&t).ends_with("\nCodes cleared"));
        (t.codes.freeze_code, t.codes.freeze) = (Some("P0401".into()), vec![("Engine speed".into(), "1890 rpm".into()), ("Coolant".into(), "85 °C".into())]);
        assert!(codes_text(&t).contains("\nFreeze frame (P0401): Engine speed 1890 rpm, Coolant 85 °C"), "{}", codes_text(&t));
        assert_eq!(log_label(&Logging::On("x".into())), "Log: on");
        assert_eq!(log_label(&Logging::Stopped("full".into())), "Log: stopped");
    }

    /// R114: Home's card, the status slot, the shift lights and Drive's trip, from the same telemetry.
    #[test]
    fn card_slot_lights_and_trip() {
        let now = Instant::now();
        let mut t = car();
        assert_eq!(card(&t, now), (String::new(), true, "No data".into(), "Tap to read".into()), "not started: no bad news");
        assert_eq!((slot(&t), rpm_lights(&t, now)), (None, 0), "no slot before the polling starts");
        t.source = Source::Simulated;
        t.status = Status::Live;
        t.sample(Ch::Speed, 62.0, now);
        t.sample(Ch::Rpm, 4000.0, now);
        t.sample(Ch::Coolant, 88.0, now);
        assert_eq!(card(&t, now), (String::new(), false, "62 km/h".into(), "Simulated".into()), "O-19: one headline value");
        assert_eq!(slot(&t), Some(("SIM", false)));
        assert_eq!(rpm_lights(&t, now), (gauge(&t, Ch::Rpm, now).fill * 12.0).round() as i32);
        assert!(rpm_lights(&t, now) > 0);
        assert_eq!(rpm_lights(&t, now + std::time::Duration::from_secs(10)), 0, "stale: dark");
        t.source = Source::Usb("ttyUSB0".into());
        assert_eq!(slot(&t), Some(("OBD", true)));
        t.status = Status::NoCar;
        assert_eq!(slot(&t), Some(("OBD", false)));
        assert_eq!(card(&t, now).3, "No answer");
        t.status = Status::Live;
        assert_eq!((card(&t, now).1, card(&t, now).3), (true, "OBD-II".into()));
    }
}
