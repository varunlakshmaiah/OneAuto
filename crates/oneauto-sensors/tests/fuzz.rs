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
