// SPDX-License-Identifier: GPL-3.0-or-later
//! The simulator: an invented car's frames (the test DBC's, `fixtures/sim.dbc`) as a candump log the player plays in
//! a loop on `sim0`, the simulator's car interface. A recorded log (a real drive, captured by the sniffer) plays in
//! its place when the maintainer puts one at `<media>/can/replay.log`. Nothing here is any real car's.

use crate::bus::{self, Desc, Value};
use crate::frame::{Frame, log_line};

/// The simulator's interfaces: its car (listen-only, like a real one) and its sensor bus.
pub const CAR: &str = "sim0";
pub const BUS: &str = "sim1";

/// A synthetic drive of `secs` seconds as `candump -L` text: steering sweeps, the four wheel speeds (the fronts
/// faster in a turn), a door opened and closed, the lights, the fuel level and outside temperature, a multiplexed
/// message, and one frame with an alive counter and a checksum (noise, as real buses have).
pub fn car_log(secs: u32) -> String {
    let mut out = String::new();
    let mut put = |t: f64, f: Frame| {
        out.push_str(&log_line(t, CAR, &f));
        out.push('\n');
    };
    for tick in 0..secs * 20 {
        let t = f64::from(tick) / 20.0;
        let steer = (t * 0.4).sin() * 90.0;
        let a = ((steer * 10.0).round() as i16).to_le_bytes();
        put(t, Frame::std(0x080, &[a[0], a[1], 0, 0, 0, 0, 0, (tick % 16) as u8]));
        let v = 40.0 + 20.0 * (t * 0.05).sin();
        let turn = steer / 900.0;
        let w = [v * (1.0 + turn), v * (1.0 - turn), v * (1.0 + turn * 0.8), v * (1.0 - turn * 0.8)].map(|k| ((k * 100.0).round() as u16).to_be_bytes());
        put(t + 0.001, Frame::std(0x200, &[w[0][0], w[0][1], w[1][0], w[1][1], w[2][0], w[2][1], w[3][0], w[3][1]]));
        let c = (tick % 16) as u8;
        put(t + 0.002, Frame::std(0x0F0, &[c, 0x55, c.wrapping_mul(37) ^ 0xA5]));
        if tick % 4 == 0 {
            let s = t as u32 % 40;
            let doors = u8::from((10..14).contains(&s)) | u8::from((12..16).contains(&s)) << 4;
            let lights = u8::from(s >= 20);
            put(t + 0.003, Frame::std(0x310, &[doors, lights]));
        }
        if tick % 20 == 0 {
            let fuel = ((62.0 - t / 30.0) * 2.0).round() as u8;
            let amb = ((31.5 + 40.0) * 2.0) as u8;
            put(t + 0.004, Frame::std(0x320, &[fuel, amb, 0, 0]));
            let m = (tick / 20 % 2) as u8;
            put(t + 0.005, Frame::std(0x330, &[m, if m == 0 { 40 + 95 } else { 40 + 88 }]));
        }
    }
    out
}

/// The simulator's sensor nodes on sim1: an oil sender (temperature and pressure), an EGT probe, and a cabin node
/// (temperature, and a humidity with no channel suggested).
pub fn nodes() -> Vec<(u8, Desc)> {
    let v = |name: &str, unit: u8, exp: i8, period_ms: u16, chan: &str| Value { name: name.into(), unit, exp, period_ms, chan: chan.into() };
    vec![
        (12, Desc { uid: 0x5EA5_0012, fw: (1, 2), name: "Oil sender".into(), values: vec![v("Oil temp", 1, -1, 500, "engine.oil_temp_c"), v("Oil pressure", 2, -2, 200, "engine.oil_press_bar")] }),
        (20, Desc { uid: 0x5EA5_0020, fw: (0, 9), name: "EGT probe".into(), values: vec![v("EGT", 1, 0, 200, "engine.egt_c")] }),
        (33, Desc { uid: 0x5EA5_0033, fw: (1, 0), name: "Cabin air".into(), values: vec![v("Cabin temp", 1, -1, 2000, "cabin.temp_c"), v("Humidity", 6, 0, 5000, "")] }),
    ]
}

/// The simulated nodes' frames: each announces at its start (and again when asked), beats once a second and sends
/// each value at its period.
pub struct SimBus {
    nodes: Vec<(u8, Desc)>,
    next_beat: f64,
    next: Vec<f64>,
    asked: Vec<u8>,
    started: bool,
}

impl Default for SimBus {
    fn default() -> Self {
        let nodes = nodes();
        let n = nodes.iter().map(|n| n.1.values.len()).sum();
        SimBus { nodes, next_beat: 0.0, next: vec![0.0; n], asked: Vec::new(), started: false }
    }
}

impl SimBus {
    /// A frame OneAuto sent on sim1: an announce request.
    pub fn heard(&mut self, f: &Frame) {
        if let Some((bus::HOST, node)) = bus::split(f)
            && f.bytes().first() == Some(&bus::ANNOUNCE_REQ)
        {
            self.asked.extend(self.nodes.iter().map(|n| n.0).filter(|id| node == bus::ALL || *id == node));
        }
    }

    /// The frames due by `t` seconds.
    pub fn due(&mut self, t: f64) -> Vec<Frame> {
        let mut out = Vec::new();
        for (id, d) in &self.nodes {
            if !self.started || self.asked.contains(id) {
                out.extend(bus::announce_frames(*id, d));
            }
        }
        (self.started, self.asked) = (true, Vec::new());
        if t >= self.next_beat {
            self.next_beat = t.floor() + 1.0;
            out.extend(self.nodes.iter().map(|(id, d)| bus::heartbeat(*id, d.uid, t as u16, d.values.len() as u8)));
        }
        let mut k = 0;
        for (id, d) in &self.nodes {
            for (i, v) in d.values.iter().enumerate() {
                if t >= self.next[k] {
                    self.next[k] = t + f64::from(v.period_ms) / 1000.0;
                    let x = match (*id, i) {
                        (12, 0) => 90.0 + 5.0 * (t / 30.0).sin(),
                        (12, 1) => 2.5 + 1.5 * (t / 7.0).sin(),
                        (20, _) => 350.0 + 150.0 * (t / 10.0).sin(),
                        (33, 0) => 24.0 + (t / 60.0).sin(),
                        _ => 45.0,
                    };
                    out.push(bus::value(*id, i as u8, (x / 10f64.powi(i32::from(v.exp))).round() as i32));
                }
                k += 1;
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::Player;

    #[test]
    fn the_simulated_nodes_announce_beat_and_publish() {
        let t0 = std::time::Instant::now();
        let (mut s, mut r) = (SimBus::default(), bus::Registry::default());
        let mut lines = Vec::new();
        for k in 0..30 {
            for f in s.due(f64::from(k) * 0.1) {
                lines.extend(r.frame(&f, t0 + std::time::Duration::from_millis(100 * k as u64)));
            }
        }
        assert_eq!(r.summary().as_deref(), Some("3 node(s): Oil sender (12), EGT probe (20), Cabin air (33)"));
        assert!(lines.iter().any(|l| matches!(l, crate::proto::Line::Nv { id: 20, idx: 0, v } if (*v - 350.0).abs() < 50.0)), "{lines:?}");
        assert_eq!(r.foreign, 0);
        // Asked again: the node announces again.
        s.heard(&Frame::std(bus::id(bus::HOST, 20), &[bus::ANNOUNCE_REQ]));
        assert_eq!(s.due(3.05).iter().filter(|f| f.id == u32::from(bus::id(bus::ANNOUNCE, 20))).count(), bus::announce_frames(20, &nodes()[1].1).len());
    }

    #[test]
    fn the_generated_drive_plays() {
        let mut p = Player::new(&car_log(60));
        assert!(p.len() > 3000);
        let first = p.due(0.5, 1000);
        assert!(first.iter().all(|(i, _)| i == CAR));
        assert!(first.iter().any(|(_, f)| f.id == 0x080) && first.iter().any(|(_, f)| f.id == 0x320));
    }
}
