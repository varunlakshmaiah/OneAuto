// SPDX-License-Identifier: GPL-3.0-or-later
//! O-3 sub-feature 2: AAC Bluetooth music through GStreamer (gst-libav's avdec_aac_latm, as in the image). The fixture
//! (oneauto-btmusic's tests/fixtures/make.sh) is FFmpeg's LOAS/LATM of a 1 kHz tone; each element goes in RTP as a
//! phone sends it, through the receiver and the restricted helper's decoder into a feed, which must hold the tone.

use oneauto_btaudio::aac::GstAac;
use oneauto_btmusic::rtp::packet;
use oneauto_btmusic::{Codec, Feed, Receiver};

const LOAS: &[u8] = include_bytes!("../../oneauto-btmusic/tests/fixtures/aac44.loas");

/// The LOAS stream's AudioMuxElements, without their 3-byte headers.
fn elements(mut b: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    while b.len() >= 3 && b[0] == 0x56 && b[1] & 0xe0 == 0xe0 {
        let n = (usize::from(b[1] & 0x1f) << 8) | usize::from(b[2]);
        out.push(&b[3..3 + n]);
        b = &b[3 + n..];
    }
    out
}

#[test]
fn aac_from_a_phone_decodes_to_the_tone() {
    let els = elements(LOAS);
    assert!(els.len() > 15, "{} elements", els.len());
    let mut aac = GstAac::new(44_100).unwrap_or_else(|e| panic!("{e} (the CI image has gst-libav)"));
    let mut pcm: Vec<i16> = Vec::new();
    // As a phone sends them: one element a packet, about 23 ms apart (here 5).
    for e in &els {
        aac.decode(e, &mut |p| pcm.extend_from_slice(p));
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    // The decoder's last frames come on its own thread: taken at the next calls (an empty payload counts an error).
    for _ in 0..40 {
        std::thread::sleep(std::time::Duration::from_millis(25));
        aac.decode(&[], &mut |p| pcm.extend_from_slice(p));
    }
    assert_eq!(aac.errors(), 40, "only the empty payloads");
    let ms = pcm.len() / 2 * 1000 / 44_100;
    assert!(ms >= 400, "decoded {ms} ms of {}", els.len() * 1024 * 1000 / 44_100);
    // A quarter second well inside the tone (past the decoder's delay, before the last frame's padding).
    let left: Vec<i16> = pcm.chunks(2).map(|f| f[0]).skip(4410).take(44_100 / 4).collect();
    let crossings = left.windows(2).filter(|w| w[0] < 0 && w[1] >= 0).count();
    assert!(crossings.abs_diff(250) <= 2, "{crossings} rising crossings in 0.25 s, 250 for 1 kHz");
}

/// The same through RTP and the receiver into a feed, as the transport's reader thread does.
#[test]
fn aac_through_the_receiver_fills_the_feed() {
    let els = elements(LOAS);
    let aac = GstAac::new(44_100).unwrap_or_else(|e| panic!("{e}"));
    let feed = Feed::new(44_100);
    let mut rx = Receiver::new(Box::new(aac), feed.clone());
    let mut pkt = Vec::new();
    // 15 packets, about 350 ms: under the feed's 500 ms, which nothing reads here.
    for (i, e) in els.iter().take(15).enumerate() {
        packet(i as u16, i as u32 * 1024, e, &mut pkt);
        rx.packet(&pkt);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let s = feed.stats();
    assert!(s.fill_ms >= 200, "{s:?}");
    assert_eq!((rx.bad, rx.codec().errors(), s.concealed), (0, 0, 0));
}
