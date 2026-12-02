// SPDX-License-Identifier: GPL-3.0-or-later
//! O-17: the output follows the sound cards while it plays. A USB DAC unplugged mid-stream moves every stream (Android
//! Auto's media, local music and a video's sound, a call) to the best card left at once; one plugged back in takes
//! the output again once it has settled, opened beside the old one at the stream's rate, the old fading out and
//! playing out, the new fading in. Nothing hangs, nothing is left silent. On a stand-in ALSA: cards that come and go,
//! devices that fail their writes once their card is gone.

use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};
use std::thread::{JoinHandle, sleep};
use std::time::{Duration, Instant};

use oneauto::audio::out::{Card, Error, Opened, Opener, Pcm, Target, run_with};
use oneauto::audio::{AudioSink, LOCAL_RATES, MediaClock, OutShared, Stream};
use oneauto::settings::{SettingChange, Settings, SettingsHub};

#[derive(Clone, Debug, PartialEq)]
enum Ev {
    Open(&'static str, u32),
    Refused(&'static str, u32),
    Write(&'static str, Vec<i32>),
    Drain(&'static str),
    Close(&'static str),
}

const DAC: &str = "ZD3";
const HDMI: &str = "vc4hdmi0";
/// pre2: the maintainer's car: the S.M.S.L PO100 (USB, playback only, to the amplifier's optical input) and a CM108-type
/// card for the microphone (capture only here).
const SMSL: &str = "PO100";
const MIC: &str = "Device";

fn card(id: &'static str) -> Card {
    let usb = |name: &str, play, capture| Card { id: id.into(), driver: "USB-Audio".into(), name: name.into(), play, capture };
    match id {
        DAC => usb("Fosi Audio ZD3", true, false),
        SMSL => usb("S.M.S.L PO100", true, false),
        MIC => usb("USB Audio Device", false, true),
        _ => Card { id: HDMI.into(), driver: "vc4-hdmi".into(), name: "vc4-hdmi-0".into(), play: true, capture: false },
    }
}

/// The stand-in's sound cards: those plugged in, the rates each takes, and what was done with them.
#[derive(Default)]
struct Rig {
    plugged: Mutex<Vec<&'static str>>,
    takes: Mutex<Vec<(&'static str, Vec<u32>)>>,
    log: Mutex<Vec<Ev>>,
}

impl Rig {
    fn plugged(&self, id: &str) -> bool {
        self.plugged.lock().unwrap().contains(&id)
    }
    fn plug(&self, id: &'static str) {
        self.plugged.lock().unwrap().push(id);
    }
    fn unplug(&self, id: &str) {
        self.plugged.lock().unwrap().retain(|c| *c != id);
    }
    fn takes(&self, id: &str) -> Vec<u32> {
        self.takes.lock().unwrap().iter().find(|t| t.0 == id).map_or(LOCAL_RATES.to_vec(), |t| t.1.clone())
    }
    fn push(&self, e: Ev) {
        self.log.lock().unwrap().push(e);
    }
}

/// A device on a stand-in card: it takes a period in the period's time, as a device does, and its writes fail once
/// the card is unplugged, as a USB device's do (ENODEV).
struct Dev {
    id: &'static str,
    rig: Arc<Rig>,
    rate: u32,
    delay: i64,
}

impl Pcm for Dev {
    fn write(&mut self, samples: &[i32]) -> Result<Option<String>, Error> {
        if !self.rig.plugged(self.id) {
            return Err("ALSA function 'snd_pcm_recover' failed with error 'No such device (19)'".into());
        }
        self.rig.push(Ev::Write(self.id, samples.to_vec()));
        sleep(Duration::from_micros(samples.len() as u64 / 2 * 1_000_000 / u64::from(self.rate)));
        Ok(None)
    }
    fn delay(&self) -> Option<i64> {
        Some(self.delay)
    }
    fn drain(&mut self) {
        self.rig.push(Ev::Drain(self.id));
    }
}

impl Drop for Dev {
    fn drop(&mut self) {
        self.rig.push(Ev::Close(self.id));
    }
}

struct Unit {
    sink: AudioSink,
    rig: Arc<Rig>,
    shared: OutShared,
    clock: MediaClock,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Unit {
    fn drop(&mut self) {
        let (sink, _) = AudioSink::new();
        drop(std::mem::replace(&mut self.sink, sink));
        if let Some(t) = self.thread.take() {
            t.join().unwrap();
        }
    }
}

/// The audio thread on the `auto` setting, with `plugged` cards; each device says it holds `delay` frames (more than 0:
/// the thread leaves the pacing to the device).
fn unit(plugged: &[&'static str], delay: i64) -> Unit {
    unit_with(plugged, delay, None)
}

/// `unit`, with the settings `hub`.
fn unit_with(plugged: &[&'static str], delay: i64, hub: Option<SettingsHub>) -> Unit {
    let rig = Arc::new(Rig::default());
    plugged.iter().for_each(|c| rig.plug(c));
    let (sink, rx) = AudioSink::new();
    let listed = rig.clone();
    let shared = OutShared { cards: Some(Arc::new(move || listed.plugged.lock().unwrap().iter().map(|c| card(c)).collect())), ..OutShared::default() };
    let clock = MediaClock::default();
    let (r, s, c) = (rig.clone(), shared.clone(), clock.clone());
    let thread = std::thread::spawn(move || {
        let opener: Opener = Box::new(move |t: &Target, rate| {
            let id = [DAC, SMSL, MIC].into_iter().find(|c| t.device.contains(&format!("CARD={c},"))).unwrap_or(HDMI);
            if !r.plugged(id) || !r.takes(id).contains(&rate) {
                r.push(Ev::Refused(id, rate));
                return Err(format!("{}: cannot open at {rate} Hz", t.device).into());
            }
            r.push(Ev::Open(id, rate));
            Ok(Opened { pcm: Box::new(Dev { id, rig: r.clone(), rate, delay }), takes: r.takes(id) })
        });
        run_with(&rx, "", hub.as_ref(), s, c, opener)
    });
    Unit { sink, rig, shared, clock, thread: Some(thread) }
}

impl Unit {
    fn events(&self) -> Vec<Ev> {
        self.rig.log.lock().unwrap().clone()
    }
    /// The events but the writes.
    fn steps(&self) -> Vec<Ev> {
        self.rig.log.lock().unwrap().iter().filter(|e| !matches!(e, Ev::Write(..))).cloned().collect()
    }
    fn wait(&self, what: &str, within: Duration, done: impl Fn(&Unit) -> bool) {
        let until = Instant::now() + within;
        while !done(self) {
            assert!(Instant::now() < until, "{what}: {:?}", self.steps());
            sleep(Duration::from_millis(2));
        }
    }
    /// `v` was written to card `id`.
    fn written(&self, id: &str, v: i32) -> bool {
        self.rig.log.lock().unwrap().iter().any(|e| matches!(e, Ev::Write(c, s) if *c == id && s.contains(&v)))
    }
    fn wrote_to(&self, id: &str) -> usize {
        self.rig.log.lock().unwrap().iter().filter(|e| matches!(e, Ev::Write(c, _) if *c == id)).count()
    }
}

/// The three ways sound reaches the audio thread: Android Auto's media (48 kHz 16-bit), local music or a video's
/// sound (here at 48 kHz, the rate both cards take), and a Bluetooth call (16 kHz mono).
#[derive(Clone, Copy, Debug)]
enum Kind {
    Phone,
    Local,
    Call,
}

impl Kind {
    fn start(self, u: &Unit) {
        match self {
            Kind::Phone => u.sink.start(Stream::Media),
            Kind::Local => u.sink.local_start(48_000),
            Kind::Call => u.sink.start(Stream::Call),
        }
    }
    /// 100 ms of the level `v` (a 16-bit level, at 32-bit scale as written), at the stream's place `pts_us`.
    fn feed(self, u: &Unit, v: i16, pts_us: u64) {
        match self {
            Kind::Phone => (0..10).for_each(|_| u.sink.data(Stream::Media, v.to_le_bytes().repeat(960))),
            Kind::Local => u.sink.local_data(pts_us, vec![i32::from(v) << 16; 9600]),
            Kind::Call => (0..10).for_each(|_| u.sink.data(Stream::Call, v.to_le_bytes().repeat(160))),
        }
    }
}

const KINDS: [Kind; 3] = [Kind::Phone, Kind::Local, Kind::Call];

/// Unplugged mid-stream: the DAC's writes fail, and the stream goes on on HDMI within a moment, at its rate, with
/// nothing hung; the gone DAC is neither drained nor tried again.
#[test]
fn unplugged_while_playing_moves_every_stream_to_the_card_left() {
    for kind in KINDS {
        let u = unit(&[HDMI, DAC], 480);
        kind.start(&u);
        kind.feed(&u, 0x1000, 0);
        u.wait(&format!("{kind:?} on the DAC"), Duration::from_secs(2), |u| u.written(DAC, 0x1000 << 16));
        assert_eq!(u.steps()[0], Ev::Open(DAC, 48_000), "{kind:?}: auto takes the USB DAC first");
        let t = Instant::now();
        u.rig.unplug(DAC);
        u.wait(&format!("{kind:?} on HDMI"), Duration::from_secs(1), |u| u.steps().contains(&Ev::Open(HDMI, 48_000)));
        let moved = t.elapsed();
        assert!(moved < Duration::from_millis(300), "{kind:?}: {moved:?} to move: within a moment");
        kind.feed(&u, 0x2000, 100_000);
        u.wait(&format!("{kind:?} heard on HDMI"), Duration::from_secs(2), |u| u.written(HDMI, 0x2000 << 16));
        let steps = u.steps();
        assert!(!steps.contains(&Ev::Drain(DAC)), "{kind:?}: a gone card is not drained: {steps:?}");
        assert_eq!(steps.iter().filter(|e| matches!(e, Ev::Open(DAC, _) | Ev::Refused(DAC, _))).count(), 1, "{kind:?}: not tried again: {steps:?}");
        assert!(u.shared.moved.load(Relaxed) >= 1, "{kind:?}: the media thread is told");
    }
}

/// Plugged back in mid-stream: once settled, the DAC opens beside HDMI at the stream's rate; HDMI's last period fades
/// to silence and plays out (drained, then closed), the DAC's first fades in, and from the next on the samples reach
/// it as they are (bit-perfect).
#[test]
fn plugged_in_while_playing_takes_the_output_with_a_fade() {
    for kind in KINDS {
        let u = unit(&[HDMI], 480);
        kind.start(&u);
        kind.feed(&u, 0x1000, 0);
        u.wait(&format!("{kind:?} on HDMI"), Duration::from_secs(2), |u| u.written(HDMI, 0x1000 << 16));
        u.rig.plug(DAC);
        let t = Instant::now();
        let mut pts = 100_000;
        // Fed as it plays, so the level stays up across the move.
        while !u.steps().contains(&Ev::Open(DAC, 48_000)) {
            assert!(t.elapsed() < Duration::from_secs(3), "{kind:?}: never moved: {:?}", u.steps());
            kind.feed(&u, 0x1000, pts);
            pts += 100_000;
            sleep(Duration::from_millis(80));
        }
        assert!(t.elapsed() >= Duration::from_millis(400), "{kind:?}: a card just plugged in settles first");
        kind.feed(&u, 0x1000, pts);
        u.wait(&format!("{kind:?} heard on the DAC"), Duration::from_secs(2), |u| u.wrote_to(DAC) > 3);
        let ev = u.events();
        let at = |e: &Ev| ev.iter().position(|x| x == e).unwrap_or_else(|| panic!("{kind:?}: no {e:?}: {:?}", u.steps()));
        let (open, drain, close) = (at(&Ev::Open(DAC, 48_000)), at(&Ev::Drain(HDMI)), at(&Ev::Close(HDMI)));
        assert!(open < drain && drain < close, "{kind:?}: opened beside, then the old one played out and closed");
        let Ev::Write(_, out) = &ev[drain - 1] else { panic!("{kind:?}: the faded period comes before the drain") };
        let left: Vec<i32> = out.iter().step_by(2).copied().collect();
        assert!(left[0] > 0x0f00 << 16 && left.last().unwrap().abs() < 0x0100 << 16, "{kind:?}: faded out: {} .. {}", left[0] >> 16, left.last().unwrap() >> 16);
        assert!(left.windows(2).all(|w| w[1] <= w[0]), "{kind:?}: down all the way");
        let dac: Vec<&Vec<i32>> = ev.iter().filter_map(|e| if let Ev::Write(DAC, s) = e { Some(s) } else { None }).collect();
        let first: Vec<i32> = dac[0].iter().step_by(2).copied().collect();
        assert!(first[0].abs() < 0x0100 << 16 && first.windows(2).all(|w| w[1] >= w[0]), "{kind:?}: faded in from silence");
        assert!(dac[1].iter().all(|&s| s == 0x1000 << 16), "{kind:?}: then as it is: {:?}", &dac[1][..4]);
        assert!(u.shared.moved.load(Relaxed) >= 1);
    }
}

/// Plugged in while local music is paused: the output moves (in silence), the clock stands still across it, and the
/// music goes on on the DAC from where it was.
#[test]
fn plugged_in_while_paused_moves_and_goes_on_from_there() {
    let u = unit(&[HDMI], 480);
    u.sink.local_start(48_000);
    u.sink.local_data(1_000_000, vec![0x1000 << 16; 48_000]);
    u.wait("playing", Duration::from_secs(2), |u| u.clock.get().is_some_and(|c| c > 1_050_000));
    u.sink.local_pause(true);
    sleep(Duration::from_millis(30));
    let frozen = u.clock.get();
    u.rig.plug(DAC);
    u.wait("moved", Duration::from_secs(3), |u| u.steps().contains(&Ev::Close(HDMI)));
    sleep(Duration::from_millis(30));
    assert_eq!(u.clock.get(), frozen, "frozen across the move");
    u.sink.local_pause(false);
    u.wait("goes on on the DAC", Duration::from_secs(2), |u| u.written(DAC, 0x1000 << 16) && u.clock.get() > frozen);
}

/// A video's clock is its sound's (R151): across an unplug and a replug it never steps back and never jumps more
/// than the device's buffer and a period, so the picture keeps its sync; and it keeps moving (no stall).
#[test]
fn a_videos_clock_keeps_sync_and_moves_on_across_both_moves() {
    let u = unit(&[HDMI, DAC], 1920);
    u.sink.local_start(48_000);
    let samples = Arc::new(Mutex::new(Vec::new()));
    let (sink, seen, clock) = (u.sink.clone(), samples.clone(), u.clock.clone());
    /// Stops the feeder when dropped, a failed wait too, so the audio thread's queue closes and it ends.
    struct Stop(Arc<std::sync::atomic::AtomicBool>);
    impl Drop for Stop {
        fn drop(&mut self) {
            self.0.store(true, Relaxed);
        }
    }
    let stop = Stop(Arc::default());
    let halt = stop.0.clone();
    // The media thread's part: samples 200 ms ahead of the clock, the clock sampled every 2 ms.
    let feeder = std::thread::spawn(move || {
        let mut next = 0u64;
        while !halt.load(Relaxed) {
            if next < clock.get().unwrap_or(0) + 200_000 {
                sink.local_data(next, vec![0x1000 << 16; 960]);
                next += 10_000;
            }
            if let Some(c) = clock.get() {
                seen.lock().unwrap().push((Instant::now(), c));
            }
            sleep(Duration::from_millis(2));
        }
    });
    sleep(Duration::from_millis(300));
    u.rig.unplug(DAC);
    u.wait("on HDMI", Duration::from_secs(1), |u| u.steps().contains(&Ev::Open(HDMI, 48_000)));
    sleep(Duration::from_millis(300));
    u.rig.plug(DAC);
    u.wait("back on the DAC", Duration::from_secs(3), |u| u.steps().iter().filter(|e| **e == Ev::Open(DAC, 48_000)).count() == 2);
    sleep(Duration::from_millis(300));
    drop(stop);
    feeder.join().unwrap();
    let s = samples.lock().unwrap().clone();
    for w in s.windows(2) {
        let (dt, dc) = (w[1].0 - w[0].0, w[1].1 as i64 - w[0].1 as i64);
        assert!(dc >= 0, "the clock stepped back by {} µs", -dc);
        assert!(dc <= dt.as_micros() as i64 + 50_000, "a jump of {dc} µs in {dt:?}: more than the buffer and a period");
    }
    // Wall time against the clock over the whole run: it never stood still for long.
    let (first, last) = (s[0], *s.last().unwrap());
    let lag = (last.0 - first.0).as_micros() as i64 - (last.1 - first.1) as i64;
    assert!(lag < 250_000, "the clock fell {lag} µs behind the wall over two moves");
}

/// A card that refuses (here: not the stream's rate) is left alone: the output stays on HDMI without a glitch (no
/// drain, no close), and it is not tried again until the cards change.
#[test]
fn a_card_that_refuses_is_left_alone_until_the_cards_change() {
    let u = unit(&[HDMI], 480);
    u.rig.takes.lock().unwrap().push((DAC, vec![44_100]));
    u.sink.start(Stream::Media);
    u.wait("on HDMI", Duration::from_secs(2), |u| u.wrote_to(HDMI) > 0);
    u.rig.plug(DAC);
    u.wait("tried", Duration::from_secs(3), |u| u.steps().contains(&Ev::Refused(DAC, 48_000)));
    sleep(Duration::from_millis(1500));
    let steps = u.steps();
    assert_eq!(steps, [Ev::Open(HDMI, 48_000), Ev::Refused(DAC, 48_000)], "tried once, HDMI untouched");
    u.rig.takes.lock().unwrap().clear();
    u.rig.unplug(DAC);
    sleep(Duration::from_millis(1200));
    u.rig.plug(DAC);
    u.wait("tried again once plugged in again", Duration::from_secs(3), |u| u.steps().contains(&Ev::Open(DAC, 48_000)));
}

/// A 96 kHz track on the DAC, unplugged, and HDMI takes 48 kHz only: the device opens at 48 kHz rather than not at
/// all, the track's 96 kHz samples are dropped (never played at the wrong speed), and the media thread is told the
/// card's rates (without 96 kHz) so it opens the track again at 48 kHz, which then plays.
#[test]
fn a_rate_the_card_left_refuses_falls_back_to_48k() {
    let u = unit(&[HDMI, DAC], 480);
    u.rig.takes.lock().unwrap().push((HDMI, vec![44_100, 48_000]));
    u.sink.local_start(96_000);
    u.sink.local_data(0, vec![0x1000 << 16; 96_000]);
    u.wait("on the DAC at 96 kHz", Duration::from_secs(2), |u| u.written(DAC, 0x1000 << 16));
    u.rig.unplug(DAC);
    u.wait("HDMI at 48 kHz", Duration::from_secs(1), |u| u.steps().contains(&Ev::Open(HDMI, 48_000)));
    assert!(u.steps().contains(&Ev::Refused(HDMI, 96_000)), "96 kHz first: {:?}", u.steps());
    sleep(Duration::from_millis(100));
    assert!(!u.written(HDMI, 0x1000 << 16), "the 96 kHz samples never play at 48 kHz");
    assert_eq!(*u.shared.takes.lock().unwrap(), [44_100, 48_000]);
    assert!(u.shared.moved.load(Relaxed) >= 1);
    // The media thread's answer: the track again at 48 kHz.
    u.sink.local_flush();
    u.sink.local_start(48_000);
    u.sink.local_data(0, vec![0x2000 << 16; 9600]);
    u.wait("the track at 48 kHz on HDMI", Duration::from_secs(2), |u| u.written(HDMI, 0x2000 << 16));
}

/// O-17: a call with no microphone says so (`mic::missing`, which the call card shows), and the mic thread looks again
/// every second while the call holds it, so one plugged in mid-call is found without a new call: here the `mic`
/// setting first names a device that isn't there, then one that opens (ALSA's null PCM).
#[test]
fn a_mic_plugged_in_mid_call_is_found() {
    use oneauto::audio::mic::{Mic, missing};
    use oneauto::settings::{Settings, SettingsHub};
    let path = std::env::temp_dir().join(format!("oneauto-hotplug-mic-{}.toml", std::process::id()));
    let hub = SettingsHub::new(Settings { mic: "hw:CARD=nomic".into(), ..Default::default() }, path);
    let gate = oneauto::screen::FirstCommit::new();
    gate.signal();
    let mic = Mic::spawn(oneauto::outbox::Outbox::new(), None, gate, Some(hub.clone()));
    let (tap, call) = std::sync::mpsc::sync_channel(64);
    mic.call(Some(tap));
    let until = Instant::now() + Duration::from_secs(3);
    while !missing() {
        assert!(Instant::now() < until, "no mic is not flagged");
        sleep(Duration::from_millis(5));
    }
    hub.update(|s| s.mic = "null".into());
    let got = call.recv_timeout(Duration::from_secs(3));
    assert!(got.is_ok(), "the mic plugged in is not found while the call goes on");
    assert!(!missing(), "found: the call no longer says so");
    mic.call(None);
}

/// The settings for the car: `f` on the defaults, in a file of the test's own.
fn hub(name: &str, f: impl FnOnce(&mut Settings)) -> SettingsHub {
    let mut s = Settings::default();
    f(&mut s);
    SettingsHub::new(s, std::env::temp_dir().join(format!("oneauto-hotplug-{name}-{}.toml", std::process::id())))
}

/// pre2: the roles. Automatic output takes a card that plays (never the capture-only one, and a playback-only DAC before
/// a USB card that also captures); the microphone takes a card that captures, never needing the output's. Both
/// whatever order the cards were plugged in.
#[test]
fn output_and_microphone_are_chosen_apart_in_either_plug_order() {
    use oneauto::audio::mic::mic_device;
    use oneauto::audio::out::pick_cards;
    let both = |c: Card| Card { play: true, capture: true, ..c };
    for cards in [vec![card(SMSL), card(MIC)], vec![card(MIC), card(SMSL)]] {
        let out: Vec<&str> = pick_cards(&cards, "auto").iter().map(|(c, _)| c.id.as_str()).collect();
        assert_eq!(out, [SMSL], "{cards:?}");
        assert_eq!(mic_device(&cards, "", None).as_deref(), Some("plughw:CARD=Device,DEV=0"), "{cards:?}");
    }
    for cards in [vec![card(SMSL), both(card(MIC))], vec![both(card(MIC)), card(SMSL)]] {
        assert_eq!(pick_cards(&cards, "auto")[0].0.id, SMSL, "the DAC before the sound card that also records: {cards:?}");
        assert_eq!(mic_device(&cards, "", None).as_deref(), Some("plughw:CARD=Device,DEV=0"));
    }
    assert_eq!(mic_device(&[card(SMSL)], "", None), None, "no card records: no microphone");
    assert_eq!(mic_device(&[card(SMSL)], "", Some("hw:x")).as_deref(), Some("hw:x"), "ONEAUTO_MIC when none is chosen");
    let two_mics = [card(MIC), Card { id: "Mic2".into(), ..card(MIC) }];
    assert_eq!(mic_device(&two_mics, "card:Mic2", None).as_deref(), Some("plughw:CARD=Mic2,DEV=0"), "the saved one");
    assert_eq!(mic_device(&two_mics[..1], "card:Mic2", None).as_deref(), Some("plughw:CARD=Device,DEV=0"), "absent: automatic");
}

/// pre2: a saved output card that isn't plugged in: automatic meanwhile (here the ZD3), and the saved one takes the
/// output again once it is plugged in and settled; unplugged again, automatic again.
#[test]
fn a_saved_output_absent_then_returning() {
    let u = unit_with(&[HDMI, DAC], 480, Some(hub("saved", |s| (s.audio_out, s.volume) = ("card:PO100".into(), 100))));
    u.sink.start(Stream::Media);
    Kind::Phone.feed(&u, 0x1000, 0);
    u.wait("automatic meanwhile", Duration::from_secs(2), |u| u.written(DAC, 0x1000 << 16));
    u.rig.plug(SMSL);
    let t = Instant::now();
    while !u.steps().contains(&Ev::Open(SMSL, 48_000)) {
        assert!(t.elapsed() < Duration::from_secs(3), "never back on the saved card: {:?}", u.steps());
        Kind::Phone.feed(&u, 0x1000, 0);
        sleep(Duration::from_millis(80));
    }
    u.rig.unplug(SMSL);
    let n = u.steps().iter().filter(|e| **e == Ev::Open(DAC, 48_000)).count();
    u.wait("automatic again", Duration::from_secs(2), |u| u.steps().iter().filter(|e| **e == Ev::Open(DAC, 48_000)).count() > n);
}

/// The 32-bit level of a 16-bit `v` at `percent` volume (the gain is its square), and a thousandth for the mixer's f32.
fn at(v: i16, percent: f64) -> i32 {
    (f64::from(v) * 65536.0 * (percent / 100.0).powi(2) * 1.001).round() as i32
}

/// The samples written to `id` from event `from` on, a period each.
fn periods(u: &Unit, id: &str, from: usize) -> Vec<Vec<i32>> {
    u.events()[from..].iter().filter_map(|e| if let Ev::Write(c, s) = e { (*c == id).then(|| s.clone()) } else { None }).collect()
}

/// A device opened for the External DSP profile: the first periods come up from silence, slowly, and nothing is ever
/// above the ceiling's level.
fn faded_in_under(u: &Unit, from: usize, ceiling: i32, what: &str) {
    let p = periods(u, SMSL, from);
    assert!(p.len() > 3, "{what}: {:?}", u.steps());
    let left: Vec<i32> = p[0].iter().step_by(2).copied().collect();
    assert!(left[0].abs() <= ceiling / 100 && left.windows(2).all(|w| w[1] >= w[0]), "{what}: from silence, up");
    assert!(*p[1].iter().max().unwrap() < ceiling / 4, "{what}: a ramp longer than a period or two");
    let top = p.iter().flatten().map(|s| s.abs()).max().unwrap();
    assert!(top <= ceiling, "{what}: {top} over the ceiling's {ceiling}");
}

/// pre2: the External DSP profile on the S.M.S.L: 48 kHz for everything (a 44.1 kHz track is dropped, never played at
/// the wrong speed, and the media thread is told to resample it to 48 kHz), OneAuto's DSP stays off even when its
/// setting is on, the volume never above the ceiling however high it is set, a ramp from silence at every open, and
/// the status line says where the sound goes.
#[test]
fn the_external_dsp_profile() {
    let h = hub("external", |s| {
        (s.audio_out, s.external_dsp, s.volume) = ("card:PO100".into(), vec![SMSL.into()], 100);
        s.dsp.on = true;
    });
    let u = unit_with(&[HDMI, SMSL], 480, Some(h.clone()));
    u.sink.local_start(44_100);
    u.sink.local_data(0, vec![0x1000 << 16; 44_100]);
    u.wait("open at 48 kHz", Duration::from_secs(2), |u| u.steps().contains(&Ev::Open(SMSL, 48_000)));
    assert!(!u.steps().iter().any(|e| matches!(e, Ev::Open(_, 44_100) | Ev::Refused(_, 44_100))), "never at 44.1 kHz: {:?}", u.steps());
    sleep(Duration::from_millis(100));
    assert!(!u.written(SMSL, 0x1000 << 16), "the 44.1 kHz samples are not played");
    assert_eq!(*u.shared.takes.lock().unwrap(), [48_000], "the media thread resamples to 48 kHz");
    assert!(u.shared.moved.load(Relaxed) >= 1, "and is told to open the track again");
    let from = u.events().len();
    u.sink.start(Stream::Media);
    for _ in 0..5 {
        Kind::Phone.feed(&u, i16::MAX, 0);
    }
    u.wait("phone audio", Duration::from_secs(3), |u| periods(u, SMSL, from).len() > 40);
    let ceiling = at(i16::MAX, 70.0);
    assert!(periods(&u, SMSL, from).iter().flatten().all(|s| s.abs() <= ceiling), "volume 100 plays at the ceiling, 70 %");
    assert!(periods(&u, SMSL, from).iter().flatten().any(|s| *s > ceiling - ceiling / 100), "and at it");
    assert!(!u.shared.dsp.load(Relaxed), "OneAuto's DSP stays off");
    // A level set now still never passes the ceiling (the hub's keys stop there too).
    h.update(|s| s.volume = 90);
    sleep(Duration::from_millis(100));
    drop(u);
    // The first open: a fade from silence.
    let u = unit_with(&[SMSL], 480, Some(h.clone()));
    u.sink.start(Stream::Media);
    for _ in 0..5 {
        Kind::Phone.feed(&u, i16::MAX, 0);
    }
    u.wait("played", Duration::from_secs(3), |u| periods(u, SMSL, 0).len() > 30);
    faded_in_under(&u, 0, at(i16::MAX, 70.0), "the first open");
}

/// pre2: no way to full scale on the External DSP profile: after the card is lost and comes back (a write error, a
/// re-open), after the profile is switched on while playing, at every open the sound comes up from silence and stays
/// under the ceiling; at shutdown the sound fades out before the device closes, and nothing opens it again.
#[test]
fn never_full_scale_on_the_external_dsp_profile() {
    let h = hub("never", |s| (s.audio_out, s.volume, s.volume_max) = ("card:PO100".into(), 100, 70));
    let u = unit_with(&[SMSL], 480, Some(h.clone()));
    let feed = |u: &Unit| (0..3).for_each(|_| Kind::Phone.feed(u, i16::MAX, 0));
    u.sink.start(Stream::Media);
    feed(&u);
    u.wait("internal, full volume", Duration::from_secs(2), |u| u.written(SMSL, i32::from(i16::MAX) << 16));
    // The profile switched on while it plays: the volume comes down to the ceiling, the device opens again, fading in.
    h.apply(SettingChange::ExternalDsp(SMSL.into(), true));
    let opens = |u: &Unit| u.steps().iter().filter(|e| **e == Ev::Open(SMSL, 48_000)).count();
    u.wait("opened again for the profile", Duration::from_secs(2), |u| opens(u) == 2);
    let from = u.events().iter().rposition(|e| *e == Ev::Open(SMSL, 48_000)).unwrap();
    feed(&u);
    u.wait("played", Duration::from_secs(3), |u| periods(u, SMSL, from).len() > 30);
    let ceiling = at(i16::MAX, 70.0);
    faded_in_under(&u, from, ceiling, "after the profile switch");
    // Lost (its writes fail) and back.
    u.rig.unplug(SMSL);
    sleep(Duration::from_millis(50));
    u.rig.plug(SMSL);
    let t = Instant::now();
    while opens(&u) < 3 {
        assert!(t.elapsed() < Duration::from_secs(8), "never opened again: {:?}", u.steps());
        feed(&u);
        sleep(Duration::from_millis(100));
    }
    let from = u.events().iter().rposition(|e| *e == Ev::Open(SMSL, 48_000)).unwrap();
    feed(&u);
    u.wait("played", Duration::from_secs(3), |u| periods(u, SMSL, from).len() > 30);
    faded_in_under(&u, from, ceiling, "after the card came back");
    // Shutdown: one period fading to silence, played out, closed; nothing opens it again.
    feed(&u);
    u.sink.shutdown();
    u.wait("closed", Duration::from_secs(2), |u| u.steps().last() == Some(&Ev::Close(SMSL)));
    let ev = u.events();
    let close = ev.len() - 1;
    assert_eq!(ev[close - 1], Ev::Drain(SMSL), "played out before it closed");
    let Ev::Write(_, last) = &ev[close - 2] else { panic!("no faded period: {:?}", u.steps()) };
    let left: Vec<i32> = last.iter().step_by(2).copied().collect();
    assert!(left.last().unwrap().abs() < ceiling / 100 && left.windows(2).all(|w| w[1] <= w[0]), "faded out");
    feed(&u);
    sleep(Duration::from_millis(300));
    assert_eq!(u.events().len(), ev.len(), "nothing plays after the shutdown");
}
