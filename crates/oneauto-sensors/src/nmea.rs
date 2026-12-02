// SPDX-License-Identifier: GPL-3.0-or-later
//! GNSS over NMEA 0183 (a u-blox NEO-M8N/M9N on a UART, or a USB receiver): GGA and RMC from any talker (GP, GN,
//! GL, GA, BD), checksum required. The receiver is untrusted input: a sentence is at most `MAX` bytes and anything
//! malformed is skipped, never a panic (tests/fuzz.rs).

use crate::chan::{Chan, Line};

pub const MAX: usize = 96;
/// The rates a receiver is tried at, most common first.
pub const BAUDS: [u32; 3] = [9600, 38400, 115200];

/// What the sentences so far say.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Fix {
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    pub alt: Option<f64>,
    pub speed_kph: Option<f64>,
    pub heading: Option<f64>,
    /// GGA's quality: 0 none, 1 GPS, 2 DGPS, 4/5 RTK, 6 dead reckoning.
    pub quality: u8,
    pub sats: u8,
    /// RMC's date and time, as Unix seconds, while its status is A (valid).
    pub utc: Option<f64>,
}

impl Fix {
    /// Good enough to set the clock from and to time laps with: a real fix (not dead reckoning) from 4 satellites.
    pub fn good(&self) -> bool {
        matches!(self.quality, 1 | 2 | 4 | 5) && self.sats >= 4 && self.utc.is_some()
    }

    /// The channels this fix fills.
    pub fn lines(&self) -> Vec<Line> {
        let mut v = vec![Line::Value(Chan::Fix, self.quality as f64), Line::Value(Chan::Sats, self.sats as f64)];
        if self.quality == 0 {
            return v;
        }
        for (c, x) in [(Chan::Lat, self.lat), (Chan::Lon, self.lon), (Chan::Alt, self.alt), (Chan::PosSpeed, self.speed_kph), (Chan::Heading, self.heading), (Chan::TimeUtc, self.utc)] {
            if let Some(x) = x {
                v.push(Line::Value(c, x));
            }
        }
        v
    }
}

/// The sentence's fields if its checksum is right: `$GNGGA,...*hh`.
pub fn fields(s: &str) -> Option<Vec<&str>> {
    let s = s.trim_end_matches(['\r', '\n']);
    if s.len() > MAX || !s.is_ascii() {
        return None;
    }
    let (body, sum) = s.strip_prefix('$')?.rsplit_once('*')?;
    let want = u8::from_str_radix(sum, 16).ok().filter(|_| sum.len() == 2)?;
    (body.bytes().fold(0u8, |a, b| a ^ b) == want).then(|| body.split(',').collect())
}

/// ddmm.mmmm and a hemisphere to degrees.
fn coord(v: &str, hemi: &str, deg_digits: usize) -> Option<f64> {
    if v.len() < deg_digits + 2 || !v.is_char_boundary(deg_digits) {
        return None;
    }
    let d: f64 = v[..deg_digits].parse().ok()?;
    let m: f64 = v[deg_digits..].parse().ok()?;
    if !(0.0..60.0).contains(&m) {
        return None;
    }
    let x = d + m / 60.0;
    match hemi {
        "N" | "E" => Some(x),
        "S" | "W" => Some(-x),
        _ => None,
    }
    .filter(|x| x.abs() <= if deg_digits == 2 { 90.0 } else { 180.0 })
}

/// Days from 1970-01-01 to a civil date (Howard Hinnant's algorithm).
fn days(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

/// RMC's hhmmss.ss and ddmmyy as Unix seconds (years 2000-2099).
fn utc(time: &str, date: &str) -> Option<f64> {
    let n = |s: &str| s.parse::<i64>().ok();
    if time.len() < 6 || date.len() != 6 || !time.is_char_boundary(6) || !date.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (h, mi, s) = (n(&time[0..2])?, n(&time[2..4])?, time[4..].parse::<f64>().ok()?);
    let (d, mo, y) = (n(&date[0..2])?, n(&date[2..4])?, n(&date[4..6])?);
    if h > 23 || mi > 59 || !(0.0..61.0).contains(&s) || !(1..=31).contains(&d) || !(1..=12).contains(&mo) {
        return None;
    }
    Some((days(2000 + y, mo, d) * 86_400 + h * 3600 + mi * 60) as f64 + s)
}

impl Fix {
    /// Takes one sentence; true if it was a GGA or RMC that changed the fix.
    pub fn feed(&mut self, sentence: &str) -> bool {
        let Some(f) = fields(sentence) else { return false };
        let kind = f[0].get(2..).unwrap_or("");
        let get = |i: usize| f.get(i).copied().unwrap_or("");
        match kind {
            "GGA" if f.len() >= 10 => {
                self.quality = get(6).parse().unwrap_or(0);
                self.sats = get(7).parse::<u8>().unwrap_or(0);
                if self.quality > 0 {
                    self.lat = coord(get(2), get(3), 2);
                    self.lon = coord(get(4), get(5), 3);
                    self.alt = get(9).parse().ok().filter(|a: &f64| a.is_finite() && a.abs() < 20_000.0);
                }
                true
            }
            "RMC" if f.len() >= 10 => {
                let valid = get(2) == "A";
                self.utc = if valid { utc(get(1), get(9)) } else { None };
                if valid {
                    self.speed_kph = get(7).parse::<f64>().ok().filter(|v| v.is_finite() && (0.0..1000.0).contains(v)).map(|kn| kn * 1.852);
                    self.heading = get(8).parse::<f64>().ok().filter(|h| (0.0..=360.0).contains(h));
                }
                true
            }
            _ => false,
        }
    }
}

/// How many good sentences `bytes` holds: the baud probe takes the rate where this is 2 or more.
pub fn count(bytes: &[u8]) -> usize {
    bytes.split(|&b| b == b'\n').filter(|l| std::str::from_utf8(l).ok().and_then(fields).is_some()).count()
}

/// UBX-CFG-RATE: a u-blox receiver to `ms` between fixes (100: 10 Hz). Sent only at 38400 baud or more, where ten
/// fixes a second fit; other receivers ignore it.
pub fn ubx_rate(ms: u16) -> Vec<u8> {
    let mut m = vec![0xB5, 0x62, 0x06, 0x08, 6, 0, ms as u8, (ms >> 8) as u8, 1, 0, 1, 0];
    let (mut a, mut b) = (0u8, 0u8);
    for &x in &m[2..] {
        a = a.wrapping_add(x);
        b = b.wrapping_add(a);
    }
    m.extend([a, b]);
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recorded_sentences_make_a_fix() {
        let mut f = Fix::default();
        for l in include_str!("../tests/fixtures/neo-m8n.nmea").lines() {
            f.feed(l);
        }
        assert_eq!((f.quality, f.sats), (1, 9));
        assert!((f.lat.unwrap() - 1.006_366).abs() < 1e-5, "{:?}", f.lat);
        assert!((f.lon.unwrap() - 1.002_633).abs() < 1e-5, "{:?}", f.lon);
        assert_eq!(f.alt, Some(912.4));
        assert!((f.speed_kph.unwrap() - 41.3 * 1.852).abs() < 1e-9);
        assert_eq!(f.heading, Some(87.6));
        // 2026-12-01 10:15:42.00 UTC.
        assert_eq!(f.utc, Some(1_796_120_142.0));
        assert!(f.good());
        assert!(f.lines().contains(&Line::Value(Chan::Sats, 9.0)));
    }

    #[test]
    fn bad_checksums_and_no_fix_are_kept_out() {
        let mut f = Fix::default();
        assert!(!f.feed("$GNGGA,101542.00,0100.38196,N,00100.15800,E,1,09,0.9,912.4,M,-86.3,M,,*00"));
        assert!(f.feed("$GPGGA,101542.00,,,,,0,00,99.99,,,,,,*65"));
        assert_eq!((f.quality, f.lat), (0, None));
        assert!(!f.good());
        assert_eq!(f.lines().len(), 2, "no fix: only the quality and the satellites");
        assert!(f.feed("$GNRMC,101542.00,V,,,,,,,011226,,,N*66"));
        assert_eq!(f.utc, None, "status V: no time");
    }

    #[test]
    fn baud_probe_counts_and_ubx_checksum() {
        let text = include_bytes!("../tests/fixtures/neo-m8n.nmea");
        assert!(count(text) >= 4);
        assert_eq!(count(&[0x55; 300]), 0);
        // u-blox's own example: 10 Hz is B5 62 06 08 06 00 64 00 01 00 01 00 7A 12.
        assert_eq!(ubx_rate(100), [0xB5, 0x62, 0x06, 0x08, 0x06, 0x00, 0x64, 0x00, 0x01, 0x00, 0x01, 0x00, 0x7A, 0x12]);
        assert_eq!(days(1970, 1, 1), 0);
        assert_eq!(days(2000, 3, 1), 11_017);
    }
}
