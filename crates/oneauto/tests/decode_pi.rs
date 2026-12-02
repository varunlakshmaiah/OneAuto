// SPDX-License-Identifier: GPL-3.0-or-later
//! The hardware decoder on the Pi (v4l2h264dec). All ignored; run on the Pi with
//! `cargo test -p oneauto --test decode_pi -- --ignored` (the hardware test plan).

use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};

use oneauto::video::decode::{DecodedFrame, Decoder};
use oneauto::video::gop;

const CLIP: &[u8] = include_bytes!("fixtures/clip-1080p.h264");
const FRAME_US: u64 = 16_667;

/// The clip's 60 access units, split at its access unit delimiters (tests/decode.rs checks the split).
fn access_units() -> Vec<&'static [u8]> {
    gop::access_units(CLIP)
}

fn assert_1080p_dmabuf(f: &DecodedFrame) {
    assert_eq!((f.width, f.height), (1920, 1080));
    assert!(f.fd.as_raw_fd() >= 0);
    assert!(f.strides[0] >= 1920 && f.strides[1] >= 1920, "strides {:?}", f.strides);
    assert!(f.offsets[1] >= f.offsets[0] + f.strides[0] * 1080, "offsets {:?}", f.offsets);
}

/// Takes frames until `want` have come or `timeout` passes, checking each and dropping it at
/// once so the decoder never runs short of buffers. Returns how many came.
fn drain(dec: &mut Decoder, want: usize, timeout: Duration) -> usize {
    let end = Instant::now() + timeout;
    let mut n = 0;
    while n < want {
        match dec.try_frame() {
            Some(f) => {
                assert_1080p_dmabuf(&f);
                n += 1;
            }
            None if Instant::now() >= end => break,
            None => std::thread::sleep(Duration::from_millis(2)),
        }
    }
    n
}

/// Pushes access units with increasing pts; returns how many frames came out on the way.
fn push_aus(dec: &mut Decoder, aus: &[&[u8]], pts: &mut u64) -> usize {
    let mut n = 0;
    for au in aus {
        dec.push(*pts, au).unwrap();
        *pts += FRAME_US;
        n += drain(dec, usize::MAX, Duration::ZERO);
    }
    n
}

#[test]
#[ignore = "needs the Pi's v4l2h264dec"]
fn decodes_the_clip_to_nv12_dmabufs() {
    let mut dec = Decoder::new().unwrap();
    let mut n = push_aus(&mut dec, &access_units(), &mut 0);
    n += drain(&mut dec, 55usize.saturating_sub(n), Duration::from_secs(5));
    assert!(n >= 55, "{n} frames");
}

#[test]
#[ignore = "needs the Pi's v4l2h264dec"]
fn restart_shows_a_picture_immediately() {
    let aus = access_units();
    let mut dec = Decoder::new().unwrap();
    push_aus(&mut dec, &aus[..40], &mut 0); // the last IDR is frame 30
    dec.restart().unwrap();
    assert_eq!(drain(&mut dec, 1, Duration::from_secs(2)), 1, "no picture from the cached config and frames since the IDR");
}

#[test]
#[ignore = "needs the Pi's v4l2h264dec"]
fn new_config_restarts_cleanly() {
    let aus = access_units();
    let sei = aus[0].windows(5).position(|w| w == [0, 0, 0, 1, 0x06]).unwrap();
    let config = &aus[0][..sei]; // AUD, SPS and PPS
    let mut dec = Decoder::new().unwrap();
    let mut pts = 0;
    push_aus(&mut dec, &aus, &mut pts);
    dec.push(pts, config).unwrap(); // a codec config message, as the phone sends when video restarts
    dec.restart().unwrap();
    drain(&mut dec, usize::MAX, Duration::from_secs(1)); // the replayed frames since the last IDR
    let mut n = push_aus(&mut dec, &aus, &mut pts);
    n += drain(&mut dec, 55usize.saturating_sub(n), Duration::from_secs(5));
    assert!(n >= 55, "{n} frames after the new config");
}

/// Fixture AUs 31-39 with each slice kept to its start code, NAL header and 3 more bytes and
/// the rest overwritten with 0xFF: malformed H.264 that still gets past the parser.
fn malformed(aus: &[&[u8]]) -> Vec<Vec<u8>> {
    aus[31..40]
        .iter()
        .map(|au| {
            let mut au = au.to_vec();
            let slices: Vec<_> = gop::nal_spans(&au).filter(|nal| matches!(au[nal.start] & 0x1f, 1..=5)).collect();
            for nal in slices {
                au[(nal.start + 4).min(nal.end)..nal.end].fill(0xff);
            }
            au
        })
        .collect()
}

/// Malformed slices after a real IDR (the decoder drops anything before its first sync point).
/// v4l2h264dec posts no error for a bad bitstream, so either an error or concealed pictures is
/// fine; what matters is that restart() recovers. Its Docker twin is in src/video/decode.rs.
#[test]
#[ignore = "needs the Pi's v4l2h264dec"]
fn garbage_restarts_the_pipeline() {
    let aus = access_units();
    let mut dec = Decoder::new().unwrap();
    let mut pts = 0;
    push_aus(&mut dec, &aus[..31], &mut pts);
    for au in malformed(&aus) {
        if dec.push(pts, &au).is_err() {
            break;
        }
        pts += FRAME_US;
        drain(&mut dec, usize::MAX, Duration::ZERO);
    }
    drain(&mut dec, usize::MAX, Duration::from_millis(500));
    dec.restart().unwrap();
    drain(&mut dec, usize::MAX, Duration::from_secs(1)); // the replay
    let mut n = push_aus(&mut dec, &aus, &mut pts);
    n += drain(&mut dec, 55usize.saturating_sub(n), Duration::from_secs(5));
    assert!(n >= 55, "{n} frames after the restart");
}

/// The pacer holds up to 6 frames and the display 3; decoding must go on meanwhile. 30 more
/// frames, not just a 10th, so the appsink's own 2-frame queue cannot satisfy the test alone.
#[test]
#[ignore = "needs the Pi's v4l2h264dec"]
fn downstream_can_hold_9_frames() {
    let aus = access_units();
    let mut dec = Decoder::new().unwrap();
    let (mut next, mut pts) = (aus.iter().cycle(), 0);
    let mut push = |dec: &mut Decoder| {
        dec.push(pts, next.next().unwrap()).unwrap();
        pts += FRAME_US;
    };
    let mut held = Vec::new();
    let end = Instant::now() + Duration::from_secs(5);
    while held.len() < 9 {
        assert!(Instant::now() < end, "only {} frames", held.len());
        push(&mut dec);
        held.extend(dec.try_frame());
    }
    let (end, mut more) = (Instant::now() + Duration::from_secs(2), 0);
    while more < 30 {
        assert!(Instant::now() < end, "{more} frames within 2 s while 9 are held");
        push(&mut dec);
        more += drain(&mut dec, 30 - more, Duration::from_millis(5));
    }
    held.iter().for_each(assert_1080p_dmabuf);
}
