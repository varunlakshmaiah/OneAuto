// SPDX-License-Identifier: GPL-3.0-or-later
//! M6 Task 8: the audio pipeline on the CI fixtures (tools/make-media-fixtures.sh, which tools/ci.sh runs into
//! ONEAUTO_MEDIA_FIXTURES). GStreamer's own FLAC, MP3, AC-3 and DTS decoders are ranked out, so these run on
//! gst-libav's, as the image does (R140, Task 9). The QEMU `--media-check` runs prove the image's own versions.
#![cfg(target_os = "linux")]

use std::path::PathBuf;
use std::process::Command;
use std::sync::Once;
use std::time::{Duration, Instant};

use oneauto::audio::{LOCAL_RATES, device_rate};
use oneauto::media::pipeline::{Opts, PipeEvent, Pipeline, Tags, audio_caps};

/// The image has none of these: gst-libav decodes those formats there.
const RANKS: &str = "flacdec:0,mpg123audiodec:0,a52dec:0,dtsdec:0";

fn fixture(name: &str) -> PathBuf {
    static RANK: Once = Once::new();
    // SAFETY: once, before this process's first gst::init, which reads it; no other thread reads the environment then.
    RANK.call_once(|| unsafe { std::env::set_var("GST_PLUGIN_FEATURE_RANK", RANKS) });
    let dir = std::env::var("ONEAUTO_MEDIA_FIXTURES").expect("ONEAUTO_MEDIA_FIXTURES is unset: run tools/ci.sh, which makes the fixtures");
    PathBuf::from(dir).join(name)
}

/// Every sample of `name` delivered at `out_rate_for`'s rate, and every event, or the error.
fn decode(name: &str, out_rate_for: impl Fn(u32) -> u32 + Send + 'static) -> Result<(Vec<i32>, Vec<PipeEvent>), String> {
    let opts = Opts { out_rate_for: Box::new(out_rate_for), audio_track: None, video: false, subtitle: None, start_ms: 0 };
    let p = Pipeline::open(&fixture(name), opts).map_err(|e| e.to_string())?;
    p.play();
    let (deadline, mut samples, mut events) = (Instant::now() + Duration::from_secs(60), Vec::new(), Vec::new());
    loop {
        if let Some((_, s)) = p.audio(Duration::from_millis(50)) {
            samples.extend(s);
            continue;
        }
        let new = p.events();
        if let Some(PipeEvent::Error(e)) = new.iter().find(|e| matches!(e, PipeEvent::Error(_))) {
            return Err(e.clone());
        }
        let done = new.contains(&PipeEvent::Eos);
        events.extend(new);
        if done {
            return Ok((samples, events));
        }
        assert!(Instant::now() < deadline, "{name}: no end within 60 s");
    }
}

/// As local music plays with no phone, on a device that takes every rate: the file's own rate.
fn native(r: u32) -> u32 {
    device_rate(false, Some(r), &LOCAL_RATES)
}

fn format(events: &[PipeEvent]) -> (String, u32, u32) {
    events
        .iter()
        .find_map(|e| match e {
            PipeEvent::Format { codec, native_rate, out_rate, channels, .. } => {
                assert!(*channels >= 1);
                Some((codec.clone(), *native_rate, *out_rate))
            }
            _ => None,
        })
        .expect("a format event")
}

fn source(name: &str) -> Vec<i32> {
    std::fs::read(fixture(name)).unwrap().as_chunks::<4>().0.iter().map(|b| i32::from_le_bytes(*b)).collect()
}

/// R97, R150: lossless files reach the mixer as their PCM, shifted to 32 bits, at their own rate.
#[test]
fn lossless_fixtures_bit_exact() {
    for (file, src, codec, rate) in [
        ("pcm-s16-44k1.wav", "src-44k1.s32", "PCM", 44_100),
        ("pcm-s24-96k.wav", "src-96k.s32", "PCM", 96_000),
        ("pcm-s16-44k1.aiff", "src-44k1.s32", "PCM", 44_100),
        ("flac-s16-44k1.flac", "src-44k1.s32", "FLAC", 44_100),
        ("flac-s24-88k2.flac", "src-88k2.s32", "FLAC", 88_200),
        ("flac-s24-96k.flac", "src-96k.s32", "FLAC", 96_000),
        ("flac-s24-176k4.flac", "src-176k4.s32", "FLAC", 176_400),
        ("flac-s24-192k.flac", "src-192k.s32", "FLAC", 192_000),
        ("alac-s16-44k1.m4a", "src-44k1.s32", "ALAC", 44_100),
        ("alac-s24-96k.m4a", "src-96k.s32", "ALAC", 96_000),
    ] {
        let (got, events) = decode(file, native).unwrap_or_else(|e| panic!("{file}: {e}"));
        assert_eq!(format(&events), (codec.to_string(), rate, rate), "{file}");
        let want = source(src);
        assert_eq!(got.len(), want.len(), "{file}: sample count");
        let first_diff = got.iter().zip(&want).position(|(g, w)| g != w);
        assert_eq!(first_diff, None, "{file}: {:?} vs {:?}", first_diff.map(|i| got[i]), first_diff.map(|i| want[i]));
    }
}

/// Lossy and multichannel formats decode, downmixed to stereo, at the rate asked for, and are not silence.
#[test]
fn lossy_fixtures_decode() {
    for (file, seconds) in [
        ("mp3-128.mp3", 2.0),
        ("aac-lc.m4a", 2.0),
        ("aac-lc.aac", 2.0),
        ("vorbis.ogg", 2.0),
        ("opus.opus", 2.0),
        ("wmav2.wma", 2.0),
        ("ac3-51.ac3", 2.0),
        ("eac3-51.eac3", 2.0),
        ("dts-51.dts", 2.0),
    ] {
        let (got, events) = decode(file, |_| 48_000).unwrap_or_else(|e| panic!("{file}: {e}"));
        let (_, _, out) = format(&events);
        assert_eq!(out, 48_000, "{file}");
        let (frames, want) = (got.len() / 2, (seconds * 48_000.0) as usize);
        assert!(frames * 100 >= want * 95 && frames * 100 <= want * 105, "{file}: {frames} frames, want about {want}");
        let loud = got.iter().filter(|s| s.unsigned_abs() > 1 << 24).count();
        assert!(loud > got.len() / 10, "{file}: mostly silence ({loud} of {})", got.len());
    }
}

/// §2.5: the LAME header's delay and padding are trimmed, so two halves of one sine add up to it, sample for sample,
/// and the join does not click.
#[test]
fn mp3_gapless_sample_count() {
    let (a, ea) = decode("gapless-1.mp3", native).unwrap();
    let (b, _) = decode("gapless-2.mp3", native).unwrap();
    assert_eq!(format(&ea).1, 44_100);
    assert_eq!((a.len() / 2, b.len() / 2), (44_223, 88_200 - 44_223), "each half's own length");
    // ffmpeg's sine is 1/8 of full scale: a 440 Hz step between samples is at most 2π·440/44100 of that.
    let step = |x: i32, y: i32| (i64::from(x) - i64::from(y)).abs();
    let most = (f64::from(i32::MAX) / 8.0 * 2.0 * std::f64::consts::PI * 440.0 / 44_100.0 * 1.5) as i64;
    let join = step(a[a.len() - 2], b[0]);
    assert!(join <= most, "a click at the join: {join} > {most}");
}

/// R150: with a phone up (or a device that does not take the rate) a 96 kHz file is delivered at 48 kHz.
#[test]
fn resampled_to_48k_when_asked() {
    let (got, events) = decode("flac-s24-96k.flac", |r| device_rate(true, Some(r), &LOCAL_RATES)).unwrap();
    assert_eq!(format(&events), ("FLAC".to_string(), 96_000, 48_000));
    let frames = got.len() / 2;
    assert!(frames.abs_diff(96_000) <= 96, "{frames} frames for 2 s at 48 kHz");
    assert_eq!(audio_caps(48_000), "audio/x-raw,format=S32LE,layout=interleaved,channels=2,rate=48000");
}

#[test]
fn tags_from_pipeline() {
    let (_, events) = decode("mp3-128.mp3", native).unwrap();
    let tags = events.iter().rev().find_map(|e| if let PipeEvent::Tags(t) = e { Some(t.clone()) } else { None });
    let want = Tags { title: Some("Fixture Tone".into()), artist: Some("OneAuto CI".into()), album: Some("Synthetic".into()) };
    assert_eq!(tags, Some(want));
    let duration = events.iter().find_map(|e| if let PipeEvent::Duration(ms) = e { Some(*ms) } else { None });
    assert!(duration.is_some_and(|ms| ms.abs_diff(2000) < 100), "{duration:?}");
}

/// R148: a damaged file is an error, never a panic or a hang.
#[test]
fn corrupt_file_is_error_not_panic() {
    for file in ["bad-truncated.m4a", "bad-random.mp3", "no-such-file.mp3"] {
        assert!(decode(file, native).is_err(), "{file} decoded");
    }
}

/// The QEMU check's line (Task 13): codec, rate→delivered, frames, and the decoder that did it.
#[test]
fn media_check_cli_lines() {
    let files = ["flac-s24-96k.flac", "mp3-128.mp3", "bad-random.mp3"].map(fixture);
    let out = Command::new(env!("CARGO_BIN_EXE_oneauto")).arg("--media-check").args(&files).env("GST_PLUGIN_FEATURE_RANK", RANKS).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(out.status.code(), Some(1), "a file failed: {text}");
    assert_eq!(lines.len(), 3, "{text}");
    let f = files[0].display();
    assert_eq!(lines[0], format!("media-check: {f}: audio FLAC 96000\u{2192}96000 192000 samples (avdec_flac)"));
    assert!(lines[1].starts_with(&format!("media-check: {}: audio MP3 44100\u{2192}44100 ", files[1].display())), "{}", lines[1]);
    assert!(lines[1].ends_with(" samples (avdec_mp3float)") || lines[1].ends_with(" samples (avdec_mp3)"), "{}", lines[1]);
    assert!(lines[2].starts_with(&format!("media-check: {}: error ", files[2].display())), "{}", lines[2]);
    // R158: the registry's cost alone, for the QEMU check.
    let out = Command::new(env!("CARGO_BIN_EXE_oneauto")).args(["--media-check", "--init-only"]).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && text.starts_with("media-check: gst init ") && text.trim_end().ends_with(" ms"), "{text}");
}
