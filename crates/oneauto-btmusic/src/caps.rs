// SPDX-License-Identifier: GPL-3.0-or-later
//! A2DP's codec information elements (A2DP 1.3, 4.3.2 SBC and 4.5.2 MPEG-2/4 AAC): what OneAuto's sink endpoints
//! offer BlueZ, the configuration picked from a phone's capabilities when OneAuto starts the stream, and the rate and
//! channels a configuration means. A configuration comes from the phone through BlueZ: it is checked, never trusted.

/// BlueZ's codec ids (`Media1.RegisterEndpoint`'s `Codec`).
pub const SBC: u8 = 0x00;
pub const AAC: u8 = 0x02;

/// SBC: every rate, mode, block length, subband count and allocation; bitpool 2 to 64 (BlueZ's own high-quality
/// limit; a phone's SBC-XQ dual channel at 44.1 kHz fits under it).
pub const SBC_CAPS: [u8; 4] = [0xff, 0xff, 2, 64];
/// AAC: MPEG-2 and MPEG-4 AAC LC, 44.1 and 48 kHz, mono or stereo, VBR, up to 320 kbit/s.
pub const AAC_CAPS: [u8; 6] = [0xc0, 0x01, 0x8c, 0x80 | (320_000u32 >> 16) as u8, (320_000u32 >> 8) as u8, 320_000u32 as u8];

/// The bitpool OneAuto asks for when it picks: A2DP's recommended high quality.
const SBC_BITPOOL: u8 = 53;

/// A stream's configuration as OneAuto plays it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Config {
    pub codec: u8,
    pub rate: u32,
    pub channels: u8,
}

impl Config {
    /// "SBC · 44.1 kHz", for Now Playing.
    pub fn label(&self) -> String {
        let name = if self.codec == AAC { "AAC" } else { "SBC" };
        format!("{name} · {} kHz", f64::from(self.rate) / 1000.0)
    }
}

/// The one bit set in `bits` under `mask` that `pref` ranks first (each a single bit), or `None`.
fn pick(bits: u8, pref: &[u8]) -> Option<u8> {
    pref.iter().copied().find(|&b| bits & b != 0)
}

/// Our SBC configuration from the phone's capabilities: 44.1 kHz then 48, joint stereo then stereo, dual, mono; 16
/// blocks, 8 subbands, loudness; the bitpool at 53 within the phone's range.
pub fn select_sbc(caps: &[u8]) -> Option<[u8; 4]> {
    let &[a, b, min, max] = caps else { return None };
    let rate = pick(a & 0xf0, &[0x20, 0x10, 0x40, 0x80])?;
    let mode = pick(a & 0x0f, &[0x01, 0x02, 0x04, 0x08])?;
    let blocks = pick(b & 0xf0, &[0x10, 0x20, 0x40, 0x80])?;
    let subbands = pick(b & 0x0c, &[0x04, 0x08])?;
    let alloc = pick(b & 0x03, &[0x01, 0x02])?;
    let (min, max) = (min.max(SBC_CAPS[2]), max.min(SBC_CAPS[3]));
    (min <= max).then(|| [rate | mode, blocks | subbands | alloc, min, SBC_BITPOOL.clamp(min, max)])
}

/// Our AAC configuration from the phone's: MPEG-4 LC then MPEG-2 LC, 48 kHz then 44.1, stereo then mono, VBR if both
/// do it, the bitrate the lower of the two.
pub fn select_aac(caps: &[u8]) -> Option<[u8; 6]> {
    let &[obj, f1, f2, b3, b4, b5] = caps else { return None };
    let obj = pick(obj & AAC_CAPS[0], &[0x40, 0x80])?;
    let (f1, f2) = match pick(f2 & 0x80, &[0x80]) {
        Some(f) => (0, f),
        None => (pick(f1 & 0x01, &[0x01])?, 0),
    };
    let ch = pick(caps[2] & 0x0c, &[0x04, 0x08])?;
    let vbr = b3 & 0x80 & AAC_CAPS[3];
    let theirs = u32::from(b3 & 0x7f) << 16 | u32::from(b4) << 8 | u32::from(b5);
    let br = if theirs == 0 { 320_000 } else { theirs.min(320_000) };
    Some([obj, f1, f2 | ch, vbr | (br >> 16) as u8, (br >> 8) as u8, br as u8])
}

/// The rate and channels of a configuration BlueZ gave (`SetConfiguration`): exactly one rate and one mode set, or
/// `None` (refused).
pub fn parse(codec: u8, config: &[u8]) -> Option<Config> {
    let one = |v: u8| v.count_ones() == 1;
    match (codec, config) {
        (SBC, &[a, b, min, max]) => {
            let (rate, mode) = (a & 0xf0, a & 0x0f);
            let ok = one(rate) && one(mode) && one(b & 0xf0) && one(b & 0x0c) && one(b & 0x03) && min <= max && min >= 2;
            let rate = [(0x80, 16_000), (0x40, 32_000), (0x20, 44_100), (0x10, 48_000)].into_iter().find(|&(b, _)| b == rate)?.1;
            ok.then_some(Config { codec, rate, channels: if mode == 0x08 { 1 } else { 2 } })
        }
        (AAC, &[obj, f1, f2, ..]) if config.len() == 6 => {
            let rates = u16::from(f1) << 8 | u16::from(f2 & 0xf0);
            let rate = match rates {
                0x0100 => 44_100,
                0x0080 => 48_000,
                _ => return None,
            };
            let ch = f2 & 0x0c;
            (one(obj & 0xc0) && obj & 0x3f == 0 && one(ch)).then_some(Config { codec, rate, channels: if ch == 0x08 { 1 } else { 2 } })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sbc_picks_high_quality_from_a_phone() {
        // A typical phone: 44.1 and 48 kHz, every mode, 4–16 blocks, both subbands and allocations, bitpool 2–53.
        let cfg = select_sbc(&[0x3f, 0xff, 2, 53]).unwrap();
        assert_eq!(cfg, [0x21, 0x15, 2, 53]);
        assert_eq!(parse(SBC, &cfg), Some(Config { codec: SBC, rate: 44_100, channels: 2 }));
        // A phone that only does 48 kHz mono, bitpool up to 30.
        assert_eq!(select_sbc(&[0x18, 0x15, 2, 30]), Some([0x18, 0x15, 2, 30]));
        assert_eq!(select_sbc(&[0x0f, 0xff, 2, 53]), None, "no rate");
        assert_eq!(select_sbc(&[0x3f, 0xff, 70, 80]), None, "a bitpool range past ours");
        assert_eq!(select_sbc(&[0x3f, 0xff]), None);
    }

    #[test]
    fn a_configuration_needs_one_choice_of_each() {
        assert_eq!(parse(SBC, &[0x31, 0x15, 2, 53]), None, "two rates");
        assert_eq!(parse(SBC, &[0x23, 0x15, 2, 53]), None, "two modes");
        assert_eq!(parse(SBC, &[0x21, 0x15, 2]), None);
        assert_eq!(parse(SBC, &[0x28, 0x15, 2, 53]).map(|c| c.channels), Some(1));
        assert_eq!(parse(7, &[0x21, 0x15, 2, 53]), None, "another codec");
    }

    #[test]
    fn aac_picks_and_parses() {
        // An Android phone: MPEG-2/4 LC, 44.1 and 48 kHz, stereo, VBR, 320 kbit/s.
        let cfg = select_aac(&[0xc0, 0x01, 0x84, 0x84, 0xe2, 0x00]).unwrap();
        assert_eq!(cfg, [0x40, 0x00, 0x84, 0x84, 0xe2, 0x00]);
        assert_eq!(parse(AAC, &cfg), Some(Config { codec: AAC, rate: 48_000, channels: 2 }));
        // An iPhone: MPEG-2 LC only, 44.1 kHz, no VBR, 256 kbit/s.
        let cfg = select_aac(&[0x80, 0x01, 0x04, 0x03, 0xe8, 0x00]).unwrap();
        assert_eq!(cfg, [0x80, 0x01, 0x04, 0x03, 0xe8, 0x00]);
        assert_eq!(parse(AAC, &cfg).map(|c| c.rate), Some(44_100));
        assert_eq!(parse(AAC, &[0x40, 0x01, 0x84, 0x84, 0xe2, 0x00]), None, "two rates");
        assert_eq!(select_aac(&[0x20, 0x01, 0x84, 0x84, 0xe2, 0x00]), None, "LTP only");
        assert_eq!(AAC_CAPS, [0xc0, 0x01, 0x8c, 0x84, 0xe2, 0x00]);
        assert_eq!(Config { codec: AAC, rate: 44_100, channels: 2 }.label(), "AAC · 44.1 kHz");
    }
}
