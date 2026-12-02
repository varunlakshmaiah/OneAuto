// SPDX-License-Identifier: GPL-3.0-or-later
//! The media packets on an A2DP transport (A2DP 1.3, 4.3.4 and 4.5.4; RFC 3550's RTP header), and the receiver that
//! decodes them into a [`PcmOut`] (a [`Feed`], or the restricted `oneauto-btaudio` process's socket back to OneAuto):
//! a gap in the sequence numbers is played as the silence the timestamps say was lost.

use crate::{Codec, Feed};

/// Where decoded audio goes: interleaved stereo S16 at `rate`.
pub trait PcmOut: Send {
    fn rate(&self) -> u32;
    fn push(&self, pcm: &[i16]);
    /// `frames` of silence for audio a lost packet held.
    fn conceal(&self, frames: usize);
    /// Packets lost past concealing.
    fn lost(&self, packets: u64);
}

impl PcmOut for Feed {
    fn rate(&self) -> u32 {
        Feed::rate(self)
    }
    fn push(&self, pcm: &[i16]) {
        Feed::push(self, pcm);
    }
    fn conceal(&self, frames: usize) {
        Feed::conceal(self, frames);
    }
    fn lost(&self, packets: u64) {
        Feed::lost(self, packets);
    }
}

/// One RTP packet's header fields and its payload.
#[derive(Debug, PartialEq, Eq)]
pub struct Rtp<'a> {
    pub seq: u16,
    pub ts: u32,
    pub marker: bool,
    pub payload: &'a [u8],
}

/// RFC 3550 5.1: version 2, CSRCs, an extension and padding skipped, all within `pkt`; anything else is `None`.
pub fn parse(pkt: &[u8]) -> Option<Rtp<'_>> {
    let &[b0, b1, s0, s1, t0, t1, t2, t3, ..] = pkt else { return None };
    if b0 >> 6 != 2 {
        return None;
    }
    let mut at = 12 + 4 * usize::from(b0 & 0x0f);
    if b0 & 0x10 != 0 {
        let ext = pkt.get(at + 2..at + 4)?;
        at += 4 + 4 * usize::from(u16::from_be_bytes([ext[0], ext[1]]));
    }
    let end = if b0 & 0x20 != 0 { pkt.len().checked_sub(usize::from(*pkt.last()?))? } else { pkt.len() };
    Some(Rtp { seq: u16::from_be_bytes([s0, s1]), ts: u32::from_be_bytes([t0, t1, t2, t3]), marker: b1 & 0x80 != 0, payload: pkt.get(at..end)? })
}

/// A lost stretch longer than this is not filled with silence: the feed rebuffers instead.
const MAX_CONCEAL_MS: u32 = 200;

/// Decodes one stream's packets into its output. The receiving thread's own: no allocation per packet.
pub struct Receiver {
    codec: Box<dyn Codec>,
    feed: Box<dyn PcmOut>,
    rate: u32,
    /// The next sequence number expected, the last timestamp, and the timestamp step between two packets in a row (the
    /// samples a packet holds), once seen: a decoder may give its samples later than its packet (AAC).
    next: Option<(u16, u32)>,
    step: Option<u32>,
    /// Packets that weren't RTP, or came out of order (dropped).
    pub bad: u64,
}

impl Receiver {
    pub fn new(codec: Box<dyn Codec>, out: impl PcmOut + 'static) -> Receiver {
        let rate = out.rate();
        Receiver { codec, feed: Box::new(out), rate, next: None, step: None, bad: 0 }
    }

    pub fn codec(&self) -> &dyn Codec {
        &*self.codec
    }

    /// One packet from the transport.
    pub fn packet(&mut self, pkt: &[u8]) {
        let Some(p) = parse(pkt) else {
            self.bad += 1;
            return;
        };
        if let Some((seq, ts)) = self.next {
            let gap = p.seq.wrapping_sub(seq);
            if gap >= 0x8000 {
                self.bad += 1; // late or repeated: already played around
                return;
            }
            let step = p.ts.wrapping_sub(ts);
            if gap == 0 {
                self.step = Some(step);
            } else {
                // The timestamp counts samples at the stream's rate (A2DP 4.3.4): the lost packets' share of the
                // stretch since the last one, if believable.
                let lost = self.step.map_or(u32::MAX, |s| s.saturating_mul(u32::from(gap)));
                if lost < step && lost <= self.rate / 1000 * MAX_CONCEAL_MS {
                    self.feed.conceal(lost as usize);
                } else {
                    self.feed.lost(u64::from(gap));
                }
            }
        }
        let feed = &self.feed;
        self.codec.decode(p.payload, &mut |pcm| feed.push(pcm));
        self.next = Some((p.seq.wrapping_add(1), p.ts));
    }
}

/// An RTP packet around `payload`, as a phone sends one (payload type 96): for tests and the simulator.
pub fn packet(seq: u16, ts: u32, payload: &[u8], out: &mut Vec<u8>) {
    out.clear();
    out.extend_from_slice(&[0x80, 96]);
    out.extend_from_slice(&seq.to_be_bytes());
    out.extend_from_slice(&ts.to_be_bytes());
    out.extend_from_slice(&[0, 0, 0, 1]);
    out.extend_from_slice(payload);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_fields_and_extensions() {
        let mut v = Vec::new();
        packet(7, 1024, &[1, 2, 3], &mut v);
        assert_eq!(parse(&v), Some(Rtp { seq: 7, ts: 1024, marker: false, payload: &[1, 2, 3] }));
        // One CSRC, an extension of one word, two bytes of padding; the marker.
        let pkt = [0xb1, 0xe0, 0, 9, 0, 0, 1, 0, 0, 0, 0, 1, 9, 9, 9, 9, 0xbe, 0xde, 0, 1, 7, 7, 7, 7, 5, 6, 0, 2];
        assert_eq!(parse(&pkt), Some(Rtp { seq: 9, ts: 256, marker: true, payload: &[5, 6] }));
        assert_eq!(parse(&pkt[..20]), None, "the extension runs past the end");
        assert_eq!(parse(&[0x40, 96, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]), None, "version 1");
        assert_eq!(parse(&[0xa0, 96, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff]), None, "padding longer than the packet");
    }

    #[test]
    fn random_bytes_never_panic() {
        let mut x = 0x9e37_79b9_7f4a_7c15u64;
        let mut buf = [0u8; 64];
        for _ in 0..100_000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let n = (x % 65) as usize;
            buf.iter_mut().enumerate().take(n).for_each(|(i, b)| *b = (x >> (i % 8 * 8)) as u8 ^ i as u8);
            if let Some(p) = parse(&buf[..n]) {
                assert!(p.payload.len() <= n);
            }
        }
    }
}
