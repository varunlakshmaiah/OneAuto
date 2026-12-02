// SPDX-License-Identifier: GPL-3.0-or-later
//! Aircraft and vessels: readsb's JSON and AIS sentences made by hand (tests/fixtures/ais.py, its own encoder), into
//! the cache; random bytes never panic the parsers.

use std::time::{Duration, Instant};

use oneauto_radio::targets::{Ais, Cache, Kind, Target, aircraft, nmea_ok};

#[test]
fn readsb_s_aircraft_with_a_position() {
    let a = aircraft(include_bytes!("fixtures/aircraft.json"));
    let ids: Vec<&str> = a.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(ids, ["800abc", "800def"], "no position, a bad address, a bad latitude: left out");
    assert_eq!((a[0].name.as_str(), a[0].alt_ft, a[0].speed_kt, a[0].course), ("AIC101", Some(35000), Some(450.2), Some(270.1)));
    assert!(aircraft(b"{").is_empty() && aircraft(&vec![b' '; 2 << 20]).is_empty());
}

#[test]
fn ais_positions_with_their_names() {
    let mut ais = Ais::default();
    let got: Vec<Target> = include_str!("fixtures/ais.nmea").lines().filter_map(|l| ais.line(l)).collect();
    assert_eq!(got.len(), 3, "two type 1, one type 18; the bad checksum dropped: {got:?}");
    assert_eq!((got[0].id.as_str(), got[0].name.as_str()), ("419000123", ""), "before its name came");
    assert!((got[0].lat - 9.96667).abs() < 1e-4 && (got[0].lon - 76.24167).abs() < 1e-4, "{:?}", got[0]);
    assert_eq!((got[0].speed_kt, got[0].course), (Some(12.3), Some(87.5)));
    assert_eq!(got[1].name, "SAGAR DEEP", "type 5's name");
    assert_eq!((got[2].id.as_str(), got[2].speed_kt, got[2].course), ("419000456", Some(6.0), Some(180.0)));
    assert!(nmea_ok("!AIVDM,1,1,,A,16?Ug>h01sUM0KD5dwHSJwvt0000,0*2D") && !nmea_ok("!AIVDM,1,1,,A,16?Ug>h01sUM0KD5dwHSJwvt0000,0*00"));
    let mut c = Cache::default();
    let t0 = Instant::now();
    for t in got {
        c.insert(t, t0);
    }
    let l = c.list(t0 + Duration::from_secs(60));
    assert_eq!(l.len(), 2);
    assert!(l.iter().all(|(t, age)| t.kind == Kind::Vessel && *age == Duration::from_secs(60)));
    assert!(c.list(t0 + Duration::from_secs(300)).is_empty(), "five minutes old: gone");
}

#[test]
fn random_bytes_never_panic_the_parsers() {
    let mut x: u64 = 0x2545_F491_4F6C_DD1D;
    let mut ais = Ais::default();
    let alphabet = b"!AIVDM,12A*0123456789abcdefghijklmnopqrstuvwxyz:;<=>?@`'{}[]\"hex lat lon flight aircraft";
    for round in 0..20_000 {
        let len = (x % 150) as usize;
        let b: Vec<u8> = (0..len)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                if round % 2 == 0 { x as u8 } else { alphabet[(x % alphabet.len() as u64) as usize] }
            })
            .collect();
        let t = String::from_utf8_lossy(&b);
        let _ = ais.line(&t);
        let _ = aircraft(&b);
        let _ = Target::decode(&t);
    }
}
