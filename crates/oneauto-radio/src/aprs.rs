// SPDX-License-Identifier: GPL-3.0-or-later
//! APRS (docs/design/radio-hobby.md): Bell 202 AFSK at 1200 baud (1200 Hz mark, 2200 Hz space) in a narrow-FM channel,
//! HDLC framing, AX.25 UI frames, and the APRS position reports in them (plain, compressed and Mic-E).
//!
//! - [`Afsk`]: 48 kHz audio to bits (tone correlators over one bit, a clock that follows the transitions).
//! - [`Hdlc`]: bits to frames (flags, bit unstuffing, the CRC-16 FCS); frames are at most `MAX_FRAME` bytes.
//! - [`parse`]: an AX.25 frame to a [`Station`]: the call sign, the position, the symbol, the comment.
//!
//! All of it takes air as hostile: bounded lengths, every number range-checked, nothing indexes unchecked.

use std::f32::consts::TAU;

pub const RATE: usize = 48_000;
const BIT: usize = RATE / 1200;
pub const MAX_FRAME: usize = 330;

/// The regional channels (the frequency is a setting; the preset only fills it in).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Region {
    /// India and the ISS: 145.825 MHz (the ISS digipeater, heard worldwide).
    Iss,
    Americas,
    Europe,
    Australia,
    Japan,
}

impl Region {
    pub const ALL: [Region; 5] = [Region::Iss, Region::Americas, Region::Europe, Region::Australia, Region::Japan];
    pub fn hz(self) -> u32 {
        match self {
            Region::Iss => 145_825_000,
            Region::Americas => 144_390_000,
            Region::Europe => 144_800_000,
            Region::Australia => 145_175_000,
            Region::Japan => 144_640_000,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Region::Iss => "ISS / India",
            Region::Americas => "Americas",
            Region::Europe => "Europe, Africa",
            Region::Australia => "Australia",
            Region::Japan => "Japan",
        }
    }
    pub fn next(self) -> Region {
        Region::ALL[(Region::ALL.iter().position(|r| *r == self).unwrap_or(0) + 1) % Region::ALL.len()]
    }
    /// The preset a stored frequency is (or the ISS's).
    pub fn of(hz: u32) -> Region {
        Region::ALL.into_iter().find(|r| r.hz() == hz).unwrap_or(Region::Iss)
    }
}

/// One tone's correlator over a bit: a running sum of the products with a quadrature pair.
struct Tone {
    c: Vec<f32>,
    s: Vec<f32>,
    ic: [f32; BIT],
    is: [f32; BIT],
    sum_c: f32,
    sum_s: f32,
}

impl Tone {
    fn new(hz: f32) -> Tone {
        let (c, s): (Vec<f32>, Vec<f32>) = (0..BIT * 40).map(|n| ((TAU * hz * n as f32 / RATE as f32).cos(), (TAU * hz * n as f32 / RATE as f32).sin())).unzip();
        Tone { c, s, ic: [0.0; BIT], is: [0.0; BIT], sum_c: 0.0, sum_s: 0.0 }
    }
    fn push(&mut self, n: usize, x: f32) -> f32 {
        // 1200 and 2200 Hz both repeat every 40 samples' multiple: BIT*40 samples is a whole number of cycles of each.
        let k = n % (BIT * 40);
        let (pc, ps) = (x * self.c[k], x * self.s[k]);
        let i = n % BIT;
        self.sum_c += pc - self.ic[i];
        self.sum_s += ps - self.is[i];
        (self.ic[i], self.is[i]) = (pc, ps);
        self.sum_c * self.sum_c + self.sum_s * self.sum_s
    }
}

/// Audio samples to HDLC bits (NRZI decoded).
pub struct Afsk {
    mark: Tone,
    space: Tone,
    n: usize,
    prev: bool,
    last: bool,
    clock: f32,
}

impl Default for Afsk {
    fn default() -> Self {
        Afsk { mark: Tone::new(1200.0), space: Tone::new(2200.0), n: 0, prev: false, last: false, clock: 0.0 }
    }
}

impl Afsk {
    /// One audio sample; a bit when the clock says so.
    pub fn push(&mut self, x: f32) -> Option<bool> {
        let (m, s) = (self.mark.push(self.n, x), self.space.push(self.n, x));
        self.n = self.n.wrapping_add(1);
        let tone = m > s;
        let t = BIT as f32;
        // The clock: transitions belong at 0 (mod a bit); the bit is read half a bit later.
        if tone != self.last {
            let err = if self.clock < t / 2.0 { self.clock } else { self.clock - t };
            self.clock -= 0.25 * err;
            self.last = tone;
        }
        let before = self.clock;
        self.clock += 1.0;
        let mut out = None;
        if before < t / 2.0 && self.clock >= t / 2.0 {
            // NRZI: no change is a 1.
            out = Some(tone == self.prev);
            self.prev = tone;
        }
        if self.clock >= t {
            self.clock -= t;
        }
        out
    }
}

/// X.25's FCS: CRC-16, reflected 0x8408, init 0xFFFF, inverted at the end.
pub fn fcs(d: &[u8]) -> u16 {
    let mut c = 0xFFFFu16;
    for &b in d {
        c ^= u16::from(b);
        for _ in 0..8 {
            c = if c & 1 != 0 { (c >> 1) ^ 0x8408 } else { c >> 1 };
        }
    }
    !c
}

/// Bits to frames.
#[derive(Default)]
pub struct Hdlc {
    bits: Vec<bool>,
    ones: u32,
    open: bool,
    /// Frames of the right shape closed by a flag whose check sequence was wrong.
    pub bad: u32,
}

impl Hdlc {
    /// One bit; a frame (FCS checked and removed) when a closing flag completes a good one.
    pub fn push(&mut self, bit: bool) -> Option<Vec<u8>> {
        if bit {
            self.ones += 1;
            if self.ones >= 7 {
                self.bits.clear();
                self.open = false;
                return None;
            }
            if self.open {
                self.bits.push(true);
                if self.bits.len() > MAX_FRAME * 8 {
                    self.bits.clear();
                self.open = false;
                }
            }
            return None;
        }
        let ones = std::mem::take(&mut self.ones);
        match ones {
            6 => {
                // A flag: what came before it (minus the flag's own leading 0 and six 1s) is a frame.
                let n = self.bits.len().saturating_sub(7);
                let frame = (self.open && n.is_multiple_of(8) && n >= 8 * 17).then(|| {
                    let bytes: Vec<u8> = self.bits[..n].chunks(8).map(|c| c.iter().enumerate().fold(0u8, |a, (i, &b)| a | (u8::from(b) << i))).collect();
                    bytes
                });
                self.bits.clear();
                self.open = true;
                let f = frame?;
                let (body, sum) = f.split_at(f.len() - 2);
                let good = u16::from_le_bytes([sum[0], sum[1]]) == fcs(body);
                self.bad += u32::from(!good);
                good.then(|| body.to_vec())
            }
            5 => None, // a stuffed 0
            _ => {
                if self.open {
                    self.bits.push(false);
                }
                None
            }
        }
    }
}

/// A station heard.
#[derive(Clone, Debug, PartialEq)]
pub struct Station {
    /// `CALL-SSID` (the SSID left out when 0).
    pub call: String,
    pub lat: f64,
    pub lon: f64,
    pub symbol: (char, char),
    pub course: Option<f32>,
    pub speed_kt: Option<f32>,
    pub comment: String,
}

fn call(a: &[u8]) -> Option<String> {
    let name: String = a.get(..6)?.iter().map(|b| (b >> 1) as char).collect::<String>().trim_end().to_string();
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    let ssid = (a.get(6)? >> 1) & 0x0F;
    Some(if ssid == 0 { name } else { format!("{name}-{ssid}") })
}

fn text(b: &[u8], max: usize) -> String {
    b.iter().take(max).map(|&c| if (0x20..0x7f).contains(&c) { c as char } else { ' ' }).collect::<String>().trim().to_string()
}

fn digits(b: &[u8]) -> Option<f64> {
    let s = std::str::from_utf8(b).ok()?;
    s.bytes().all(|c| c.is_ascii_digit() || c == b'.' || c == b' ').then_some(())?;
    s.replace(' ', "0").parse().ok()
}

/// `ddmm.hhN`
fn plain_lat(b: &[u8]) -> Option<f64> {
    let (d, m) = (digits(b.get(..2)?)?, digits(b.get(2..7)?)?);
    let v = d + m / 60.0;
    let v = match b.get(7)? {
        b'N' => v,
        b'S' => -v,
        _ => return None,
    };
    (v.abs() <= 90.0 && m < 60.0).then_some(v)
}

/// `dddmm.hhE`
fn plain_lon(b: &[u8]) -> Option<f64> {
    let (d, m) = (digits(b.get(..3)?)?, digits(b.get(3..8)?)?);
    let v = d + m / 60.0;
    let v = match b.get(8)? {
        b'E' => v,
        b'W' => -v,
        _ => return None,
    };
    (v.abs() <= 180.0 && m < 60.0).then_some(v)
}

/// A symbol table or code byte: printable and not a space (it ends up in a protocol line and on the map).
fn graphic(c: u8) -> bool {
    (b'!'..=b'~').contains(&c)
}

fn base91(b: &[u8]) -> Option<f64> {
    b.iter().try_fold(0f64, |a, &c| (33..=123).contains(&c).then(|| a * 91.0 + f64::from(c - 33)))
}

/// The information field's position (the data type decides the layout).
/// Latitude, longitude, symbol, course, speed and where the comment starts.
type Pos = (f64, f64, (char, char), Option<f32>, Option<f32>, usize);

fn position(info: &[u8], dest: &[u8]) -> Option<Pos> {
    let t = *info.first()?;
    match t {
        b'!' | b'=' | b'/' | b'@' => {
            let at = if t == b'/' || t == b'@' { 8 } else { 1 };
            let p = info.get(at..)?;
            if p.first().is_some_and(u8::is_ascii_digit) {
                // lat(8) table(1) lon(9) code(1)
                let (lat, lon) = (plain_lat(p)?, plain_lon(p.get(9..)?)?);
                let (tab, code) = (*p.get(8)?, *p.get(18)?);
                (graphic(tab) && graphic(code)).then_some(())?;
                let (mut course, mut speed, mut used) = (None, None, at + 19);
                // The course/speed extension `ccc/sss` of a moving station.
                if let Some(e) = p.get(19..26)
                    && e[3] == b'/'
                    && let (Some(c), Some(s)) = (digits(&e[..3]), digits(&e[4..]))
                {
                    (course, speed, used) = ((c <= 360.0).then_some(c as f32), Some(s as f32), at + 26);
                }
                Some((lat, lon, (tab as char, code as char), course, speed, used))
            } else {
                // Compressed: table, 4 + 4 base-91 digits, code, 2 for course/speed, a type byte.
                let (tab, y, x, code) = (*p.first()?, base91(p.get(1..5)?)?, base91(p.get(5..9)?)?, *p.get(9)?);
                let (lat, lon) = (90.0 - y / 380_926.0, -180.0 + x / 190_463.0);
                (graphic(tab) && graphic(code)).then_some(())?;
                let (mut course, mut speed) = (None, None);
                // The compression-type byte: with the GGA source bits (10) the two bytes are the altitude, not
                // a course and speed.
                let altitude = p.get(12).is_some_and(|t| (33..=123).contains(t) && ((t - 33) >> 3) & 3 == 2);
                if let (Some(&c), Some(&s)) = (p.get(10), p.get(11))
                    && !altitude
                    && c != b' '
                    && (33..=123).contains(&c)
                    && (33..=123).contains(&s)
                    && c < b'!' + 90
                {
                    course = Some(f32::from(c - 33) * 4.0);
                    speed = Some((1.08f32.powi(i32::from(s) - 33) - 1.0).min(1000.0));
                }
                ((-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lon)).then_some((lat, lon, (tab as char, code as char), course, speed, at + 13))
            }
        }
        b'`' | b'\'' => {
            // Mic-E: the latitude is in the destination address.
            let d = dest.get(..6)?;
            let dig = |c: u8| match c {
                b'0'..=b'9' => Some(c - b'0'),
                b'A'..=b'J' => Some(c - b'A'),
                b'P'..=b'Y' => Some(c - b'P'),
                b'K' | b'L' | b'Z' => Some(0),
                _ => None,
            };
            let v: Vec<u8> = d.iter().map(|&c| dig(c)).collect::<Option<_>>()?;
            // Degrees up to 90 and minutes under 60: the digits of a hostile destination can say more.
            if v[0] * 10 + v[1] > 90 || v[2] * 10 + v[3] >= 60 {
                return None;
            }
            let lat = f64::from(v[0]) * 10.0 + f64::from(v[1]) + (f64::from(v[2]) * 10.0 + f64::from(v[3]) + (f64::from(v[4]) * 10.0 + f64::from(v[5])) / 100.0) / 60.0;
            if lat > 90.0 {
                return None; // 90 degrees and some minutes
            }
            let lat = if d[3] >= b'P' { lat } else { -lat };
            let b = info.get(1..9)?;
            let mut deg = i32::from(b[0]) - 28 + if d[4] >= b'P' { 100 } else { 0 };
            if (180..=189).contains(&deg) {
                deg -= 80;
            } else if (190..=199).contains(&deg) {
                deg -= 190;
            }
            let mut min = i32::from(b[1]) - 28;
            if min >= 60 {
                min -= 60;
            }
            let hun = i32::from(b[2]) - 28;
            let lon = f64::from(deg) + (f64::from(min) + f64::from(hun) / 100.0) / 60.0;
            let lon = if d[5] >= b'P' { -lon } else { lon };
            let mut sp = (i32::from(b[3]) - 28) * 10 + (i32::from(b[4]) - 28) / 10;
            let mut cse = ((i32::from(b[4]) - 28) % 10) * 100 + (i32::from(b[5]) - 28);
            if sp >= 800 {
                sp -= 800;
            }
            if cse >= 400 {
                cse -= 400;
            }
            let ok = (0..=180).contains(&deg) && lon.abs() <= 180.0 && (0..60).contains(&min) && (0..100).contains(&hun) && (0..=360).contains(&cse) && (0..=2000).contains(&sp) && graphic(b[6]) && graphic(b[7]);
            ok.then_some((lat, lon, (b[7] as char, b[6] as char), (cse > 0).then_some(cse as f32), Some(sp as f32), 9))
        }
        _ => None,
    }
}

/// An AX.25 UI frame (FCS already removed) to a station with a position, or nothing.
pub fn parse(f: &[u8]) -> Option<Station> {
    if !(18..=MAX_FRAME).contains(&f.len()) {
        return None;
    }
    let dest = f.get(..7)?;
    let src = f.get(7..14)?;
    let mut at = 14;
    // The digipeaters, up to 8, until an address whose last bit ends the list.
    let mut end = src[6] & 1 == 1;
    let mut n = 0;
    while !end {
        let a = f.get(at..at + 7)?;
        call(a)?;
        end = a[6] & 1 == 1;
        at += 7;
        n += 1;
        if n > 8 {
            return None;
        }
    }
    if f.get(at)? & 0xEF != 0x03 || *f.get(at + 1)? != 0xF0 {
        return None;
    }
    let info = f.get(at + 2..)?;
    let dest_text: Vec<u8> = dest.get(..6)?.iter().map(|b| b >> 1).collect();
    let (lat, lon, symbol, course, speed_kt, used) = position(info, &dest_text)?;
    Some(Station { call: call(src)?, lat, lon, symbol, course, speed_kt, comment: text(info.get(used..).unwrap_or(&[]), 43) })
}

/// The frames from audio, end to end: the stations heard.
#[derive(Default)]
pub struct AprsRx {
    afsk: Afsk,
    hdlc: Hdlc,
    /// Frames with a good FCS (positions or not), for the status line.
    pub frames: u32,
}

impl AprsRx {
    /// Frames that ended in a flag, whether their check sequence was right or not.
    pub fn heard(&self) -> u32 {
        self.frames + self.hdlc.bad
    }
}

impl AprsRx {
    pub fn push(&mut self, x: f32, out: &mut Vec<Station>) {
        if let Some(bit) = self.afsk.push(x)
            && let Some(f) = self.hdlc.push(bit)
        {
            self.frames += 1;
            out.extend(parse(&f));
        }
    }
}

// --- the transmitter (the tests' and the simulator's) ---

fn addr(call: &str, last: bool) -> [u8; 7] {
    let (name, ssid) = call.split_once('-').map_or((call, 0), |(n, s)| (n, s.parse::<u8>().unwrap_or(0)));
    let mut a = [b' ' << 1; 7];
    for (i, c) in name.bytes().take(6).enumerate() {
        a[i] = c << 1;
    }
    a[6] = 0x60 | ((ssid & 0xF) << 1) | u8::from(last);
    a
}

/// A UI frame from `src` to `dest` through `via`, with `info`.
pub fn ax25(src: &str, dest: &str, via: &[&str], info: &[u8]) -> Vec<u8> {
    let mut f = Vec::new();
    f.extend(addr(dest, false));
    f.extend(addr(src, via.is_empty()));
    for (i, v) in via.iter().enumerate() {
        f.extend(addr(v, i + 1 == via.len()));
    }
    f.extend([0x03, 0xF0]);
    f.extend(info);
    f
}

/// The frame as AFSK audio at 48 kHz: `flags` opening flags, bit stuffing, NRZI, the FCS, a closing flag.
pub fn modulate(frame: &[u8], flags: usize) -> Vec<f32> {
    afsk(&hdlc_bits(frame, flags, fcs(frame)))
}

/// The frame as HDLC bits with the given check sequence (a wrong one makes a bad frame for the tests).
fn hdlc_bits(frame: &[u8], flags: usize, sum: u16) -> Vec<bool> {
    let mut bits: Vec<bool> = Vec::new();
    let flag = |b: &mut Vec<bool>| b.extend((0..8).map(|i| (0x7Eu8 >> i) & 1 == 1));
    for _ in 0..flags {
        flag(&mut bits);
    }
    let sum = sum.to_le_bytes();
    let mut ones = 0;
    for &byte in frame.iter().chain(sum.iter()) {
        for i in 0..8 {
            let b = (byte >> i) & 1 == 1;
            bits.push(b);
            ones = if b { ones + 1 } else { 0 };
            if ones == 5 {
                bits.push(false);
                ones = 0;
            }
        }
    }
    flag(&mut bits);
    flag(&mut bits);
    bits
}

fn afsk(bits: &[bool]) -> Vec<f32> {
    let (mut phase, mut tone) = (0f32, true);
    let mut out = Vec::with_capacity(bits.len() * BIT);
    for &b in bits {
        if !b {
            tone = !tone;
        }
        let hz = if tone { 1200.0 } else { 2200.0 };
        for _ in 0..BIT {
            phase = (phase + TAU * hz / RATE as f32) % TAU;
            out.push(phase.sin());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn heard(audio: &[f32]) -> Vec<Station> {
        let (mut rx, mut out) = (AprsRx::default(), Vec::new());
        for &x in audio {
            rx.push(x, &mut out);
        }
        out
    }

    #[test]
    fn the_fcs_matches_the_standard_check_value() {
        // CRC-16/X-25 of "123456789" is 0x906E.
        assert_eq!(fcs(b"123456789"), 0x906E);
    }

    #[test]
    fn a_plain_position_report_goes_through_the_air() {
        let f = ax25("VU2ABC-9", "APRS", &["WIDE1-1", "WIDE2-1"], b"!4903.50N/07201.75W>Test 73");
        let mut audio = vec![0.0; 777];
        audio.extend(modulate(&f, 30));
        audio.extend(vec![0.0; 2000]);
        let s = heard(&audio);
        assert_eq!(s.len(), 1, "{s:?}");
        assert_eq!(s[0].call, "VU2ABC-9");
        assert!((s[0].lat - 49.058_333).abs() < 1e-4 && (s[0].lon + 72.029_166).abs() < 1e-4, "{:?}", s[0]);
        assert_eq!((s[0].symbol, s[0].comment.as_str()), (('/', '>'), "Test 73"));
    }

    #[test]
    fn tolerates_noise_and_a_slow_clock() {
        let f = ax25("N0CALL", "APRS", &[], b"=1259.50N/07716.20E-Bengaluru");
        let mut audio = modulate(&f, 40);
        // 1.5% fast: resample by dropping every 67th sample; plus noise and a quiet 0.3 level.
        let mut seed = 7u32;
        let mut noise = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5
        };
        audio = audio.iter().enumerate().filter(|(i, _)| i % 67 != 0).map(|(_, &x)| x * 0.3 + 0.12 * noise()).collect();
        let s = heard(&audio);
        assert_eq!(s.len(), 1, "{s:?}");
        assert!((s[0].lat - 12.991_666).abs() < 1e-4 && (s[0].lon - 77.27).abs() < 1e-3);
    }

    #[test]
    fn a_bad_check_sequence_is_heard_but_not_ok() {
        let f = ax25("N0CALL", "APRS", &[], b"=1259.50N/07716.20E>x");
        let mut h = Hdlc::default();
        let good = hdlc_bits(&f, 3, fcs(&f)).into_iter().filter_map(|b| h.push(b)).count();
        let bad = hdlc_bits(&f, 3, fcs(&f) ^ 1).into_iter().filter_map(|b| h.push(b)).count();
        assert_eq!((good, bad, h.bad), (1, 0, 1));
    }

    #[test]
    fn compressed_and_mic_e_positions() {
        // The APRS spec's compressed example: /5L!!<*e7> sT : 49.5 N, 72.75 W.
        let f = ax25("A1B", "APRS", &[], b"=/5L!!<*e7>7P[");
        let s = parse(&f).expect("compressed");
        assert!((s.lat - 49.5).abs() < 1e-3 && (s.lon + 72.75).abs() < 1e-3, "{s:?}");
        // Mic-E: 33 deg 25.64 N, 112 deg 07.74 W, 20 kn, course 251, built by the spec's encoding: dest digits 3,3,2 then
        // U (5, north), V (6, longitude +100), T (4, west).
        let d = "332UVT";
        let info = [b'`', 12 + 28, 7 + 28, 74 + 28, 2 + 28, 2 + 28, 51 + 28, b'>', b'/'];
        let mut f = ax25("MIC", d, &[], &info);
        let s = parse(&f).expect("mic-e");
        assert!((s.lat - (33.0 + 25.64 / 60.0)).abs() < 1e-4, "{s:?}");
        assert!((s.lon + (112.0 + 7.74 / 60.0)).abs() < 1e-4, "{s:?}");
        assert_eq!(s.speed_kt, Some(20.0));
        assert_eq!(s.course, Some(251.0));
        f.truncate(16);
        assert_eq!(parse(&f), None);
    }

    #[test]
    fn hostile_input_never_panics_and_gives_nothing_wrong() {
        let mut seed = 99u32;
        let mut next = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 16) as u8
        };
        for n in 0..3000 {
            let len = (n % 400) as usize;
            let junk: Vec<u8> = (0..len).map(|_| next()).collect();
            let _ = parse(&junk);
            // A well-formed header with junk information.
            let mut f = ax25("N0CALL", "APRS", &[], &junk);
            if let Some(s) = parse(&f) {
                assert!((-90.0..=90.0).contains(&s.lat) && (-180.0..=180.0).contains(&s.lon));
            }
            f.truncate(n as usize % 30);
            let _ = parse(&f);
        }
        // Bits: a long run of ones, and flags with no end.
        let mut h = Hdlc::default();
        for i in 0..100_000 {
            let _ = h.push(i % 11 != 0);
        }
        assert!(h.bits.len() <= MAX_FRAME * 8 + 8);
        // Audio noise gives no station.
        let noise: Vec<f32> = (0..200_000).map(|_| f32::from(next()) / 128.0 - 1.0).collect();
        assert!(heard(&noise).is_empty());
        // A frame with a bad FCS is dropped.
        let f = ax25("N0CALL", "APRS", &[], b"!4903.50N/07201.75W>x");
        assert_eq!(heard(&afsk(&hdlc_bits(&f, 20, fcs(&f)))).len(), 1);
        assert!(heard(&afsk(&hdlc_bits(&f, 20, fcs(&f) ^ 1))).is_empty());
        // A call sign with junk characters and out-of-range numbers.
        assert_eq!(parse(&ax25("N0CALL", "APRS", &[], b"!9999.99N/07201.75W>")), None);
        assert_eq!(parse(&ax25("N0CALL", "APRS", &[], b"!4903.50X/07201.75W>")), None);
        assert_eq!(parse(&ax25("N0CALL", "APRS", &[], b"")), None);
    }

    #[test]
    fn presets() {
        assert_eq!(Region::Iss.hz(), 145_825_000);
        assert_eq!(Region::of(144_390_000), Region::Americas);
        assert_eq!(Region::Japan.next(), Region::Iss);
    }
}
