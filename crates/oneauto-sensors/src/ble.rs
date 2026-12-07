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

/// One advertisement as BlueZ reports a device: its address, its local name if it has one, and its manufacturer data
/// with the company id first (little-endian, as the key of `ManufacturerData`).
pub struct Adv<'a> {
    pub addr: [u8; 6],
    pub name: &'a str,
    pub data: &'a [u8],
}

/// Longest name and data taken: a legal advertisement is 31 bytes (a few more with the extended ones); more is not a sensor.
pub const MAX_NAME: usize = 32;
pub const MAX_DATA: usize = 64;

/// The families decoded, each with where its format comes from. Their byte positions are the open-source Theengs
/// Decoder's (theengs/decoder, src/devices, read from its JSON); nothing here has met a real sensor.
/// - "TPMS": `TPMS_json.h`, the 18-byte data above (verified against the decoder's text, not against hardware).
/// - "BR": `TPMSBR_json.h`, sensors whose name starts with "BR": 7 bytes (company id first): byte 1 the battery volts
///   x10, byte 2 the temperature in degrees C, bytes 3 and 4 the pressure, big-endian, in tenths of a psi absolute (the
///   decoder subtracts one atmosphere, 14.5 psi, to give gauge). Best-effort on two points the decoder's JSON leaves
///   open: its length condition (14) is read as hex characters (7 bytes), and the temperature as a signed byte.
pub const FAMILIES: [&str; 2] = ["TPMS", "BR"];

/// Any family's advertisement to a reading, or `None`. Hostile input: bounded, no panics.
pub fn decode(a: &Adv) -> Option<Reading> {
    if a.data.len() > MAX_DATA || a.name.len() > MAX_NAME {
        return None;
    }
    parse(a.addr, a.data).or_else(|| parse_br(a))
}

fn parse_br(a: &Adv) -> Option<Reading> {
    let d = a.data;
    if d.len() != 7 || !a.name.starts_with("BR") {
        return None;
    }
    let volts = f64::from(d[1]) / 10.0;
    let temp_c = f64::from(d[2] as i8);
    let psi_abs = f64::from(u16::from_be_bytes([d[3], d[4]])) / 10.0;
    let gauge = (psi_abs - 14.5) * PSI_KPA;
    // A coin cell is 2 to 3.6 V; a reading outside that, or a pressure no tyre has, is not this family. A flat tyre reads
    // a little under one atmosphere absolute (negative gauge, down to -50 kPa of sensor error): shown as 0 and flagged,
    // never dropped.
    ((1.5..=4.0).contains(&volts) && (-40.0..=150.0).contains(&temp_c) && (-50.0..=700.0).contains(&gauge))
        .then_some(Reading { addr: a.addr, kpa: gauge.max(0.0), temp_c, battery: ((volts - 2.0) * 100.0).clamp(0.0, 100.0) as u8, alarm: gauge < 0.0 })
}

const PSI_KPA: f64 = 6.894_757;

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

    fn br(volts10: u8, temp: i8, tenths_psi: u16) -> Vec<u8> {
        let p = tenths_psi.to_be_bytes();
        vec![0x00, volts10, temp as u8, p[0], p[1], 0x12, 0x34]
    }

    #[test]
    fn br_family() {
        let a = [0xaa; 6];
        // 508 tenths of a psi absolute is 50.8 psi: (50.8 - 14.5) psi = 250.3 kPa; 3.0 V; 21 C.
        let d = br(30, 21, 508);
        let r = decode(&Adv { addr: a, name: "BR1234", data: &d }).unwrap();
        assert!((r.kpa - 250.3).abs() < 0.5 && r.temp_c == 21.0 && r.battery == 100, "{r:?}");
        assert!(decode(&Adv { addr: a, name: "XX1234", data: &d }).is_none(), "the name is the family's mark");
        assert!(decode(&Adv { addr: a, name: "BR1234", data: &d[..6] }).is_none());
        assert!(decode(&Adv { addr: a, name: "BR1234", data: &br(30, 21, 20) }).is_none(), "below one atmosphere");
        assert!(decode(&Adv { addr: a, name: "BR1234", data: &br(90, 21, 508) }).is_none(), "9 V is not a coin cell");
        assert_eq!(decode(&Adv { addr: a, name: "BR1234", data: &br(30, -5, 508) }).unwrap().temp_c, -5.0);
    }

    #[test]
    fn generic_family_through_decode_and_the_bounds() {
        let good = encode(A, 2, 230.0, 20.0, 80, false);
        assert_eq!(decode(&Adv { addr: A, name: "", data: &good }).unwrap().kpa, 230.0);
        assert!(decode(&Adv { addr: A, name: &"B".repeat(500), data: &good }).is_none());
        assert!(decode(&Adv { addr: A, name: "", data: &[0; 5000] }).is_none());
    }

    #[test]
    fn hostile_advertisements_never_panic_and_never_pass_out_of_range() {
        // A xorshift of fixed seed: random and mutated advertisements of every length.
        let mut x = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let seed = encode(A, 1, 230.0, 20.0, 80, false);
        for i in 0..20_000 {
            let n = (next() % 80) as usize;
            let mut d: Vec<u8> = if i % 2 == 0 { (0..n).map(|_| next() as u8).collect() } else { seed.iter().cycle().take(n).copied().collect() };
            for _ in 0..(next() % 4) {
                if !d.is_empty() {
                    let k = (next() as usize) % d.len();
                    d[k] = next() as u8;
                }
            }
            let name = if next() % 2 == 0 { "BR" } else { "TPMS" };
            if let Some(r) = decode(&Adv { addr: A, name, data: &d }) {
                assert!((0.0..=700.0).contains(&r.kpa) && (-40.0..=150.0).contains(&r.temp_c) && r.battery <= 100, "{d:?} -> {r:?}");
                assert!(matches!(r.line(), Line::Tpms { .. }));
            }
        }
    }

    /// The BR family's 7 bytes (company id first), random: the fuzz above reaches length 7 only now and then.
    #[test]
    fn hostile_br_advertisements_stay_in_range_and_a_flat_tyre_is_kept() {
        let mut x = 0x2545_f491_4f6c_dd1du64;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let mut got = 0;
        for _ in 0..50_000 {
            let mut d: Vec<u8> = (0..7).map(|_| next() as u8).collect();
            d[1] = 20 + (next() % 20) as u8; // volts x10 in the plausible band half the time
            if let Some(r) = decode(&Adv { addr: A, name: "BR1234", data: &d }) {
                got += 1;
                assert!((0.0..=700.0).contains(&r.kpa) && (-40.0..=150.0).contains(&r.temp_c) && r.battery <= 100, "{d:?} -> {r:?}");
            }
        }
        assert!(got > 100, "the BR branch is reached: {got}");
        // 13.0 psi absolute is 1.5 psi under one atmosphere: a flat tyre, kept as 0 and flagged.
        let flat = [0x4c, 30, 20, 0, 130, 0, 0];
        let r = decode(&Adv { addr: A, name: "BR1234", data: &flat }).expect("a flat tyre is a reading");
        assert_eq!((r.kpa, r.alarm), (0.0, true));
        let ok = [0x4c, 30, 20, 0, 0xf0, 0, 0]; // 24.0 psi absolute: 65 kPa gauge
        let r = decode(&Adv { addr: A, name: "BR1234", data: &ok }).unwrap();
        assert!(r.kpa > 60.0 && !r.alarm, "{r:?}");
        assert_eq!(decode(&Adv { addr: A, name: "BR1234", data: &[0x4c, 30, 20, 0, 10, 0, 0] }), None, "1 psi absolute is no tyre");
    }

    #[test]
    fn simulator_hears_four_corners() {
        let lines: Vec<_> = SimScanner.poll().iter().filter_map(|(a, d)| parse(*a, d)).map(|r| r.line()).collect();
        assert_eq!(lines.len(), 4);
        assert!(matches!(&lines[3], Line::Tpms { kpa, .. } if *kpa == 190.0));
    }
}
