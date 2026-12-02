// SPDX-License-Identifier: GPL-3.0-or-later
//! What a restarted decoder needs to show a picture at once: the latest codec config and every
//! access unit since the last IDR (spec 7.3). Every byte comes from the phone, so nothing here
//! trusts the stream's structure.

use std::collections::VecDeque;
use std::ops::Range;

/// Access units kept since the last IDR.
pub const CAP: usize = 240;
/// Bytes kept: about 4 s at 60 Mbps, so it bounds only a hostile stream.
pub const MAX_BYTES: usize = 32 << 20;

#[derive(Default)]
pub struct GopCache {
    /// The latest SPS and PPS, each with a 4-byte start code; empty until seen.
    sps: Vec<u8>,
    pps: Vec<u8>,
    /// Access units from the last IDR on; empty until the first IDR.
    frames: VecDeque<(u64, Vec<u8>)>,
    bytes: usize,
    /// The frames were replayed since the last IDR.
    replayed: bool,
}

impl GopCache {
    pub fn push(&mut self, pts_us: u64, annexb: &[u8]) {
        let (mut idr, mut frame) = (false, false);
        for nal in nals(annexb) {
            match nal[0] & 0x1f {
                t @ (7 | 8) => {
                    let cached = if t == 7 { &mut self.sps } else { &mut self.pps };
                    let new = [&[0, 0, 0, 1][..], nal].concat();
                    if *cached != new {
                        // The frames cached under the old config do not decode under the new one.
                        *cached = new;
                        self.frames.clear();
                        self.bytes = 0;
                    }
                }
                t @ 1..=5 => (idr, frame) = (idr || t == 5, true), // a coded slice: this is a picture
                _ => {}
            }
        }
        if idr {
            self.frames.clear();
            self.bytes = 0;
            self.replayed = false;
        }
        // shortcut: past a cap the newest are dropped, so a replay can be up to 4 s stale; asking the phone for an IDR is the fix.
        let room = self.frames.len() < CAP && self.bytes + annexb.len() <= MAX_BYTES;
        if frame && (idr || !self.frames.is_empty()) && room {
            self.frames.push_back((pts_us, annexb.to_vec()));
            self.bytes += annexb.len();
        }
    }

    /// The cached config, then the access units since the last IDR, oldest first. The config
    /// takes the first frame's pts, so the parser does not stamp the IDR with an older one.
    /// Until the next IDR, later replays are the config alone: a decoder that failed again after
    /// a replay may have failed on one of those frames.
    pub fn replay(&mut self) -> impl Iterator<Item = (u64, &[u8])> {
        let frames = if std::mem::replace(&mut self.replayed, true) { 0 } else { self.frames.len() };
        let pts = self.frames.front().map_or(0, |f| f.0);
        let config = [&self.sps, &self.pps].into_iter().filter(|c| !c.is_empty()).map(move |c| (pts, c.as_slice()));
        config.chain(self.frames.iter().take(frames).map(|(pts, au)| (*pts, au.as_slice())))
    }

    /// The cached SPS and PPS as one Annex-B buffer.
    pub fn config(&self) -> Vec<u8> {
        [self.sps.as_slice(), &self.pps].concat()
    }
}

/// The highest level_idc the Pi 4 decoder takes: 4.2, which holds 1080p60, the most OneAuto asks for.
pub const MAX_LEVEL: u8 = 42;

/// The buffer with each SPS's level_idc above `MAX_LEVEL` lowered to it, and the first level so
/// lowered; None if no SPS needs it. GStreamer's v4l2 decoder takes its sink caps' levels from the
/// device, so a stream that signals 5.1 (as phones often do) fails to negotiate (R92).
pub fn clamp_sps_level(annexb: &[u8]) -> Option<(Vec<u8>, u8)> {
    // level_idc is byte 3 of the NAL, after the header, profile_idc and the constraint flags. An
    // emulation-prevention byte follows two zero bytes, and the header (0x67) and profile_idc
    // (never 0) are not zero, so byte 3 is the raw level; nonzero for nonzero leaves every zero run as it was.
    let at: Vec<usize> = nal_spans(annexb)
        .filter(|n| n.len() >= 4 && annexb[n.start] & 0x1f == 7 && annexb[n.start + 1] != 0 && annexb[n.start + 3] > MAX_LEVEL)
        .map(|n| n.start + 3)
        .collect();
    let was = annexb[*at.first()?];
    let mut out = annexb.to_vec();
    at.iter().for_each(|&i| out[i] = MAX_LEVEL);
    Some((out, was))
}

/// One line on a video message for the log (R93): its size, first 24 bytes, framing and NAL
/// types, the first 32 of them. "len-prefixed" is AVCC (4-byte lengths, no start codes); "avcC" a decoder config record.
pub fn describe(data: &[u8]) -> String {
    let hex: String = data.iter().take(24).map(|b| format!("{b:02x}")).collect();
    let types = |t: Vec<u8>| {
        let shown = t.iter().take(32).map(u8::to_string).collect::<Vec<_>>().join(",");
        if t.len() > 32 { format!("{shown}... of {}", t.len()) } else { shown }
    };
    let framing = match data {
        [0, 0, 0, 1, ..] => format!("sc4 nal {}", types(nals(data).map(|n| n[0] & 0x1f).collect())),
        [0, 0, 1, ..] => format!("sc3 nal {}", types(nals(data).map(|n| n[0] & 0x1f).collect())),
        [1, _, _, _, _, _, ..] => "avcC?".into(),
        _ => match length_prefixed(data) {
            Some(t) => format!("len-prefixed nal {}", types(t)),
            None => "no start code".into(),
        },
    };
    format!("{} B {hex} {framing}", data.len())
}

/// The NAL types of an AVCC buffer, if it parses as one exactly: 4-byte big-endian lengths.
fn length_prefixed(data: &[u8]) -> Option<Vec<u8>> {
    let (mut at, mut types) = (0, Vec::new());
    while at < data.len() {
        let len = u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?) as usize;
        types.push(*data.get(at + 4)? & 0x1f);
        at = at.checked_add(4 + len)?;
    }
    (at == data.len() && !types.is_empty()).then_some(types)
}

/// The SPS's profile_idc and level_idc, if `config` has one (bytes 1 and 3 of the NAL).
pub fn sps_profile_level(config: &[u8]) -> Option<(u8, u8)> {
    nals(config).find(|n| n[0] & 0x1f == 7 && n.len() >= 4).map(|n| (n[1], n[3]))
}

impl GopCache {
    /// Whether an SPS and a PPS are cached.
    pub fn has_config(&self) -> (bool, bool) {
        (!self.sps.is_empty(), !self.pps.is_empty())
    }
}

/// True if the buffer holds a coded slice (NAL types 1 to 5): a picture, not just config.
pub fn is_picture(annexb: &[u8]) -> bool {
    nals(annexb).any(|nal| matches!(nal[0] & 0x1f, 1..=5))
}

/// True if the buffer holds an IDR slice (NAL type 5): a picture that references none before it.
pub fn is_idr(annexb: &[u8]) -> bool {
    nals(annexb).any(|nal| nal[0] & 0x1f == 5)
}

/// Splits an Annex-B stream at its access unit delimiters (NAL type 9), start codes kept.
/// Anything before the first delimiter goes with the first access unit; no delimiter, none.
pub fn access_units(annexb: &[u8]) -> Vec<&[u8]> {
    let (mut cuts, mut end) = (Vec::new(), 0);
    for nal in nal_spans(annexb) {
        if annexb[nal.start] & 0x1f == 9 {
            // Where the previous NAL ended, so the delimiter keeps its whole start code.
            cuts.push(if cuts.is_empty() { 0 } else { end });
        }
        end = nal.end;
    }
    cuts.push(annexb.len());
    cuts.windows(2).map(|w| &annexb[w[0]..w[1]]).collect()
}

/// The non-empty NAL units in an Annex-B buffer (3- or 4-byte start codes), without start codes.
/// Bytes before the first start code are skipped.
fn nals(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    nal_spans(data).map(|span| &data[span])
}

/// Where each non-empty NAL unit is in an Annex-B buffer, start codes excluded.
pub fn nal_spans(data: &[u8]) -> impl Iterator<Item = Range<usize>> {
    let mut starts = (0..data.len().saturating_sub(2)).filter(|&i| data[i..i + 3] == [0, 0, 1]).peekable();
    std::iter::from_fn(move || loop {
        let begin = starts.next()? + 3;
        let next = starts.peek().copied().unwrap_or(data.len());
        // Trailing zeros belong to the next 4-byte start code, not to this NAL.
        let end = begin + data[begin..next].iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
        if end > begin {
            return Some(begin..end);
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPS: &[u8] = &[0, 0, 0, 1, 0x67, 0x64, 0x00, 0x2a];
    const PPS: &[u8] = &[0, 0, 1, 0x68, 0xee, 0x3c, 0xb0];
    const IDR: &[u8] = &[0, 0, 0, 1, 0x65, 0x88, 0x84];
    const P: &[u8] = &[0, 0, 1, 0x41, 0x9a, 0x02];

    fn replayed(gop: &mut GopCache) -> Vec<(u64, Vec<u8>)> {
        gop.replay().map(|(pts, au)| (pts, au.to_vec())).collect()
    }

    fn nal(start_code_and_nal: &[u8]) -> Vec<u8> {
        let nal = start_code_and_nal.iter().position(|&b| b == 1).unwrap() + 1;
        [&[0, 0, 0, 1][..], &start_code_and_nal[nal..]].concat()
    }

    #[test]
    fn gop_cache_keeps_config_and_frames_since_idr() {
        let mut gop = GopCache::default();
        gop.push(0, P); // before any IDR: undecodable, not kept
        gop.push(5, &[SPS, PPS].concat());
        gop.push(10, IDR);
        gop.push(20, P);
        gop.push(30, P);
        // The config is replayed with the first frame's pts, one NAL per item, 4-byte start codes.
        assert_eq!(
            replayed(&mut gop),
            [(10, nal(SPS)), (10, nal(PPS)), (10, IDR.to_vec()), (20, P.to_vec()), (30, P.to_vec())]
        );
    }

    #[test]
    fn gop_cache_drops_frames_before_a_new_idr() {
        let mut gop = GopCache::default();
        gop.push(0, &[SPS, PPS, IDR].concat());
        gop.push(10, P);
        let new_pps = &[0, 0, 1, 0x68, 0xaa][..];
        gop.push(20, &[new_pps, IDR].concat()); // a PPS alone replaces only the PPS
        gop.push(30, P);
        assert_eq!(
            replayed(&mut gop),
            [(20, nal(SPS)), (20, nal(new_pps)), (20, [new_pps, IDR].concat()), (30, P.to_vec())]
        );
    }

    /// A new SPS (spec 7.3: say, a new resolution) means the cached frames no longer decode.
    #[test]
    fn gop_cache_new_config_drops_the_old_frames() {
        let mut gop = GopCache::default();
        gop.push(0, &[SPS, PPS, IDR].concat());
        gop.push(10, P);
        let new_sps = &[0, 0, 0, 1, 0x67, 0x64, 0x00, 0x28][..];
        gop.push(20, new_sps);
        gop.push(30, P); // before the new stream's IDR: not decodable, not kept
        assert_eq!(replayed(&mut gop), [(0, nal(new_sps)), (0, nal(PPS))]);
        let new_pps = &[0, 0, 1, 0x68, 0xaa][..];
        gop.push(40, &[new_pps, IDR].concat());
        let newer_pps = &[0, 0, 1, 0x68, 0xbb][..];
        gop.push(50, newer_pps); // a PPS alone that differs drops the frames too
        assert_eq!(replayed(&mut gop), [(0, nal(new_sps)), (0, nal(newer_pps))]);
    }

    /// The same config again (in band at every IDR, or a repeated config message) keeps the frames.
    #[test]
    fn gop_cache_same_config_keeps_the_frames() {
        let mut gop = GopCache::default();
        gop.push(0, &[SPS, PPS, IDR].concat());
        gop.push(10, P);
        gop.push(20, &[SPS, PPS].concat());
        gop.push(30, P);
        assert_eq!(
            replayed(&mut gop),
            [(0, nal(SPS)), (0, nal(PPS)), (0, [SPS, PPS, IDR].concat()), (10, P.to_vec()), (30, P.to_vec())]
        );
    }

    /// A restart replays the frames since the IDR once. If the decoder fails again before the next
    /// IDR, one of those frames may be what breaks it: the next replay is the config alone.
    #[test]
    fn gop_cache_second_replay_without_a_new_idr_is_config_only() {
        let mut gop = GopCache::default();
        gop.push(0, &[SPS, PPS, IDR].concat());
        gop.push(10, P);
        let all = [(0, nal(SPS)), (0, nal(PPS)), (0, [SPS, PPS, IDR].concat()), (10, P.to_vec())];
        assert_eq!(replayed(&mut gop), all);
        gop.push(20, P);
        assert_eq!(replayed(&mut gop), [(0, nal(SPS)), (0, nal(PPS))], "a P frame is no new IDR");
        assert_eq!(replayed(&mut gop), [(0, nal(SPS)), (0, nal(PPS))]);
        gop.push(30, IDR);
        assert_eq!(replayed(&mut gop), [(30, nal(SPS)), (30, nal(PPS)), (30, IDR.to_vec())], "a new IDR: frames again");
    }

    #[test]
    fn gop_cache_caps_at_240() {
        let mut gop = GopCache::default();
        gop.push(0, IDR);
        for pts in 1..1000 {
            gop.push(pts, P);
        }
        let frames = replayed(&mut gop);
        // Keeps the IDR and what follows it, so the replay still decodes.
        assert_eq!(frames.len(), CAP);
        assert_eq!(frames[0], (0, IDR.to_vec()));
        assert_eq!(frames[CAP - 1], (CAP as u64 - 1, P.to_vec()));
        gop.push(2000, IDR);
        assert_eq!(replayed(&mut gop), [(2000, IDR.to_vec())]);
        // A hostile phone's 8 MiB messages are capped by size long before 240 of them.
        let big = [P, &[0x55; 1 << 20]].concat();
        for pts in 2001..2100 {
            gop.push(pts, &big);
        }
        assert!(gop.bytes <= MAX_BYTES && gop.bytes > MAX_BYTES - big.len(), "{} bytes", gop.bytes);
        assert_eq!(gop.bytes, gop.frames.iter().map(|f| f.1.len()).sum::<usize>());
    }

    /// Phones often signal level 5.x; the Pi 4 decoder's caps stop at 4.2 (R92).
    #[test]
    fn sps_level_above_42_is_clamped() {
        let sps51 = [0, 0, 0, 1, 0x67, 0x64, 0x00, 51, 0xac, 0xd9];
        let (out, was) = clamp_sps_level(&[&sps51[..], PPS, IDR].concat()).unwrap();
        assert_eq!(was, 51);
        assert_eq!(out, [&[0, 0, 0, 1, 0x67, 0x64, 0x00, 42, 0xac, 0xd9][..], PPS, IDR].concat());
    }

    #[test]
    fn sps_level_41_and_non_sps_are_untouched() {
        assert!(clamp_sps_level(&[0, 0, 0, 1, 0x67, 0x64, 0x00, 41, 0xac]).is_none());
        // Byte 3 above 42 in a PPS, an IDR and a P slice: not a level.
        assert!(clamp_sps_level(&[&[0, 0, 1, 0x68, 0xee, 0x3c, 0xb0][..], &[0, 0, 0, 1, 0x65, 0x88, 0x84, 0xff], &[0, 0, 1, 0x41, 0x9a, 0x02, 0x60]].concat()).is_none());
        assert!(clamp_sps_level(&[0, 0, 1, 0x67, 0x64]).is_none(), "too short to have a level");
    }

    #[test]
    fn sps_level_clamp_takes_3_and_4_byte_start_codes() {
        let au = [&[0, 0, 1, 0x67, 0x4d, 0x40, 52, 0x01][..], &[0, 0, 0, 1, 0x67, 0x64, 0x00, 50, 0x02], IDR].concat();
        let (out, was) = clamp_sps_level(&au).unwrap();
        assert_eq!(was, 52);
        assert_eq!(out, [&[0, 0, 1, 0x67, 0x4d, 0x40, 42, 0x01][..], &[0, 0, 0, 1, 0x67, 0x64, 0x00, 42, 0x02], IDR].concat());
    }

    #[test]
    fn describe_names_the_framing_and_nal_types() {
        assert_eq!(describe(&[SPS, PPS].concat()), "15 B 000000016764002a00000168ee3cb0 sc4 nal 7,8");
        assert!(describe(P).ends_with(" sc3 nal 1"));
        let avcc = [&[0, 0, 0, 3, 0x65, 0x88, 0x84][..], &[0, 0, 0, 2, 0x41, 0x9a]].concat();
        assert_eq!(describe(&avcc), "13 B 0000000365888400000002419a len-prefixed nal 5,1");
        assert!(describe(&[1, 0x64, 0, 0x2a, 0xff, 0xe1, 0]).ends_with(" avcC?"));
        assert!(describe(&[0xff; 40]).ends_with(" no start code"));
        assert_eq!(describe(&[]), "0 B  no start code");
        assert_eq!(sps_profile_level(&[SPS, PPS].concat()), Some((0x64, 0x2a)));
        assert_eq!(sps_profile_level(PPS), None);
    }

    /// The fuzz suite's finding: the line listed every NAL type, so an 8 MiB message of 4-byte units (logged as the
    /// first video config or media, R93) made a multi-MB line. It lists the first 32 and counts the rest.
    #[test]
    fn describe_stays_one_short_line() {
        let line = describe(&[0u8, 0, 1, 0x41].repeat(64 << 10));
        assert!(line.len() <= 256 && line.ends_with(" sc3 nal 1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1... of 65536"), "a {}-byte line: {line:.200}", line.len());
        // AVCC: 4-byte lengths, here of 2-byte units.
        let line = describe(&[0u8, 0, 0, 2, 0x41, 0xff].repeat(64 << 10));
        assert!(line.len() <= 256 && line.contains(" len-prefixed nal 1,1,1") && line.ends_with("... of 65536"), "a {}-byte line: {line:.200}", line.len());
    }

    #[test]
    fn gop_cache_ignores_garbage() {
        let mut gop = GopCache::default();
        for junk in [&[][..], &[0xff; 64 * 1024], &[0, 0, 1], &[0, 0, 0, 1], &[0, 0, 0, 0, 1, 0, 0], &[1, 0, 0]] {
            gop.push(1, junk);
        }
        assert_eq!(replayed(&mut gop), []);
        gop.push(10, IDR);
        gop.push(20, &[0xff; 100]); // no start code: not an access unit
        gop.push(25, &[0, 0, 1, 0x09, 0x10, 0, 0, 1, 0x06, 0x05]); // AUD and SEI: no picture, not an access unit
        assert_eq!(replayed(&mut gop), [(10, IDR.to_vec())]);
        gop.push(30, &[0, 0, 1, 0x67]); // a 1-byte "SPS" is kept as the latest config, and drops the frames
        assert_eq!(replayed(&mut gop), [(0, vec![0, 0, 0, 1, 0x67])]);
    }
}
