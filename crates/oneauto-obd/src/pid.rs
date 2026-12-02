// SPDX-License-Identifier: GPL-3.0-or-later
//! The channels OneAuto shows, the mode 01 PIDs they come from, and SAE J1979's formulas. Chosen for a diesel (the
//! maintainer's 1.5 TDCi): no fuel trims or O2 sensors; boost from MAP and barometric pressure; fuel from the load.

/// A value on the Vehicle screen. `Boost`, and `FuelRate` and `Economy` without PID 5E, are derived.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Ch {
    Rpm,
    Speed,
    Load,
    Throttle,
    Maf,
    Map,
    Boost,
    Coolant,
    Intake,
    Voltage,
    FuelLevel,
    Ambient,
    Baro,
    Runtime,
    Distance,
    FuelRate,
    Economy,
}

/// How a channel is shown and how often it is asked for.
#[derive(Debug)]
pub struct Info {
    pub ch: Ch,
    pub name: &'static str,
    pub unit: &'static str,
    /// The mode 01 PID; `None` for a derived channel.
    pub pid: Option<u8>,
    /// How often it is asked for: the fast channels (engine and road) every 250 ms, temperatures every 2 s, the rest
    /// every 10 or 30 s.
    pub period_ms: u64,
    /// The bar's span.
    pub range: (f32, f32),
    pub decimals: usize,
}

const fn info(ch: Ch, name: &'static str, unit: &'static str, pid: Option<u8>, period_ms: u64, range: (f32, f32), decimals: usize) -> Info {
    Info { ch, name, unit, pid, period_ms, range, decimals }
}

pub const FAST: u64 = 250;
const MEDIUM: u64 = 2_000;
const SLOW: u64 = 10_000;

/// Every channel, in `Ch` order.
pub const CHANNELS: [Info; 17] = [
    info(Ch::Rpm, "Engine", "rpm", Some(0x0C), FAST, (0.0, 5000.0), 0),
    info(Ch::Speed, "Speed", "km/h", Some(0x0D), FAST, (0.0, 180.0), 0),
    info(Ch::Load, "Load", "%", Some(0x04), FAST, (0.0, 100.0), 0),
    info(Ch::Throttle, "Throttle", "%", Some(0x11), FAST, (0.0, 100.0), 0),
    info(Ch::Maf, "Air flow", "g/s", Some(0x10), FAST, (0.0, 120.0), 1),
    info(Ch::Map, "Manifold", "kPa", Some(0x0B), FAST, (0.0, 255.0), 0),
    info(Ch::Boost, "Boost", "bar", None, FAST, (0.0, 1.5), 2),
    info(Ch::Coolant, "Coolant", "°C", Some(0x05), MEDIUM, (-40.0, 130.0), 0),
    info(Ch::Intake, "Intake air", "°C", Some(0x0F), MEDIUM, (-40.0, 80.0), 0),
    info(Ch::Voltage, "Battery", "V", Some(0x42), MEDIUM, (10.0, 16.0), 1),
    info(Ch::FuelLevel, "Fuel", "%", Some(0x2F), SLOW, (0.0, 100.0), 0),
    info(Ch::Ambient, "Outside", "°C", Some(0x46), SLOW, (-20.0, 55.0), 0),
    info(Ch::Baro, "Air pressure", "kPa", Some(0x33), SLOW, (60.0, 110.0), 0),
    info(Ch::Runtime, "Running", "s", Some(0x1F), SLOW, (0.0, 7200.0), 0),
    info(Ch::Distance, "Since codes cleared", "km", Some(0x31), 3 * SLOW, (0.0, 65535.0), 0),
    info(Ch::FuelRate, "Fuel rate", "L/h", Some(0x5E), FAST, (0.0, 20.0), 1),
    info(Ch::Economy, "Economy", "L/100 km", None, FAST, (0.0, 20.0), 1),
];

impl Ch {
    pub fn info(self) -> &'static Info {
        &CHANNELS[self as usize]
    }
}

/// The channel that `pid` fills, if any.
pub fn channel(pid: u8) -> Option<Ch> {
    CHANNELS.iter().find(|i| i.pid == Some(pid)).map(|i| i.ch)
}

/// A mode 01 PID's value from its data bytes (after `41 pid`); `None` if too short or not a channel's PID.
pub fn decode(pid: u8, b: &[u8]) -> Option<f32> {
    let a = *b.first()? as f32;
    let ab = || Some(256.0 * a + *b.get(1)? as f32);
    Some(match pid {
        0x04 | 0x11 | 0x2F => a * 100.0 / 255.0,
        0x05 | 0x0F | 0x46 => a - 40.0,
        0x0B | 0x0D | 0x33 => a,
        0x0C => ab()? / 4.0,
        0x10 => ab()? / 100.0,
        0x1F | 0x31 => ab()?,
        0x42 => ab()? / 1000.0,
        0x5E => ab()? / 20.0,
        _ => return None,
    })
}

/// The PIDs mode 01 supports, from the 0100, 0120, ... bitmaps of every ECU that answered.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Support([u8; 32]);

impl Support {
    /// Adds the bitmap `bits` (four bytes) of the range after `base` (0x00, 0x20, ...).
    pub fn add(&mut self, base: u8, bits: &[u8]) {
        let at = base as usize / 8;
        for (i, b) in bits.iter().take(4).enumerate() {
            if let Some(slot) = self.0.get_mut(at + i) {
                *slot |= b;
            }
        }
    }

    /// PID `pid` (1–255) is supported. Bit 7 of the range's first byte is `base + 1`.
    pub fn has(&self, pid: u8) -> bool {
        let Some(i) = (pid as usize).checked_sub(1) else { return false };
        self.0[i / 8] & (0x80 >> (i % 8)) != 0
    }
}
