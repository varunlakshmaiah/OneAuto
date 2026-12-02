// SPDX-License-Identifier: GPL-3.0-or-later
//! Decoder checks that run anywhere GStreamer is installed (the Docker image); the hardware ones are in decode_pi.rs.

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app::AppSink;
use oneauto::video::decode::{DecodeError, Decoder};
use oneauto::video::gop::{access_units, is_picture};

#[test]
fn missing_decoder_is_reported() {
    gst::init().unwrap();
    if gst::ElementFactory::find("v4l2h264dec").is_some() {
        return; // a Pi: decode_pi.rs covers the decoder itself
    }
    assert_eq!(Decoder::new().err(), Some(DecodeError::Missing("v4l2h264dec (gstreamer1.0-plugins-good)")));
}

/// The fixture the Pi tests rely on, decoded in software: 60 High-profile frames of 1920x1080 at 60 fps.
#[test]
fn fixture_is_1080p60_h264() {
    gst::init().unwrap();
    let clip = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/clip-1080p.h264");
    let pipeline = gst::parse::launch(&format!(
        "filesrc location={clip} ! video/x-h264,stream-format=byte-stream ! h264parse ! video/x-h264,profile=high \
         ! avdec_h264 ! appsink name=sink sync=false"
    ))
    .unwrap()
    .downcast::<gst::Pipeline>()
    .unwrap();
    let sink = pipeline.by_name("sink").and_downcast::<AppSink>().unwrap();
    pipeline.set_state(gst::State::Playing).unwrap();
    let mut frames = 0;
    while let Some(sample) = sink.try_pull_sample(gst::ClockTime::from_seconds(10)) {
        let caps = sample.caps().unwrap().structure(0).unwrap();
        assert_eq!((caps.get::<i32>("width").unwrap(), caps.get::<i32>("height").unwrap()), (1920, 1080));
        assert_eq!(caps.get::<gst::Fraction>("framerate").unwrap(), gst::Fraction::new(60, 1));
        frames += 1;
    }
    pipeline.set_state(gst::State::Null).unwrap();
    assert_eq!(frames, 60);
}

/// The Pi tests push the fixture one access unit at a time, as the phone does.
#[test]
fn fixture_splits_into_60_access_units() {
    let clip = include_bytes!("fixtures/clip-1080p.h264");
    let aus = access_units(clip);
    assert_eq!(aus.len(), 60);
    assert!(aus.concat() == clip, "the split loses or adds bytes");
    for au in &aus {
        assert!(au.starts_with(&[0, 0, 0, 1, 9]) && is_picture(au));
    }
    let idrs: Vec<usize> = (0..60).filter(|&i| aus[i].windows(4).any(|w| w == [0, 0, 1, 0x65])).collect();
    assert_eq!(idrs, [0, 30]);
}
