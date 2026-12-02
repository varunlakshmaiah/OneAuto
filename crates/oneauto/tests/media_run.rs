// SPDX-License-Identifier: GPL-3.0-or-later
//! The media thread (Task 13): nothing before the first frame (G1), GStreamer only after it (R158), resume at start
//! (R157), the crash marker (R148), and the queue the media screens see (R163). Local video (R151, R154, R155): its
//! feed to the display thread, its clock, track switches and subtitles, and nothing of it until a video plays.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use oneauto::audio::{AudioMsg, AudioRx, AudioSink, MediaClock, OutShared};
use oneauto::media::arbiter::{MediaEvents, MusicOwner, Owner};
use oneauto::media::pipeline::{GST_INITS, PipeEvent, TrackInfo};
use oneauto::media::player::Cmd;
use oneauto::media::queue::QItem;
use oneauto::media::resume::{BadFiles, Resume, load_resume, save_resume, write_crash_marker};
use oneauto::media::subs::Cue;
use oneauto::media::run::{Engine, Media, MediaIo, Paths, RESUME_WAIT, Track, folder_queue, gstreamer, run};
use oneauto::media::sources::Source;
use oneauto::outbox::Outbox;
use oneauto::screen::FirstCommit;
use oneauto::ui::MediaStatus;
use oneauto::video::local::{LocalFrames, LocalVideo, LocalVideoLink, VideoClock};

const MOUNT: &str = "36 25 0:31 / /run/media/usb-test ro,nosuid,nodev,noexec,noatime - exfat /dev/sdx1 ro\n";

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<String>>>);

impl Log {
    fn push(&self, s: String) {
        self.0.lock().unwrap().push(s);
    }
    fn get(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

/// A file that opens, and records what it is told.
struct Fake(Log);

impl Track for Fake {
    fn play(&self) {
        self.0.push("play".into());
    }
    fn pause(&self) {
        self.0.push("pause".into());
    }
    fn seek(&self, ms: u64) {
        self.0.push(format!("seek {ms}"));
    }
    fn audio(&self, _: Duration) -> Option<(u64, Vec<i32>)> {
        None
    }
    fn events(&self) -> Vec<PipeEvent> {
        vec![]
    }
}

fn fake(log: &Log) -> Engine {
    let log = log.clone();
    Box::new(move |path, opts| {
        log.push(format!("open {} {}", path.display(), opts.start_ms));
        Ok(Box::new(Fake(log.clone())) as Box<dyn Track>)
    })
}

/// A directory of its own for the files, and the paths into it; the source is mounted when `mounted`.
fn paths(name: &str, mounted: bool) -> Paths {
    let d = std::env::temp_dir().join(format!("oneauto-media-run-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join("run")).unwrap();
    let p = Paths {
        resume: d.join("media/resume.toml"),
        bad: d.join("media/bad.txt"),
        run: d.join("run"),
        mountinfo: d.join("mountinfo"),
        sys_block: d.join("sys-block"),
        notes: d.join("notes"),
        media: d.join("media"),
    };
    mount(&p, mounted);
    p
}

fn mount(p: &Paths, on: bool) {
    std::fs::write(&p.mountinfo, if on { MOUNT } else { "" }).unwrap();
}

fn item(rel: &str) -> QItem {
    QItem { source: "usb-test".into(), rel: rel.into() }
}

/// A saved queue of `items`, at `position_ms` in the first, with local music playing when it was saved.
fn saved(p: &Paths, items: &[&str], position_ms: u64) {
    let items: Vec<QItem> = items.iter().map(|r| item(r)).collect();
    let order = (0..items.len()).collect();
    save_resume(&p.resume, &Resume { local: true, items, order, position_ms, ..Resume::default() }).unwrap();
}

fn io(paths: Paths) -> (MediaIo, AudioRx, MediaStatus) {
    let (cmd_tx, cmds) = mpsc::sync_channel(32);
    let (_, events) = MediaEvents::channel();
    let (audio, audio_rx) = AudioSink::new();
    let status = MediaStatus::default();
    let io = MediaIo {
        cmds,
        cmd_tx,
        events,
        audio,
        shared: OutShared::default(),
        clock: MediaClock::default(),
        outbox: Outbox::new(),
        status: status.clone(),
        owner: MusicOwner::default(),
        paths,
        video: LocalVideoLink::default(),
        bt: std::sync::Arc::new(std::sync::OnceLock::<aa_wireless::Wireless>::new()),
        radio: None,
    };
    (io, audio_rx, status)
}

fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(5);
    while !f() {
        assert!(Instant::now() < until, "{what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn resume_starts_at_position() {
    let p = paths("position", true);
    saved(&p, &["Album/01.flac", "Album/02.flac"], 42_000);
    let (log, owner) = (Log::default(), MusicOwner::default());
    let (mut io, audio, _) = io(p.clone());
    io.owner = owner.clone();
    let _m = Media::start(io, fake(&log), Instant::now());
    assert_eq!(log.get(), ["open /run/media/usb-test/Album/01.flac 42000", "play"]);
    assert_eq!(owner.get(), Owner::Local, "local owns the music: the keys go to it (R159)");
    let msgs: Vec<AudioMsg> = std::iter::from_fn(|| audio.try_recv().ok()).collect();
    assert_eq!(msgs, [AudioMsg::LocalFlush, AudioMsg::LocalPause(false), AudioMsg::PhoneMediaMuted(true)]);
}

#[test]
fn resume_waits_for_source_10s_then_gives_up() {
    // The stick mounts 9 s after start: resumed.
    let p = paths("wait", false);
    saved(&p, &["a.mp3"], 0);
    let (log, t0) = (Log::default(), Instant::now());
    let mut m = Media::start(io(p.clone()).0, fake(&log), t0);
    m.rescan(t0 + Duration::from_secs(5));
    assert!(log.get().is_empty());
    mount(&p, true);
    m.rescan(t0 + Duration::from_secs(9));
    assert_eq!(log.get(), ["open /run/media/usb-test/a.mp3 0", "play"]);
    // It mounts after 10 s: not resumed, even when it then appears.
    let p = paths("give-up", false);
    saved(&p, &["a.mp3"], 0);
    let log = Log::default();
    let mut m = Media::start(io(p.clone()).0, fake(&log), t0);
    m.rescan(t0 + RESUME_WAIT + Duration::from_secs(1));
    mount(&p, true);
    m.rescan(t0 + RESUME_WAIT + Duration::from_secs(2));
    assert!(log.get().is_empty(), "{:?}", log.get());
    // Saved while paused or stopped (local = false): never resumed.
    let p = paths("paused", true);
    save_resume(&p.resume, &Resume { local: false, items: vec![item("a.mp3")], order: vec![0], ..Resume::default() }).unwrap();
    let log = Log::default();
    let _m = Media::start(io(p).0, fake(&log), t0);
    assert!(log.get().is_empty());
}

#[test]
fn crash_marker_checked_at_start() {
    // R148: the last OneAuto died decoding a.mp3 in this boot: it goes on the bad list, and resume skips it.
    let p = paths("marker", true);
    saved(&p, &["a.mp3", "b.mp3"], 30_000);
    write_crash_marker(&p.run, &item("a.mp3")).unwrap();
    let log = Log::default();
    let _m = Media::start(io(p.clone()).0, fake(&log), Instant::now());
    assert!(BadFiles::load(&p.bad).has(&item("a.mp3")), "a.mp3 not on {}", p.bad.display());
    assert_eq!(log.get(), ["open /run/media/usb-test/b.mp3 0", "play"]);
    // The marker now names the file being decoded.
    assert_eq!(std::fs::read_to_string(p.run.join("media-playing")).unwrap(), "usb-test\tb.mp3\n");
}

#[test]
fn media_thread_waits_for_first_commit() {
    // G1: no marker taken, no file read or opened, nothing published, until the first frame.
    let p = paths("gate", true);
    saved(&p, &["a.mp3", "b.mp3"], 0);
    write_crash_marker(&p.run, &item("a.mp3")).unwrap();
    let (log, gate) = (Log::default(), FirstCommit::new());
    let (io, _audio, status) = io(p.clone());
    let (g, engine) = (gate.clone(), fake(&log));
    std::thread::spawn(move || run(g, io, engine));
    std::thread::sleep(Duration::from_millis(300));
    assert!(p.run.join("media-playing").exists() && !p.bad.exists() && log.get().is_empty() && status.version() == 0);
    gate.signal();
    wait_for("the resume after the first frame", || log.get().len() == 2);
    assert!(BadFiles::load(&p.bad).has(&item("a.mp3")) && status.version() > 0);
}

#[test]
fn no_gst_init_before_first_commit() {
    // R158: GStreamer loads at the first play or a due resume, never before the first frame. The resume's file is
    // missing: the open fails after gst::init.
    let p = paths("gst", true);
    saved(&p, &["missing.flac"], 0);
    let gate = FirstCommit::new();
    let before = GST_INITS.load(Relaxed);
    let g = gate.clone();
    std::thread::spawn(move || run(g, io(p).0, gstreamer()));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(GST_INITS.load(Relaxed), before);
    gate.signal();
    wait_for("gst::init for the due resume", || GST_INITS.load(Relaxed) > before);
}

#[test]
fn queue_shown_in_play_order_and_jump_follows_it() {
    // m6-ui's seam: MediaView.queue is in play order, and Cmd::Jump(i) plays its i-th entry.
    let p = paths("order", true);
    let log = Log::default();
    let (io, _audio, status) = io(p);
    let mut m = Media::start(io, fake(&log), Instant::now());
    let items: Vec<QItem> = (0..20).map(|i| item(&format!("{i:02}.flac"))).collect();
    m.cmd(Cmd::Shuffle(true));
    m.cmd(Cmd::PlayItems(items.clone(), 3));
    m.publish();
    let v = status.get();
    assert_eq!(v.queue.len(), 20);
    assert_ne!(v.queue, items, "shuffled");
    assert_eq!(v.queue[v.current], items[3], "the tapped one plays first");
    m.cmd(Cmd::Jump(7));
    m.publish();
    let want = format!("open /run/media/usb-test/{} 0", status.get().queue[7].rel.display());
    assert_eq!(log.get().iter().rev().nth(1), Some(&want), "{:?}", log.get());
    assert_eq!(status.get().current, 7);
    assert_eq!(status.get().now.map(|n| n.title), Some(v.queue[7].rel.display().to_string()));
}

#[test]
fn play_folder_queues_its_audio_from_the_tapped_file() {
    // Cmd::PlayFolder, resolved by the media thread as Browse lists the folder: audio only, natural order.
    let root = std::env::temp_dir().join(format!("oneauto-media-run-folder-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("Album/Sub")).unwrap();
    for f in ["10 ten.mp3", "2 two.flac", "cover.jpg", "notes.txt", "1 one.m4a", ".hidden.mp3", "clip.mp4"] {
        std::fs::write(root.join("Album").join(f), b"x").unwrap();
    }
    let s = Source { id: "usb-test".into(), root, name: "USB".into(), bytes: 0, removable: true };
    let (items, at) = folder_queue(&s, Path::new("Album"), Some(Path::new("Album/2 two.flac"))).unwrap();
    let rels: Vec<PathBuf> = items.iter().map(|i| i.rel.clone()).collect();
    assert_eq!(rels, ["Album/1 one.m4a", "Album/2 two.flac", "Album/10 ten.mp3"].map(PathBuf::from));
    assert!(items.iter().all(|i| i.source == "usb-test"));
    assert_eq!(at, 1);
    assert_eq!(folder_queue(&s, Path::new("Album"), None).unwrap().1, 0, "Play all");
    assert_eq!(folder_queue(&s, Path::new("Album"), Some(Path::new("elsewhere.mp3"))).unwrap().1, 0);
}

/// A video file: it records what it is told; its first `events` are its audio tracks (English and French) and one
/// embedded subtitle track, then `eos` if set; with `sound` it has an audio stream.
struct FakeVideo {
    log: Log,
    sound: bool,
    events: Mutex<Vec<PipeEvent>>,
}

struct NoFrames;

impl LocalFrames for NoFrames {
    fn frame(&mut self) -> Option<oneauto::media::pipeline::MediaFrame> {
        None
    }
    fn cue(&mut self) -> Option<Cue> {
        None
    }
}

impl Track for FakeVideo {
    fn play(&self) {
        self.log.push("play".into());
    }
    fn pause(&self) {
        self.log.push("pause".into());
    }
    fn seek(&self, ms: u64) {
        self.log.push(format!("seek {ms}"));
    }
    fn audio(&self, _: Duration) -> Option<(u64, Vec<i32>)> {
        None
    }
    fn events(&self) -> Vec<PipeEvent> {
        std::mem::take(&mut *self.events.lock().unwrap())
    }
    fn video_out(&self) -> Option<Box<dyn LocalFrames>> {
        Some(Box::new(NoFrames))
    }
    fn has_audio(&self) -> bool {
        self.sound
    }
}

fn track(codec: &str, language: &str, channels: u32) -> TrackInfo {
    TrackInfo { codec: codec.into(), language: Some(language.into()), channels }
}

/// Opens `.mkv` and `.mp4` files as videos (`silent` in the name: no sound; `ends` in it: at its end at once), the rest
/// as music, logging each open with what it was asked for.
fn fake_av(log: &Log) -> Engine {
    let log = log.clone();
    Box::new(move |path, opts| {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        log.push(format!("open {name} {} video={} track={:?} sub={:?}", opts.start_ms, opts.video, opts.audio_track, opts.subtitle));
        if name.ends_with(".wmv") {
            return Err(oneauto::media::pipeline::MediaError("format not supported: WMV video".into()));
        }
        if !(name.ends_with(".mkv") || name.ends_with(".mp4")) {
            return Ok(Box::new(Fake(log.clone())) as Box<dyn Track>);
        }
        let mut events = vec![PipeEvent::Tracks(vec![track("AC-3", "eng", 6), track("AAC", "fra", 2)], 0), PipeEvent::Subtitles(vec![track("SRT", "eng", 0)])];
        if name.contains("ends") {
            events.push(PipeEvent::Eos);
        }
        // The HEVC block, failing in the file's first open.
        if name.contains("hevc") && opts.start_ms == 0 {
            events.push(PipeEvent::Video { info: Default::default(), decoder: "v4l2slh265dec".into() });
            events.push(PipeEvent::Error("v4l2slh265dec0: failed to decode".into()));
        }
        Ok(Box::new(FakeVideo { log: log.clone(), sound: !name.contains("silent"), events: Mutex::new(events) }) as Box<dyn Track>)
    })
}

/// What the media thread sent the display thread since the last call, in short.
fn sent(link: &LocalVideoLink) -> Vec<String> {
    link.take()
        .into_iter()
        .map(|m| match m {
            LocalVideo::Start(f) => format!("start {}", if matches!(f.clock, VideoClock::Audio(_)) { "audio" } else { "wall" }),
            LocalVideo::Paused(p) => format!("paused {p}"),
            LocalVideo::Flush => "flush".into(),
            LocalVideo::Cues(c) => format!("cues {:?}", c.at(1_500)),
            LocalVideo::Stop => "stop".into(),
        })
        .collect()
}

fn video_media(name: &str, log: &Log) -> (Media, LocalVideoLink, AudioRx, MediaStatus) {
    let (io, audio, status) = io(paths(name, true));
    let link = io.video.clone();
    (Media::start(io, fake_av(log), Instant::now()), link, audio, status)
}

#[test]
fn video_feed_follows_play_pause_seek_and_close() {
    // R151, R154: a video's feed goes to the display thread when it opens, with the audio as its clock; play, pause
    // and a seek follow it there; the music after it stops the feed.
    let log = Log::default();
    let (mut m, link, _audio, _) = video_media("video-feed", &log);
    m.cmd(Cmd::PlayItems(vec![item("Films/film.mkv"), item("Music/song.flac")], 0));
    assert_eq!(log.get(), ["open film.mkv 0 video=true track=None sub=None", "play"]);
    assert_eq!(sent(&link), ["start audio", "paused false"]);
    m.cmd(Cmd::Pause);
    assert_eq!(sent(&link), ["paused true"]);
    m.cmd(Cmd::Play);
    assert_eq!(sent(&link), ["paused false"]);
    m.cmd(Cmd::Seek(30_000));
    assert_eq!(sent(&link), ["flush"]);
    m.cmd(Cmd::Next);
    assert_eq!(log.get().iter().rev().nth(1).map(String::as_str), Some("open song.flac 0 video=false track=None sub=None"));
    assert_eq!(sent(&link), ["stop"], "music next: the video's feed ends");
    m.cmd(Cmd::Prev);
    assert_eq!(sent(&link), ["start audio", "paused false"], "a video again");
    m.cmd(Cmd::Stop);
    assert_eq!(sent(&link), ["stop"]);
}

#[test]
fn video_never_joins_gaplessly() {
    // A video's clock is its own pts: the audio before it is flushed, even at a file's end, where music joins.
    let log = Log::default();
    let (mut m, link, audio, _) = video_media("video-join", &log);
    m.cmd(Cmd::PlayItems(vec![item("ends.mkv"), item("film.mkv")], 0));
    while audio.try_recv().is_ok() {}
    sent(&link);
    m.pump(); // ends.mkv's end: film.mkv opens after it
    assert_eq!(log.get().iter().rev().nth(1).map(String::as_str), Some("open film.mkv 0 video=true track=None sub=None"));
    let msgs: Vec<AudioMsg> = std::iter::from_fn(|| audio.try_recv().ok()).collect();
    assert!(msgs.contains(&AudioMsg::LocalFlush), "{msgs:?}");
    assert_eq!(sent(&link), ["start audio", "paused false"], "the next video's feed, no stop between");
}

#[test]
fn audio_track_switch_reopens_where_it_was() {
    // Task 18: another audio track reopens the file at the position, with that track; paused stays paused.
    let log = Log::default();
    let (mut m, link, _audio, status) = video_media("video-track", &log);
    m.cmd(Cmd::PlayItems(vec![item("film.mkv")], 0));
    m.pump();
    m.cmd(Cmd::Seek(42_000));
    m.cmd(Cmd::Pause);
    sent(&link);
    m.cmd(Cmd::AudioTrack(1));
    assert_eq!(log.get().last().map(String::as_str), Some("open film.mkv 42000 video=true track=Some(1) sub=None"), "{:?}", log.get());
    assert_eq!(sent(&link), ["start audio", "paused true"]);
    m.pump();
    m.publish();
    let v = status.get().video.expect("a video's view");
    assert_eq!((v.tracks, v.track), (vec!["ENG · AC-3 5.1".to_string(), "FRA · AAC stereo".to_string()], 0));
}

#[test]
fn subtitles_embedded_reopen_a_file_loads_its_cues() {
    // R155: the choices are the embedded text tracks, then the files beside the video. An embedded one reopens the
    // file with it; a file's cues go to the display thread (and an embedded one goes off); off is no cues.
    let root = std::path::PathBuf::from(format!("/run/media/usb-subs{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("film.mkv"), b"x").unwrap();
    std::fs::write(root.join("film.srt"), b"1\n00:00:01,000 --> 00:00:02,000\nHello\n").unwrap();
    let p = paths("video-subs", false);
    std::fs::write(&p.mountinfo, format!("36 25 0:31 / {} ro - exfat /dev/sdy1 ro\n", root.display())).unwrap();
    let (log, (io, _audio, status)) = (Log::default(), io(p));
    let link = io.video.clone();
    let mut m = Media::start(io, fake_av(&log), Instant::now());
    let source = root.file_name().unwrap().to_string_lossy().into_owned();
    m.cmd(Cmd::PlayItems(vec![QItem { source, rel: "film.mkv".into() }], 0));
    m.pump();
    m.publish();
    let v = status.get().video.expect("a video's view");
    assert_eq!((v.subs, v.sub), (vec!["ENG · SRT".to_string(), "film.srt".to_string()], None));
    sent(&link);
    m.cmd(Cmd::Subtitle(Some(0)));
    assert_eq!(log.get().last().map(String::as_str), Some("play"));
    assert_eq!(log.get().iter().rev().nth(1).map(String::as_str), Some("open film.mkv 0 video=true track=Some(0) sub=Some(0)"), "the track playing kept");
    assert_eq!(sent(&link), ["cues None", "start audio"], "playing: the feed starts playing");
    m.cmd(Cmd::Subtitle(Some(1)));
    assert_eq!(log.get().iter().rev().nth(1).map(String::as_str), Some("open film.mkv 0 video=true track=Some(0) sub=None"), "the embedded one off");
    assert_eq!(sent(&link), ["cues Some(\"Hello\")", "start audio"], "the file's cues, kept across the reopen");
    let opens = log.get().len();
    m.cmd(Cmd::Subtitle(None));
    assert_eq!(sent(&link), ["cues None"]);
    assert_eq!(log.get().len(), opens, "a file's cues off: no reopen");
    m.publish();
    assert_eq!(status.get().video.unwrap().sub, None);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn video_without_sound_runs_on_a_wall_clock() {
    // R151: no audio stream: the video's clock runs from play, stops at pause and moves with a seek, and the position
    // shown is its.
    let log = Log::default();
    let (mut m, link, _audio, status) = video_media("video-wall", &log);
    m.cmd(Cmd::PlayItems(vec![item("silent.mp4")], 0));
    let clock = match link.take().into_iter().next() {
        Some(LocalVideo::Start(f)) => f.clock,
        _ => panic!("no feed"),
    };
    assert!(matches!(clock, VideoClock::Wall(_)));
    std::thread::sleep(Duration::from_millis(50));
    let t = clock.get().expect("running");
    assert!(t >= 40_000, "{t} µs");
    m.cmd(Cmd::Pause);
    let paused = clock.get().unwrap();
    std::thread::sleep(Duration::from_millis(30));
    assert_eq!(clock.get(), Some(paused), "frozen while paused");
    m.cmd(Cmd::Seek(10_000));
    assert_eq!(clock.get(), Some(10_000_000));
    m.publish();
    assert_eq!(status.get().now.unwrap().position_ms, 10_000);
}

#[test]
fn a_video_is_not_resumed_at_start() {
    // The car starting must not give the screen to a film over Android Auto: a video playing is saved for its own
    // position (R157), not as music to resume at the next start.
    let log = Log::default();
    let p = paths("video-resume", true);
    let (io, _audio, _) = io(p.clone());
    let mut m = Media::start(io, fake_av(&log), Instant::now());
    m.cmd(Cmd::PlayItems(vec![item("film.mkv")], 0));
    m.cmd(Cmd::Seek(20_000));
    assert!(!load_resume(&p.resume).local, "a video plays: no resume at start");
    m.cmd(Cmd::PlayItems(vec![item("song.flac")], 0));
    m.cmd(Cmd::Seek(1_000));
    assert!(load_resume(&p.resume).local, "music still resumes");
}

#[test]
fn no_video_until_a_video_plays() {
    // Tier 3: resumed music sends the display thread nothing of video; GStreamer is the engine's (a fake here).
    let p = paths("video-idle", true);
    saved(&p, &["Album/01.flac"], 0);
    let log = Log::default();
    let (io, _audio, status) = io(p);
    let link = io.video.clone();
    let mut m = Media::start(io, fake_av(&log), Instant::now());
    m.pump();
    m.publish();
    assert_eq!(log.get(), ["open 01.flac 0 video=false track=None sub=None", "play"]);
    assert!(sent(&link).is_empty() && status.get().video.is_none());
}

#[test]
fn hevc_block_failing_mid_file_goes_on_in_software() {
    // R153: an error from the HEVC block turns it off for the run and opens the file again where it was (R152 then
    // picks software), rather than skipping it.
    let log = Log::default();
    let (mut m, link, _audio, _) = video_media("video-hevc", &log);
    m.cmd(Cmd::PlayItems(vec![item("hevc.mkv"), item("next.mkv")], 0));
    m.cmd(Cmd::Seek(5_000));
    sent(&link);
    m.pump();
    assert_eq!(log.get().iter().rev().nth(1).map(String::as_str), Some("open hevc.mkv 5000 video=true track=None sub=None"), "{:?}", log.get());
    assert_eq!(sent(&link), ["start audio"], "the feed again, playing");
    assert!(!log.get().iter().any(|l| l.contains("next.mkv")), "not skipped");
}

#[test]
fn a_file_that_cannot_play_says_why_on_screen() {
    // R115: a file in a dropped format is skipped, and the media screens say why for a few seconds.
    let log = Log::default();
    let (mut m, _link, _audio, status) = video_media("video-unsupported", &log);
    let t0 = Instant::now();
    m.cmd(Cmd::PlayItems(vec![item("Films/old.wmv"), item("Films/film.mkv")], 0));
    assert_eq!(log.get().iter().rev().nth(1).map(String::as_str), Some("open film.mkv 0 video=true track=None sub=None"), "skipped to the next");
    m.publish();
    assert_eq!(status.get().error.as_deref(), Some("old.wmv: format not supported: WMV video"));
    m.tick(t0 + Duration::from_secs(3));
    m.publish();
    assert!(status.get().error.is_some(), "still up after 3 s");
    m.tick(t0 + Duration::from_secs(7));
    m.publish();
    assert_eq!(status.get().error, None, "gone after 6 s");
}

/// MPEG-1 Layer III frames, as tests/media_library.rs makes them: lofty reads them as an MP3 with no tags.
fn mp3() -> Vec<u8> {
    (0..40)
        .flat_map(|_| {
            let mut f = vec![0u8; 417];
            f[..4].copy_from_slice(&[0xff, 0xfb, 0x90, 0x44]);
            f
        })
        .collect()
}

/// A drive the tests can fill: `/run/media/<id>` (a source must be mounted directly under /run/media; R11's Docker runs
/// the tests as root), holding `files`, and mounted there in `p`'s mountinfo. Its id and root.
fn drive(p: &Paths, name: &str, files: &[&str]) -> (String, PathBuf) {
    let id = format!("usb-{name}-{}", std::process::id());
    let root = Path::new("/run/media").join(&id);
    let _ = std::fs::remove_dir_all(&root);
    for f in files {
        let path = root.join(f);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, mp3()).unwrap();
    }
    mount_at(p, &root);
    (id, root)
}

fn mount_at(p: &Paths, root: &Path) {
    std::fs::write(&p.mountinfo, format!("36 25 0:31 / {} ro,nosuid,nodev,noexec,noatime - exfat /dev/sdx1 ro\n", root.display())).unwrap();
}

/// Task 23 (tier 3): no scan before the media screens are first used; then the media thread's scan thread reads each
/// drive into its index on the data partition and the library of them all reaches the media screens; a drive gone, or back with a new
/// file, makes a new library.
#[test]
fn library_scanned_at_first_use_and_published() {
    let p = paths("library", false);
    let (id, root) = drive(&p, "lib", &["A/one.mp3", "A/two.mp3", "Videos/clip.mkv"]);
    let index = p.media.join(format!("library-{id}.tsv"));
    let (io, _audio, status) = io(p.clone());
    let mut m = Media::start(io, fake(&Log::default()), Instant::now());
    std::thread::sleep(Duration::from_millis(300));
    m.publish();
    assert!(status.get().library.is_none() && !index.exists(), "nothing scanned before the media screens are used");
    m.cmd(Cmd::Library);
    let songs = |n: usize| move |s: &MediaStatus| s.get().library.is_some_and(|l| l.songs().len() == n);
    wait_for("the library of the drive", || {
        m.publish();
        songs(2)(&status)
    });
    assert_eq!(status.get().library.unwrap().videos().len(), 1);
    assert!(index.is_file(), "the drive's index on the data partition");
    mount(&p, false);
    m.rescan(Instant::now());
    wait_for("the drive gone from the library", || {
        m.publish();
        songs(0)(&status)
    });
    std::fs::write(root.join("A/three.mp3"), mp3()).unwrap();
    mount_at(&p, &root);
    m.rescan(Instant::now());
    wait_for("the drive back, with its new file", || {
        m.publish();
        songs(3)(&status)
    });
    let _ = std::fs::remove_dir_all(&root);
}

/// R161: the media thread saves the queue (off its own thread), lists the saved playlists, plays one against the
/// drives mounted now, and deletes one; a name that isn't a saved playlist's is refused.
#[test]
fn playlists_saved_listed_played_and_deleted() {
    let p = paths("playlists", false);
    let (id, root) = drive(&p, "pl", &["A/one.mp3", "A/two.mp3"]);
    let (io, _audio, status) = io(p.clone());
    let mut m = Media::start(io, fake(&Log::default()), Instant::now());
    let items: Vec<QItem> = ["A/one.mp3", "A/two.mp3"].iter().map(|r| QItem { source: id.clone(), rel: r.into() }).collect();
    m.cmd(Cmd::PlayItems(items.clone(), 1));
    m.cmd(Cmd::SaveQueue("Road trip".into()));
    // Saved on a thread of its own, which then asks for the list again.
    let back = m.io.cmds.recv_timeout(Duration::from_secs(5)).expect("the save's own Library");
    assert_eq!(back, Cmd::Library);
    m.cmd(back);
    m.publish();
    assert_eq!(status.get().playlists, ["Road trip"]);
    let file = p.media.join("playlists/Road trip.m3u8");
    assert!(file.is_file());
    m.cmd(Cmd::PlayPlaylist("Road trip".into()));
    assert_eq!(m.io.cmds.recv_timeout(Duration::from_secs(5)).ok(), Some(Cmd::PlayItems(items, 0)), "the whole playlist, from its first");
    std::fs::write(p.media.join("resume-copy"), b"x").unwrap();
    for bad in ["", "../resume-copy", "..", ".hidden", "a/b", "Road trip.m3u8"] {
        m.cmd(Cmd::PlayPlaylist(bad.into()));
        m.cmd(Cmd::DeletePlaylist(bad.into()));
    }
    assert!(m.io.cmds.recv_timeout(Duration::from_millis(300)).is_err(), "no playlist of those names");
    assert!(file.is_file() && p.media.join("resume-copy").is_file(), "nothing deleted by those names");
    m.cmd(Cmd::DeletePlaylist("Road trip".into()));
    m.publish();
    assert!(!file.exists());
    assert!(status.get().playlists.is_empty());
    let _ = std::fs::remove_dir_all(&root);
}

/// A music file at 96 kHz that says so once opened (its format, at the rate `Opts::out_rate_for` gives it).
struct HiRes {
    events: Mutex<Vec<PipeEvent>>,
}

impl Track for HiRes {
    fn play(&self) {}
    fn pause(&self) {}
    fn seek(&self, _: u64) {}
    fn audio(&self, _: Duration) -> Option<(u64, Vec<i32>)> {
        None
    }
    fn events(&self) -> Vec<PipeEvent> {
        std::mem::take(&mut *self.events.lock().unwrap())
    }
}

#[test]
fn a_card_move_opens_the_track_again_at_a_rate_the_new_card_takes() {
    // O-17: a 96 kHz file playing at 48 kHz on HDMI; the USB DAC plugged in (it takes every rate) opens it again at
    // 96 kHz from where it is (bit-perfect); unplugged again, back to 48 kHz. Nothing reopens without a move, nor for
    // a move that changes no rate, nor with a session up (its 48 kHz rebuild is the arbiter's).
    let log = Log::default();
    let (io, _audio, _) = io(paths("card-move", true));
    let shared = io.shared.clone();
    let hdmi = vec![44_100, 48_000];
    *shared.takes.lock().unwrap() = hdmi.clone();
    let opened = log.clone();
    let engine: Engine = Box::new(move |path, opts| {
        let out_rate = (opts.out_rate_for)(96_000);
        opened.push(format!("open {} {} at {out_rate}", path.file_name().unwrap().to_string_lossy(), opts.start_ms));
        let format = PipeEvent::Format { codec: "FLAC".into(), native_rate: 96_000, bits: 24, channels: 2, out_rate };
        Ok(Box::new(HiRes { events: Mutex::new(vec![format]) }) as Box<dyn Track>)
    });
    let mut m = Media::start(io, engine, Instant::now());
    m.cmd(Cmd::PlayItems(vec![item("Music/hi-res.flac")], 0));
    m.pump();
    let opens = || log.get().into_iter().filter(|l| l.starts_with("open")).collect::<Vec<_>>();
    assert_eq!(opens(), ["open hi-res.flac 0 at 48000"]);
    *shared.takes.lock().unwrap() = oneauto::audio::LOCAL_RATES.to_vec();
    m.pump();
    assert_eq!(opens().len(), 1, "no move, no reopen");
    shared.moved.fetch_add(1, Relaxed);
    m.pump();
    assert_eq!(opens(), ["open hi-res.flac 0 at 48000", "open hi-res.flac 0 at 96000"], "the DAC: the file's own rate");
    m.pump();
    m.pump();
    assert_eq!(opens().len(), 2, "once");
    shared.moved.fetch_add(1, Relaxed);
    m.pump();
    assert_eq!(opens().len(), 2, "a move to a card that takes 96 kHz too changes nothing");
    *shared.takes.lock().unwrap() = hdmi;
    shared.moved.fetch_add(1, Relaxed);
    m.pump();
    assert_eq!(opens().last().map(String::as_str), Some("open hi-res.flac 0 at 48000"), "unplugged: 48 kHz again");
    m.pump();
    *shared.takes.lock().unwrap() = oneauto::audio::LOCAL_RATES.to_vec();
    shared.session_up.store(true, Relaxed);
    shared.moved.fetch_add(1, Relaxed);
    m.pump();
    assert_eq!(opens().len(), 3, "a session up: 48 kHz stays");
}
