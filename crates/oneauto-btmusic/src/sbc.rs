// SPDX-License-Identifier: GPL-3.0-or-later
//! SBC, A2DP's mandatory codec, decoded in safe Rust from the A2DP 1.3 specification's appendix B (12.6 frame syntax,
//! 12.6.3 bit allocation, 12.6.4 reconstruction, 12.8 synthesis): floating point, no tables beyond the prototype filter.
//!
//! The phone is untrusted: a frame is checked (sync word, bitpool, length, CRC) before anything is read from it, every
//! read is bounded by the frame's length, and nothing here panics or allocates.

use crate::Codec;

/// The most samples one frame decodes to: 16 blocks of 8 subbands, two channels, interleaved.
pub const MAX_SAMPLES: usize = 16 * 8 * 2;
const SYNC: u8 = 0x9c;
/// The most bytes one frame takes: dual channel's, 4 header bytes, 8 of scale factors, 16 blocks of two channels at
/// bitpool 128 (joint stereo's largest is 523).
pub const MAX_FRAME: usize = 4 + 8 + 16 * 2 * 128 / 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Mono,
    Dual,
    Stereo,
    Joint,
}

/// A frame's header (12.6.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub rate: u32,
    pub blocks: usize,
    pub mode: Mode,
    /// Allocation by SNR, else by loudness.
    pub snr: bool,
    pub subbands: usize,
    pub bitpool: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SbcError {
    /// Fewer bytes than the header says the frame takes.
    Short,
    Sync,
    /// A bitpool past the mode's limit (12.6.1: 16 or 32 per subband).
    Bitpool,
    Crc,
}

pub const RATES: [u32; 4] = [16_000, 32_000, 44_100, 48_000];

impl Header {
    pub fn parse(b: &[u8]) -> Result<Header, SbcError> {
        let &[sync, a, bitpool, _, ..] = b else { return Err(SbcError::Short) };
        if sync != SYNC {
            return Err(SbcError::Sync);
        }
        let mode = [Mode::Mono, Mode::Dual, Mode::Stereo, Mode::Joint][usize::from(a >> 2 & 3)];
        let h = Header {
            rate: RATES[usize::from(a >> 6)],
            blocks: 4 * (usize::from(a >> 4 & 3) + 1),
            mode,
            snr: a & 2 != 0,
            subbands: if a & 1 != 0 { 8 } else { 4 },
            bitpool,
        };
        let per_band = if matches!(mode, Mode::Mono | Mode::Dual) { 16 } else { 32 };
        if usize::from(bitpool) > per_band * h.subbands {
            return Err(SbcError::Bitpool);
        }
        Ok(h)
    }

    pub fn channels(&self) -> usize {
        if self.mode == Mode::Mono { 1 } else { 2 }
    }

    /// The frame's length in bytes (12.9).
    pub fn bytes(&self) -> usize {
        let (nch, bp) = (self.channels(), usize::from(self.bitpool));
        let audio_bits = match self.mode {
            Mode::Mono | Mode::Dual => self.blocks * nch * bp,
            Mode::Stereo => self.blocks * bp,
            Mode::Joint => self.subbands + self.blocks * bp,
        };
        4 + 4 * self.subbands * nch / 8 + audio_bits.div_ceil(8)
    }

    /// PCM samples per channel the frame decodes to.
    pub fn frames(&self) -> usize {
        self.blocks * self.subbands
    }
}

/// Reads `n` bits MSB first; past the end of `b` it reads zeros (never reached: lengths are checked first).
struct Bits<'a> {
    b: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    fn get(&mut self, n: u32) -> u32 {
        let mut v = 0;
        for _ in 0..n {
            let byte = self.b.get(self.pos / 8).copied().unwrap_or(0);
            v = v << 1 | u32::from(byte >> (7 - self.pos % 8) & 1);
            self.pos += 1;
        }
        v
    }
}

/// CRC-8 (x^8 + x^4 + x^3 + x^2 + 1) over `bits` bits of `b`, MSB first, from `crc`.
fn crc8(mut crc: u8, b: &[u8], bits: usize) -> u8 {
    for i in 0..bits {
        let bit = b.get(i / 8).map_or(0, |v| v >> (7 - i % 8) & 1);
        let top = crc >> 7 ^ bit;
        crc <<= 1;
        if top != 0 {
            crc ^= 0x1d;
        }
    }
    crc
}

/// 12.6.3's loudness offsets, by sampling frequency.
const OFFSET4: [[i32; 4]; 4] = [[-1, 0, 0, 0], [-2, 0, 0, 1], [-2, 0, 0, 1], [-2, 0, 0, 1]];
const OFFSET8: [[i32; 8]; 4] = [[-2, 0, 0, 0, 0, 0, 0, 1], [-3, 0, 0, 0, 0, 0, 1, 2], [-4, 0, 0, 0, 0, 0, 1, 2], [-4, 0, 0, 0, 0, 0, 1, 2]];

/// 12.6.3: the bits per sample of each channel and subband.
fn allocate(h: &Header, scale: &[[u8; 8]; 2], bits: &mut [[u8; 8]; 2]) {
    let rate = RATES.iter().position(|&r| r == h.rate).unwrap_or(0);
    let m = h.subbands;
    let mut need = [[0i32; 8]; 2];
    for ch in 0..h.channels() {
        for sb in 0..m {
            let sf = i32::from(scale[ch][sb]);
            need[ch][sb] = if h.snr {
                sf
            } else if sf == 0 {
                -5
            } else {
                let loud = sf - if m == 4 { OFFSET4[rate][sb] } else { OFFSET8[rate][sb] };
                if loud > 0 { loud / 2 } else { loud }
            };
        }
    }
    let bitpool = i32::from(h.bitpool);
    // Mono and dual channel: each channel by itself; stereo and joint: both channels as one pool.
    let groups: &[&[usize]] = if matches!(h.mode, Mode::Mono) {
        &[&[0]]
    } else if h.mode == Mode::Dual {
        &[&[0], &[1]]
    } else {
        &[&[0, 1]]
    };
    for chs in groups {
        // The (channel, subband) pairs in the spec's order: by subband, then channel.
        let pairs = || (0..m).flat_map(move |sb| chs.iter().map(move |&ch| (ch, sb)));
        let max = pairs().map(|(ch, sb)| need[ch][sb]).max().unwrap_or(0);
        let (mut count, mut slice_count, mut slice) = (0, 0, max + 1);
        // Each band adds at most 16 over 16 slices, and the bitpool is at most 16 a band: it ends within 40 slices.
        for _ in 0..40 {
            slice -= 1;
            count += slice_count;
            slice_count = 0;
            for (ch, sb) in pairs() {
                let n = need[ch][sb];
                if n > slice + 1 && n < slice + 16 {
                    slice_count += 1;
                } else if n == slice + 1 {
                    slice_count += 2;
                }
            }
            if count + slice_count >= bitpool {
                break;
            }
        }
        if count + slice_count == bitpool {
            count += slice_count;
            slice -= 1;
        }
        for (ch, sb) in pairs() {
            let n = need[ch][sb];
            bits[ch][sb] = if n < slice + 2 { 0 } else { (n - slice).min(16) as u8 };
        }
        for (ch, sb) in pairs() {
            if count >= bitpool {
                break;
            }
            let b = &mut bits[ch][sb];
            if (2..16).contains(b) {
                *b += 1;
                count += 1;
            } else if need[ch][sb] == slice + 1 && bitpool > count + 1 {
                *b = 2;
                count += 2;
            }
        }
        for (ch, sb) in pairs() {
            if count >= bitpool {
                break;
            }
            if bits[ch][sb] < 16 {
                bits[ch][sb] += 1;
                count += 1;
            }
        }
    }
}

/// 12.8's prototype filters (Proto_4_40, Proto_8_80), as the specification tabulates them.
#[rustfmt::skip]
#[allow(clippy::excessive_precision)] // the specification's figures, as printed
const PROTO4: [f32; 40] = [
    0.0, 5.36548976E-04, 1.49188357E-03, 2.73370904E-03, 3.83720193E-03, 3.89205149E-03, 1.86581691E-03, -3.06012286E-03,
    1.09137620E-02, 2.04385087E-02, 2.88757392E-02, 3.21939290E-02, 2.58767811E-02, 6.13245186E-03, -2.88217274E-02, -7.76463494E-02,
    1.35593274E-01, 1.94987841E-01, 2.46636662E-01, 2.81828203E-01, 2.94315332E-01, 2.81828203E-01, 2.46636662E-01, 1.94987841E-01,
    -1.35593274E-01, -7.76463494E-02, -2.88217274E-02, 6.13245186E-03, 2.58767811E-02, 3.21939290E-02, 2.88757392E-02, 2.04385087E-02,
    -1.09137620E-02, -3.06012286E-03, 1.86581691E-03, 3.89205149E-03, 3.83720193E-03, 2.73370904E-03, 1.49188357E-03, 5.36548976E-04,
];
#[rustfmt::skip]
#[allow(clippy::excessive_precision)]
const PROTO8: [f32; 80] = [
    0.0, 1.56575398E-04, 3.43256425E-04, 5.54620202E-04, 8.23919506E-04, 1.13992507E-03, 1.47640169E-03, 1.78371725E-03,
    2.01182542E-03, 2.10371989E-03, 1.99454554E-03, 1.61656283E-03, 9.02154502E-04, -1.78805361E-04, -1.64973098E-03, -3.49717454E-03,
    5.65949473E-03, 8.02941163E-03, 1.04584443E-02, 1.27472335E-02, 1.46525263E-02, 1.59045603E-02, 1.62208471E-02, 1.53184106E-02,
    1.29371806E-02, 8.85757540E-03, 2.92408442E-03, -4.91578024E-03, -1.46404076E-02, -2.61098752E-02, -3.90751381E-02, -5.31873032E-02,
    6.79989431E-02, 8.29847578E-02, 9.75753918E-02, 1.11196689E-01, 1.23264548E-01, 1.33264415E-01, 1.40753505E-01, 1.45389847E-01,
    1.46955068E-01, 1.45389847E-01, 1.40753505E-01, 1.33264415E-01, 1.23264548E-01, 1.11196689E-01, 9.75753918E-02, 8.29847578E-02,
    -6.79989431E-02, -5.31873032E-02, -3.90751381E-02, -2.61098752E-02, -1.46404076E-02, -4.91578024E-03, 2.92408442E-03, 8.85757540E-03,
    1.29371806E-02, 1.53184106E-02, 1.62208471E-02, 1.59045603E-02, 1.46525263E-02, 1.27472335E-02, 1.04584443E-02, 8.02941163E-03,
    -5.65949473E-03, -3.49717454E-03, -1.64973098E-03, -1.78805361E-04, 9.02154502E-04, 1.61656283E-03, 1.99454554E-03, 2.10371989E-03,
    2.01182542E-03, 1.78371725E-03, 1.47640169E-03, 1.13992507E-03, 8.23919506E-04, 5.54620202E-04, 3.43256425E-04, 1.56575398E-04,
];

/// 12.8's synthesis filter for one channel: V, its 20M-sample history.
#[derive(Clone)]
struct Synth {
    v: [f32; 160],
}

/// Decodes SBC frames. One per stream: each channel's synthesis history carries from frame to frame.
pub struct SbcDecoder {
    synth: [Synth; 2],
    /// The matrixing cosines, N[k][i] (12.8), for 4 and 8 subbands.
    n4: [[f32; 4]; 8],
    n8: [[f32; 8]; 16],
    /// The configuration of the last frame: a change resets the histories.
    last: Option<(usize, Mode)>,
    errors: u64,
}

impl Default for SbcDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl SbcDecoder {
    pub fn new() -> SbcDecoder {
        let n = |k: usize, i: usize, m: usize| ((i as f64 + 0.5) * (k as f64 + m as f64 / 2.0) * std::f64::consts::PI / m as f64).cos() as f32;
        let mut d = SbcDecoder { synth: [Synth { v: [0.0; 160] }, Synth { v: [0.0; 160] }], n4: [[0.0; 4]; 8], n8: [[0.0; 8]; 16], last: None, errors: 0 };
        for (k, row) in d.n4.iter_mut().enumerate() {
            row.iter_mut().enumerate().for_each(|(i, c)| *c = n(k, i, 4));
        }
        for (k, row) in d.n8.iter_mut().enumerate() {
            row.iter_mut().enumerate().for_each(|(i, c)| *c = n(k, i, 8));
        }
        d
    }

    /// One frame from the start of `data` into `pcm`, interleaved by channel: its header and the bytes it took. The
    /// samples are `h.frames() * h.channels()`.
    pub fn frame(&mut self, data: &[u8], pcm: &mut [i16; MAX_SAMPLES]) -> Result<(Header, usize), SbcError> {
        let h = Header::parse(data)?;
        let len = h.bytes();
        let Some(f) = data.get(..len) else { return Err(SbcError::Short) };
        let (nch, m) = (h.channels(), h.subbands);
        let mut r = Bits { b: f, pos: 32 };
        let mut join = [false; 8];
        if h.mode == Mode::Joint {
            for j in join.iter_mut().take(m) {
                *j = r.get(1) == 1;
            }
            join[m - 1] = false; // the last bit is reserved
        }
        let mut scale = [[0u8; 8]; 2];
        for s in scale.iter_mut().take(nch) {
            for v in s.iter_mut().take(m) {
                *v = r.get(4) as u8;
            }
        }
        let covered = r.pos - 32;
        let crc = crc8(crc8(0x0f, &f[1..3], 16), &f[4..], covered);
        if crc != f[3] {
            self.errors += 1;
            return Err(SbcError::Crc);
        }
        let mut bits = [[0u8; 8]; 2];
        allocate(&h, &scale, &mut bits);
        if self.last != Some((m, h.mode)) {
            self.synth = [Synth { v: [0.0; 160] }, Synth { v: [0.0; 160] }];
            self.last = Some((m, h.mode));
        }
        for blk in 0..h.blocks {
            let mut s = [[0f32; 8]; 2];
            for ch in 0..nch {
                for sb in 0..m {
                    let b = bits[ch][sb];
                    if b == 0 {
                        continue;
                    }
                    let q = r.get(u32::from(b)) as f32;
                    let levels = ((1u32 << b) - 1) as f32;
                    let sf = (1u32 << (scale[ch][sb] + 1)) as f32;
                    s[ch][sb] = sf * ((q * 2.0 + 1.0) / levels - 1.0);
                }
            }
            for sb in (0..m).filter(|&sb| join[sb]) {
                (s[0][sb], s[1][sb]) = (s[0][sb] + s[1][sb], s[0][sb] - s[1][sb]);
            }
            for ch in 0..nch {
                let out = &mut pcm[(blk * m * nch + ch)..];
                self.synthesize(ch, &s[ch], m, out, nch);
            }
        }
        Ok((h, len))
    }

    /// 12.8 for one block of channel `ch`: `m` samples into `out`, every `step`th.
    fn synthesize(&mut self, ch: usize, s: &[f32; 8], m: usize, out: &mut [i16], step: usize) {
        let v = &mut self.synth[ch].v;
        v.copy_within(0..18 * m, 2 * m);
        for k in 0..2 * m {
            v[k] = (0..m).map(|i| s[i] * if m == 4 { self.n4[k][i] } else { self.n8[k][i] }).sum();
        }
        let proto: &[f32] = if m == 4 { &PROTO4 } else { &PROTO8 };
        for j in 0..m {
            let mut x = 0f32;
            for i in 0..10 {
                // U from V (12.8): the 5 groups of 2M, each from the first M and the last M of 4M samples.
                let at = j + m * i;
                let u = v[(at / (2 * m)) * 4 * m + if at % (2 * m) < m { at % (2 * m) } else { at % (2 * m) + 2 * m }];
                x += u * proto[at];
            }
            if let Some(o) = out.get_mut(j * step) {
                *o = (x * m as f32 * SYNTH_SIGN).round().clamp(-32768.0, 32767.0) as i16;
            }
        }
    }

    pub fn errors(&self) -> u64 {
        self.errors
    }
}

/// D = -M x Proto (12.8): the window's sign and gain.
const SYNTH_SIGN: f32 = -1.0;

/// A2DP's SBC media payload (A2DP 1.3, 4.3.4): a header byte (fragmented, start, last, the frame count), then the
/// frames. Fragmented frames (a frame larger than the link's MTU, which no phone sends) are dropped and counted.
pub struct SbcPayload {
    dec: SbcDecoder,
    pcm: [i16; MAX_SAMPLES],
    errors: u64,
}

impl Default for SbcPayload {
    fn default() -> Self {
        SbcPayload { dec: SbcDecoder::new(), pcm: [0; MAX_SAMPLES], errors: 0 }
    }
}

impl Codec for SbcPayload {
    fn decode(&mut self, payload: &[u8], out: &mut dyn FnMut(&[i16])) {
        let Some((&head, mut rest)) = payload.split_first() else {
            self.errors += 1;
            return;
        };
        if head & 0x80 != 0 {
            self.errors += 1; // shortcut: fragmented frames are dropped; reassemble them if a phone is seen sending them
            return;
        }
        for _ in 0..head & 0x0f {
            match self.dec.frame(rest, &mut self.pcm) {
                Ok((h, len)) => {
                    let n = h.frames();
                    if h.channels() == 1 {
                        // Mono plays on both sides: spread in place, from the end.
                        for i in (0..n).rev() {
                            (self.pcm[2 * i], self.pcm[2 * i + 1]) = (self.pcm[i], self.pcm[i]);
                        }
                    }
                    out(&self.pcm[..2 * n]);
                    rest = &rest[len..];
                }
                Err(_) => {
                    self.errors += 1;
                    return;
                }
            }
        }
    }

    fn errors(&self) -> u64 {
        self.errors
    }

    fn name(&self) -> &'static str {
        "SBC"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_and_length_follow_the_specification() {
        // 44.1 kHz, 16 blocks, joint stereo, loudness, 8 subbands, bitpool 53: the common phone setting, 119 bytes.
        let h = Header::parse(&[0x9c, 0xbd, 53, 0]).unwrap();
        assert_eq!(h, Header { rate: 44_100, blocks: 16, mode: Mode::Joint, snr: false, subbands: 8, bitpool: 53 });
        assert_eq!(h.bytes(), 119);
        // mSBC's fixed setting as plain SBC: 16 kHz mono, 15 blocks is mSBC only; 16 blocks, bitpool 26 is 57 + 4.
        let m = Header::parse(&[0x9c, 0x31, 26, 0]).unwrap();
        assert_eq!((m.rate, m.blocks, m.mode, m.subbands, m.bytes()), (16_000, 16, Mode::Mono, 8, 4 + 4 + 52));
        assert_eq!(Header::parse(&[0x9c, 0x31, 129, 0]), Err(SbcError::Bitpool));
        assert_eq!(Header::parse(&[0x9d, 0x31, 26, 0]), Err(SbcError::Sync));
        assert_eq!(Header::parse(&[0x9c, 0x31]), Err(SbcError::Short));
    }

    #[test]
    fn the_largest_frame_fits_max_frame() {
        for a in 0..=255u8 {
            for bitpool in [0, 128, 250, 255] {
                if let Ok(h) = Header::parse(&[0x9c, a, bitpool, 0]) {
                    assert!(h.bytes() <= MAX_FRAME && h.frames() * h.channels() <= MAX_SAMPLES, "{h:?}");
                }
            }
        }
    }

    /// The bit allocation spends the whole bitpool whenever the scale factors leave room for it (12.6.3).
    #[test]
    fn allocation_spends_the_bitpool() {
        let h = Header { rate: 44_100, blocks: 16, mode: Mode::Joint, snr: false, subbands: 8, bitpool: 53 };
        let scale = [[9, 8, 8, 7, 6, 5, 4, 3], [7, 6, 5, 5, 4, 3, 2, 2]];
        let mut bits = [[0u8; 8]; 2];
        allocate(&h, &scale, &mut bits);
        let used: u32 = bits.iter().flatten().map(|&b| u32::from(b)).sum();
        assert_eq!(used, 53, "{bits:?}");
        let mono = Header { mode: Mode::Mono, bitpool: 20, ..h };
        let mut bits = [[0u8; 8]; 2];
        allocate(&mono, &scale, &mut bits);
        assert_eq!(bits[0].iter().map(|&b| u32::from(b)).sum::<u32>(), 20, "{bits:?}");
        assert_eq!(bits[1], [0; 8]);
    }

    #[test]
    fn a_bad_crc_is_refused() {
        let mut f = [0u8; 119];
        f[..4].copy_from_slice(&[0x9c, 0xbd, 53, 0]);
        let mut pcm = [0; MAX_SAMPLES];
        let crc = crc8(crc8(0x0f, &f[1..3], 16), &f[4..], 8 + 64);
        f[3] = crc ^ 1;
        assert_eq!(SbcDecoder::new().frame(&f, &mut pcm), Err(SbcError::Crc));
        f[3] = crc;
        assert!(SbcDecoder::new().frame(&f, &mut pcm).is_ok());
        assert_eq!(SbcDecoder::new().frame(&f[..118], &mut pcm), Err(SbcError::Short));
    }

    /// Untrusted input: random bytes (and random bytes behind a valid sync word) never panic.
    #[test]
    fn random_bytes_never_panic() {
        let mut x = 0x2545_f491_4f6c_dd1du64;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let mut p = SbcPayload::default();
        let mut buf = [0u8; 1200];
        for round in 0..20_000 {
            let n = (next() % 1200) as usize;
            buf.iter_mut().take(n).for_each(|b| *b = next() as u8);
            if round % 2 == 0 && n > 2 {
                (buf[0], buf[1]) = ((next() % 16) as u8, 0x9c);
            }
            p.decode(&buf[..n], &mut |pcm| assert!(pcm.len() <= MAX_SAMPLES));
        }
    }
}
