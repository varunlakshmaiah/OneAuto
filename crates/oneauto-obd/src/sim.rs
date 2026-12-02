// SPDX-License-Identifier: GPL-3.0-or-later
//! The simulator: an ELM327 on CAN 11-bit, in front of a diesel like the maintainer's driving a four-minute town cycle
//! (idle, 60, 90, 30 km/h, stop) over and over, warming up as it goes. It speaks the same dialogue as an adapter, so
//! the whole stack runs on it; the Vehicle screen labels its values SIMULATED (the source, not the data, says so).

use std::collections::VecDeque;
use std::io;
use std::time::{Duration, Instant};

use crate::Link;

/// The PIDs the simulated ECU lists: no fuel rate (5E), as on most diesels, so fuel is estimated from the load.
const PIDS: [u8; 14] = [0x04, 0x05, 0x0B, 0x0C, 0x0D, 0x0F, 0x10, 0x11, 0x1F, 0x2F, 0x31, 0x33, 0x42, 0x46];
const CYCLE: f64 = 240.0;
/// (s, km/h): the cycle's corners, linear in between.
const ROUTE: [(f64, f32); 10] = [(0.0, 0.0), (20.0, 0.0), (40.0, 60.0), (90.0, 60.0), (105.0, 90.0), (150.0, 90.0), (170.0, 30.0), (190.0, 30.0), (205.0, 0.0), (240.0, 0.0)];
/// km/h at 1000 rpm in each of the five gears.
const GEARS: [f32; 5] = [8.0, 14.5, 22.0, 30.0, 38.0];
const BARO: f32 = 100.0;

/// The engine and the road at one moment.
#[derive(Clone, Copy, Debug)]
pub struct Drive {
    pub speed: f32,
    pub rpm: f32,
    pub load: f32,
    pub throttle: f32,
    /// Manifold pressure, kPa absolute.
    pub map: f32,
    pub maf: f32,
    pub coolant: f32,
}

/// A smooth wobble in [-1, 1], the same for the same `t`, so a test sees what the screen saw.
fn wobble(t: f64, k: f64) -> f32 {
    (((t * 1.7 + k).sin() + (t * 3.1 + 2.0 * k).sin()) / 2.0) as f32
}

/// The drive at `t` seconds since the simulation began.
pub fn drive(t: f64) -> Drive {
    let c = t.rem_euclid(CYCLE);
    let i = ROUTE.windows(2).position(|w| c < w[1].0).unwrap_or(ROUTE.len() - 2);
    let ((t0, v0), (t1, v1)) = (ROUTE[i], ROUTE[i + 1]);
    let slope = (v1 - v0) / (t1 - t0) as f32; // km/h a second
    let speed = (v0 + slope * (c - t0) as f32).max(0.0);
    // The highest gear that keeps the engine above 1400 rpm, the clutch slipping below 1000; idle below walking pace.
    let gear = |k: &f32| speed / k * 1000.0;
    let rpm = if speed < 5.0 { 800.0 } else { GEARS.iter().rev().map(gear).find(|&r| r >= 1400.0).unwrap_or(gear(&GEARS[0])).max(1000.0) };
    let (load, boost) = if speed < 1.0 {
        (16.0, 2.0)
    } else if slope > 0.5 {
        ((70.0 + slope * 3.0).min(95.0), 85.0)
    } else if slope < -0.5 {
        (0.0, 0.0) // on the overrun: no fuel
    } else {
        (18.0 + speed * 0.25, 15.0 + speed * 0.25)
    };
    let w = 1.0 + 0.015 * wobble(t, 1.0);
    let map = BARO + boost * w;
    let maf = 1.498 / 2.0 * (rpm / 60.0) * 1.18 * (map / BARO) * 0.85;
    let coolant = 32.0 + 58.0 * (1.0 - (-t / 240.0).exp()) as f32;
    Drive { speed, rpm: rpm * w, load: load * w, throttle: (load * 0.8).min(100.0), map, maf: maf * w, coolant }
}

/// Mode 01 data bytes for `pid` at `t`, by SAE J1979's formulas backwards.
fn value(pid: u8, t: f64) -> Vec<u8> {
    let d = drive(t);
    let pct = |v: f32| vec![(v.clamp(0.0, 100.0) * 2.55).round() as u8];
    let temp = |v: f32| vec![(v + 40.0).clamp(0.0, 255.0) as u8];
    let word = |v: f32| (v.clamp(0.0, 65535.0) as u16).to_be_bytes().to_vec();
    match pid {
        0x04 => pct(d.load),
        0x05 => temp(d.coolant),
        0x0B => vec![d.map.clamp(0.0, 255.0) as u8],
        0x0C => word(d.rpm * 4.0),
        0x0D => vec![d.speed.round() as u8],
        0x0F => temp(30.0 + (d.map - BARO) * 0.05),
        0x10 => word(d.maf * 100.0),
        0x11 => pct(d.throttle),
        0x1F => word(t as f32),
        0x2F => pct(62.0 - (t / 600.0) as f32),
        0x31 => word(1234.0),
        0x33 => vec![BARO as u8],
        0x42 => word((14.2 + 0.05 * wobble(t, 3.0)) * 1000.0),
        0x46 => temp(29.0),
        _ => Vec::new(),
    }
}

/// The mode 01 support bitmap for the range after `base`, with the next range's bit if anything is listed past it.
fn bitmap(base: u8) -> Vec<u8> {
    let mut bits = 0u32;
    for &p in PIDS.iter().filter(|&&p| p > base && p <= base.saturating_add(0x20)) {
        bits |= 1 << (32 - (p - base) as u32);
    }
    if PIDS.iter().any(|&p| p > base.saturating_add(0x20)) {
        bits |= 1;
    }
    bits.to_be_bytes().to_vec()
}

/// The simulated adapter. Its clock is the time since it was made, or a test's.
pub struct SimLink {
    clock: Box<dyn FnMut() -> f64 + Send>,
    line: Vec<u8>,
    out: VecDeque<u8>,
    echo: bool,
    headers: bool,
    searched: bool,
    stored: Vec<[u8; 2]>,
}

impl Default for SimLink {
    fn default() -> Self {
        Self::new()
    }
}

impl SimLink {
    pub fn new() -> Self {
        let start = Instant::now();
        Self::with_clock(Box::new(move || start.elapsed().as_secs_f64()))
    }

    /// Simulated seconds from `clock`.
    pub fn with_clock(clock: Box<dyn FnMut() -> f64 + Send>) -> Self {
        // P0401, EGR flow insufficient: a diesel's classic.
        SimLink { clock, line: Vec::new(), out: VecDeque::new(), echo: true, headers: false, searched: false, stored: vec![[0x04, 0x01]] }
    }

    /// An ECU frame: 7E8 and the length byte with headers on, the bare data without.
    fn frame(&self, data: &[u8]) -> String {
        let hex: Vec<String> = data.iter().map(|b| format!("{b:02X}")).collect();
        if self.headers { format!("7E8 {:02X} {}", data.len(), hex.join(" ")) } else { hex.join(" ") }
    }

    fn answer(&mut self, cmd: &str) -> String {
        let t = (self.clock)();
        let at = |s: &str| cmd.strip_prefix("AT").is_some_and(|c| c == s);
        if at("Z") || at("WS") {
            (self.echo, self.headers, self.searched) = (true, false, false);
            return "\r\rELM327 v1.5".into();
        }
        match cmd {
            "ATI" => return "ELM327 v1.5".into(),
            "ATE0" => self.echo = false,
            "ATE1" => self.echo = true,
            "ATH1" => self.headers = true,
            "ATH0" => self.headers = false,
            "ATDPN" => return "A6".into(),
            "ATRV" => return format!("{:.1}V", 14.2 + 0.05 * wobble(t, 3.0)),
            c if c.starts_with("AT") => {}
            _ => return self.obd(cmd, t),
        }
        "OK".into()
    }

    fn obd(&mut self, cmd: &str, t: f64) -> String {
        let searching = if std::mem::replace(&mut self.searched, true) { "" } else { "SEARCHING...\r" };
        let byte = |i: usize| cmd.get(i..i + 2).and_then(|h| u8::from_str_radix(h, 16).ok());
        let data = match (cmd.len(), byte(0)) {
            (4, Some(0x01)) => match byte(2) {
                Some(p) if p.is_multiple_of(0x20) && p <= 0x40 => [vec![0x41, p], bitmap(p)].concat(),
                Some(p) if PIDS.contains(&p) => [vec![0x41, p], value(p, t)].concat(),
                _ => Vec::new(),
            },
            (2, Some(0x03)) => [vec![0x43, self.stored.len() as u8], self.stored.concat()].concat(),
            // vehnet 6: the freeze frame of the stored code: the code, then the PIDs at the moment it was stored.
            (6, Some(0x02)) if !self.stored.is_empty() && byte(4) == Some(0) => match byte(2) {
                Some(0x02) => [vec![0x42, 0x02, 0x00], self.stored[0].to_vec()].concat(),
                Some(p) if PIDS.contains(&p) => [vec![0x42, p, 0x00], value(p, 12.0)].concat(),
                _ => Vec::new(),
            },
            (2, Some(0x07)) => vec![0x47, 0],
            (2, Some(0x04)) => {
                self.stored.clear();
                vec![0x44]
            }
            _ => return "?".into(),
        };
        if data.is_empty() { format!("{searching}NO DATA") } else { format!("{searching}{}", self.frame(&data)) }
    }
}

impl Link for SimLink {
    fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
        for &b in bytes {
            if b != b'\r' {
                if self.line.len() < 64 {
                    self.line.push(b);
                }
                continue;
            }
            let cmd: String = String::from_utf8_lossy(&std::mem::take(&mut self.line)).chars().filter(|c| !c.is_whitespace()).collect::<String>().to_ascii_uppercase();
            let echo = if self.echo { format!("{cmd}\r") } else { String::new() };
            let reply = self.answer(&cmd);
            self.out.extend(format!("{echo}{reply}\r\r>").bytes());
        }
        Ok(())
    }

    fn recv(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize> {
        if self.out.is_empty() {
            // As an idle adapter: nothing comes in the time asked for (a short wait, so a test's loop stays fast).
            std::thread::sleep(timeout.min(Duration::from_millis(5)));
            return Ok(0);
        }
        let n = self.out.len().min(buf.len());
        for (i, b) in self.out.drain(..n).enumerate() {
            buf[i] = b;
        }
        Ok(n)
    }
}
