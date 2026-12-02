// SPDX-License-Identifier: GPL-3.0-or-later
//! What is kept on disk: the trip (written atomically: a power cut keeps the old one or the new one), and the CSV
//! log, only while the user has it on, in a bounded space. Both are on the data partition, whose root is oneauto's, so both go through
//! oneauto-data: nothing an earlier boot planted there (a FIFO, a link, a directory) blocks, is followed or stops a save.

use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::pid::CHANNELS;
use crate::telemetry::{Source, Telemetry, Trip};

/// A trip file is three short lines: anything bigger is not one.
const TRIP_MAX: u64 = 4096;
/// The CSV logs' share of the data partition: about 37 hours at a row a second.
pub const LOG_CAP: u64 = 16 << 20;

/// The trip in `path`, or a new one if there is none or it is damaged (each bad value is zero).
pub fn load_trip(path: &Path) -> Trip {
    let Ok(text) = oneauto_data::read(path, TRIP_MAX) else { return Trip::default() };
    let mut trip = Trip::default();
    for line in String::from_utf8_lossy(&text).lines() {
        let Some((k, v)) = line.split_once('=') else { continue };
        let Some(v) = v.trim().parse::<f64>().ok().filter(|v| v.is_finite() && (0.0..1e9).contains(v)) else { continue };
        match k.trim() {
            "distance_km" => trip.distance_km = v,
            "time_s" => trip.time_s = v,
            "fuel_l" => trip.fuel_l = v,
            _ => {}
        }
    }
    trip
}

pub fn save_trip(path: &Path, trip: &Trip) -> io::Result<()> {
    let body = format!("distance_km={:.4}\ntime_s={:.1}\nfuel_l={:.4}\n", trip.distance_km, trip.time_s, trip.fuel_l);
    // A temporary file beside it, synced, renamed over it, the directory synced (G6).
    oneauto_data::write_atomic(path, body.as_bytes())
}

/// `obd-NNNN.csv`'s number.
fn log_number(name: &str) -> Option<u32> {
    name.strip_prefix("obd-")?.strip_suffix(".csv")?.parse().ok()
}

/// One CSV file of the channels' values, a row at a time; it stops when the logs reach their cap.
pub struct CsvLog {
    w: BufWriter<File>,
    path: PathBuf,
    /// Bytes still allowed, across every log in the directory.
    room: u64,
    started: Instant,
}

impl CsvLog {
    /// A new file after the last `obd-NNNN.csv` in `dir`, unless the logs there already take `cap` bytes.
    pub fn start(dir: &Path, cap: u64, now: Instant) -> io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let (mut used, mut last) = (0u64, 0u32);
        for e in std::fs::read_dir(dir)?.flatten() {
            if let Some(n) = e.file_name().to_str().and_then(log_number) {
                used += e.metadata().map_or(0, |m| m.len());
                last = last.max(n);
            }
        }
        if used >= cap {
            return Err(io::Error::other("log space full"));
        }
        let path = dir.join(format!("obd-{:04}.csv", last.saturating_add(1)));
        // A new file (O_EXCL), never one that was there, and through the data partition's open: no wait, no link followed.
        let f = oneauto_data::open(&path, File::options().write(true).create_new(true))?;
        let mut log = CsvLog { w: BufWriter::new(f), path, room: cap - used, started: now };
        let mut header = String::from("time_s,source");
        for i in &CHANNELS {
            header.push_str(&format!(",{} ({})", i.name, i.unit));
        }
        log.write(&format!("{header},Trip (km)\n"))?;
        Ok(log)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// A row of the current values (empty where a value is stale or missing). An error once the cap is reached.
    pub fn row(&mut self, t: &Telemetry, now: Instant) -> io::Result<()> {
        let source = match t.source {
            Source::Simulated => "simulated",
            Source::Usb(_) => "usb",
            Source::Bluetooth(_) => "bluetooth",
            Source::Off => "off",
        };
        let mut row = format!("{:.1},{source}", now.saturating_duration_since(self.started).as_secs_f64());
        for i in &CHANNELS {
            row.push(',');
            if let Some(v) = t.get(i.ch).value.filter(|_| t.fresh(i.ch, now)) {
                row.push_str(&format!("{v:.prec$}", prec = i.decimals + 1));
            }
        }
        self.write(&format!("{row},{:.3}\n", t.trip.distance_km))
    }

    fn write(&mut self, line: &str) -> io::Result<()> {
        let n = line.len() as u64;
        if n > self.room {
            return Err(io::Error::other("log space full"));
        }
        self.room -= n;
        self.w.write_all(line.as_bytes())?;
        self.w.flush() // a power cut loses the row being written, not a buffer's worth
    }
}
