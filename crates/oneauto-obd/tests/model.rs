// SPDX-License-Identifier: GPL-3.0-or-later
//! PID formulas, the scheduler, the telemetry model with its derived values, the trip file, the CSV log and the
//! simulator's drive cycle.

mod common;

use std::time::{Duration, Instant};

use oneauto_obd::elm::{Elm, Which, dtc};
use oneauto_obd::pid::{CHANNELS, Ch, Support, channel, decode};
use oneauto_obd::sched::{MISSES, Poll, Scheduler};
use oneauto_obd::sim::{SimLink, drive};
use oneauto_obd::store::{CsvLog, load_trip, save_trip};
use oneauto_data::write_atomic as atomic_write;
use oneauto_obd::telemetry::{TRACE, Telemetry, Trip, fuel_from_load, fuel_from_maf};

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-3
}

fn tmp(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("oneauto-obd-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn sae_formulas() {
    let cases: [(u8, &[u8], f32); 15] = [
        (0x0C, &[0x1A, 0xF8], 1726.0),
        (0x0D, &[0x32], 50.0),
        (0x05, &[0x7B], 83.0),
        (0x0F, &[0x00], -40.0),
        (0x46, &[0x45], 29.0),
        (0x04, &[0xFF], 100.0),
        (0x11, &[0x80], 50.196),
        (0x2F, &[0x33], 20.0),
        (0x10, &[0x01, 0xF4], 5.0),
        (0x0B, &[0xBE], 190.0),
        (0x33, &[0x64], 100.0),
        (0x42, &[0x37, 0x6E], 14.19),
        (0x1F, &[0x01, 0x2C], 300.0),
        (0x31, &[0x04, 0xD2], 1234.0),
        (0x5E, &[0x00, 0x64], 5.0),
    ];
    for (pid, b, want) in cases {
        assert!(close(decode(pid, b).unwrap(), want), "{pid:02X}: {:?}", decode(pid, b));
        assert!(channel(pid).is_some(), "{pid:02X} fills a channel");
    }
    assert_eq!(decode(0x0C, &[0x1A]), None, "short");
    assert_eq!(decode(0x0D, &[]), None);
    assert_eq!(decode(0x08, &[1, 2]), None, "no channel's");
    for (i, c) in CHANNELS.iter().enumerate() {
        assert_eq!(c.ch as usize, i, "CHANNELS is in Ch order");
    }
}

#[test]
fn trouble_code_text() {
    assert_eq!(dtc(0x01, 0x23), "P0123");
    assert_eq!(dtc(0x44, 0x01), "C0401");
    assert_eq!(dtc(0x9A, 0xBC), "B1ABC");
    assert_eq!(dtc(0xC1, 0x00), "U0100");
    assert_eq!(dtc(0x20, 0x02), "P2002", "a diesel particulate filter's");
}

#[test]
fn support_bits() {
    let mut s = Support::default();
    s.add(0x00, &[0x98, 0x3B, 0x80, 0x13]);
    s.add(0x40, &[0x40, 0, 0, 0]);
    let has: Vec<u8> = (1..=255).filter(|&p| s.has(p)).collect();
    assert_eq!(has, [0x01, 0x04, 0x05, 0x0B, 0x0C, 0x0D, 0x0F, 0x10, 0x11, 0x1C, 0x1F, 0x20, 0x42]);
    assert!(!s.has(0));
}

fn support(pids: &[u8]) -> Support {
    let mut s = Support::default();
    for &p in pids {
        let base = (p - 1) / 0x20 * 0x20;
        let bit = 1u32 << (32 - (p - base) as u32);
        s.add(base, &bit.to_be_bytes());
    }
    s
}

/// Fast channels are asked for far more often than slow ones, nothing is starved, unsupported PIDs are never asked
/// for, and ATRV stands in for a missing PID 42.
#[test]
fn scheduler_prioritises_fast_channels() {
    let mut s = Scheduler::new(&support(&[0x0C, 0x0D, 0x04, 0x05, 0x2F, 0x31]));
    assert!(s.polls().any(|p| p == Poll::Voltage), "no PID 42: the adapter's ATRV");
    let t0 = Instant::now();
    let mut counts = std::collections::HashMap::new();
    // A slow adapter: 80 ms a request, for a minute.
    let mut now = t0;
    while now < t0 + Duration::from_secs(60) {
        match s.next(now) {
            Ok(p) => {
                *counts.entry(p).or_insert(0) += 1;
                now += Duration::from_millis(80);
            }
            Err(at) => now = at,
        }
    }
    let n = |p| counts.get(&p).copied().unwrap_or(0);
    assert!(n(Poll::Pid(0x0C)) > 150, "rpm {}", n(Poll::Pid(0x0C)));
    assert!(n(Poll::Pid(0x05)) >= 25, "coolant {}", n(Poll::Pid(0x05)));
    assert!((5..=7).contains(&n(Poll::Pid(0x2F))), "fuel level {}", n(Poll::Pid(0x2F)));
    assert!((2..=3).contains(&n(Poll::Pid(0x31))), "distance {}", n(Poll::Pid(0x31)));
    assert!(n(Poll::Pid(0x0C)) > 20 * n(Poll::Pid(0x2F)));
    assert_eq!(n(Poll::Pid(0x10)), 0, "MAF is not supported");
    // An idle adapter is not kept busy: with everything just asked, the next is in the future.
    let mut s = Scheduler::new(&support(&[0x0C]));
    assert_eq!(s.next(t0), Ok(Poll::Pid(0x0C)));
    assert_eq!(s.next(t0), Ok(Poll::Voltage));
    assert_eq!(s.next(t0), Err(t0 + Duration::from_millis(250)));
}

#[test]
fn a_pid_that_never_answers_is_dropped() {
    let mut s = Scheduler::new(&support(&[0x0C, 0x2F, 0x42]));
    for _ in 1..MISSES {
        assert!(!s.missed(Poll::Pid(0x2F)));
    }
    s.answered(Poll::Pid(0x2F));
    for _ in 1..MISSES {
        assert!(!s.missed(Poll::Pid(0x2F)), "an answer resets the count");
    }
    assert!(s.missed(Poll::Pid(0x2F)));
    assert!(!s.polls().any(|p| p == Poll::Pid(0x2F)));
    assert!(!s.polls().any(|p| p == Poll::Voltage), "PID 42 is there");
}

fn every_channel(t: &mut Telemetry) {
    t.set_supported(|ch| ch.info().pid.is_some());
}

#[test]
fn values_min_max_trace_and_freshness() {
    let mut t = Telemetry::new();
    every_channel(&mut t);
    let t0 = Instant::now();
    for (i, v) in [900.0, 2500.0, 1500.0].into_iter().enumerate() {
        t.sample(Ch::Rpm, v, t0 + Duration::from_millis(100 * i as u64));
    }
    let r = t.get(Ch::Rpm);
    assert_eq!((r.value, r.min, r.max), (Some(1500.0), Some(900.0), Some(2500.0)));
    assert!(t.fresh(Ch::Rpm, t0 + Duration::from_secs(1)));
    assert!(!t.fresh(Ch::Rpm, t0 + Duration::from_secs(3)), "a fast channel is stale after 1.75 s");
    for i in 0..(TRACE + 50) {
        t.sample(Ch::Rpm, i as f32, t0);
    }
    assert_eq!(t.get(Ch::Rpm).trace.len(), TRACE);
    assert_eq!(t.get(Ch::Rpm).trace.back(), Some(&((TRACE + 49) as f32)));
    t.sample(Ch::Rpm, f32::NAN, t0);
    assert_eq!(t.get(Ch::Rpm).value, Some((TRACE + 49) as f32), "NaN is not a value");
    assert!(!t.fresh(Ch::Coolant, t0), "never sampled");
}

#[test]
fn boost_from_map_and_baro() {
    let mut t = Telemetry::new();
    every_channel(&mut t);
    assert_eq!(t.get(Ch::Boost).supported, Some(true));
    let t0 = Instant::now();
    t.sample(Ch::Map, 190.0, t0);
    assert_eq!(t.get(Ch::Boost).value, None, "no barometric pressure yet");
    t.sample(Ch::Baro, 98.0, t0);
    assert!(close(t.get(Ch::Boost).value.unwrap(), 0.92));
    t.sample(Ch::Map, 95.0, t0);
    assert_eq!(t.get(Ch::Boost).value, Some(0.0), "below the air outside is no boost");
    let mut t = Telemetry::new();
    t.set_supported(|ch| ch != Ch::Baro);
    assert_eq!(t.get(Ch::Boost).supported, Some(false), "not derivable");
}

/// A diesel's fuel: from the load and rpm (an estimate), else the air flow, or PID 5E's measured rate.
#[test]
fn fuel_estimates_for_a_diesel() {
    assert!((0.3..0.9).contains(&fuel_from_load(800.0, 16.0)), "idle {}", fuel_from_load(800.0, 16.0));
    assert!((15.0..25.0).contains(&fuel_from_load(3750.0, 100.0)), "full power {}", fuel_from_load(3750.0, 100.0));
    assert!((3.0..6.0).contains(&fuel_from_maf(40.0)));
    let t0 = Instant::now();
    let mut t = Telemetry::new();
    t.set_supported(|ch| ch != Ch::FuelRate);
    assert!(t.get(Ch::FuelRate).estimate && t.get(Ch::Economy).estimate);
    t.sample(Ch::Speed, 60.0, t0);
    t.sample(Ch::Rpm, 1580.0, t0);
    t.sample(Ch::Load, 33.0, t0);
    let rate = t.get(Ch::FuelRate).value.unwrap();
    assert!(close(rate, fuel_from_load(1580.0, 33.0)));
    assert!(close(t.get(Ch::Economy).value.unwrap(), rate / 60.0 * 100.0));
    let mut t = Telemetry::new();
    t.set_supported(|ch| ch == Ch::Maf || ch == Ch::Speed);
    t.sample(Ch::Maf, 40.0, t0);
    assert!(close(t.get(Ch::FuelRate).value.unwrap(), fuel_from_maf(40.0)));
    let mut t = Telemetry::new();
    every_channel(&mut t);
    assert!(!t.get(Ch::FuelRate).estimate, "PID 5E: measured");
    t.sample(Ch::Rpm, 1580.0, t0);
    t.sample(Ch::Load, 33.0, t0);
    assert_eq!(t.get(Ch::FuelRate).value, None, "no estimate over a measured rate");
    t.sample(Ch::FuelRate, 2.5, t0);
    assert_eq!(t.get(Ch::FuelRate).value, Some(2.5));
}

#[test]
fn trip_distance_time_fuel_and_averages() {
    let mut t = Telemetry::new();
    t.set_supported(|ch| ch != Ch::FuelRate);
    let t0 = Instant::now();
    // Ten minutes at 60 km/h, a sample a second: 10 km.
    for s in 0..=600u64 {
        let at = t0 + Duration::from_secs(s);
        t.sample(Ch::Rpm, 1580.0, at);
        t.sample(Ch::Load, 33.0, at);
        t.sample(Ch::Speed, 60.0, at);
    }
    let trip = t.trip;
    assert!((trip.distance_km - 10.0).abs() < 0.01, "{trip:?}");
    assert!((trip.time_s - 600.0).abs() < 1.0);
    assert!((trip.avg_speed().unwrap() - 60.0).abs() < 0.1);
    let litres = f64::from(fuel_from_load(1580.0, 33.0)) / 6.0;
    assert!((trip.fuel_l - litres).abs() < 0.01, "{} vs {litres}", trip.fuel_l);
    assert!((trip.avg_economy().unwrap() - litres * 10.0).abs() < 0.1);
    // A stall of a minute is not ten minutes' driving.
    t.sample(Ch::Speed, 60.0, t0 + Duration::from_secs(660));
    assert!((t.trip.distance_km - 10.0).abs() < 0.01);
    assert_eq!(Trip::default().avg_speed(), None);
    assert_eq!(Trip::default().avg_economy(), None);
}

#[test]
fn trip_file_round_trip_and_damage() {
    let d = tmp("trip");
    let p = d.join("trip.txt");
    assert_eq!(load_trip(&p), Trip::default(), "none yet");
    let trip = Trip { distance_km: 123.4567, time_s: 7200.5, fuel_l: 6.25 };
    save_trip(&p, &trip).unwrap();
    assert!(!d.join("trip.txt.tmp").exists(), "renamed into place");
    let back = load_trip(&p);
    assert!((back.distance_km - 123.4567).abs() < 1e-4 && (back.time_s - 7200.5).abs() < 0.1 && (back.fuel_l - 6.25).abs() < 1e-4);
    atomic_write(&p, b"distance_km=-5\ntime_s=NaN\nfuel_l=2\njunk\n=\n").unwrap();
    assert_eq!(load_trip(&p), Trip { fuel_l: 2.0, ..Default::default() }, "bad values are zero");
    atomic_write(&p, &vec![b'9'; 10_000]).unwrap();
    assert_eq!(load_trip(&p), Trip::default(), "too big to be a trip");
    let mut rng = common::Rng(7);
    for _ in 0..200 {
        let n = (rng.next() % 300) as usize;
        atomic_write(&p, &rng.bytes(n)).unwrap();
        let t = load_trip(&p);
        assert!(t.distance_km.is_finite() && t.time_s >= 0.0);
    }
    std::fs::create_dir_all(d.join("dir")).unwrap();
    assert_eq!(load_trip(&d.join("dir")), Trip::default(), "a directory");
    // The data partition's root is oneauto's: a FIFO an earlier boot left at the trip or its temporary file neither blocks the polling
    // thread nor stops the save (oneauto-data).
    for at in [p.clone(), d.join("trip.txt.tmp")] {
        let _ = std::fs::remove_file(&at);
        assert!(std::process::Command::new("mkfifo").arg(&at).status().unwrap().success());
        let (q, (tx, rx)) = (p.clone(), std::sync::mpsc::channel());
        std::thread::spawn(move || tx.send((load_trip(&q), save_trip(&q, &Trip { fuel_l: 1.0, ..Default::default() }).is_ok())));
        let (read, saved) = rx.recv_timeout(Duration::from_secs(2)).expect("blocked on a FIFO");
        assert!(saved, "{}", at.display());
        assert!(read == Trip::default() || at != p, "a FIFO read as a trip");
        assert_eq!(load_trip(&p).fuel_l, 1.0);
    }
}

#[test]
fn csv_log_rows_and_cap() {
    let d = tmp("csv");
    let t0 = Instant::now();
    let mut t = Telemetry::new();
    every_channel(&mut t);
    t.source = oneauto_obd::telemetry::Source::Simulated;
    t.sample(Ch::Rpm, 1726.0, t0);
    let mut log = CsvLog::start(&d, 1 << 20, t0).unwrap();
    assert!(log.path().ends_with("obd-0001.csv"));
    log.row(&t, t0 + Duration::from_secs(1)).unwrap();
    drop(log);
    let text = std::fs::read_to_string(d.join("obd-0001.csv")).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines[0].starts_with("time_s,source,Engine (rpm),Speed (km/h)"), "{}", lines[0]);
    assert!(lines[1].starts_with("1.0,simulated,1726.0,,"), "{}", lines[1]);
    assert_eq!(lines[0].split(',').count(), lines[1].split(',').count());
    let mut next = CsvLog::start(&d, 1 << 20, t0).unwrap();
    assert!(next.path().ends_with("obd-0002.csv"), "a new file each time it is turned on");
    // The cap counts every log in the directory: a full one refuses to start, a nearly full one stops.
    let used = std::fs::metadata(d.join("obd-0001.csv")).unwrap().len() + std::fs::metadata(d.join("obd-0002.csv")).unwrap().len();
    assert!(CsvLog::start(&d, used, t0).is_err());
    drop(next.row(&t, t0));
    let mut small = CsvLog::start(&d, used + 2000, t0).unwrap();
    let ok = (0..100).take_while(|_| small.row(&t, t0).is_ok()).count();
    assert!(ok < 100, "stopped at the cap after {ok} rows");
}

/// The simulator's drive is plausible for a 1.5 TDCi: idle at 800 rpm, at most about 90 km/h and 3000 rpm, boost
/// under acceleration, the coolant warming up, and every PID it lists answered.
#[test]
fn simulator_drive_cycle_is_plausible() {
    let (mut top, mut max_rpm, mut max_boost) = (0f32, 0f32, 0f32);
    for s in 0..480 {
        let d = drive(s as f64);
        top = top.max(d.speed);
        max_rpm = max_rpm.max(d.rpm);
        max_boost = max_boost.max(d.map - 100.0);
        assert!((700.0..3200.0).contains(&d.rpm), "{s}: {d:?}");
        assert!((0.0..=100.0).contains(&d.load) && d.maf > 0.0, "{s}: {d:?}");
    }
    assert!((85.0..=92.0).contains(&top) && max_rpm > 2000.0 && max_boost > 60.0);
    assert!(drive(10.0).speed == 0.0 && (780.0..820.0).contains(&drive(10.0).rpm), "idle");
    assert!(drive(1.0).coolant < 40.0 && drive(1200.0).coolant > 85.0, "warms up");
    let t = std::sync::Arc::new(std::sync::Mutex::new(70.0));
    let clock = t.clone();
    let mut elm = Elm::connect(SimLink::with_clock(Box::new(move || *clock.lock().unwrap()))).unwrap();
    let s = elm.discover().unwrap();
    assert_eq!(elm.protocol(), Some(6));
    for i in &CHANNELS {
        if let Some(p) = i.pid.filter(|&p| s.has(p)) {
            assert!(decode(p, &elm.pid(p).unwrap()).is_some(), "{p:02X}");
        }
    }
    assert!(!s.has(0x5E), "fuel is estimated, as on most diesels");
    assert_eq!(decode(0x0D, &elm.pid(0x0D).unwrap()), Some(60.0));
    assert_eq!(elm.codes(Which::Stored).unwrap(), ["P0401"]);
    elm.clear_codes().unwrap();
    assert_eq!(elm.codes(Which::Stored).unwrap(), Vec::<String>::new());
    assert!(elm.voltage().unwrap() > 13.0);
}
