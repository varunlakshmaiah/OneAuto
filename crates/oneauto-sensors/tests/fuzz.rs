// SPDX-License-Identifier: GPL-3.0-or-later
//! The sensor process's inputs are untrusted (the I2C bus, a receiver on a UART or USB, 1-Wire sysfs, anyone on 433
//! MHz, and the process's own lines as OneAuto reads them): random bytes never panic any parser.

use oneauto_sensors::{chan::Line, ident, imu::Chip, nmea, tpms, w1};

#[test]
fn random_bytes_never_panic() {
    let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut next = || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    let alphabet = b"$GPNRMCA,*0123456789.EWS\r\n{}\":tpyeTPMSidkPa_-@ imu engine.rpm w1 28-ignitionreverselights found none";
    for round in 0..20_000 {
        let len = (next() % 200) as usize;
        let bytes: Vec<u8> = (0..len).map(|_| if round % 2 == 0 { next() as u8 } else { alphabet[(next() % alphabet.len() as u64) as usize] }).collect();
        let text = String::from_utf8_lossy(&bytes);
        let mut fix = nmea::Fix::default();
        for l in text.split('\n') {
            fix.feed(l);
            let _ = Line::decode(l);
            let _ = tpms::parse(l);
        }
        let _ = fix.lines();
        let _ = nmea::count(&bytes);
        let _ = w1::parse(&text);
        let _ = Chip::Mpu6050.decode(&bytes);
        let _ = ident::rtc_kind(&bytes);
        let _ = ident::gpio_inputs(&text);
    }
}

/// BLE tyre-sensor advertisements come from anyone in radio range: random lengths and bytes, and a real advertisement
/// with bytes changed, never panic, and a reading that gets through is inside the sensor's physical range.
#[test]
fn ble_advertisements_never_panic() {
    use oneauto_sensors::ble;
    let mut x: u64 = 0xD1B5_4A32_D192_ED03;
    let mut next = || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    let addr = [0x38, 0x89, 0x00, 0x00, 0x11, 0x22];
    let good = ble::encode(addr, 1, 220.0, 31.5, 87, true);
    assert!(ble::parse(addr, &good).is_some());
    let mut accepted = 0;
    for round in 0..50_000 {
        let d: Vec<u8> = if round % 2 == 0 {
            let mut d = good.clone();
            for _ in 0..1 + next() % 4 {
                let i = (next() as usize) % d.len();
                d[i] = next() as u8;
            }
            if next() % 8 == 0 {
                d.truncate((next() as usize) % (ble::LEN + 3));
            }
            d
        } else {
            (0..(next() % 64) as usize).map(|_| next() as u8).collect()
        };
        if let Some(r) = ble::parse(addr, &d) {
            accepted += 1;
            assert!((0.0..=700.0).contains(&r.kpa) && (-40.0..=150.0).contains(&r.temp_c) && r.battery <= 100, "{r:?}");
            let _ = r.line();
            let _ = r.id();
        }
    }
    assert!(accepted > 0, "no mutation reached the reading's checks");
}
