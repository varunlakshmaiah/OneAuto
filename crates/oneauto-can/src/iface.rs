// SPDX-License-Identifier: GPL-3.0-or-later
//! An interface's health: frames, errors, bus-offs, the controller's state and the bus load, from its frames and
//! error frames (`sock::Rx`), one `proto::Iface` line a second.

use crate::frame::Frame;
use crate::proto::{Iface, Role};

/// Linux's error classes (linux/can/error.h) and the controller detail byte's bits.
pub const ERR_CRTL: u32 = 0x04;
pub const ERR_PROT: u32 = 0x08;
pub const ERR_ACK: u32 = 0x20;
pub const ERR_BUSOFF: u32 = 0x40;
pub const ERR_BUSERROR: u32 = 0x80;
pub const ERR_RESTARTED: u32 = 0x100;
const CTRL_WARNING: u8 = 0x04 | 0x08;
const CTRL_PASSIVE: u8 = 0x10 | 0x20;
const CTRL_ACTIVE: u8 = 0x40;

#[derive(Clone, Debug, PartialEq)]
pub struct Counters {
    pub name: String,
    pub role: Role,
    pub bitrate: u32,
    pub up: bool,
    pub state: &'static str,
    pub rx: u64,
    pub rx_err: u64,
    pub tx_err: u64,
    pub bus_off: u64,
    /// Bits seen since the last line, for the load.
    bits: u64,
}

impl Counters {
    pub fn new(name: &str, role: Role, bitrate: u32) -> Counters {
        Counters { name: name.into(), role, bitrate, up: false, state: "down", rx: 0, rx_err: 0, tx_err: 0, bus_off: 0, bits: 0 }
    }

    pub fn frame(&mut self, f: &Frame) {
        self.rx += 1;
        self.bits += u64::from(f.bits());
        if self.state == "down" {
            (self.up, self.state) = (true, "up");
        }
    }

    /// An error frame: a bus-off counts and is the state until the controller restarts; a protocol or bus error counts
    /// as a receive error (a listen-only controller never sends, so it has none of its own to count).
    pub fn error(&mut self, class: u32, ctrl: u8) {
        if class & ERR_BUSOFF != 0 {
            self.bus_off += 1;
            self.state = "busoff";
        } else if class & ERR_RESTARTED != 0 {
            self.state = "up";
        } else if class & ERR_CRTL != 0 {
            self.state = if ctrl & CTRL_PASSIVE != 0 {
                "passive"
            } else if ctrl & CTRL_WARNING != 0 {
                "warning"
            } else if ctrl & CTRL_ACTIVE != 0 {
                "up"
            } else {
                self.state
            };
        }
        if class & (ERR_PROT | ERR_BUSERROR) != 0 {
            self.rx_err += 1;
        }
        if class & ERR_ACK != 0 {
            self.tx_err += 1;
        }
    }

    /// The kernel's own view (sysfs), when there is one: up or down, and its error counts if higher.
    pub fn kernel(&mut self, up: bool, rx_err: u64, tx_err: u64) {
        self.up = up;
        if !up {
            self.state = "down";
        } else if self.state == "down" {
            self.state = "up";
        }
        self.rx_err = self.rx_err.max(rx_err);
        self.tx_err = self.tx_err.max(tx_err);
    }

    /// The line for the last `secs` seconds; the load restarts.
    pub fn line(&mut self, secs: f64) -> Iface {
        let load = if secs > 0.0 && self.bitrate > 0 { (self.bits as f64 / secs / f64::from(self.bitrate) * 100.0).min(100.0) } else { 0.0 };
        self.bits = 0;
        Iface { name: self.name.clone(), role: self.role, state: self.state.into(), bitrate: self.bitrate, rx: self.rx, rx_err: self.rx_err, tx_err: self.tx_err, bus_off: self.bus_off, load: (load * 10.0).round() / 10.0 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_bus_off_and_load() {
        let mut c = Counters::new("can0", Role::Car, 500_000);
        assert_eq!(c.line(1.0).state, "down");
        for _ in 0..1000 {
            c.frame(&Frame::std(0x100, &[0; 8]));
        }
        let l = c.line(1.0);
        // 1000 frames of 111 bits plus a fifth: about 26.6 % of 500 kbit/s.
        assert_eq!((l.state.as_str(), l.rx), ("up", 1000));
        assert!((l.load - 26.6).abs() < 0.2, "{}", l.load);
        assert_eq!(c.line(1.0).load, 0.0, "the load is per line");
        c.error(ERR_CRTL, 0x08);
        assert_eq!(c.state, "warning");
        c.error(ERR_CRTL | ERR_PROT, 0x20);
        assert_eq!((c.state, c.rx_err), ("passive", 1));
        c.error(ERR_BUSOFF, 0);
        assert_eq!((c.state, c.bus_off), ("busoff", 1));
        c.error(ERR_RESTARTED, 0);
        assert_eq!(c.state, "up");
        c.kernel(false, 7, 0);
        assert_eq!((c.state, c.rx_err), ("down", 7));
    }
}
