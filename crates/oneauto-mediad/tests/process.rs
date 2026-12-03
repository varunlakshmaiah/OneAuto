// SPDX-License-Identifier: GPL-3.0-or-later
//! Decoder isolation: the real `oneauto-mediad` process (limits and system-call filters on, as under root) against the
//! in-process pipeline on the CI media fixtures (tools/make-media-fixtures.sh; ONEAUTO_MEDIA_FIXTURES, which tools/ci.sh
//! sets). OneAuto's side is `RemoteTrack`, the `Track` the media thread plays. Covered: PCM and events identical to the
//! in-process path, hostile files (zero-length, truncated, random, bit-flipped) ending only their own track, the helper
//! killed mid-track and started again, seek, pause and end, and the protocol's bounds on a live connection.
#![cfg(target_os = "linux")]

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::{Mutex, Once};
use std::time::{Duration, Instant};

use oneauto::audio::{LOCAL_RATES, device_rate};
use oneauto::media::pipeline::{Opts, PipeEvent, Pipeline};
use oneauto::media::remote::RemoteTrack;
use oneauto::media::run::Track;
use oneauto_mediad::{MAX_PAYLOAD, Msg, NATIVE_RATES, fd, read_msg};

/// The image has none of these: gst-libav decodes those formats there (as tests/media_audio.rs).
const RANKS: &str = "flacdec:0,mpg123audiodec:0,a52dec:0,dtsdec:0";

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("oneauto-mediad-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// GStreamer's registry made once, by gst-inspect (the helper may not exec gst-plugin-scanner, nor write a registry),
/// and used by this process and the helpers.
fn registry() -> PathBuf {
    static SETUP: Once = Once::new();
    let reg = std::env::temp_dir().join(format!("oneauto-mediad-registry-{}.bin", std::process::id()));
    SETUP.call_once(|| {
        let ok = Command::new("gst-inspect-1.0").arg("fdsrc").env("GST_REGISTRY", &reg).env("GST_PLUGIN_FEATURE_RANK", RANKS).output().unwrap().status.success();
        assert!(ok && reg.exists(), "no registry made");
        // SAFETY: once, before this process's first gst::init, which reads them.
        unsafe {
            std::env::set_var("GST_REGISTRY", &reg);
            std::env::set_var("GST_REGISTRY_UPDATE", "no");
            std::env::set_var("GST_PLUGIN_FEATURE_RANK", RANKS);
        }
    });
    reg
}

fn fixture(name: &str) -> PathBuf {
    registry();
    let dir = std::env::var("ONEAUTO_MEDIA_FIXTURES").expect("ONEAUTO_MEDIA_FIXTURES is unset: run tools/ci.sh, which makes the fixtures");
    PathBuf::from(dir).join(name)
}

/// The helper process, killed and reaped when dropped; `start` is what root's request does.
struct Helper {
    dir: PathBuf,
    child: Mutex<Option<Child>>,
}

impl Helper {
    fn new(name: &str) -> Helper {
        let h = Helper { dir: tmp(name), child: Mutex::new(None) };
        h.start();
        h
    }
    fn socket(&self) -> PathBuf {
        self.dir.join("sock")
    }
    /// As oneauto-power's `mediad`: none started while one runs.
    fn start(&self) {
        let mut c = self.child.lock().unwrap();
        if c.as_mut().is_some_and(|c| c.try_wait().unwrap().is_none()) {
            return;
        }
        *c = Some(Command::new(env!("CARGO_BIN_EXE_oneauto-mediad")).arg(self.socket()).env("GST_REGISTRY", registry()).env("GST_REGISTRY_UPDATE", "no").spawn().unwrap());
    }
    fn kill(&self) {
        let mut c = self.child.lock().unwrap();
        let c = c.as_mut().unwrap();
        c.kill().unwrap();
        c.wait().unwrap();
    }
    fn alive(&self) -> bool {
        self.child.lock().unwrap().as_mut().is_some_and(|c| c.try_wait().unwrap().is_none())
    }
    fn open(&self, path: &Path, start_ms: u64) -> Result<RemoteTrack, String> {
        RemoteTrack::open(&self.socket(), &|| self.start(), path, opts(start_ms)).map_err(|e| e.0)
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        if let Some(c) = self.child.lock().unwrap().as_mut() {
            let _ = c.kill();
            let _ = c.wait();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn opts(start_ms: u64) -> Opts {
    // As local music plays with no phone, on a device that takes every rate, except that 88.2 kHz and up are brought to
    // 48 kHz: both rules appear in the table.
    let out = |r: u32| if r > 50_000 { 48_000 } else { device_rate(false, Some(r), &LOCAL_RATES) };
    Opts { out_rate_for: Box::new(out), audio_track: None, video: false, subtitle: None, start_ms }
}

/// All the samples of a track played to its end (or its error), and every event.
fn play_out(t: &dyn Track) -> (Vec<i32>, Vec<PipeEvent>, Option<String>) {
    t.play();
    let (end, mut samples, mut events) = (Instant::now() + Duration::from_secs(60), Vec::new(), Vec::new());
    loop {
        if let Some((_, s)) = t.audio(Duration::from_millis(50)) {
            samples.extend(s);
            continue;
        }
        let new = t.events();
        let error = new.iter().find_map(|e| if let PipeEvent::Error(e) = e { Some(e.clone()) } else { None });
        let done = new.contains(&PipeEvent::Eos);
        events.extend(new);
        if done || error.is_some() {
            return (samples, events, error);
        }
        assert!(Instant::now() < end, "no end within 60 s");
    }
}

fn first<T>(events: &[PipeEvent], f: impl Fn(&PipeEvent) -> Option<T>) -> Option<T> {
    events.iter().find_map(f)
}

/// The same file through both paths: every sample, the format, the length and the tags equal.
#[test]
fn the_helper_decodes_what_the_pipeline_does() {
    let h = Helper::new("equal");
    for name in [
        "pcm-s16-44k1.wav",
        "pcm-s24-96k.wav",
        "flac-s16-44k1.flac",
        "flac-s24-192k.flac",
        "alac-s16-44k1.m4a",
        "aac-lc.m4a",
        "aac-lc.aac",
        "art-aac.m4a",
        "art-flac.flac",
        "mp3-128.mp3",
        "gapless-1.mp3",
        "vorbis.ogg",
        "opus.opus",
        "wmav2.wma",
        "ac3-51.ac3",
        "dts-51.dts",
    ] {
        let path = fixture(name);
        if !path.exists() {
            panic!("{name}: not in the fixtures");
        }
        let local = Pipeline::open(&path, opts(0)).unwrap_or_else(|e| panic!("{name}: {e}"));
        let (want, want_events, e) = play_out(&local);
        assert_eq!(e, None, "{name}");
        drop(local);
        let remote = h.open(&path, 0).unwrap_or_else(|e| panic!("{name}: {e}"));
        let (got, got_events, e) = play_out(&remote);
        assert_eq!(e, None, "{name}");
        assert!(!want.is_empty(), "{name}");
        assert_eq!(got.len(), want.len(), "{name}: sample count");
        assert!(got == want, "{name}: samples differ");
        let fmt = |ev: &[PipeEvent]| first(ev, |e| matches!(e, PipeEvent::Format { .. }).then(|| e.clone()));
        assert_eq!(fmt(&got_events), fmt(&want_events), "{name}: format");
        let dur = |ev: &[PipeEvent]| first(ev, |e| if let PipeEvent::Duration(d) = e { Some(*d) } else { None });
        assert_eq!(dur(&got_events), dur(&want_events), "{name}: duration");
        let tags = |ev: &[PipeEvent]| ev.iter().rev().find_map(|e| if let PipeEvent::Tags(t) = e { Some(t.clone()) } else { None });
        assert_eq!(tags(&got_events), tags(&want_events), "{name}: tags");
        let tracks = |ev: &[PipeEvent]| ev.iter().rev().find_map(|e| if let PipeEvent::Tracks(t, i) = e { Some((t.clone(), *i)) } else { None });
        assert_eq!(tracks(&got_events), tracks(&want_events), "{name}: tracks");
        assert!(got_events.iter().filter(|e| **e == PipeEvent::Eos).count() == 1, "{name}: one end");
    }
}

/// A start position and a table rate are the pipeline's too (gapless trimming is the decoder's, so the MP3 pair above
/// carries it).
#[test]
fn a_start_position_is_the_pipelines() {
    let h = Helper::new("start");
    let path = fixture("flac-s16-44k1.flac");
    let local = Pipeline::open(&path, opts(1000)).unwrap();
    let (want, _, _) = play_out(&local);
    let (got, _, e) = play_out(&h.open(&path, 1000).unwrap());
    assert_eq!(e, None);
    assert!(got == want && got.len() < 44_100 * 2 * 3 / 2 && !got.is_empty());
}

/// What a hostile or broken file does to one track: an error at the open, an error while playing, or an end (early,
/// or with garbage decoded). Never a hang (`play_out` ends within 60 s) and never more than that track.
fn try_file(h: &Helper, path: &Path) -> Result<(usize, Option<String>), String> {
    let t = h.open(path, 0)?;
    let (samples, _, error) = play_out(&t);
    Ok((samples.len(), error))
}

/// Zero-length, truncated, random and bit-flipped files: each ends its own track, the helper may die and is started
/// again, and a good file plays afterwards.
#[test]
fn hostile_files_end_only_their_track() {
    let h = Helper::new("hostile");
    let dir = tmp("hostile-files");
    let read = |n: &str| std::fs::read(fixture(n)).unwrap();
    let (flac, aac, mp3) = (read("flac-s16-44k1.flac"), read("aac-lc.m4a"), read("mp3-128.mp3"));
    let flip = |b: &[u8], step: usize| {
        let mut b = b.to_vec();
        for i in (64..b.len()).step_by(step) {
            b[i] ^= 0x5a;
        }
        b
    };
    let files: Vec<(&str, Vec<u8>)> = vec![
        ("zero.mp3", vec![]),
        ("zero.flac", vec![]),
        ("text.m4a", b"this is not audio at all\n".repeat(100)),
        ("trunc.flac", flac[..flac.len() / 3].to_vec()),
        ("trunc-tiny.flac", flac[..40].to_vec()),
        ("trunc.m4a", aac[..aac.len() / 2].to_vec()),
        ("flip.flac", flip(&flac, 97)),
        ("flip.m4a", flip(&aac, 211)),
        ("flip.mp3", flip(&mp3, 53)),
        ("zeros.mp3", vec![0u8; 100_000]),
        ("ff.mp3", vec![0xffu8; 100_000]),
        ("bad-random.mp3", read("bad-random.mp3")),
        ("bad-truncated.m4a", read("bad-truncated.m4a")),
    ];
    let good = fixture("mp3-128.mp3");
    for (name, bytes) in &files {
        let p = dir.join(name);
        std::fs::write(&p, bytes).unwrap();
        let r = try_file(&h, &p);
        eprintln!("{name}: {r:?}");
        // The helper that served it (or a new one the next open asks for) still decodes a good file.
        let (n, e) = try_file(&h, &good).unwrap_or_else(|e| panic!("after {name}: {e}"));
        assert!(e.is_none() && n > 44_100 * 2, "after {name}: {n} samples, {e:?}");
    }
    // Not files at all: a FIFO and a directory open nothing here (OneAuto's side never hands them over).
    let fifo = dir.join("fifo.mp3");
    rustix::fs::mknodat(rustix::fs::CWD, &fifo, rustix::fs::FileType::Fifo, rustix::fs::Mode::from_raw_mode(0o600), 0).unwrap();
    assert!(h.open(&fifo, 0).is_err() && h.open(&dir, 0).is_err());
}

/// The helper killed in the middle of a track: the track ends with an error once what was already sent is played, the
/// app's side goes on, and the next open asks for a new helper (`start`) and plays the file to its end.
#[test]
fn a_killed_helper_ends_the_track_and_the_next_open_respawns_it() {
    let h = Helper::new("crash");
    let t = h.open(&fixture("flac-s24-192k.flac"), 0).unwrap();
    t.play();
    assert!(t.audio(Duration::from_secs(5)).is_some(), "no first sample");
    h.kill();
    assert!(!h.alive());
    let end = Instant::now() + Duration::from_secs(20);
    let error = loop {
        while t.audio(Duration::from_millis(20)).is_some() {} // what it had sent first
        if let Some(e) = t.events().into_iter().find_map(|e| if let PipeEvent::Error(e) = e { Some(e) } else { None }) {
            break e;
        }
        assert!(Instant::now() < end, "no error after the kill");
    };
    assert!(error.contains("decoder process"), "{error}");
    drop(t);
    // Lazily: nothing starts it until the next open, which finds the dead one's socket refusing and asks.
    assert!(!h.alive());
    let again = h.open(&fixture("aac-lc.m4a"), 0).unwrap();
    assert!(h.alive());
    let (samples, _, e) = play_out(&again);
    assert!(e.is_none() && samples.len() > 44_100 * 2);
}

/// Seek, pause and the end: a seek lands about where asked and nothing from before it follows; the end comes once and
/// again after a seek back; a pause holds the samples and a play lets them go on.
#[test]
fn seek_pause_and_end_behave_as_the_pipelines() {
    let h = Helper::new("seek");
    let t = h.open(&fixture("flac-s16-44k1.flac"), 0).unwrap(); // two seconds
    t.play();
    let mut early = 0;
    while early < 44_100 / 5 * 2 {
        early += t.audio(Duration::from_secs(5)).expect("a sample").1.len();
    }
    t.seek(1500);
    let pts = loop {
        let (pts, s) = t.audio(Duration::from_secs(5)).expect("a sample after the seek");
        if !s.is_empty() {
            break pts;
        }
    };
    assert!((1_400_000..=1_600_000).contains(&pts), "the first sample after a seek to 1.5 s is at {pts} us");
    // The rest: about 0.5 s of stereo (less the buffer taken above), and one end.
    let (rest, events, e) = play_out(&t);
    assert_eq!(e, None);
    assert!(rest.len() < 44_100 * 2 && rest.len() > 44_100 / 4, "{} samples after a seek to 1.5 s", rest.len());
    assert_eq!(events.iter().filter(|e| **e == PipeEvent::Eos).count(), 1);
    // After the end, a seek back plays and ends again.
    t.seek(0);
    t.play();
    let (again, events, e) = play_out(&t);
    assert_eq!(e, None);
    assert!(again.len() > 44_100 * 2 * 3 / 2, "{} samples", again.len());
    assert_eq!(events.iter().filter(|e| **e == PipeEvent::Eos).count(), 1);
    // Pause: the pipeline holds a few buffers and then nothing comes until play.
    t.seek(0);
    t.pause();
    std::thread::sleep(Duration::from_millis(300));
    while t.audio(Duration::from_millis(200)).is_some() {}
    assert!(t.audio(Duration::from_millis(300)).is_none(), "samples while paused");
    assert!(!t.events().contains(&PipeEvent::Eos));
    let (rest, events, e) = play_out(&t);
    assert!(e.is_none() && !rest.is_empty() && events.contains(&PipeEvent::Eos));
}

fn raw_open(h: &Helper, file: &Path) -> std::os::unix::net::UnixStream {
    let conn = fd::connect(&h.socket(), &|| h.start()).unwrap();
    let rates = NATIVE_RATES.iter().map(|&n| (n, 44_100)).collect();
    fd::send_open(&conn, fd::open_regular(file).unwrap(), &Msg::Open { start_ms: 0, track: u32::MAX, rates }).unwrap();
    conn
}

/// The protocol's bounds on a live connection: a frame over the limit, an unknown kind, a short frame and a reply-only
/// frame sent the wrong way each end that connection, and the helper serves the next.
#[test]
fn a_misbehaving_app_ends_its_connection_only() {
    let h = Helper::new("bounds");
    let good = fixture("mp3-128.mp3");
    let attacks: Vec<Vec<u8>> = vec![
        vec![0x7f, 0, 0, 0, 0],                                                    // an unknown kind
        [&[2u8][..], &(MAX_PAYLOAD as u32 + 1).to_le_bytes()].concat(),            // over the limit, no payload follows
        [&[4u8][..], &u32::MAX.to_le_bytes()].concat(),                            // a length of 4 GiB
        [&[4u8][..], &3u32.to_le_bytes(), &[1, 2, 3]].concat(),                    // a Seek too short
        [&[0x87u8][..], &12u32.to_le_bytes(), &[0u8; 12]].concat(),                // PCM sent to the helper
    ];
    for a in &attacks {
        std::thread::sleep(Duration::from_millis(300)); // the last one's pipeline is torn down, its slot freed
        let mut conn = raw_open(&h, &good);
        conn.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        while !matches!(read_msg(&mut conn).unwrap(), Some(Msg::Opened)) {}
        conn.write_all(a).unwrap();
        // Frames already in flight (PCM, events) may come first; then the close.
        let end = Instant::now() + Duration::from_secs(10);
        while read_msg(&mut conn).ok().flatten().is_some() {
            assert!(Instant::now() < end, "the connection was not closed after {a:?}");
        }
    }
    // An Open with no descriptor is refused, bytes that are no frame are too, and the helper still serves.
    let mut conn = fd::connect(&h.socket(), &|| h.start()).unwrap();
    conn.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    conn.write_all(&Msg::Open { start_ms: 0, track: u32::MAX, rates: vec![(44_100, 44_100)] }.encode()).unwrap();
    assert!(matches!(read_msg(&mut conn), Ok(Some(Msg::Error(_))) | Ok(None) | Err(_)));
    let mut junk = fd::connect(&h.socket(), &|| h.start()).unwrap();
    junk.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    junk.write_all(&[0xffu8; 300]).unwrap();
    let _ = junk.read(&mut [0u8; 1]);
    assert!(h.alive());
    let (n, e) = try_file(&h, &good).unwrap();
    assert!(e.is_none() && n > 44_100 * 2);
}

/// Several tracks at once (the playing one, the next of a gapless join) are served; a fifth is refused at the open, and
/// served again once one ends.
#[test]
fn four_tracks_at_once_and_no_more() {
    let h = Helper::new("four");
    let path = fixture("mp3-128.mp3");
    let held: Vec<_> = (0..4).map(|_| h.open(&path, 0).unwrap()).collect();
    assert!(h.open(&path, 0).is_err(), "a fifth track was served");
    drop(held);
    std::thread::sleep(Duration::from_millis(500));
    assert!(h.open(&path, 0).is_ok());
}
