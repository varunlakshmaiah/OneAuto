// SPDX-License-Identifier: GPL-3.0-or-later
//! The radio's inputs are untrusted (OneAuto's commands as the process reads them, the process's lines as OneAuto
//! reads them, anyone transmitting): random bytes never panic a parser.

use oneauto_radio::proto::{Cmd, Event};
use oneauto_radio::rds::{Demod, Groups};

pub fn bytes(seed: u64, alphabet: &[u8], rounds: usize, mut f: impl FnMut(&[u8])) {
    let mut x = seed | 1;
    let mut next = || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    for round in 0..rounds {
        let len = (next() % 300) as usize;
        let b: Vec<u8> = (0..len).map(|_| if round % 2 == 0 { next() as u8 } else { alphabet[(next() % alphabet.len() as u64) as usize] }).collect();
        f(&b);
    }
}

#[test]
fn random_bytes_never_panic() {
    let alphabet = b"source fm am gen nfm usb view spectrum off audible 1 0 gain ppm -98300000 sig rds ps rt pty ct pi found scanned spec noise cal mode tpms @radio active 0123456789abcdef. \n";
    bytes(0x9E37_79B9_7F4A_7C15, alphabet, 20_000, |b| {
        let text = String::from_utf8_lossy(b);
        for l in text.split('\n') {
            let _ = Cmd::decode(l);
            let _ = Event::decode(l);
        }
    });
}

/// Anyone can transmit: random bits never panic the group decoder, nor random samples the demodulator.
#[test]
fn random_rds_never_panics() {
    let mut g = Groups::default();
    let mut d = Demod::new();
    bytes(0x1234_5678_9ABC_DEF1, b"01", 2_000, |b| {
        for &x in b {
            g.push(x & 1 == 1);
            d.push(f32::from(x) / 128.0 - 1.0);
        }
    });
    let _ = (g.out.len(), d.take());
}

/// A deterministic generator for the mutation tests below.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }

    /// `good` with a few bit flips, byte overwrites, truncations, or an insert of a long run.
    fn mutate(&mut self, good: &[u8]) -> Vec<u8> {
        let mut v = good.to_vec();
        for _ in 0..=self.below(4) {
            if v.is_empty() {
                break;
            }
            let at = self.below(v.len());
            match self.below(5) {
                0 => v[at] ^= 1 << self.below(8),
                1 => v[at] = self.next() as u8,
                2 => v.truncate(at),
                3 => {
                    let (b, n) = (self.next() as u8, self.below(2000));
                    v.splice(at..at, std::iter::repeat_n(b, n));
                }
                _ => v[at] = [0x00, 0xFF, b'9', b'-', b' ', b'N', b'.'][self.below(7)],
            }
        }
        v
    }
}

/// APRS frames, valid and then bent: whatever comes out is a sane position with a printable symbol.
#[test]
fn mutated_aprs_frames_never_panic_or_say_nonsense() {
    use oneauto_radio::aprs::{ax25, parse};
    let goods = [
        ax25("N0CALL-9", "APRS", &["WIDE1-1"], b"=1259.50N/07716.20E>Bengaluru"),
        ax25("A1B", "APRS", &[], b"=/5L!!<*e7>7P["),
        ax25("MIC", "332UVT", &[], &[b'`', 40, 35, 102, 30, 30, 79, b'>', b'/']),
        ax25("N0CALL", "APRS", &[], b"@092345z4903.50N/07201.75W>088/036"),
    ];
    let mut r = Rng(0xA9F2_71C3_D00D_BEEF);
    for n in 0..20_000 {
        let m = r.mutate(&goods[n % goods.len()]);
        if let Some(s) = parse(&m) {
            assert!((-90.0..=90.0).contains(&s.lat) && (-180.0..=180.0).contains(&s.lon), "{s:?}");
            assert!(s.speed_kt.is_none_or(|v| (0.0..=2000.0).contains(&v)) && s.course.is_none_or(|v| (0.0..=360.0).contains(&v)), "{s:?}");
            assert!(s.symbol.0.is_ascii_graphic() && s.symbol.1.is_ascii_graphic(), "{s:?}");
            assert!(s.call.bytes().all(|b| b.is_ascii_graphic()));
        }
    }
}

/// Mic-E from the destination's digits alone: no latitude over 90 degrees or minutes over 59.
#[test]
fn mic_e_destinations_are_range_checked() {
    use oneauto_radio::aprs::{ax25, parse};
    let info = [b'`', 40, 35, 102, 30, 30, 79, b'>', b'/'];
    let mut r = Rng(0x5EED);
    let digits = b"0123456789ABCDEFGHIJKLPQRSTUVWXYZ";
    for _ in 0..20_000 {
        let d: String = (0..6).map(|_| digits[r.below(digits.len())] as char).collect();
        if let Some(s) = parse(&ax25("MIC", &d, &[], &info)) {
            assert!(s.lat.abs() <= 90.0, "{d}: {s:?}");
        }
    }
    // 61 minutes and 95 degrees, spelled out.
    assert_eq!(parse(&ax25("MIC", "339UVT", &[], &info)), None);
    assert_eq!(parse(&ax25("MIC", "952UVT", &[], &info)), None);
}

/// A symbol byte that is a space or a control is not a station.
#[test]
fn a_station_symbol_must_be_printable() {
    use oneauto_radio::aprs::{ax25, parse};
    assert!(parse(&ax25("A1B", "APRS", &[], b"=1259.50N/07716.20E>x")).is_some());
    for bad in [b' ', b'\n', 0x80, 0x1B] {
        let mut info = b"=1259.50N/07716.20E>x".to_vec();
        info[19] = bad;
        assert_eq!(parse(&ax25("A1B", "APRS", &[], &info)), None, "{bad:#x}");
        let mut info = b"=1259.50N/07716.20E>x".to_vec();
        info[9] = bad;
        assert_eq!(parse(&ax25("A1B", "APRS", &[], &info)), None, "{bad:#x}");
    }
}

/// A compressed position whose type byte says "altitude" has no course or speed.
#[test]
fn compressed_altitude_is_not_a_course() {
    use oneauto_radio::aprs::{ax25, parse};
    // The type byte `[` is 0x3B (GGA bits 10 at bits 3-4: 0b01011 -> 01); `S` (0x33 + ...) builds 0b10_xxx.
    let moving = parse(&ax25("A1B", "APRS", &[], b"=/5L!!<*e7>7P[")).unwrap();
    assert!(moving.course.is_some());
    // 33 + 0b10_000 (GGA) + 0b110 (current, 'Y' ...) = 33 + 16 = 49 = '1'.
    let alt = parse(&ax25("A1B", "APRS", &[], b"=/5L!!<*e7>7P1")).unwrap();
    assert_eq!((alt.course, alt.speed_kt), (None, None));
}

/// RS41 frames: the real encoder's frame bent, truncated, with bad parity. A position is never wrong in kind.
#[test]
fn mutated_rs41_frames_never_panic() {
    use oneauto_radio::sonde::{Fix, decode_frame, make_frame};
    let good = make_frame(&Fix { serial: "T1234567".into(), frame: 4242, lat: 13.0827, lon: 80.2707, alt_m: 12_345.0, climb: 5.0, sats: 9 });
    let mut r = Rng(0x0DD5_0DD5_1234_5678);
    for _ in 0..20_000 {
        let m = r.mutate(&good);
        if let Some(f) = decode_frame(&m) {
            assert!((-90.0..=90.0).contains(&f.lat) && (-180.0..=180.0).contains(&f.lon) && f.sats >= 4, "{f:?}");
        }
    }
    // Pure noise, and every length up to a frame.
    for n in 0..good.len() + 10 {
        let junk: Vec<u8> = (0..n).map(|_| r.next() as u8).collect();
        let _ = decode_frame(&junk);
    }
}

/// A frame whose position block checks out but reports no satellites is not a fix.
#[test]
fn a_sonde_fix_needs_satellites() {
    use oneauto_radio::sonde::{Fix, decode_frame, make_frame};
    let f = |sats| decode_frame(&make_frame(&Fix { serial: "T1234567".into(), frame: 1, lat: 13.0, lon: 80.0, alt_m: 9000.0, climb: 0.0, sats }));
    assert!(f(3).is_none() && f(0).is_none());
    assert!(f(4).is_some());
}

fn tle_checksum(l: &mut Vec<u8>) {
    l.truncate(68);
    while l.len() < 68 {
        l.push(b' ');
    }
    let s: u32 = l.iter().map(|&c| if c.is_ascii_digit() { u32::from(c - b'0') } else { u32::from(c == b'-') }).sum();
    l.push(b'0' + (s % 10) as u8);
}

/// TLE text: fields bent and the checksums made right again (so the numbers are reached), 20,000 times.
#[test]
fn mutated_tles_never_panic_and_propagate_finite() {
    use oneauto_radio::sat::parse_tles;
    let (l1, l2) = ("1 00005U 58002B   00179.78495062  .00000023  00000-0  28098-4 0  4753", "2 00005  34.2682 348.7242 1859667 331.7664  19.3264 10.82419157413667");
    let mut r = Rng(0x7E1E_7E1E_0042_0042);
    for n in 0..20_000 {
        let (mut a, mut b) = (l1.as_bytes().to_vec(), l2.as_bytes().to_vec());
        for _ in 0..=r.below(3) {
            let (line, at) = if r.below(2) == 0 { (&mut a, r.below(68)) } else { (&mut b, r.below(68)) };
            line[at] = if n % 3 == 0 { b"NaInf+-.e9 0"[r.below(12)] } else { b"0123456789 -+."[r.below(14)] };
        }
        tle_checksum(&mut a);
        tle_checksum(&mut b);
        let text = format!("NAME\n{}\n{}\n", String::from_utf8_lossy(&a), String::from_utf8_lossy(&b));
        for s in parse_tles(&text) {
            for t in [0.0, 90.0, 1440.0, -1440.0, 100_000.0] {
                if let Some((p, v)) = s.propagate(t) {
                    assert!(p.iter().chain(&v).all(|x| x.is_finite()), "{text} {t}");
                }
            }
        }
    }
    // Truncations, huge files, and a count far over the cap.
    let both = format!("{l1}\n{l2}");
    for n in 0..=both.len() {
        let _ = parse_tles(&both[..n]);
    }
    let big = format!("{l1}\n{l2}\n").repeat(5000);
    assert!(parse_tles(&big).len() <= oneauto_radio::sat::MAX_SATS);
    assert!(parse_tles(&"x".repeat(1 << 20)).is_empty());
}

/// NaN and infinity pass every range comparison: they are refused outright.
#[test]
fn non_finite_elements_are_refused() {
    use oneauto_radio::sat::Sat;
    let ok = |b: f64, i: f64, e: f64, n: f64| Sat::new("X", 1, 2_460_000.5, b, i, 10.0, e, 20.0, 30.0, n);
    assert!(ok(1e-4, 51.6, 0.001, 15.5).is_some());
    for (b, i, e, n) in [(f64::NAN, 51.6, 0.001, 15.5), (1e-4, f64::NAN, 0.001, 15.5), (1e-4, 51.6, 0.001, f64::NAN), (1e-4, 51.6, 0.001, f64::INFINITY), (f64::INFINITY, 51.6, 0.001, 15.5)] {
        assert!(ok(b, i, e, n).is_none(), "{b} {i} {e} {n}");
    }
}

/// The same satellite in two files is one, the newer set; stale sets go.
#[test]
fn prune_dedupes_and_drops_stale_elements() {
    use oneauto_radio::sat::{Sat, jd_of_unix, prune};
    let now = 1_764_000_000.0;
    let mk = |norad, age_days: f64| Sat::new("S", norad, jd_of_unix(now) - age_days, 1e-4, 51.6, 10.0, 0.001, 20.0, 30.0, 15.5).unwrap();
    let kept = prune(vec![mk(1, 10.0), mk(1, 2.0), mk(2, 31.0), mk(3, 29.0), mk(1, 5.0)], now);
    let ids: Vec<(u32, i64)> = kept.iter().map(|s| (s.norad, (jd_of_unix(now) - s.epoch).round() as i64)).collect();
    assert_eq!(ids, [(1, 2), (3, 29)]);
}
