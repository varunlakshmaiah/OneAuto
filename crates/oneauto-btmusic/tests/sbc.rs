// SPDX-License-Identifier: GPL-3.0-or-later
//! The decoder against BlueZ's libsbc: tests/fixtures/make.sh encoded two tones with libsbc in four configurations
//! (joint stereo 44.1 kHz at bitpool 53 as phones send, stereo 48 kHz by SNR, dual channel 32 kHz with 4 subbands, mono
//! 16 kHz), and kept libsbc's own decode. Ours must match it to well under a bit of 16.

use oneauto_btmusic::rtp::packet;
use oneauto_btmusic::sbc::{MAX_SAMPLES, SbcDecoder, SbcPayload};
use oneauto_btmusic::{Feed, Receiver};

const DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/");

fn fixture(name: &str) -> (Vec<u8>, Vec<i16>) {
    let sbc = std::fs::read(format!("{DIR}{name}.sbc")).unwrap();
    let raw = std::fs::read(format!("{DIR}{name}.raw")).unwrap();
    (sbc, raw.as_chunks::<2>().0.iter().map(|&b| i16::from_le_bytes(b)).collect())
}

/// Every frame of `sbc`, decoded in order, with each frame's length.
fn decode_all(sbc: &[u8]) -> (Vec<i16>, Vec<usize>) {
    let (mut dec, mut pcm, mut out, mut lens, mut at) = (SbcDecoder::new(), [0i16; MAX_SAMPLES], Vec::new(), Vec::new(), 0);
    while at < sbc.len() {
        let (h, len) = dec.frame(&sbc[at..], &mut pcm).unwrap_or_else(|e| panic!("frame at {at}: {e:?}"));
        out.extend_from_slice(&pcm[..h.frames() * h.channels()]);
        lens.push(len);
        at += len;
    }
    (out, lens)
}

fn snr_db(reference: &[i16], ours: &[i16]) -> f64 {
    let signal: f64 = reference.iter().map(|&r| f64::from(r).powi(2)).sum();
    let noise: f64 = reference.iter().zip(ours).map(|(&r, &o)| (f64::from(r) - f64::from(o)).powi(2)).sum();
    10.0 * (signal / noise.max(1e-9)).log10()
}

#[test]
fn matches_libsbc_in_every_mode() {
    for name in ["j44", "s48", "d32", "m16"] {
        let (sbc, reference) = fixture(name);
        let (ours, _) = decode_all(&sbc);
        assert_eq!(ours.len(), reference.len(), "{name}: samples");
        let snr = snr_db(&reference, &ours);
        let worst = reference.iter().zip(&ours).map(|(&r, &o)| (i32::from(r) - i32::from(o)).abs()).max().unwrap();
        println!("{name}: SNR against libsbc {snr:.1} dB, worst sample {worst}");
        assert!(snr > 60.0 && worst <= 8, "{name}: SNR {snr:.1} dB, worst sample off by {worst}");
    }
}

/// As a phone sends it: five frames a packet, RTP around them; one packet lost on the way is five frames of silence,
/// in their place, and the rest of the stream plays on in step.
#[test]
fn a_stream_with_a_lost_packet_plays_on_in_step() {
    let (sbc, reference) = fixture("j44");
    let (_, lens) = decode_all(&sbc);
    let feed = Feed::new(44_100);
    let mut rx = Receiver::new(Box::new(SbcPayload::default()), feed.clone());
    let (mut at, mut seq, mut ts, mut pkt) = (0, 100u16, 5000u32, Vec::new());
    for (i, chunk) in lens.chunks(5).enumerate() {
        let len: usize = chunk.iter().sum();
        let mut payload = vec![chunk.len() as u8];
        payload.extend_from_slice(&sbc[at..at + len]);
        packet(seq, ts, &payload, &mut pkt);
        if i != 2 {
            rx.packet(&pkt);
        }
        (at, seq, ts) = (at + len, seq.wrapping_add(1), ts + 128 * chunk.len() as u32);
    }
    let s = feed.stats();
    assert_eq!((s.concealed, s.lost, rx.bad), (5 * 128, 0, 0), "{s:?}");
    // Everything is there, at the reference's length: what was decoded plus the concealed silence.
    let mut out = vec![0f32; reference.len()];
    feed.end();
    feed.take(44_100, &mut out);
    assert_eq!(feed.stats().underruns, 0);
    let played: Vec<i16> = out.iter().map(|&v| v as i16).collect();
    let lost = 2 * 5 * 128 * 2..3 * 5 * 128 * 2;
    assert!(played[lost.clone()].iter().all(|&v| v == 0), "the lost packet is silence");
    // After the loss the synthesis history differs for one frame; from the packet after, it matches libsbc again.
    let after = 4 * 5 * 128 * 2..reference.len() - 64;
    assert!(snr_db(&reference[after.clone()], &played[after]) > 30.0);
}

/// Out of order or repeated packets are dropped, not played twice.
#[test]
fn a_late_packet_is_dropped() {
    let (sbc, _) = fixture("j44");
    let (_, lens) = decode_all(&sbc);
    let feed = Feed::new(44_100);
    let mut rx = Receiver::new(Box::new(SbcPayload::default()), feed.clone());
    let mut pkt = Vec::new();
    let payload = [&[1u8][..], &sbc[..lens[0]]].concat();
    packet(10, 0, &payload, &mut pkt);
    rx.packet(&pkt);
    rx.packet(&pkt);
    packet(9, 0, &payload, &mut pkt);
    rx.packet(&pkt);
    assert_eq!(rx.bad, 2);
    assert_eq!(rx.codec().errors(), 0);
}
