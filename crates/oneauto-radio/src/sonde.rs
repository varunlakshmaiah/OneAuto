// SPDX-License-Identifier: GPL-3.0-or-later
//! Radiosondes (docs/design/radio-hobby.md): the Vaisala RS41 at 400 to 406 MHz, written to its public frame layout
//! (the layout and constants as in the open decoders rs41ptu.c and radiosonde_auto_rx; no code taken from them).
//!
//! On air: GFSK, 4800 baud, +-2.4 kHz. A frame is the 8-byte header (bits sent least significant first), then 8 + 48
//! bytes of Reed-Solomon parity and the data, 320 bytes (518 with the extended block), every byte after the header
//! XORed with a 64-byte mask. Blocks inside carry their own CRC-16. Position is the GPS block (ECEF, cm).
//!
//! - [`SondeRx`]: 240 kS/s 8-bit I/Q to frames (NCO, 48 kHz channel, discriminator, header search at 10 samples a bit).
//! - [`decode_frame`]: bytes to a [`Fix`] (CRC-checked; the Reed-Solomon is tried only when a CRC fails).
//! - Other types (RS92, DFM-09/17, M10, IMD's own sondes) are not decoded; see the user guide.

use crate::dsp::{CDecim, lowpass};
use crate::rx::iq;
use crate::synth::Osc;

pub const BAUD: u32 = 4800;
pub const RATE: u32 = 48_000;
const SPS: usize = (RATE / BAUD) as usize;
pub const HEADER: u64 = 0x086D_5388_4469_481F;
pub const FRAME_STD: usize = 320;
pub const FRAME_EXT: usize = 518;

const MASK: [u8; 64] = [
    0x96, 0x83, 0x3E, 0x51, 0xB1, 0x49, 0x08, 0x98, 0x32, 0x05, 0x59, 0x0E, 0xF9, 0x44, 0xC6, 0x26, 0x21, 0x60, 0xC2, 0xEA, 0x79, 0x5D, 0x6D, 0xA1, 0x54, 0x69, 0x47, 0x0C, 0xDC, 0xE8, 0x5C, 0xF1, 0xF7, 0x76, 0x82,
    0x7F, 0x07, 0x99, 0xA2, 0x2C, 0x93, 0x7C, 0x30, 0x63, 0xF5, 0x10, 0x2E, 0x61, 0xD0, 0xBC, 0xB4, 0xB6, 0x06, 0xAA, 0xF4, 0x23, 0x78, 0x6E, 0x3B, 0xAE, 0xBF, 0x7B, 0x4C, 0xC1,
];

/// One sonde's report.
#[derive(Clone, Debug, PartialEq)]
pub struct Fix {
    pub serial: String,
    pub frame: u16,
    pub lat: f64,
    pub lon: f64,
    pub alt_m: f64,
    /// Climb rate m/s (positive up) from the ECEF velocity at the sonde's position.
    pub climb: f64,
    pub sats: u8,
}

fn crc16(d: &[u8]) -> u16 {
    let mut c = 0xFFFFu16;
    for &b in d {
        c ^= u16::from(b) << 8;
        for _ in 0..8 {
            c = if c & 0x8000 != 0 { (c << 1) ^ 0x1021 } else { c << 1 };
        }
    }
    c
}

// --- Reed-Solomon over GF(256), polynomial 0x11d, roots alpha^0..alpha^23 ---

const NROOTS: usize = 24;

struct Gf {
    exp: [u8; 512],
    log: [u8; 256],
}

impl Gf {
    fn new() -> Gf {
        let (mut exp, mut log) = ([0u8; 512], [0u8; 256]);
        let mut x = 1u16;
        for (i, e) in exp.iter_mut().enumerate().take(255) {
            *e = x as u8;
            log[x as usize] = i as u8;
            x <<= 1;
            if x & 0x100 != 0 {
                x ^= 0x11d;
            }
        }
        exp.copy_within(0..255, 255);
        exp.copy_within(0..2, 510);
        Gf { exp, log }
    }
    fn mul(&self, a: u8, b: u8) -> u8 {
        if a == 0 || b == 0 { 0 } else { self.exp[usize::from(self.log[a as usize]) + usize::from(self.log[b as usize])] }
    }
    fn inv(&self, a: u8) -> u8 {
        self.exp[255 - usize::from(self.log[a as usize])]
    }
    /// The codeword (ascending powers of x) evaluated at alpha^i.
    fn eval(&self, cw: &[u8], i: usize) -> u8 {
        cw.iter().rev().fold(0u8, |acc, &c| self.mul(acc, self.exp[i]) ^ c)
    }
}

/// Corrects up to 12 symbol errors in `cw` (parity first, then the message; ascending powers). Returns the number
/// corrected, or `None` when it cannot.
fn rs_correct(gf: &Gf, cw: &mut [u8]) -> Option<usize> {
    let s: Vec<u8> = (0..NROOTS).map(|i| gf.eval(cw, i)).collect();
    if s.iter().all(|&x| x == 0) {
        return Some(0);
    }
    // Berlekamp-Massey.
    let (mut sigma, mut b) = (vec![1u8], vec![1u8]);
    let (mut l, mut m, mut bb) = (0usize, 1usize, 1u8);
    for n in 0..NROOTS {
        let mut d = s[n];
        for i in 1..=l.min(sigma.len() - 1) {
            d ^= gf.mul(sigma[i], s[n - i]);
        }
        if d == 0 {
            m += 1;
            continue;
        }
        let t = sigma.clone();
        let k = gf.mul(d, gf.inv(bb));
        if sigma.len() < b.len() + m {
            sigma.resize(b.len() + m, 0);
        }
        for (i, &bi) in b.iter().enumerate() {
            sigma[i + m] ^= gf.mul(k, bi);
        }
        if 2 * l <= n {
            (l, b, bb, m) = (n + 1 - l, t, d, 1);
        } else {
            m += 1;
        }
    }
    if l > NROOTS / 2 {
        return None;
    }
    // Chien search: position p is in error when sigma(alpha^-p) = 0.
    let positions: Vec<usize> = (0..cw.len()).filter(|&p| sigma.iter().enumerate().fold(0u8, |a, (i, &c)| a ^ gf.mul(c, gf.exp[(255 - (p * i) % 255) % 255])) == 0).collect();
    if positions.len() != l {
        return None;
    }
    // omega = S(x) sigma(x) mod x^24; Forney (first root alpha^0): e = X * omega(X^-1) / sigma'(X^-1).
    let mut omega = [0u8; NROOTS];
    for (i, o) in omega.iter_mut().enumerate() {
        for j in 0..=i.min(sigma.len() - 1) {
            *o ^= gf.mul(sigma[j], s[i - j]);
        }
    }
    for &p in &positions {
        let xinv = gf.exp[(255 - p % 255) % 255];
        let num = omega.iter().rev().fold(0u8, |a, &c| gf.mul(a, xinv) ^ c);
        let den = sigma.iter().enumerate().skip(1).step_by(2).fold(0u8, |a, (i, &c)| a ^ gf.mul(c, gf.exp[((i - 1) * (255 - p % 255)) % 255]));
        if den == 0 {
            return None;
        }
        cw[p] ^= gf.mul(gf.exp[p % 255], gf.mul(num, gf.inv(den)));
    }
    (0..NROOTS).all(|i| gf.eval(cw, i) == 0).then_some(positions.len())
}

fn rs_parity(gf: &Gf, msg: &[u8]) -> [u8; NROOTS] {
    // g(x) = prod (x - alpha^i); remainder of msg(x) x^24 divided by g, msg[0] the lowest power of the message.
    let mut g = vec![1u8];
    for i in 0..NROOTS {
        let mut n = vec![0u8; g.len() + 1];
        for (j, &c) in g.iter().enumerate() {
            n[j + 1] ^= c;
            n[j] ^= gf.mul(c, gf.exp[i]);
        }
        g = n;
    }
    let mut r = vec![0u8; NROOTS + msg.len()];
    r[NROOTS..].copy_from_slice(msg);
    for i in (NROOTS..r.len()).rev() {
        let c = r[i];
        if c != 0 {
            for (j, &gj) in g.iter().enumerate() {
                r[i - NROOTS + j] ^= gf.mul(c, gj);
            }
        }
    }
    let mut p = [0u8; NROOTS];
    p.copy_from_slice(&r[..NROOTS]);
    p
}

/// The frame (header included, bytes XORed back) with its Reed-Solomon applied in place: both orders of the
/// codeword are tried; the caller's CRCs decide.
fn rs_fix(frame: &mut [u8], descending: bool) -> bool {
    let gf = Gf::new();
    let msglen = (frame.len() - 56) / 2;
    let mut ok = true;
    for c in 0..2 {
        let mut cw: Vec<u8> = (0..NROOTS).map(|j| frame[8 + 2 * j + c]).chain((0..msglen).map(|k| frame[56 + 2 * k + c])).collect();
        if descending {
            cw.reverse();
        }
        if rs_correct(&gf, &mut cw).is_none() {
            ok = false;
            continue;
        }
        if descending {
            cw.reverse();
        }
        for j in 0..NROOTS {
            frame[8 + 2 * j + c] = cw[j];
        }
        for k in 0..msglen {
            frame[56 + 2 * k + c] = cw[NROOTS + k];
        }
    }
    ok
}

fn block(f: &[u8], at: usize, id: u8, len: usize) -> Option<&[u8]> {
    let d = f.get(at..at + 2 + len + 2)?;
    (d[0] == id && usize::from(d[1]) == len && u16::from_le_bytes([d[2 + len], d[3 + len]]) == crc16(&d[2..2 + len])).then(|| &d[2..2 + len])
}

fn i32le(d: &[u8], at: usize) -> i32 {
    i32::from_le_bytes([d[at], d[at + 1], d[at + 2], d[at + 3]])
}

/// ECEF metres to WGS84 latitude, longitude (degrees) and height.
pub fn geodetic(x: f64, y: f64, z: f64) -> (f64, f64, f64) {
    let (a, f) = (6_378_137.0f64, 1.0 / 298.257_223_563);
    let e2 = f * (2.0 - f);
    let p = x.hypot(y);
    let mut lat = z.atan2(p * (1.0 - e2));
    let mut h = 0.0;
    for _ in 0..6 {
        let n = a / (1.0 - e2 * lat.sin().powi(2)).sqrt();
        h = p / lat.cos() - n;
        lat = z.atan2(p * (1.0 - e2 * n / (n + h)));
    }
    (lat.to_degrees(), y.atan2(x).to_degrees(), h)
}

/// A frame as it came off the air (header first): the position, if its blocks check out. `raw` is the bytes as
/// received (LSB-first bits assembled), still whitened.
pub fn decode_frame(raw: &[u8]) -> Option<Fix> {
    if raw.len() < FRAME_STD {
        return None;
    }
    let mut f: Vec<u8> = raw.iter().enumerate().map(|(i, &b)| if i < 8 { b } else { b ^ MASK[i % 64] }).collect();
    let n = if f.get(0x38) == Some(&0xF0) && raw.len() >= FRAME_EXT { FRAME_EXT } else { FRAME_STD };
    f.truncate(n);
    let read = |f: &[u8]| -> Option<Fix> {
        let fr = block(f, 0x39, 0x79, 0x28)?;
        let gps = block(f, 0x112, 0x7B, 0x15)?;
        let serial: String = fr[2..10].iter().take_while(|&&b| b != 0).map(|&b| b as char).collect();
        if serial.is_empty() || !serial.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return None;
        }
        // A fix needs at least four satellites (fewer is a stale or invented position).
        if gps[18] < 4 {
            return None;
        }
        let m = |at: usize| f64::from(i32le(gps, at)) / 100.0;
        let (x, y, z) = (m(0), m(4), m(8));
        let r = (x * x + y * y + z * z).sqrt();
        if !(6.3e6..6.5e6).contains(&r) {
            return None;
        }
        let (lat, lon, alt) = geodetic(x, y, z);
        let v = |at: usize| f64::from(i16::from_le_bytes([gps[at], gps[at + 1]])) / 100.0;
        let climb = (v(12) * x + v(14) * y + v(16) * z) / r;
        (-500.0..=50_000.0).contains(&alt).then_some(Fix { serial, frame: u16::from_le_bytes([fr[0], fr[1]]), lat, lon, alt_m: alt, climb, sats: gps[18].min(99) })
    };
    if let Some(x) = read(&f) {
        return Some(x);
    }
    for descending in [false, true] {
        let mut g = f.clone();
        if rs_fix(&mut g, descending)
            && let Some(x) = read(&g)
        {
            return Some(x);
        }
    }
    None
}

/// The bit stream to frames: the header search at every phase of the 10 samples a bit; the phases where it matches
/// are collected over one bit time and the middle one is the sampling instant; then the bytes.
pub struct Framer {
    dc: f32,
    n: u64,
    regs: [u64; SPS],
    /// A header seen: the sample it first matched at, the polarity, and the offsets (from that sample) that matched.
    seen: Option<(u64, bool, Vec<u64>)>,
    /// Locked: the phase, the sample after which the data starts, the polarity, the frame so far and its bit count.
    lock: Option<(usize, u64, bool, Vec<u8>, usize)>,
}

impl Default for Framer {
    fn default() -> Self {
        Framer { dc: 0.0, n: 0, regs: [0; SPS], seen: None, lock: None }
    }
}

impl Framer {
    /// One discriminator sample at 48 kHz; a frame when one is complete.
    pub fn push(&mut self, d: f32) -> Option<Vec<u8>> {
        self.dc += 0.001 * (d - self.dc);
        let bit = d > self.dc;
        let n = self.n;
        let ph = (n % SPS as u64) as usize;
        self.n += 1;
        self.regs[ph] = (self.regs[ph] << 1) | u64::from(bit);
        if let Some((p, after, inv, f, nb)) = self.lock.as_mut() {
            if ph != *p || n <= *after {
                return None;
            }
            let b = bit != *inv;
            if *nb % 8 == 0 {
                f.push(0);
            }
            if let Some(last) = f.last_mut() {
                *last |= u8::from(b) << (*nb % 8);
            }
            *nb += 1;
            let want = if f.len() > 0x38 && f[0x38] ^ MASK[0x38] == 0xF0 { FRAME_EXT } else { FRAME_STD };
            if *nb % 8 == 0 && f.len() >= want {
                let out = std::mem::take(f);
                self.lock = None;
                self.regs = [0; SPS];
                return Some(out);
            }
            return None;
        }
        let r = self.regs[ph];
        let matches = |inv: bool| ((if inv { !r } else { r }) ^ HEADER).count_ones() <= 1;
        match self.seen.as_mut() {
            None => {
                for inv in [false, true] {
                    if matches(inv) {
                        self.seen = Some((n, inv, vec![0]));
                        break;
                    }
                }
            }
            Some((n0, inv, offs)) => {
                if matches(*inv) {
                    offs.push(n - *n0);
                }
                if n - *n0 >= SPS as u64 - 1 {
                    let mid = offs[offs.len() / 2];
                    let (p, after, inv) = (((*n0 + mid) % SPS as u64) as usize, *n0 + mid, *inv);
                    let mut f = Vec::with_capacity(FRAME_EXT);
                    f.extend(HEADER.to_be_bytes().iter().map(|b| b.reverse_bits()));
                    self.lock = Some((p, after, inv, f, 0));
                    self.seen = None;
                }
            }
        }
        None
    }
}

/// From 240 kS/s 8-bit I/Q at `offset` Hz from the centre to fixes.
pub struct SondeRx {
    nco: Osc,
    dec: CDecim,
    chan: CDecim,
    last: (f32, f32),
    pub framer: Framer,
    /// Frames whose header was found, and those that decoded.
    pub heard: u32,
    pub decoded: u32,
    sum: f64,
    n: u32,
    /// Signal level in dBFS (last reading).
    pub level: f32,
}

impl SondeRx {
    pub fn new(offset: f64) -> Self {
        SondeRx {
            nco: Osc::new(-offset, f64::from(crate::arbiter::NARROW_RATE)),
            dec: CDecim::new(lowpass(48, 18_000.0, f64::from(crate::arbiter::NARROW_RATE)), 5),
            chan: CDecim::new(lowpass(63, 9_000.0, f64::from(RATE)), 1),
            last: (1.0, 0.0),
            framer: Framer::default(),
            heard: 0,
            decoded: 0,
            sum: 0.0,
            n: 0,
            level: -120.0,
        }
    }

    pub fn feed(&mut self, buf: &[u8], out: &mut Vec<Fix>) {
        for s in buf.as_chunks::<2>().0 {
            let (i, q) = iq(s);
            let (c, sn) = self.nco.sample();
            let Some((a, b)) = self.dec.push(i * c - q * sn, i * sn + q * c) else { continue };
            let Some((zi, zq)) = self.chan.push(a, b) else { continue };
            self.sum += f64::from(zi * zi + zq * zq);
            self.n += 1;
            if self.n >= RATE / 2 {
                self.level = (10.0 * (self.sum / f64::from(self.n)).max(1e-12).log10()) as f32;
                (self.sum, self.n) = (0.0, 0);
            }
            let (li, lq) = self.last;
            self.last = (zi, zq);
            let d = (zq * li - zi * lq).atan2(zi * li + zq * lq);
            if let Some(frame) = self.framer.push(d) {
                self.heard += 1;
                if let Some(fix) = decode_frame(&frame) {
                    self.decoded += 1;
                    out.push(fix);
                }
            }
        }
    }
}

// --- the transmitter (the tests' and the simulator's) ---

/// A whitened on-air frame for `fix` (sats from `fix.sats`): the header, parity, blocks, CRCs.
pub fn make_frame(fix: &Fix) -> Vec<u8> {
    let mut f = vec![0u8; FRAME_STD];
    f[0x38] = 0x0F;
    let put = |f: &mut Vec<u8>, at: usize, id: u8, data: &[u8]| {
        f[at] = id;
        f[at + 1] = data.len() as u8;
        f[at + 2..at + 2 + data.len()].copy_from_slice(data);
        let c = crc16(data).to_le_bytes();
        f[at + 2 + data.len()..at + 4 + data.len()].copy_from_slice(&c);
    };
    let mut fr = vec![0u8; 0x28];
    fr[..2].copy_from_slice(&fix.frame.to_le_bytes());
    for (i, b) in fix.serial.bytes().take(8).enumerate() {
        fr[2 + i] = b;
    }
    put(&mut f, 0x39, 0x79, &fr);
    let (a, fl) = (6_378_137.0f64, 1.0 / 298.257_223_563);
    let e2 = fl * (2.0 - fl);
    let (la, lo) = (fix.lat.to_radians(), fix.lon.to_radians());
    let n = a / (1.0 - e2 * la.sin().powi(2)).sqrt();
    let (x, y, z) = ((n + fix.alt_m) * la.cos() * lo.cos(), (n + fix.alt_m) * la.cos() * lo.sin(), (n * (1.0 - e2) + fix.alt_m) * la.sin());
    let mut g = vec![0u8; 0x15];
    for (i, v) in [x, y, z].iter().enumerate() {
        g[i * 4..i * 4 + 4].copy_from_slice(&((v * 100.0).round() as i32).to_le_bytes());
    }
    // Climb as ECEF velocity along the local vertical.
    let up = [la.cos() * lo.cos(), la.cos() * lo.sin(), la.sin()];
    for (i, u) in up.iter().enumerate() {
        g[12 + 2 * i..14 + 2 * i].copy_from_slice(&((fix.climb * u * 100.0).round() as i16).to_le_bytes());
    }
    g[18] = fix.sats;
    put(&mut f, 0x112, 0x7B, &g);
    let gf = Gf::new();
    let msglen = (FRAME_STD - 56) / 2;
    for c in 0..2 {
        let msg: Vec<u8> = (0..msglen).map(|k| f[56 + 2 * k + c]).collect();
        for (j, p) in rs_parity(&gf, &msg).iter().enumerate() {
            f[8 + 2 * j + c] = *p;
        }
    }
    for (i, b) in f.iter_mut().enumerate() {
        *b = if i < 8 { HEADER.to_be_bytes()[i].reverse_bits() } else { *b ^ MASK[i % 64] };
    }
    f
}

/// The frame as GFSK baseband samples at 48 kHz, 10 a bit (+-1 for the two tones), with `lead` idle samples.
pub fn frame_samples(frame: &[u8], lead: usize) -> Vec<f32> {
    let mut v = vec![0.0; lead];
    for &b in frame {
        for k in 0..8 {
            let s = if (b >> k) & 1 == 1 { 1.0 } else { -1.0 };
            v.extend(std::iter::repeat_n(s, SPS));
        }
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fix() -> Fix {
        Fix { serial: "T1234567".into(), frame: 4242, lat: 13.0827, lon: 80.2707, alt_m: 12_345.0, climb: 5.0, sats: 9 }
    }

    #[test]
    fn a_frame_round_trips_and_the_position_is_right() {
        let f = make_frame(&fix());
        let d = decode_frame(&f).expect("decoded");
        assert_eq!((d.serial.as_str(), d.frame, d.sats), ("T1234567", 4242, 9));
        assert!((d.lat - 13.0827).abs() < 1e-4 && (d.lon - 80.2707).abs() < 1e-4 && (d.alt_m - 12_345.0).abs() < 1.0, "{d:?}");
        assert!((d.climb - 5.0).abs() < 0.1, "{d:?}");
    }

    #[test]
    fn reed_solomon_repairs_twelve_errors_a_codeword_and_refuses_more() {
        let good = make_frame(&fix());
        let mut bad = good.clone();
        // 12 symbol errors in each interleaved codeword (even and odd bytes), inside the data and the parity.
        for k in 0..12 {
            bad[56 + 2 * (k * 9)] ^= 0x5A;
            bad[57 + 2 * (k * 9 + 3)] ^= 0xA5;
        }
        assert!(decode_frame(&bad).is_some(), "twelve a codeword are repaired");
        let mut worse = good.clone();
        for k in 0..40 {
            worse[0x10 + 3 * k] ^= 0xFF;
            worse[0x112 + (k % 20)] ^= 0x33;
        }
        assert_eq!(decode_frame(&worse), None, "never a wrong position: the CRCs hold");
    }

    #[test]
    fn junk_and_short_input_give_nothing() {
        assert_eq!(decode_frame(&[]), None);
        assert_eq!(decode_frame(&[0x55; FRAME_STD]), None);
        assert_eq!(decode_frame(&vec![0u8; 600]), None);
        // A valid frame with an impossible position (the Earth's centre) is refused.
        let mut f = fix();
        f.alt_m = -6_000_000.0;
        assert_eq!(decode_frame(&make_frame(&f)), None);
    }

    #[test]
    fn the_framer_finds_the_header_at_any_phase_and_polarity() {
        for (lead, inv) in [(0usize, false), (3, false), (7, true), (1234, false)] {
            let frame = make_frame(&fix());
            let mut s = frame_samples(&frame, lead + 400);
            s.extend(std::iter::repeat_n(0.0, 400));
            let mut fr = Framer::default();
            let mut got = None;
            for x in s {
                // Some noise-free tone with an offset (the frequency error shows as a DC).
                if let Some(f) = fr.push((if inv { -x } else { x }) * 0.3 + 0.05) {
                    got = Some(f);
                }
            }
            let f = got.unwrap_or_else(|| panic!("no frame at lead {lead}"));
            assert_eq!(decode_frame(&f).map(|x| x.serial), Some("T1234567".into()), "lead {lead}");
        }
    }

    #[test]
    fn the_whole_chain_from_8_bit_iq_with_noise() {
        let frame = make_frame(&fix());
        let base = frame_samples(&frame, 2400);
        // FM at 2.4 kHz deviation, 48 kHz, then 5x up (zero-order) to 240 kS/s, 30 kHz off the centre, with noise.
        let mut ph = 0f64;
        let mut osc = 0f64;
        let mut seed = 12345u32;
        let mut noise = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5
        };
        let mut bytes = Vec::new();
        for x in base.iter().chain(std::iter::repeat_n(&0.0, 4800)) {
            for _ in 0..5 {
                ph += std::f64::consts::TAU * f64::from(*x) * 2_400.0 / 240_000.0;
                osc += std::f64::consts::TAU * 30_000.0 / 240_000.0;
                let a = (osc + ph).rem_euclid(std::f64::consts::TAU);
                bytes.push((127.5 + 90.0 * a.cos() as f32 + 25.0 * noise()).clamp(0.0, 255.0) as u8);
                bytes.push((127.5 + 90.0 * a.sin() as f32 + 25.0 * noise()).clamp(0.0, 255.0) as u8);
            }
        }
        let mut rx = SondeRx::new(30_000.0);
        let mut out = Vec::new();
        for c in bytes.chunks(16_384) {
            rx.feed(&c[..c.len() & !1], &mut out);
        }
        assert_eq!(out.len(), 1, "heard {} decoded {}", rx.heard, rx.decoded);
        assert!((out[0].lat - 13.0827).abs() < 1e-4 && out[0].serial == "T1234567");
    }
}
