// SPDX-License-Identifier: GPL-3.0-or-later
//! M6 Tasks 16, 18 and 19: the video pipeline on the CI fixtures (tools/make-media-fixtures.sh, which tools/ci.sh runs
//! into ONEAUTO_MEDIA_FIXTURES). CI has no V4L2 decoder, so H.264 and HEVC take the software path, as everything does
//! here; the hardware paths are hardware items (M6-16, M6-18).
#![cfg(target_os = "linux")]

use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use gstreamer_video::VideoInfo;
use oneauto::audio::{LOCAL_RATES, device_rate};
use oneauto::media::pipeline::{MediaFrame, Opts, PipeEvent, Pipeline, TrackInfo};
use oneauto::media::subs::{Cue, Cues};
use oneauto::video::clock_pacer::ClockPacer;
use oneauto::video::local::LocalFrames;

fn fixture(name: &str) -> PathBuf {
    let dir = std::env::var("ONEAUTO_MEDIA_FIXTURES").expect("ONEAUTO_MEDIA_FIXTURES is unset: run tools/ci.sh, which makes the fixtures");
    PathBuf::from(dir).join(name)
}

fn opts(audio_track: Option<usize>, subtitle: Option<usize>, start_ms: u64) -> Opts {
    Opts { out_rate_for: Box::new(|r| device_rate(false, Some(r), &LOCAL_RATES)), audio_track, video: true, subtitle, start_ms }
}

/// A frame's pts, size, pixel aspect ratio and video format.
#[derive(Debug)]
struct Seen {
    pts_us: u64,
    w: u32,
    h: u32,
    par: (i32, i32),
    format: String,
}

/// What a played file gave until its end (or `until_us` of audio): frames, audio pts and samples, cues and events.
#[derive(Default)]
struct Played {
    frames: Vec<Seen>,
    audio: Vec<(u64, Vec<i32>)>,
    cues: Vec<Cue>,
    events: Vec<PipeEvent>,
}

fn play(name: &str, o: Opts, until_us: Option<u64>) -> Result<Played, String> {
    let p = Pipeline::open(&fixture(name), o).map_err(|e| e.to_string())?;
    p.play();
    let mut out = p.video_out().ok_or("no video")?;
    let (mut got, deadline) = (Played::default(), Instant::now() + Duration::from_secs(60));
    loop {
        while let Some(f) = out.frame() {
            let MediaFrame::Raw(r) = f else { return Err("a dmabuf frame in CI".into()) };
            let format = VideoInfo::from_caps(r.sample.caps().unwrap()).map(|i| format!("{:?}", i.format())).unwrap_or_default();
            got.frames.push(Seen { pts_us: r.pts_us, w: r.w, h: r.h, par: r.par, format });
        }
        got.cues.extend(std::iter::from_fn(|| out.cue()));
        if let Some(a) = p.audio(Duration::from_millis(5)) {
            let end = a.0;
            got.audio.push(a);
            if until_us.is_some_and(|u| end >= u) {
                // Audio can be 0.5 s in before the first software-decoded picture is out (a fast audio path on a runner): wait for it.
                let wait = Instant::now() + Duration::from_secs(5);
                while got.frames.is_empty() && p.has_video() && Instant::now() < wait {
                    if let Some(MediaFrame::Raw(r)) = out.frame() {
                        got.frames.push(Seen { pts_us: r.pts_us, w: r.w, h: r.h, par: r.par, format: String::new() });
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
                got.events.extend(p.events());
                return Ok(got);
            }
            continue;
        }
        let new = p.events();
        if let Some(PipeEvent::Error(e)) = new.iter().find(|e| matches!(e, PipeEvent::Error(_))) {
            return Err(e.clone());
        }
        let done = new.contains(&PipeEvent::Eos);
        got.events.extend(new);
        if done {
            return Ok(got);
        }
        assert!(Instant::now() < deadline, "{name}: no end within 60 s");
    }
}

fn tracks(events: &[PipeEvent]) -> Option<(Vec<TrackInfo>, usize)> {
    events.iter().rev().find_map(|e| if let PipeEvent::Tracks(t, i) = e { Some((t.clone(), *i)) } else { None })
}

/// Zero crossings a second in a stereo S32 run's left channel: which of the test tones it is.
fn crossings_per_s(samples: &[i32], rate: u32) -> f64 {
    let left: Vec<i32> = samples.iter().step_by(2).copied().collect();
    let n = left.windows(2).filter(|w| (w[0] < 0) != (w[1] < 0)).count();
    n as f64 * f64::from(rate) / left.len().max(1) as f64
}

#[test]
fn each_container_fixture_demuxes() {
    for (name, w, h, min) in [
        ("h264-high-360p.mp4", 640, 360, 55),
        ("h264-main-360p.mov", 640, 360, 55),
        ("h264.ts", 640, 360, 55),
        ("h264.flv", 640, 360, 55),
        ("h264.avi", 640, 360, 55),
        ("tracks-subs.mkv", 320, 240, 95),
        ("vp8.webm", 640, 360, 55),
        ("vp9.webm", 640, 360, 55),
        ("hevc-main.mp4", 640, 360, 55),
        ("mpeg4-xvid.avi", 640, 360, 55),
        ("mpeg2.ts", 640, 360, 55),
        ("mpeg2.mpg", 640, 360, 55),
    ] {
        let got = play(name, opts(None, None, 0), None).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(got.frames.len() >= min, "{name}: {} frames", got.frames.len());
        assert!(got.frames.iter().all(|f| (f.w, f.h) == (w, h)), "{name}: {:?}", got.frames[0]);
        // Never backwards; an MPEG program stream can repeat a timestamp where frames carry none (seen on a 4-core runner).
        assert!(got.frames.windows(2).all(|p| p[0].pts_us <= p[1].pts_us), "{name}: pts going backwards");
        assert!(got.frames[0].pts_us < got.frames[got.frames.len() - 1].pts_us, "{name}: pts not rising");
        assert!(!got.audio.is_empty(), "{name}: no sound");
        let video = got.events.iter().find_map(|e| if let PipeEvent::Video { decoder, .. } = e { Some(decoder.clone()) } else { None });
        // Software in CI: gst-libav's.
        assert!(video.is_some_and(|d| d.starts_with("avdec_")), "{name}: {:?}", got.events);
    }
}

/// R115: a file in a format the image has no decoder for fails its open at once with a reason people can read
/// ("format not supported: …"), never a hang; CI's GStreamer could decode them, so the refusal is R152's table's.
#[test]
fn dropped_formats_fail_cleanly_and_fast() {
    for (name, label) in [("theora.ogv", "Theora"), ("msmpeg4v3.avi", "DivX 3"), ("wmv2.wmv", "WMV"), ("flv1.flv", "Flash")] {
        let t = Instant::now();
        let e = Pipeline::open(&fixture(name), opts(None, None, 0)).err().unwrap_or_else(|| panic!("{name} opened"));
        assert_eq!(e.to_string(), format!("format not supported: {label} video"), "{name}");
        assert!(t.elapsed() < Duration::from_secs(5), "{name}: {:?} to fail", t.elapsed());
    }
}

/// R152: software frames come as I420, whatever the decoder gives (10-bit converted).
#[test]
fn software_frames_are_i420() {
    for name in ["vp9.webm", "h264-hi10p.mkv", "hevc-main10.mkv"] {
        let got = play(name, opts(None, None, 0), None).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(!got.frames.is_empty() && got.frames.iter().all(|f| f.format == "I420"), "{name}: {:?}", got.frames.first());
    }
}

#[test]
fn par_carried() {
    let got = play("anamorphic.mkv", opts(None, None, 0), None).unwrap();
    assert_eq!((got.frames[0].w, got.frames[0].h, got.frames[0].par), (720, 480, (32, 27)));
}

/// R151: a video without sound plays (on its own clock); one too large for software is refused, and is no crash.
#[test]
fn video_only_and_too_large() {
    let p = Pipeline::open(&fixture("h264-noaudio.mp4"), opts(None, None, 0)).unwrap();
    assert!(p.has_video() && !p.has_audio());
    let got = play("h264-noaudio.mp4", opts(None, None, 0), None).unwrap();
    assert!(got.frames.len() >= 55);
    let e = Pipeline::open(&fixture("vp9-1440p.webm"), opts(None, None, 0)).err().expect("refused");
    assert!(e.to_string().contains("too large for software decoding on the Pi"), "{e}");
    assert!(Pipeline::open(&fixture("bad-truncated.mp4"), opts(None, None, 0)).is_err());
}

#[test]
fn two_audio_tracks_listed_with_language() {
    let got = play("tracks-subs.mkv", opts(None, None, 0), None).unwrap();
    let (audio, playing) = tracks(&got.events).expect("no tracks");
    let langs: Vec<Option<&str>> = audio.iter().map(|t| t.language.as_deref()).collect();
    assert_eq!(langs, [Some("en"), Some("fr")], "GStreamer gives ISO 639-1 where there is one");
    assert!(audio.iter().all(|t| t.codec == "AAC" && t.channels == 1), "{audio:?}");
    assert_eq!(playing, 0, "the first is the default");
    let subs = got.events.iter().rev().find_map(|e| if let PipeEvent::Subtitles(s) = e { Some(s.clone()) } else { None }).unwrap();
    assert_eq!(subs.iter().map(|t| t.codec.as_str()).collect::<Vec<_>>(), ["SRT", "ASS"], "named by the file's streams");
}

/// Task 18: the stream the file flags as default plays, else the first.
#[test]
fn default_track_flag_wins() {
    let got = play("tracks-default.mkv", opts(None, None, 0), Some(1_000_000)).unwrap();
    assert_eq!(tracks(&got.events).map(|t| t.1), Some(1));
    let samples: Vec<i32> = got.audio.iter().flat_map(|a| a.1.clone()).collect();
    let hz = crossings_per_s(&samples, 48_000) / 2.0;
    assert!((600.0..720.0).contains(&hz), "the 660 Hz track, not {hz:.0} Hz");
    let first = play("tracks-default.mkv", opts(Some(0), None, 0), Some(1_000_000)).unwrap();
    let hz = crossings_per_s(&first.audio.iter().flat_map(|a| a.1.clone()).collect::<Vec<_>>(), 48_000) / 2.0;
    assert!((400.0..480.0).contains(&hz), "asked for track 0: {hz:.0} Hz");
}

/// Task 18: a track switch is a new pipeline at the position, with the other track: it goes on within 1 s of it.
#[test]
fn audio_track_switch_keeps_position_within_1s() {
    let before = play("tracks-subs.mkv", opts(Some(0), None, 0), Some(1_500_000)).unwrap();
    let at = before.audio.last().unwrap().0;
    let after = play("tracks-subs.mkv", opts(Some(1), None, at / 1000), Some(at + 500_000)).unwrap();
    let first = after.audio[0].0;
    assert!(first.abs_diff(at) <= 1_000_000, "stopped at {at} µs, went on at {first} µs");
    let pts: Vec<u64> = after.frames.iter().take(5).map(|f| f.pts_us).collect();
    assert!(pts.first().is_some_and(|p| p.abs_diff(at) <= 1_000_000), "the picture too: at {at}, audio from {first}, frames {pts:?}");
    let hz = crossings_per_s(&after.audio.iter().flat_map(|a| a.1.clone()).collect::<Vec<_>>(), 48_000) / 2.0;
    assert!((600.0..720.0).contains(&hz), "the other track: {hz:.0} Hz");
}

/// Task 18, O-13: a seek lands both streams where it was asked; the clock pacer, reset, shows the new frames and none
/// from before.
#[test]
fn seek_flushes_audio_and_pacer() {
    let p = Pipeline::open(&fixture("tracks-subs.mkv"), opts(None, None, 0)).unwrap();
    p.play();
    let mut out = p.video_out().unwrap();
    let mut pacer = ClockPacer::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    while pacer.wants() && Instant::now() < deadline {
        if let Some(f) = out.frame() {
            pacer.push(f.pts_us(), f.pts_us());
        }
        let _ = p.audio(Duration::from_millis(5));
    }
    p.seek(2_300);
    pacer.reset();
    let audio = std::iter::from_fn(|| p.audio(Duration::from_millis(50))).find(|a| !a.1.is_empty()).unwrap();
    assert!((2_250_000..2_350_000).contains(&audio.0), "audio from 2.3 s: {} µs", audio.0);
    let deadline = Instant::now() + Duration::from_secs(10);
    let frame = loop {
        if let Some(f) = out.frame() {
            break f;
        }
        assert!(Instant::now() < deadline, "no frame after the seek");
        std::thread::sleep(Duration::from_millis(2));
    };
    assert!((2_250_000..2_350_000).contains(&frame.pts_us()), "video from 2.3 s: {} µs", frame.pts_us());
    pacer.push(frame.pts_us(), frame.pts_us());
    assert_eq!(pacer.on_vblank(Some(audio.0)), Some(frame.pts_us()), "only the new frame is there to show");
}

/// The first decoded audio and video after a seek: the earliest pts of each.
fn after_seek(p: &Pipeline, out: &mut impl LocalFrames) -> (u64, u64) {
    let deadline = Instant::now() + Duration::from_secs(10);
    let audio = loop {
        match p.audio(Duration::from_millis(50)) {
            Some((pts, s)) if !s.is_empty() => break pts,
            _ => assert!(Instant::now() < deadline, "no audio after the seek"),
        }
    };
    let frame = loop {
        if let Some(f) = out.frame() {
            break f.pts_us();
        }
        assert!(Instant::now() < deadline, "no frame after the seek");
        std::thread::sleep(Duration::from_millis(2));
    };
    (audio, frame)
}

/// O-13: the seek bar lands where it is let go. The maintainer's clips have one key frame in 8 s, and a key-unit seek
/// took every touch on the bar back to the start; here one key frame in 6 s, sought to 3 s and then to 4.5 s.
#[test]
fn seek_lands_where_asked_far_from_a_key_frame() {
    let p = Pipeline::open(&fixture("h264-one-key.mp4"), opts(None, None, 0)).unwrap();
    p.play();
    let mut out = p.video_out().unwrap();
    for ms in [3_000, 4_500] {
        p.seek(ms);
        let (audio, frame) = after_seek(&p, &mut out);
        let near = |us: u64| us.abs_diff(ms * 1000) <= 100_000;
        assert!(near(audio) && near(frame), "sought to {ms} ms: audio from {audio} µs, the picture from {frame} µs");
    }
}

#[test]
fn text_pad_gives_cues() {
    let got = play("tracks-subs.mkv", opts(None, Some(0), 0), None).unwrap();
    let mut cues = Cues::default();
    got.cues.iter().cloned().for_each(|c| cues.push(c));
    assert_eq!(cues.at(1_000), Some("First cue"), "{:?}", got.cues);
    assert_eq!(cues.at(2_500), Some("Second & last"), "pango's &amp; undone");
    assert_eq!(cues.at(1_700), None);
    let ass = play("tracks-subs.mkv", opts(None, Some(1), 0), None).unwrap();
    let mut cues = Cues::default();
    ass.cues.iter().cloned().for_each(|c| cues.push(c));
    assert_eq!(cues.at(1_000), Some("ASS one, with a comma"), "{:?}", ass.cues);
    let none = play("tracks-subs.mkv", opts(None, None, 0), None).unwrap();
    assert!(none.cues.is_empty(), "no subtitle chosen: none");
}

/// R155: the cues come with the stream, ahead of the clock that shows them: each is in hand once the decoded audio is
/// half a second past its start (the clock, the audio at the speaker, lags what is decoded by the mixer's lead), its
/// own thread given 100 ms to hand it over (this test decodes far faster than real time).
#[test]
fn embedded_srt_cues_follow_clock() {
    let p = Pipeline::open(&fixture("tracks-subs.mkv"), opts(None, Some(0), 0)).unwrap();
    p.play();
    let mut out = p.video_out().unwrap();
    let (mut cues, mut seen) = (Cues::default(), Vec::new());
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        while out.frame().is_some() {}
        while let Some(c) = out.cue() {
            cues.push(c);
        }
        let Some((pts, _)) = p.audio(Duration::from_millis(20)) else {
            if p.events().contains(&PipeEvent::Eos) {
                break;
            }
            continue;
        };
        for (at, want) in [(1_000_000u64, Some("First cue")), (1_700_000, None), (2_500_000, Some("Second & last"))] {
            if pts >= at + 500_000 && !seen.contains(&at) {
                seen.push(at);
                let until = Instant::now() + Duration::from_millis(100);
                while cues.at(at / 1000) != want && Instant::now() < until {
                    std::thread::sleep(Duration::from_millis(2));
                    while let Some(c) = out.cue() {
                        cues.push(c);
                    }
                }
                assert_eq!(cues.at(at / 1000), want, "at {at} µs");
            }
        }
    }
    assert_eq!(seen.len(), 3, "the audio reached each cue");
}

/// The QEMU check's lines for videos (Task 21): both streams, and the decoders that did them; `--list-decoders` says
/// whether the hardware ones are registered.
#[test]
fn media_check_video_lines() {
    let files = ["h264-high-360p.mp4", "h264-noaudio.mp4", "vp9-1440p.webm", "wmv2.wmv"].map(fixture);
    let out = Command::new(env!("CARGO_BIN_EXE_oneauto")).arg("--media-check").args(&files).arg("--list-decoders").output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(out.status.code(), Some(1), "the 1440p file failed: {text}");
    assert_eq!(lines.len(), 6, "{text}");
    let f = |i: usize| files[i].display().to_string();
    assert!(lines[0].starts_with(&format!("media-check: {}: audio AAC 48000\u{2192}48000 ", f(0))), "{}", lines[0]);
    assert!(lines[0].contains("; video h264 640x360 ") && lines[0].ends_with(" frames (avdec_h264)"), "{}", lines[0]);
    assert_eq!(lines[1], format!("media-check: {}: video h264 640x360 60 frames (avdec_h264)", f(1)), "2 s at 30 fps, no sound");
    assert!(lines[2].starts_with(&format!("media-check: {}: error ", f(2))) && lines[2].contains("too large"), "{}", lines[2]);
    assert_eq!(lines[3], format!("media-check: {}: error format not supported: WMV video", f(3)), "R115");
    assert_eq!(lines[4..], ["media-check: v4l2h264dec: absent", "media-check: v4l2slh265dec: absent"]);
}
