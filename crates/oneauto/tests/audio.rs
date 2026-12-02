// SPDX-License-Identifier: GPL-3.0-or-later
//! The audio thread on ALSA's built-in null PCM (Docker has no sound card), and `AudioSink`'s bounds.

use std::sync::{Mutex, Once};
use std::thread::{JoinHandle, sleep};
use std::time::{Duration, Instant};

use log::Level;
use oneauto::audio::mic::Mic;
use oneauto::audio::{AudioMsg, AudioSink, Stream};
use oneauto::outbox::Outbox;
use oneauto::screen::FirstCommit;
use oneauto::settings::{Settings, SettingsHub};
use rustix::time::{ClockId, clock_gettime};

static RECORDS: Mutex<Vec<(Level, String)>> = Mutex::new(Vec::new());

/// The audio status line is the process's (`out::DIAG_LINE`, set by a real device's open and cleared when it is lost,
/// and the DSP flag, set by any audio thread that makes or drops a DSP stage): the tests that change either hold this,
/// so one test's read is never another's write. A failed test poisons it; the next goes on.
fn status_line_owner() -> std::sync::MutexGuard<'static, ()> {
    static OWNER: Mutex<()> = Mutex::new(());
    OWNER.lock().unwrap_or_else(|e| e.into_inner())
}

struct Capture;
impl log::Log for Capture {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }
    fn log(&self, r: &log::Record) {
        RECORDS.lock().unwrap().push((r.level(), r.args().to_string()));
    }
    fn flush(&self) {}
}

/// The log lines naming `device`.
fn logs(device: &str) -> Vec<(Level, String)> {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        log::set_logger(&Capture).unwrap();
        log::set_max_level(log::LevelFilter::Trace);
    });
    RECORDS.lock().unwrap().iter().filter(|(_, m)| m.contains(device)).cloned().collect()
}

/// Runs the audio thread on `device`; it returns the CPU time the thread used.
fn spawn(device: &str) -> (AudioSink, JoinHandle<Duration>) {
    logs(device);
    let (sink, rx) = AudioSink::new();
    let device = device.to_string();
    let thread = std::thread::spawn(move || {
        oneauto::audio::out::run(&rx, &device, None);
        let t = clock_gettime(ClockId::ThreadCPUTime);
        Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
    });
    (sink, thread)
}

/// 10 ms of 48 kHz stereo S16LE.
fn media_10ms() -> Vec<u8> {
    vec![0x10; 1920]
}

fn wait_for(within: Duration, done: impl Fn() -> bool) -> bool {
    let start = Instant::now();
    while !done() {
        if start.elapsed() > within {
            return false;
        }
        sleep(Duration::from_millis(1));
    }
    true
}

#[test]
fn null_device_plays_without_error() {
    let _line = status_line_owner();
    let (sink, thread) = spawn("null");
    sink.start(Stream::Media);
    for _ in 0..20 {
        sink.data(Stream::Media, media_10ms());
    }
    sink.stop(Stream::Media); // so running dry at the end is no underrun, however slow the thread
    sleep(Duration::from_millis(300)); // it plays out
    sink.end_session();
    assert_eq!(sink.dropped(), 0);
    drop(sink);
    assert!(wait_for(Duration::from_secs(1), || thread.is_finished()), "the thread did not take everything within 1 s");
    let cpu = thread.join().unwrap();
    let logs = logs("null");
    assert!(logs.iter().any(|(l, m)| *l == Level::Info && m.contains("48000 Hz")), "the open and its parameters: {logs:?}");
    // The session's end says how the audio fared: the mixer's underruns and drops, and the queue's.
    let end = "audio null: session end; mixer underruns 0, samples dropped 0; queue dropped 0 messages since start";
    assert!(logs.iter().any(|(l, m)| *l == Level::Info && m == end), "{logs:?}");
    assert!(logs.iter().all(|(l, _)| *l >= Level::Info), "{logs:?}");
    // The null PCM takes writes at once: the thread must pace itself, not spin.
    assert!(cpu < Duration::from_millis(100), "{cpu:?} of CPU in 300 ms");
}

#[test]
fn missing_output_device_logs_and_keeps_draining() {
    let _line = status_line_owner();
    let (sink, thread) = spawn("hw:CARD=nosuch");
    sink.start(Stream::Media);
    assert!(wait_for(Duration::from_secs(5), || !logs("nosuch").is_empty()), "the failed open was not logged");
    // Bursts of 100, each taken before the next: a fixed sleep let a descheduled thread fall 512 behind and drop.
    for burst in 0..20 {
        for _ in 0..100 {
            sink.data(Stream::Media, media_10ms());
        }
        assert!(wait_for(Duration::from_secs(2), || sink.queued() == 0), "burst {burst} not taken within 2 s");
    }
    assert_eq!(sink.dropped(), 0, "the queue backed up");
    sink.end_session();
    drop(sink);
    thread.join().unwrap();
    let logs = logs("nosuch");
    assert!(matches!(&logs[..], [(Level::Error, _), (Level::Info, end)] if end.contains("session end")), "one error, not one per message: {logs:?}");
    // The path a busy device takes too (src/audio/out.rs, busy_device_says_so): an error, then retries.
    assert!(logs[0].1.starts_with("audio hw:CARD=nosuch: cannot open it: ") && logs[0].1.ends_with("; trying again every 5s"), "{logs:?}");
}

/// R97: `ONEAUTO_AUDIO_OUT` overrides the `audio_out` setting; without it the setting's card is chosen at each open,
/// and with no card (Docker has none) that is "default". R38: the `mic` setting, when set, names the device in
/// place of `ONEAUTO_MIC`'s (here devices that do not exist), at the next open.
#[test]
fn env_overrides_audio_out_and_mic_setting_overrides_env() {
    let _line = status_line_owner();
    logs("");
    let path = std::env::temp_dir().join(format!("oneauto-audio-{}.toml", std::process::id()));
    let hub = SettingsHub::new(Settings { audio_out: "usb".into(), mic: "plug:null".into(), ..Default::default() }, path);
    for env in ["plug:null", ""] {
        let (sink, rx) = AudioSink::new();
        let h = hub.clone();
        let thread = std::thread::spawn(move || oneauto::audio::out::run(&rx, env, Some(&h)));
        sink.start(Stream::Media);
        let want = if env.is_empty() { "audio default: " } else { "audio plug:null: opened" };
        assert!(wait_for(Duration::from_secs(5), || !logs(want).is_empty()), "{:?}", logs("audio"));
        sink.end_session();
        drop(sink);
        thread.join().unwrap();
    }
    assert!(logs("audio: plug:null (env) 48000 Hz S32_LE via plug:null").iter().any(|(l, _)| *l == Level::Info), "{:?}", logs("audio"));

    let (outbox, gate) = (Outbox::new(), FirstCommit::new());
    gate.signal();
    let _session = outbox.open();
    let mic = Mic::spawn(outbox, Some("hw:CARD=envmic".into()), gate, Some(hub.clone()));
    mic.open();
    assert!(wait_for(Duration::from_secs(5), || !logs("mic plug:null: opened").is_empty()), "{:?}", logs("mic"));
    mic.close();
    assert!(wait_for(Duration::from_secs(5), || !logs("mic plug:null: closed").is_empty()), "{:?}", logs("mic"));
    assert!(logs("envmic").is_empty(), "{:?}", logs("envmic"));
    hub.update(|s| s.mic.clear());
    mic.open();
    assert!(wait_for(Duration::from_secs(5), || !logs("mic hw:CARD=envmic").is_empty()), "an empty setting: the environment's device");
    mic.close();
}

#[test]
fn audio_sink_bounds_queued_bytes() {
    let (sink, rx) = AudioSink::new();
    for _ in 0..128 {
        sink.data(Stream::Media, vec![0; 64 << 10]); // 8 MiB in all
    }
    assert_eq!(sink.dropped(), 64, "4 MiB waits at most");
    sink.start(Stream::Speech);
    sink.focus(3);
    sink.stop(Stream::Speech);
    sink.end_session();
    let got: Vec<AudioMsg> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
    assert_eq!(got.len(), 64 + 4);
    assert!(got[..64].iter().all(|m| matches!(m, AudioMsg::Data(Stream::Media, pcm) if pcm.len() == 64 << 10)));
    let control = [AudioMsg::Start(Stream::Speech), AudioMsg::Focus(3), AudioMsg::Stop(Stream::Speech), AudioMsg::EndSession];
    assert_eq!(got[64..], control);
    sink.data(Stream::Media, vec![0; 64 << 10]);
    assert_eq!(sink.dropped(), 64, "taken messages give their room back");
}

#[test]
fn audio_sink_bounds_queued_messages() {
    let (sink, rx) = AudioSink::new();
    for _ in 0..600 {
        sink.data(Stream::System, vec![0; 2]);
    }
    assert_eq!(sink.dropped(), 600 - 512);
    sink.stop(Stream::System);
    assert_eq!(std::iter::from_fn(|| rx.try_recv().ok()).last(), Some(AudioMsg::Stop(Stream::System)));
}

// M6 Task 7 (R150, R151): local music at the file's rate, drain-then-reopen, and the media clock, on a stand-in
// device that records what the audio thread does with it.

use oneauto::audio::mixer::{Duck, Mixer};
use oneauto::audio::out::{Error as OutError, Opened, Pcm, device_rate, run_with};
use oneauto::audio::{LOCAL_RATES, MediaClock, OutShared};
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq)]
enum Ev {
    Open(u32),
    Write(Vec<i32>),
    Drain,
    Close,
}

type Log = Arc<Mutex<Vec<Ev>>>;

struct Fake {
    log: Log,
    delay: i64,
}

impl Pcm for Fake {
    fn write(&mut self, samples: &[i32]) -> Result<Option<String>, OutError> {
        self.log.lock().unwrap().push(Ev::Write(samples.to_vec()));
        sleep(Duration::from_micros(500)); // a device takes time to accept a period
        Ok(None)
    }
    fn delay(&self) -> Option<i64> {
        Some(self.delay)
    }
    fn drain(&mut self) {
        self.log.lock().unwrap().push(Ev::Drain);
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.log.lock().unwrap().push(Ev::Close);
    }
}

struct Local {
    sink: AudioSink,
    log: Log,
    shared: OutShared,
    clock: MediaClock,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Local {
    fn drop(&mut self) {
        let (sink, _) = AudioSink::new();
        drop(std::mem::replace(&mut self.sink, sink));
        if let Some(t) = self.thread.take() {
            t.join().unwrap();
        }
    }
}

/// The audio thread on the stand-in: the device takes `takes`, and holds `delay` frames.
fn local(takes: &[u32], delay: i64) -> Local {
    local_with(takes, delay, None)
}

/// `local`, with settings.
fn local_with(takes: &[u32], delay: i64, hub: Option<SettingsHub>) -> Local {
    let (sink, rx) = AudioSink::new();
    let (log, shared, clock) = (Log::default(), OutShared::default(), MediaClock::default());
    let (l, s, c, takes) = (log.clone(), shared.clone(), clock.clone(), takes.to_vec());
    let thread = std::thread::spawn(move || {
        let opener: oneauto::audio::out::Opener = Box::new(move |_, rate| {
            l.lock().unwrap().push(Ev::Open(rate));
            Ok(Opened { pcm: Box::new(Fake { log: l.clone(), delay }), takes: takes.clone() })
        });
        run_with(&rx, "fake", hub.as_ref(), s, c, opener)
    });
    Local { sink, log, shared, clock, thread: Some(thread) }
}

impl Local {
    fn events(&self) -> Vec<Ev> {
        self.log.lock().unwrap().clone()
    }
    /// Every sample written, in order, each event's index beside it.
    fn samples(&self) -> Vec<(usize, i32)> {
        self.events().iter().enumerate().flat_map(|(i, e)| if let Ev::Write(s) = e { s.iter().map(|&v| (i, v)).collect() } else { vec![] }).collect()
    }
    fn wait(&self, what: &str, done: impl Fn(&Local) -> bool) {
        assert!(wait_for(Duration::from_secs(5), || done(self)), "{what}: {:?}", self.events().iter().filter(|e| !matches!(e, Ev::Write(_))).collect::<Vec<_>>());
    }
    fn written(&self, v: i32) -> bool {
        self.samples().iter().any(|&(_, s)| s == v)
    }
}

/// Interleaved stereo of `frames` frames, 24-bit content at 32-bit scale, never 0, each value once; `sign` tells
/// two tracks apart.
fn track(frames: usize, sign: i32) -> Vec<i32> {
    // 7919 is prime to 0x7f_0000: below it, each `i` gives its own value.
    (0..frames * 2).map(|i| sign * ((((i as i64 * 7919) % 0x7f_0000 + 1) << 8) as i32)).collect()
}

#[test]
fn rate_rule_table() {
    let (all, only48) = (&LOCAL_RATES[..], &[48_000][..]);
    for (session, local, takes, want) in [
        (false, None, all, 48_000),
        (false, Some(44_100), all, 44_100),
        (false, Some(96_000), all, 96_000),
        (false, Some(192_000), all, 192_000),
        (false, Some(44_100), only48, 48_000),
        (false, Some(96_000), only48, 48_000),
        (false, Some(192_000), only48, 48_000),
        (true, None, all, 48_000),
        (true, Some(44_100), all, 48_000),
        (true, Some(96_000), all, 48_000),
        (true, Some(192_000), all, 48_000),
        (true, Some(96_000), only48, 48_000),
        (false, Some(22_050), all, 48_000),
        (false, Some(384_000), all, 48_000),
        (false, Some(96_000), &[], 96_000),
    ] {
        assert_eq!(device_rate(session, local, takes), want, "session {session}, local {local:?}, takes {takes:?}");
    }
}

/// R97 for local music: at 100% the file's samples reach the device as they are, 24-bit content and all.
#[test]
fn local_bit_exact_at_full_volume() {
    let l = local(&LOCAL_RATES, 0);
    let a = track(9600, 1);
    l.sink.local_start(96_000);
    l.sink.local_data(0, a.clone());
    l.sink.local_end();
    l.wait("all of it written", |l| l.written(*a.last().unwrap()));
    let got: Vec<i32> = l.samples().into_iter().map(|(_, v)| v).skip_while(|&v| v == 0).take(a.len()).collect();
    assert_eq!(got, a);
    assert_eq!(l.events()[0], Ev::Open(96_000));
    assert_eq!(*l.shared.takes.lock().unwrap(), LOCAL_RATES, "the device's rates, for the next track's choice");
}

#[test]
fn local_ducked_by_speech_to_30_percent() {
    let mut m = Mixer::with_rate(Duck::Streams, 48_000);
    let v = 10_000 << 16;
    m.push_local(0, &vec![v; 48_000 * 2]);
    let mut out = vec![0i32; 960];
    m.fill(&mut out);
    assert_eq!(out[0], v, "full level first");
    m.start(Stream::Speech);
    m.push(Stream::Speech, &[0; 640]);
    for _ in 0..30 {
        m.push_local(0, &vec![v; 960]);
        m.fill(&mut out);
    }
    let low = out[out.len() - 1] as f32 / v as f32;
    assert!((low - 0.3).abs() < 0.01, "{low}");
    m.stop(Stream::Speech);
    for _ in 0..120 {
        m.push_local(0, &vec![v; 960]);
        m.fill(&mut out);
    }
    assert!((out[out.len() - 1] as f32 / v as f32 - 1.0).abs() < 0.01, "back up after the prompt");
}

/// R149: while local music owns the output the phone's media stream is dropped, whatever the phone sends.
#[test]
fn phone_media_muted_while_local() {
    let mut m = Mixer::new();
    m.push(Stream::Media, &1000i16.to_le_bytes().repeat(2 * 48 * 100));
    m.push_local(0, &vec![7 << 16; 2 * 48 * 100]);
    let mut out = vec![0i32; 2 * 48 * 10];
    m.fill(&mut out);
    assert_eq!(out[0], (1000 + 7) << 16, "both until the mute");
    m.mute_phone_media(true);
    m.fill(&mut out);
    assert!(out.iter().all(|&s| s == 7 << 16), "local only");
    m.mute_phone_media(false);
    m.fill(&mut out);
    assert_eq!(out[0], (1000 + 7) << 16);
}

/// R150: a track at another rate waits for the one before it: every sample of A, the drain, the reopen, then B.
#[test]
fn rate_change_waits_for_track_end() {
    let l = local(&LOCAL_RATES, 0);
    let (a, b) = (track(44_100, 1), track(9600, -1));
    l.sink.local_start(44_100);
    l.sink.local_data(0, a.clone());
    l.sink.local_start(96_000);
    l.sink.local_data(0, b.clone());
    l.sink.local_end();
    l.wait("B written", |l| l.written(*b.last().unwrap()));
    let ev = l.events();
    let at = |e: &Ev| ev.iter().position(|x| x == e).unwrap_or_else(|| panic!("no {e:?}"));
    let (drain, reopen) = (at(&Ev::Drain), at(&Ev::Open(96_000)));
    assert_eq!(ev[0], Ev::Open(44_100));
    assert!(drain < reopen && ev[drain + 1] == Ev::Close, "drained and closed, then reopened");
    let samples = l.samples();
    let a_at: Vec<usize> = samples.iter().filter(|(_, v)| *v > 0).map(|(i, _)| *i).collect();
    let b_at: Vec<usize> = samples.iter().filter(|(_, v)| *v < 0).map(|(i, _)| *i).collect();
    assert_eq!((a_at.len(), b_at.len()), (a.len(), b.len()), "nothing lost");
    assert!(a_at.iter().all(|&i| i < drain) && b_at.iter().all(|&i| i > reopen));
    let a_got: Vec<i32> = samples.iter().map(|&(_, v)| v).filter(|&v| v > 0).collect();
    assert_eq!(a_got, a, "A whole and in order");
}

/// R150: tracks at the same rate run on: no drain, no reopen, and no silence between them.
#[test]
fn same_rate_tracks_gapless() {
    let l = local(&LOCAL_RATES, 0);
    let (a, b) = (track(22_050, 1), track(4410, -1)); // within the 1 s local holds
    l.sink.local_start(44_100);
    l.sink.local_data(0, a.clone());
    l.sink.local_start(44_100);
    l.sink.local_data(0, b.clone());
    l.sink.local_end();
    l.wait("B written", |l| l.written(*b.last().unwrap()));
    let ev = l.events();
    assert_eq!(ev.iter().filter(|e| !matches!(e, Ev::Write(_))).collect::<Vec<_>>(), [&Ev::Open(44_100)]);
    let got: Vec<i32> = l.samples().into_iter().map(|(_, v)| v).skip_while(|&v| v == 0).take(a.len() + b.len()).collect();
    assert_eq!(got, [a, b].concat(), "A then B, sample for sample");
}

/// R150: a session coming up while local plays at 96 kHz switches at once: no drain, local dropped, 48 kHz.
#[test]
fn session_start_switches_now() {
    let l = local(&LOCAL_RATES, 0);
    let a = track(96_000, 1);
    l.sink.local_start(96_000);
    l.sink.local_data(0, a.clone());
    l.wait("A playing", |l| l.written(a[0]));
    l.sink.session_start();
    l.wait("reopened at 48 kHz", |l| l.events().contains(&Ev::Open(48_000)));
    assert!(l.shared.session_up.load(std::sync::atomic::Ordering::Relaxed));
    sleep(Duration::from_millis(50));
    let ev = l.events();
    let reopen = ev.iter().position(|e| *e == Ev::Open(48_000)).unwrap();
    assert!(!ev.contains(&Ev::Drain), "no play-out: at once");
    assert_eq!(ev[reopen - 1], Ev::Close);
    let after: Vec<i32> = ev[reopen..].iter().flat_map(|e| if let Ev::Write(s) = e { s.clone() } else { vec![] }).collect();
    assert!(!after.is_empty() && after.iter().all(|&v| v == 0), "local's queue was dropped");
    assert!(l.samples().iter().filter(|(_, v)| *v > 0).count() < a.len(), "not played out");
    // The phone's audio plays at 48 kHz from now; a local track asks for 48 kHz too.
    assert_eq!(device_rate(true, Some(96_000), &LOCAL_RATES), 48_000);
}

/// The phone's audio while local plays at another rate is a session start too: it never plays at 96 kHz.
#[test]
fn phone_audio_at_96k_switches_to_48k() {
    let l = local(&LOCAL_RATES, 0);
    l.sink.local_start(96_000);
    l.sink.local_data(0, track(96_000, 1));
    l.wait("A playing", |l| l.events().len() > 2);
    l.sink.start(Stream::Media);
    for _ in 0..5 {
        l.sink.data(Stream::Media, vec![0x10; 1920]);
    }
    l.wait("reopened at 48 kHz", |l| l.events().contains(&Ev::Open(48_000)));
    l.wait("the phone's audio written", |l| l.written(0x1010 << 16));
}

/// w1-calls: a Bluetooth call while local plays at 96 kHz is no session start: the device stays at local's rate (no
/// reopen, local's place kept for after the call), the call plays resampled to it, and no session is marked up.
#[test]
fn a_call_plays_at_the_local_rate() {
    use std::sync::atomic::Ordering::Relaxed;
    let l = local(&LOCAL_RATES, 0);
    l.sink.local_start(96_000);
    l.sink.local_data(0, track(96_000, 1));
    l.wait("A playing", |l| l.events().len() > 2);
    l.sink.local_pause(true);
    l.sink.start(Stream::Call);
    for _ in 0..10 {
        l.sink.data(Stream::Call, 0x1010i16.to_le_bytes().repeat(160));
    }
    l.wait("the call written", |l| l.written(0x1010 << 16));
    l.sink.stop(Stream::Call);
    let opens: Vec<Ev> = l.events().into_iter().filter(|e| matches!(e, Ev::Open(_))).collect();
    assert_eq!(opens, [Ev::Open(96_000)], "no reopen for the call");
    assert!(!l.shared.session_up.load(Relaxed), "a call is no session");
}

/// Bug audit L3: an Android Auto session that ends during a Bluetooth call (the cable pulled, the phone's Android Auto
/// crashing) leaves the call alone: the device stays open, no reopen, and the call's samples go on being written.
#[test]
fn a_session_ending_during_a_call_keeps_the_call() {
    let l = local(&LOCAL_RATES, 0);
    l.sink.start(Stream::Media); // the session's music, ducked under the call
    l.sink.start(Stream::Call);
    for _ in 0..10 {
        l.sink.data(Stream::Call, 0x1010i16.to_le_bytes().repeat(160));
    }
    l.wait("the call written", |l| l.written(0x1010 << 16));
    l.sink.end_session();
    sleep(Duration::from_millis(50));
    for _ in 0..10 {
        l.sink.data(Stream::Call, 0x2020i16.to_le_bytes().repeat(160));
    }
    l.wait("the call goes on", |l| l.written(0x2020 << 16));
    let events: Vec<Ev> = l.events().into_iter().filter(|e| !matches!(e, Ev::Write(_))).collect();
    assert_eq!(events, [Ev::Open(48_000)], "no close and no reopen in the call");
}

/// The pts of the local sample at the speaker, `t`, with A starting at 1 s: the frames written past 1 s, less what
/// the device holds.
fn clock_after(l: &Local, frames_written: usize, delay: i64, rate: u64) -> u64 {
    assert!(!l.samples().is_empty());
    1_000_000 + frames_written as u64 * 1_000_000 / rate - delay as u64 * 1_000_000 / rate
}

/// R151: the clock is the next local sample's pts less the device's delay: 1,920 frames at 48 kHz is 40 ms.
#[test]
fn clock_is_pts_minus_delay() {
    let l = local(&LOCAL_RATES, 1920);
    assert_eq!(l.clock.get(), None, "no local audio yet");
    let a = track(48_000, 1);
    l.sink.local_start(48_000);
    l.sink.local_data(1_000_000, a);
    l.wait("A playing", |l| l.samples().iter().filter(|(_, v)| *v > 0).count() > 4800);
    l.sink.local_pause(true);
    sleep(Duration::from_millis(30));
    let played = l.samples().iter().filter(|(_, v)| *v > 0).count() / 2;
    assert_eq!(l.clock.get(), Some(clock_after(&l, played, 1920, 48_000)), "{played} frames played");
}

#[test]
fn clock_frozen_on_pause() {
    let l = local(&LOCAL_RATES, 480);
    l.sink.local_start(48_000);
    l.sink.local_data(0, track(48_000, 1));
    l.wait("A playing", |l| l.clock.get().is_some_and(|c| c > 50_000));
    l.sink.local_pause(true);
    sleep(Duration::from_millis(30));
    let frozen = l.clock.get();
    sleep(Duration::from_millis(50));
    assert_eq!(l.clock.get(), frozen, "frozen while paused");
    let writes = l.events().len();
    l.wait("silence while paused", |l| l.events().len() > writes + 5);
    l.sink.local_pause(false);
    l.wait("moves on", |l| l.clock.get() > frozen);
}

#[test]
fn clock_none_after_end() {
    let l = local(&LOCAL_RATES, 0);
    let a = track(48_000, 1);
    l.sink.local_start(48_000);
    l.sink.local_data(0, a.clone());
    l.wait("a clock", |l| l.clock.get().is_some());
    l.sink.local_end();
    l.wait("played out", |l| l.written(*a.last().unwrap()));
    l.wait("no clock after the end", |l| l.clock.get().is_none());
}

// w2-dsp: the DSP stage between the mixer and the device. Tier 3: it exists only from the first audio with its
// setting on; off, the output is the mixer's, bit for bit.

use oneauto::settings::SettingChange;
use oneauto_dsp::{Cmd, Field};
use std::sync::atomic::Ordering::Relaxed;

/// Settings at 100% (the mixer's gain is 1: its output is the input), saved under a path of the test's own.
fn hub(name: &str, f: impl FnOnce(&mut Settings)) -> SettingsHub {
    let mut s = Settings { volume: 100, ..Default::default() };
    f(&mut s);
    SettingsHub::new(s, std::env::temp_dir().join(format!("oneauto-audio-{}-{name}.toml", std::process::id())))
}

/// Interleaved stereo: a sine at `hz` and `amp` of full scale at `rate`.
fn tone(rate: u32, hz: f64, amp: f64, frames: usize) -> Vec<i32> {
    (0..frames).flat_map(|i| [((2.0 * std::f64::consts::PI * hz * i as f64 / f64::from(rate)).sin() * amp * 2_147_483_648.0) as i32; 2]).collect()
}

fn peak(v: &[i32]) -> f64 {
    v.iter().fold(0.0f64, |m, &s| m.max(f64::from(s).abs())) / 2_147_483_648.0
}

/// The Android Auto path with the DSP off, the default: 48 kHz, the phone's 16-bit media at 100% reaches the device
/// as `s << 16`, every sample, and no DSP stage is ever made.
#[test]
fn dsp_off_is_bit_exact_on_the_android_auto_path() {
    let l = local_with(&LOCAL_RATES, 0, Some(hub("dsp-off", |_| {})));
    let pcm: Vec<i16> = (0..4800 * 2).map(|i| (i * 7919 % 65536 - 32768) as i16).collect();
    l.sink.start(Stream::Media);
    for chunk in pcm.chunks(960) {
        l.sink.data(Stream::Media, chunk.iter().flat_map(|s| s.to_le_bytes()).collect());
    }
    let want: Vec<i32> = pcm.iter().map(|&s| i32::from(s) << 16).collect();
    l.wait("all of it written", |l| l.written(*want.last().unwrap()));
    let got: Vec<i32> = l.samples().into_iter().map(|(_, v)| v).skip_while(|&v| v == 0).take(want.len()).collect();
    assert_eq!(got, want);
    assert_eq!(l.events()[0], Ev::Open(48_000));
    assert!(!l.shared.dsp.load(Relaxed), "no DSP stage");
}

/// On, the stage is made at the first audio, not before, and the status line says "DSP" in place of "bit-perfect";
/// switched off, it fades out and goes, and the output is bit-exact again.
#[test]
fn dsp_starts_with_the_first_audio_and_goes_when_off() {
    let _line = status_line_owner(); // dropped last: after `l`'s thread has ended
    let h = hub("dsp-on", |s| {
        s.dsp.apply(Cmd::On(true));
        s.dsp.apply(Cmd::Preset("Bass".into()));
    });
    *oneauto::audio::out::DIAG_LINE.lock().unwrap() = "audio: USB Audio DAC (usb) 48000 Hz S32_LE bit-perfect".into();
    let l = local_with(&LOCAL_RATES, 0, Some(h.clone()));
    sleep(Duration::from_millis(100));
    assert!(!l.shared.dsp.load(Relaxed), "nothing before the first audio");
    let a = tone(48_000, 63.0, 0.25, 12_000);
    l.sink.local_start(48_000);
    l.sink.local_data(0, a.clone());
    l.wait("the DSP on", |l| l.shared.dsp.load(Relaxed));
    assert_eq!(oneauto::audio::out::status_line(), "audio: USB Audio DAC (usb) 48000 Hz S32_LE DSP");
    l.wait("A written", |l| l.samples().len() > a.len() + 1920);
    let boosted = peak(&l.samples().into_iter().map(|(_, v)| v).collect::<Vec<_>>());
    assert!(boosted > peak(&a) * 1.5, "Bass lifts 63 Hz: {boosted} against {}", peak(&a));
    h.apply(SettingChange::Dsp(Cmd::On(false)));
    l.wait("the DSP gone", |l| !l.shared.dsp.load(Relaxed));
    assert_eq!(oneauto::audio::out::status_line(), "audio: USB Audio DAC (usb) 48000 Hz S32_LE bit-perfect");
    let b = track(9600, -1);
    l.sink.local_data(0, b.clone());
    l.sink.local_end();
    l.wait("B written", |l| l.written(*b.last().unwrap()));
    let got: Vec<i32> = l.samples().into_iter().map(|(_, v)| v).skip_while(|&v| v != b[0]).take(b.len()).collect();
    assert_eq!(got, b, "bit-exact again");
}

/// A rate switch with the DSP on: after the track at 48 kHz plays out and the device reopens at 96 kHz, the
/// coefficients are 96 kHz's, so a +6 dB band at 1 kHz lifts a 1 kHz tone by 6 dB there too.
#[test]
fn dsp_follows_a_rate_switch() {
    let _line = status_line_owner();
    let l = local_with(&LOCAL_RATES, 0, Some(hub("dsp-rate", |s| {
        s.dsp.apply(Cmd::On(true));
        s.dsp.apply(Cmd::Set(Field::Gain(5), 6.0));
    })));
    l.sink.local_start(48_000);
    l.sink.local_data(0, tone(48_000, 1000.0, 0.1, 9600));
    let b = tone(96_000, 1000.0, 0.1, 48_000);
    l.sink.local_start(96_000);
    l.sink.local_data(0, b.clone());
    l.sink.local_end();
    let after = |l: &Local| {
        let ev = l.events();
        let at = ev.iter().position(|e| *e == Ev::Open(96_000))?;
        Some(ev[at..].iter().flat_map(|e| if let Ev::Write(s) = e { s.clone() } else { vec![] }).collect::<Vec<_>>())
    };
    l.wait("B written", |l| after(l).is_some_and(|s| s.len() >= b.len()));
    let out = after(&l).unwrap();
    let db = 20.0 * (peak(&out[b.len() / 2..b.len()]) / 0.1).log10();
    assert!((db - 6.0).abs() < 0.1, "{db} dB at 96 kHz");
}

/// R97 with the DSP's settings there but off (w1-dsp): local music at each of the six rates reaches the device as it
/// is, track after track across the drain-and-reopen switches, with no DSP stage made; and the same after the stage
/// was made, switched off and gone. A non-flat preset is chosen, to show that off ignores it.
#[test]
fn dsp_off_is_bit_exact_for_local_music_at_every_rate() {
    let _line = status_line_owner();
    for was_on in [false, true] {
        let h = hub(&format!("dsp-off-rates-{was_on}"), |s| s.dsp.apply(Cmd::Preset("Bass".into())));
        let l = local_with(&LOCAL_RATES, 0, Some(h.clone()));
        if was_on {
            h.apply(SettingChange::Dsp(Cmd::On(true)));
            l.sink.local_start(48_000);
            l.sink.local_data(0, tone(48_000, 63.0, 0.25, 4800));
            l.wait("the DSP on", |l| l.shared.dsp.load(Relaxed));
            h.apply(SettingChange::Dsp(Cmd::On(false)));
            l.wait("the DSP gone", |l| !l.shared.dsp.load(Relaxed));
        }
        // Each track's frames a twentieth of a second at its rate, the signs alternating: no two share a last sample.
        let tracks: Vec<(u32, Vec<i32>)> = LOCAL_RATES.iter().enumerate().map(|(i, &r)| (r, track(r as usize / 20, if i % 2 == 0 { 1 } else { -1 }))).collect();
        for (rate, t) in &tracks {
            l.sink.local_start(*rate);
            l.sink.local_data(0, t.clone());
        }
        l.sink.local_end();
        let (last_rate, last) = tracks.last().unwrap();
        l.wait("every track written", |l| l.events().contains(&Ev::Open(*last_rate)) && l.written(*last.last().unwrap()));
        let ev = l.events();
        for (rate, t) in &tracks {
            // The samples written from this rate's open to the next open.
            let at = ev.iter().rposition(|e| *e == Ev::Open(*rate)).unwrap();
            let got: Vec<i32> = ev[at + 1..]
                .iter()
                .take_while(|e| !matches!(e, Ev::Open(_)))
                .flat_map(|e| if let Ev::Write(s) = e { s.clone() } else { vec![] })
                .skip_while(|&v| v != t[0])
                .take(t.len())
                .collect();
            assert!(got == *t, "{rate} Hz (DSP was on: {was_on}): not bit-exact");
        }
        assert!(!l.shared.dsp.load(Relaxed), "no DSP stage");
    }
}

/// The DSP is media's: a call goes around it. With the DSP on and both speakers' levels at their lowest (-20 dB), a
/// steady call still reaches the device sample for sample: every call sample written once the DSP has run a while is
/// the call's own value (or silence once its data has run out).
#[test]
fn a_call_skips_the_dsp() {
    let _line = status_line_owner();
    let h = hub("call-skips-dsp", |s| {
        for c in [Cmd::On(true), Cmd::Set(Field::ChannelGain(0), -20.0), Cmd::Set(Field::ChannelGain(1), -20.0)] {
            s.dsp.apply(c);
        }
    });
    let l = local_with(&LOCAL_RATES, 0, Some(h));
    l.sink.start(Stream::Call);
    l.sink.data(Stream::Call, 0x1010i16.to_le_bytes().repeat(160));
    l.wait("the DSP on", |l| l.shared.dsp.load(Relaxed));
    sleep(Duration::from_millis(200)); // past the stage's fade in
    let from = l.samples().len();
    for _ in 0..20 {
        l.sink.data(Stream::Call, 0x1010i16.to_le_bytes().repeat(160));
    }
    l.wait("the call written", |l| l.samples()[from..].iter().filter(|&&(_, v)| v == 0x1010 << 16).count() > 2000);
    l.sink.stop(Stream::Call);
    let other: Vec<i32> = l.samples()[from..].iter().map(|&(_, v)| v).filter(|&v| v != 0 && v != 0x1010 << 16).collect();
    assert!(other.len() < 8, "{} call samples changed (the DSP's level?): {:?}", other.len(), &other[..other.len().min(8)]);
}
