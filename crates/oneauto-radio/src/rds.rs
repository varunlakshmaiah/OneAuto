// SPDX-License-Identifier: GPL-3.0-or-later
//! RDS (IEC 62106 / EN 50067): the block code, the groups OneAuto uses, and their encoder (the generator's).
//!
//! A group is four 26-bit blocks: 16 information bits, then a 10-bit checkword: the remainder of m(x)·x^10 by
//! g(x) = x^10 + x^8 + x^7 + x^5 + x^4 + x^3 + 1, XORed with the block's offset word (A, B, C, C', D). The remainder of
//! a received block by g(x) is then its offset word when it is intact: that is the syndrome used for synchronisation.
//! Bits go out most significant first, at 1187.5 bit/s, differentially encoded and biphase (Manchester) coded on a
//! 57 kHz subcarrier (crate::synth makes the waveform).
//!
//! The receiver's side (`Demod`, `Groups`): the subcarrier to 0 Hz, a Costas loop, a biphase matched filter and the
//! bit clock, differential decoding; block synchronisation on the syndromes, burst-error correction (up to 2 bits,
//! once in sync), and groups 0A/0B (the station name; alternative frequencies ignored), 2A/2B (radio text), 4A (the
//! clock) and the programme type and PI of every group.

/// g(x), 11 bits.
pub const POLY: u32 = 0x5B9;
/// The offset words: A, B, C, C', D.
pub const OFFSETS: [u16; 5] = [0x0FC, 0x198, 0x168, 0x350, 0x1B4];
pub const A: usize = 0;
pub const B: usize = 1;
pub const C: usize = 2;
pub const CP: usize = 3;
pub const D: usize = 4;
/// The bit rate: 57 kHz / 48.
pub const BIT_RATE: f64 = 1187.5;

/// The remainder of a 26-bit block (or a 16-bit word shifted up 10) by g(x).
pub fn syndrome(block: u32) -> u16 {
    let mut r = block & 0x3FF_FFFF;
    for i in (10..26).rev() {
        if r & (1 << i) != 0 {
            r ^= POLY << (i - 10);
        }
    }
    r as u16
}

/// A 16-bit word with its checkword for `offset` (one of A..D): the 26-bit block.
pub fn block(word: u16, offset: usize) -> u32 {
    let m = u32::from(word) << 10;
    m | u32::from(syndrome(m) ^ OFFSETS[offset])
}

/// Days since 1858-11-17 (the Modified Julian Date) for a Unix time.
pub fn mjd(unix: i64) -> i64 {
    unix.div_euclid(86_400) + 40_587
}

/// The fields of the groups OneAuto sends (the generator) and reads (crate::rds's decoder).
#[derive(Clone, Debug, PartialEq)]
pub struct Station {
    pub pi: u16,
    pub pty: u8,
    pub ps: String,
    pub rt: String,
}

/// Group 0A: segment `seg` (0 to 3) of the station name; block C carries alternative frequencies (none: 0xE0CD, "no
/// AF follows" and the filler code).
pub fn group_0a(s: &Station, seg: u8) -> [u16; 4] {
    let ps: Vec<u8> = s.ps.bytes().chain(std::iter::repeat(b' ')).take(8).collect();
    let b = (u16::from(s.pty & 31) << 5) | 0x0008 /* music */ | u16::from(seg & 3);
    let i = usize::from(seg & 3) * 2;
    [s.pi, b, 0xE0CD, u16::from(ps[i]) << 8 | u16::from(ps[i + 1])]
}

/// Group 2A: segment `seg` (0 to 15) of the radio text, four characters; the text ends with a carriage return.
pub fn group_2a(s: &Station, seg: u8, ab: bool) -> [u16; 4] {
    let mut rt: Vec<u8> = s.rt.bytes().take(64).collect();
    if rt.len() < 64 {
        rt.push(0x0D);
    }
    rt.resize(rt.len().div_ceil(4) * 4, b' ');
    let i = usize::from(seg) * 4 % rt.len();
    let b = 0x2000 | (u16::from(s.pty & 31) << 5) | (u16::from(ab) << 4) | u16::from(seg & 15);
    [s.pi, b, u16::from(rt[i]) << 8 | u16::from(rt[i + 1]), u16::from(rt[i + 2]) << 8 | u16::from(rt[i + 3])]
}

/// The radio text's segments (to the one holding its end).
pub fn rt_segments(s: &Station) -> u8 {
    (s.rt.len().min(64) + 1).div_ceil(4).min(16) as u8
}

/// Group 4A: the clock time, UTC to the minute, and the local offset in half hours.
pub fn group_4a(s: &Station, unix: i64, offset_min: i32) -> [u16; 4] {
    let m = mjd(unix) as u32;
    let secs = unix.rem_euclid(86_400) as u32;
    let (h, min) = (secs / 3600, secs / 60 % 60);
    let half_hours = (offset_min.unsigned_abs() / 30) & 31;
    let b = 0x4000 | (u16::from(s.pty & 31) << 5) | ((m >> 15) & 3) as u16;
    let c = (((m & 0x7FFF) << 1) | (h >> 4)) as u16;
    let d = (((h & 15) << 12) | (min << 6) | (u32::from(offset_min < 0) << 5) | half_hours) as u16;
    [s.pi, b, c, d]
}

/// The four blocks of a version A group with their checkwords, as 104 bits, most significant first.
pub fn bits(group: [u16; 4]) -> impl Iterator<Item = bool> {
    let blocks = [block(group[0], A), block(group[1], B), block(group[2], C), block(group[3], D)];
    blocks.into_iter().flat_map(|b| (0..26).rev().map(move |i| b & (1 << i) != 0))
}

/// The generator's group sequence: the station name and the radio text interleaved (two name segments to one text
/// segment), and the clock time at the start, at each new minute and every 4 s.
pub struct Encoder {
    pub station: Station,
    /// The UTC time of the first bit, and the local offset in minutes (India: +330).
    pub start_unix: i64,
    pub offset_min: i32,
    n: u64,
    ps_seg: u8,
    rt_seg: u8,
    last_minute: Option<i64>,
    bits: Vec<bool>,
    at: usize,
}

impl Encoder {
    pub fn new(station: Station, start_unix: i64, offset_min: i32) -> Self {
        Encoder { station, start_unix, offset_min, n: 0, ps_seg: 0, rt_seg: 0, last_minute: None, bits: Vec::with_capacity(104), at: 104 }
    }

    fn next_group(&mut self) -> [u16; 4] {
        let now = self.start_unix + (self.n as f64 * 104.0 / BIT_RATE) as i64;
        self.n += 1;
        // The clock at each new minute, as stations send it, and (a simulator's licence) every 4 s, so a receiver
        // that just tuned in has it soon.
        if self.last_minute.is_none_or(|t| t / 60 != now / 60 || now - t >= 4) {
            self.last_minute = Some(now);
            return group_4a(&self.station, now, self.offset_min);
        }
        if self.n.is_multiple_of(3) {
            let g = group_2a(&self.station, self.rt_seg, false);
            self.rt_seg = (self.rt_seg + 1) % rt_segments(&self.station).max(1);
            return g;
        }
        let g = group_0a(&self.station, self.ps_seg);
        self.ps_seg = (self.ps_seg + 1) % 4;
        g
    }

    /// The next data bit (before differential and biphase coding).
    pub fn next_bit(&mut self) -> bool {
        if self.at >= self.bits.len() {
            let g = self.next_group();
            self.bits.clear();
            self.bits.extend(bits(g));
            self.at = 0;
        }
        self.at += 1;
        self.bits[self.at - 1]
    }
}

// --- The receiver's side: from the multiplex to the fields ---

/// One RDS field decoded.
pub use crate::proto::Rds as Field;

/// Burst errors of up to `BURST` bits are corrected, while in sync only. The code can correct 5, but then about a third
/// of random blocks look correctable: a misaligned stream would pass as good. With 2, about 5 % do.
pub const BURST: u32 = 2;

/// The syndromes of every correctable burst, and the burst: built once.
fn bursts() -> &'static [(u16, u32)] {
    static T: std::sync::OnceLock<Vec<(u16, u32)>> = std::sync::OnceLock::new();
    T.get_or_init(|| {
        let mut t: Vec<(u16, u32)> = Vec::new();
        for len in 1..=BURST {
            // A burst starts and ends with a 1; any bits between.
            let inner = if len > 2 { 1u32 << (len - 2) } else { 1 };
            for mid in 0..inner {
                let pattern = if len == 1 { 1 } else { (1 << (len - 1)) | (mid << 1) | 1 };
                for shift in 0..=(26 - len) {
                    let e = pattern << shift;
                    t.push((syndrome(e), e));
                }
            }
        }
        // A syndrome two bursts share is not corrected.
        t.sort_unstable();
        let dup: Vec<u16> = t.windows(2).filter(|w| w[0].0 == w[1].0).map(|w| w[0].0).collect();
        t.retain(|x| !dup.contains(&x.0));
        t
    })
}

/// A received block checked against `offset`: its 16 bits, corrected if a short burst explains the syndrome.
pub fn check(block: u32, offset: usize, correct: bool) -> Option<u16> {
    let s = syndrome(block) ^ OFFSETS[offset];
    if s == 0 {
        return Some((block >> 10) as u16);
    }
    if !correct {
        return None;
    }
    let t = bursts();
    let i = t.binary_search_by_key(&s, |x| x.0).ok()?;
    Some(((block ^ t[i].1) >> 10) as u16)
}

/// Block synchronisation, error correction and the groups, from data bits (after differential decoding).
#[derive(Default)]
pub struct Groups {
    reg: u32,
    /// Bits taken since the last block boundary while in sync; none before sync.
    synced: Option<u32>,
    /// The block expected next (0 A, 1 B, 2 C or C', 3 D) and the group so far.
    next: usize,
    blocks: [Option<u16>; 4],
    /// Where the last good block without sync was found (bits ago), and its offset.
    seen: Option<(u64, usize)>,
    bits: u64,
    bad: u32,
    /// Good and bad blocks counted (the block error rate).
    pub good_blocks: u64,
    pub bad_blocks: u64,
    // The fields being assembled.
    ps: [u8; 8],
    ps_have: u8,
    rt: Vec<u8>,
    rt_have: u32,
    rt_ab: Option<bool>,
    pi: Option<u16>,
    pty: Option<u8>,
    said: Said,
    pub out: Vec<Field>,
}

/// What was last said of each field (said again only when it changes).
#[derive(Default)]
struct Said {
    pi: Option<u16>,
    pty: Option<u8>,
    ps: Option<[u8; 8]>,
    rt: Option<Vec<u8>>,
}

/// The offset words in a group's order (C' counted as C's place).
const ORDER: [usize; 5] = [A, B, C, CP, D];

impl Groups {
    pub fn push(&mut self, bit: bool) {
        self.bits += 1;
        self.reg = ((self.reg << 1) | u32::from(bit)) & 0x3FF_FFFF;
        match self.synced {
            None => self.hunt(),
            Some(n) => {
                if n + 1 < 26 {
                    self.synced = Some(n + 1);
                    return;
                }
                self.synced = Some(0);
                self.block();
            }
        }
    }

    /// Before sync: a block whose syndrome is an offset word, and a second one a whole number of blocks later in the
    /// right order.
    fn hunt(&mut self) {
        let s = syndrome(self.reg);
        let Some(o) = ORDER.iter().position(|&x| OFFSETS[x] == s) else { return };
        let place = |o: usize| if o >= 3 { o - 1 } else { o }; // C' is C's place
        if let Some((at, po)) = self.seen {
            let gap = self.bits - at;
            if gap.is_multiple_of(26) && gap <= 26 * 8 && (place(po) + (gap / 26) as usize) % 4 == place(o) {
                self.synced = Some(0);
                self.next = place(o);
                self.blocks = [None; 4];
                self.bad = 0;
                self.block_at(place(o), self.reg, false);
                return;
            }
        }
        self.seen = Some((self.bits, o));
    }

    fn block(&mut self) {
        let reg = self.reg;
        self.block_at(self.next, reg, true);
    }

    fn block_at(&mut self, place: usize, reg: u32, correct: bool) {
        // Place 2 is C or C' (version B groups); B's bit 11 says which, but try both.
        let word = match place {
            0 => check(reg, A, correct),
            1 => check(reg, B, correct),
            2 => check(reg, C, correct).or_else(|| check(reg, CP, correct)),
            _ => check(reg, D, correct),
        };
        let clean = check(reg, [A, B, C, D][place], false).is_some() || (place == 2 && check(reg, CP, false).is_some());
        if word.is_some() {
            self.good_blocks += 1;
        } else {
            self.bad_blocks += 1;
        }
        // Ten blocks in a row not clean (failed, or only corrected): out of step, hunt again.
        self.bad = if clean { 0 } else { self.bad + 1 };
        if self.bad >= 10 {
            (self.synced, self.seen) = (None, None);
            return;
        }
        self.blocks[place] = word;
        self.next = (place + 1) % 4;
        if place == 3 {
            let b = self.blocks;
            self.blocks = [None; 4];
            self.group(b);
        }
    }

    fn group(&mut self, b: [Option<u16>; 4]) {
        if let Some(pi) = b[0] {
            if self.pi == Some(pi) && self.said.pi != Some(pi) {
                self.said.pi = Some(pi);
                self.out.push(Field::Pi(pi));
            }
            self.pi = Some(pi);
        }
        let Some(bb) = b[1] else { return };
        let (kind, version_b) = (bb >> 12, bb & 0x0800 != 0);
        let pty = ((bb >> 5) & 31) as u8;
        if self.pty == Some(pty) && self.said.pty != Some(pty) {
            self.said.pty = Some(pty);
            self.out.push(Field::Pty(pty));
        }
        self.pty = Some(pty);
        match (kind, version_b) {
            (0, _) => {
                let Some(d) = b[3] else { return };
                let seg = usize::from(bb & 3);
                self.ps[seg * 2..seg * 2 + 2].copy_from_slice(&d.to_be_bytes());
                self.ps_have |= 1 << seg;
                if self.ps_have == 15 && self.said.ps != Some(self.ps) {
                    self.said.ps = Some(self.ps);
                    self.out.push(Field::Ps(text(&self.ps)));
                }
            }
            (2, _) => {
                let ab = bb & 0x10 != 0;
                if self.rt_ab != Some(ab) {
                    // A new text: start again.
                    (self.rt, self.rt_have, self.rt_ab) = (vec![b' '; 64], 0, Some(ab));
                }
                let seg = usize::from(bb & 15);
                let chars: Vec<u8> = if version_b {
                    let Some(d) = b[3] else { return };
                    d.to_be_bytes().to_vec()
                } else {
                    let (Some(c), Some(d)) = (b[2], b[3]) else { return };
                    [c.to_be_bytes(), d.to_be_bytes()].concat()
                };
                let at = seg * chars.len();
                self.rt[at..at + chars.len()].copy_from_slice(&chars);
                self.rt_have |= 1 << seg;
                // Complete: every segment up to the one with the end mark (or all of them).
                let width = chars.len();
                let end = self.rt.iter().position(|&c| c == 0x0D).map_or(64 / width, |p| p / width + 1);
                let all = (0..end).all(|s| self.rt_have & (1 << s) != 0);
                if all {
                    let t: Vec<u8> = self.rt.iter().copied().take_while(|&c| c != 0x0D).take(end * width).collect();
                    if self.said.rt.as_deref() != Some(&t) {
                        self.out.push(Field::Rt(text(&t).trim_end().to_string()));
                        self.said.rt = Some(t);
                    }
                }
            }
            (4, false) => {
                let (Some(c), Some(d)) = (b[2], b[3]) else { return };
                let mjd = (u32::from(bb & 3) << 15) | u32::from(c >> 1);
                let hour = (u32::from(c & 1) << 4) | u32::from(d >> 12);
                let minute = u32::from((d >> 6) & 63);
                let offset = i32::from(d & 31) * 30 * if d & 0x20 != 0 { -1 } else { 1 };
                if hour < 24 && minute < 60 && mjd > 40_587 {
                    let unix = (i64::from(mjd) - 40_587) * 86_400 + i64::from(hour) * 3600 + i64::from(minute) * 60;
                    self.out.push(Field::Ct(unix, offset));
                }
            }
            _ => {}
        }
    }
}

/// RDS characters to text: the basic set is ASCII's between 0x20 and 0x7E (the others shown as '?').
fn text(b: &[u8]) -> String {
    b.iter().map(|&c| if (0x20..0x7F).contains(&c) { c as char } else { '?' }).collect()
}

/// The RDS demodulator on the multiplex (228 kHz): 57 kHz to 0 Hz, two lowpass stages to 9.5 kHz (8 samples a bit),
/// a Costas loop for the carrier, a biphase matched filter, the bit clock from the strongest of the 8 sample phases,
/// differential decoding, then `Groups`.
pub struct Demod {
    n: usize,
    s1: crate::dsp::CDecim,
    s2: crate::dsp::CDecim,
    theta: f32,
    freq: f32,
    /// The last 8 real samples (the matched filter's window) and the energy of each sample phase.
    win: [f32; 8],
    wi: usize,
    energy: [f32; 8],
    best: usize,
    since: u32,
    last: bool,
    pub groups: Groups,
}

impl Default for Demod {
    fn default() -> Self {
        Self::new()
    }
}

/// The biphase bit's shape over 8 samples: a half sine up, a half sine down.
const SHAPE: [f32; 8] = [0.383, 0.924, 0.924, 0.383, -0.383, -0.924, -0.924, -0.383];

impl Demod {
    pub fn new() -> Self {
        Demod {
            n: 0,
            s1: crate::dsp::CDecim::new(crate::dsp::lowpass(48, 3_000.0, 228_000.0), 6),
            s2: crate::dsp::CDecim::new(crate::dsp::lowpass(89, 2_400.0, 38_000.0), 4),
            theta: 0.0,
            freq: 0.0,
            win: [0.0; 8],
            wi: 0,
            energy: [0.0; 8],
            best: 0,
            since: 0,
            last: false,
            groups: Groups::default(),
        }
    }

    /// One multiplex sample.
    #[inline]
    pub fn push(&mut self, x: f32) {
        // e^{-jπn/2}: 1, -j, -1, j.
        let (re, im) = match self.n & 3 {
            0 => (x, 0.0),
            1 => (0.0, -x),
            2 => (-x, 0.0),
            _ => (0.0, x),
        };
        self.n = self.n.wrapping_add(1);
        let Some((a, b)) = self.s1.push(re, im) else { return };
        let Some((i, q)) = self.s2.push(a, b) else { return };
        self.baseband(i, q);
    }

    fn baseband(&mut self, i: f32, q: f32) {
        // Costas: rotate by -θ; the error is I·Q over the power.
        let (c, s) = crate::synth::fast_cis(self.theta);
        let (zi, zq) = (i * c + q * s, q * c - i * s);
        let e = zi * zq / (zi * zi + zq * zq + 1e-12);
        self.freq = (self.freq + 0.0005 * e).clamp(-0.05, 0.05);
        self.theta = crate::synth::wrap(self.theta + self.freq + 0.05 * e);
        // The matched filter over the last 8 samples, at this sample phase.
        self.win[self.wi] = zi;
        self.wi = (self.wi + 1) & 7;
        let m: f32 = (0..8).map(|k| self.win[(self.wi + k) & 7] * SHAPE[k]).sum();
        let p = (self.n / 24) & 7; // the 9.5 kHz sample count, mod 8
        self.energy[p] = 0.995 * self.energy[p] + 0.005 * m.abs();
        if self.energy[p] > self.energy[self.best] * 1.05 {
            self.best = p;
        }
        self.since += 1;
        if p == self.best && self.since >= 5 {
            self.since = 0;
            let level = m > 0.0;
            // Differential decoding: a change is a 1.
            self.groups.push(level != self.last);
            self.last = level;
        }
    }

    /// The fields decoded since the last call.
    pub fn take(&mut self) -> Vec<Field> {
        std::mem::take(&mut self.groups.out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checkwords_give_the_offset_as_syndrome() {
        for (o, w) in [(A, 0x1234u16), (B, 0x0408), (C, 0xE0CD), (CP, 0x1234), (D, 0x4445)] {
            assert_eq!(syndrome(block(w, o)), OFFSETS[o]);
            assert_ne!(syndrome(block(w, o) ^ 1 << 17), OFFSETS[o], "one flipped bit is seen");
        }
        // A known group, worked by hand from the standard's generator matrix: PI 0x0000 in block A has the checkword
        // equal to offset A itself.
        assert_eq!(block(0, A), 0x0FC);
        assert_eq!(mjd(0), 40_587);
        assert_eq!(mjd(1_764_547_200), 61_010, "2025-12-01");
    }

    #[test]
    fn the_groups_carry_their_fields() {
        let s = Station { pi: 0x4103, pty: 10, ps: "DEMO FM".into(), rt: "Hello".into() };
        assert_eq!(group_0a(&s, 3), [0x4103, 0x0140 | 0x0008 | 3, 0xE0CD, u16::from_be_bytes(*b"M ")]);
        assert_eq!(rt_segments(&s), 2, "five characters and the end mark");
        assert_eq!(group_2a(&s, 1, false)[2], u16::from_be_bytes([b'o', 0x0D]));
        // 2026-12-01 10:30 UTC, IST (+5:30).
        let g = group_4a(&s, 1_796_121_000, 330);
        assert_eq!(g[3] >> 12, 10);
        assert_eq!((g[3] >> 6) & 63, 30);
        assert_eq!(g[3] & 31, 11);
        let mut e = Encoder::new(s, 1_796_121_000, 330);
        let first: Vec<bool> = (0..104).map(|_| e.next_bit()).collect();
        assert_eq!(first, bits(g).collect::<Vec<_>>(), "the clock first");
    }
}
