// SPDX-License-Identifier: GPL-3.0-or-later
//! Bluetooth Low Energy tyre sensors ("external cap" TPMS sold with a phone app), decoded from their advertisements.
//! Nothing here has run against a real sensor: the format is the one Theengs Decoder documents for its generic `TPMS`
//! device (src/devices/TPMS_json.h), reproduced exactly; see docs/user/drive-sensors.md. Advertisements are untrusted
//! (anyone can advertise), so [`parse`] checks the length and ranges and never panics.
//!
//! Format (18 bytes: the 2-byte company id, little-endian, as BlueZ's `ManufacturerData` key, then 16 bytes of data):
//! `0..2` company id `00 0N` (N is the sensor's number in its set, ignored), `2..8` the sensor's address, `8..12`
//! pressure, u32 little-endian, thousandths of a kPa, `12..16` temperature, u32 little-endian, hundredths of a degree C
//! (two's complement), `16` battery percent, `17` alarm in bit 0.
//!
//! The scan itself (BlueZ `Adapter1.StartDiscovery` with an LE filter, in a process of its own) is a seam: [`Scanner`]
//! is what it will implement; [`SimScanner`] is the simulator the tests and the docs use. The decoded sensor goes on as
//! the same `Line::Tpms` the 433 MHz path sends, so the pairing page, units and alert thresholds apply unchanged.

use crate::chan::Line;

pub const LEN: usize = 18;

/// One decoded advertisement.
#[derive(Clone, Debug, PartialEq)]
pub struct Reading {
    pub addr: [u8; 6],
    pub kpa: f64,
    pub temp_c: f64,
    pub battery: u8,
    pub alarm: bool,
}

/// Manufacturer data (company id included, as above) from the device at `addr` to a reading, or `None`.
pub fn parse(addr: [u8; 6], d: &[u8]) -> Option<Reading> {
    if d.len() != LEN || d[0] != 0 || d[1] >> 4 != 0 {
        return None;
    }
    // The sensor's own address is in the data; accept the order the format's users saw either way round.
    let mut rev = addr;
    rev.reverse();
    if d[2..8] != addr && d[2..8] != rev {
        return None;
    }
    let kpa = f64::from(u32::from_le_bytes(d[8..12].try_into().ok()?)) / 1000.0;
    let temp_c = f64::from(i32::from_le_bytes(d[12..16].try_into().ok()?)) / 100.0;
    let battery = d[16];
    ((0.0..=700.0).contains(&kpa) && (-40.0..=150.0).contains(&temp_c) && battery <= 100).then_some(Reading { addr, kpa, temp_c, battery, alarm: d[17] & 1 != 0 })
}

impl Reading {
    /// The id the pairing page shows and the settings keep: `BLE-` and the address.
    pub fn id(&self) -> String {
        format!("BLE-{}", self.addr.iter().map(|b| format!("{b:02x}")).collect::<String>())
    }
    pub fn line(&self) -> Line {
        Line::Tpms { id: self.id(), kpa: (self.kpa * 10.0).round() / 10.0, temp_c: Some((self.temp_c * 10.0).round() / 10.0) }
    }
}

/// Where advertisements come from: BlueZ on the car (seam, not written), or the simulator.
pub trait Scanner {
    /// The advertisements heard since the last call: the sender's address and its manufacturer data.
    fn poll(&mut self) -> Vec<([u8; 6], Vec<u8>)>;
}

/// Builds the data a sensor with `addr` sends; the tests' and the simulator's.
pub fn encode(addr: [u8; 6], number: u8, kpa: f64, temp_c: f64, battery: u8, alarm: bool) -> Vec<u8> {
    let mut d = vec![0, number & 0x0f];
    d.extend_from_slice(&addr);
    d.extend_from_slice(&((kpa * 1000.0).round() as u32).to_le_bytes());
    d.extend_from_slice(&((temp_c * 100.0).round() as i32).to_le_bytes());
    d.extend_from_slice(&[battery, u8::from(alarm)]);
    d
}

/// Four sensors, the rear right a little soft, like `sim`'s tyres; each `poll` hears them all once.
pub struct SimScanner;

impl Scanner for SimScanner {
    fn poll(&mut self) -> Vec<([u8; 6], Vec<u8>)> {
        (0..4u8)
            .map(|i| {
                let addr = [0x81, 0xe9, 0x00, 0x00, 0x00, 0x10 + i];
                (addr, encode(addr, i + 1, if i == 3 { 190.0 } else { 220.0 }, 26.0, 90, i == 3))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: [u8; 6] = [0x81, 0xe9, 0x12, 0x34, 0x56, 0x78];

    #[test]
    fn spec_vector() {
        // 230.000 kPa = 230000 = 0x0003_8270; 25.50 C = 2550 = 0x09F6; 87 %; no alarm.
        let mut d = vec![0x00, 0x01];
        d.extend_from_slice(&A);
        d.extend_from_slice(&[0x70, 0x82, 0x03, 0x00, 0xf6, 0x09, 0x00, 0x00, 87, 0]);
        let r = parse(A, &d).unwrap();
        assert_eq!((r.kpa, r.temp_c, r.battery, r.alarm), (230.0, 25.5, 87, false));
        assert_eq!(r.line(), Line::Tpms { id: "BLE-81e912345678".into(), kpa: 230.0, temp_c: Some(25.5) });
    }

    #[test]
    fn refuses_what_is_not_a_sensor() {
        let good = encode(A, 2, 230.0, -5.0, 50, true);
        let r = parse(A, &good).unwrap();
        assert_eq!((r.temp_c, r.alarm), (-5.0, true));
        let mut rev = A;
        rev.reverse();
        assert!(parse(rev, &good).is_some(), "address order");
        assert_eq!(parse([1; 6], &good), None, "another device's address");
        assert_eq!(parse(A, &good[..17]), None);
        assert_eq!(parse(A, &encode(A, 1, 9000.0, 20.0, 50, false)), None, "out of range");
        assert_eq!(parse(A, &encode(A, 1, 200.0, 20.0, 150, false)), None, "battery");
        let mut bad = good;
        bad[0] = 1;
        assert_eq!(parse(A, &bad), None);
        for n in 0..40 {
            let _ = parse(A, &vec![0xff; n]);
        }
    }

    #[test]
    fn simulator_hears_four_corners() {
        let lines: Vec<_> = SimScanner.poll().iter().filter_map(|(a, d)| parse(*a, d)).map(|r| r.line()).collect();
        assert_eq!(lines.len(), 4);
        assert!(matches!(&lines[3], Line::Tpms { kpa, .. } if *kpa == 190.0));
    }
}
