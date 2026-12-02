// SPDX-License-Identifier: GPL-3.0-or-later
//! The mic thread on ALSA's built-in null PCM (silence; Docker has no sound card), and the choice of
//! capture card. The session side (open, close, session end) is in tests/m1.rs, with the fake phone.

use std::thread::sleep;
use std::time::{Duration, Instant};

use aa_channels::CH_MIC;
use aa_session::message::Message;
use oneauto::audio::mic::{Mic, mic_clock, mic_device};
use oneauto::outbox::{Outbox, OutboxRx};
use oneauto::screen::FirstCommit;
use rustix::time::{ClockId, clock_gettime};

/// A mic on `device` whose splash gate is already open, and the session queue it sends to.
fn mic(device: &str) -> (Mic, OutboxRx) {
    let (outbox, gate) = (Outbox::new(), FirstCommit::new());
    gate.signal();
    let rx = outbox.open();
    (Mic::spawn(outbox, Some(device.into()), gate, None), rx)
}

fn drain(rx: &OutboxRx) -> Vec<Message> {
    std::iter::from_fn(|| rx.try_recv()).collect()
}

fn now_us() -> u64 {
    let t = clock_gettime(ClockId::Monotonic);
    t.tv_sec as u64 * 1_000_000 + t.tv_nsec as u64 / 1000
}

#[test]
fn open_streams_320_byte_messages() {
    let (mic, rx) = mic("null");
    let before = now_us();
    mic.open();
    sleep(Duration::from_millis(200));
    mic.close();
    let after = now_us();
    let got = drain(&rx);
    assert!(got.len() >= 10, "{} messages in 200 ms", got.len());
    let mut last = before;
    for m in &got {
        assert_eq!((m.channel, m.id()), (CH_MIC, Some(0)));
        assert_eq!(m.payload().len(), 8 + 320, "a u64 timestamp, then 10 ms of 16 kHz mono S16LE");
        let t = u64::from_be_bytes(m.payload()[..8].try_into().unwrap());
        assert!((last..=after).contains(&t), "CLOCK_MONOTONIC µs, non-decreasing: {t} after {last}, before {after}");
        last = t;
    }
}

#[test]
fn close_stops_messages() {
    let (mic, rx) = mic("null");
    mic.open();
    sleep(Duration::from_millis(100));
    mic.close();
    sleep(Duration::from_millis(20)); // a period in flight at the close may still arrive
    assert!(!drain(&rx).is_empty(), "the mic never sent");
    sleep(Duration::from_millis(50));
    assert_eq!(drain(&rx).len(), 0, "sent after the close");
}

/// RB8: a call's tap takes the mic: every period goes to the call and none to Android Auto, until it lets go.
#[test]
fn a_call_takes_the_mic_from_android_auto() {
    let (mic, rx) = mic("null");
    mic.open();
    sleep(Duration::from_millis(100));
    assert!(!drain(&rx).is_empty(), "Android Auto has the mic");
    let (tap, call) = std::sync::mpsc::sync_channel(64);
    mic.call(Some(tap));
    sleep(Duration::from_millis(30)); // a period in flight may still go to the outbox
    drain(&rx);
    sleep(Duration::from_millis(100));
    assert!(drain(&rx).is_empty(), "nothing to Android Auto during the call");
    let periods: Vec<Vec<i16>> = call.try_iter().collect();
    assert!(periods.len() >= 5, "{} periods to the call in 100 ms", periods.len());
    assert!(periods.iter().all(|p| p.len() == 160), "10 ms of 16 kHz each");
    mic.call(None);
    sleep(Duration::from_millis(100));
    assert!(!drain(&rx).is_empty(), "Android Auto has it back: it never closed it");
    mic.close();
}

#[test]
fn a_call_alone_opens_the_mic() {
    let (mic, rx) = mic("null");
    let (tap, call) = std::sync::mpsc::sync_channel(64);
    mic.call(Some(tap));
    sleep(Duration::from_millis(100));
    assert!(call.try_iter().count() >= 5);
    mic.close(); // Android Auto's close doesn't end the call's capture
    sleep(Duration::from_millis(60));
    assert!(call.try_iter().count() >= 3, "still capturing for the call");
    mic.call(None);
    sleep(Duration::from_millis(30));
    call.try_iter().count();
    sleep(Duration::from_millis(60));
    assert_eq!(call.try_iter().count(), 0, "closed once nobody wants it");
    assert!(drain(&rx).is_empty());
}

/// M1: commands go over a bounded channel, never block the session, and a full channel still leaves
/// the thread on the phone's latest command. The thread takes none while it waits for the splash.
#[test]
fn a_full_command_channel_keeps_the_latest_command() {
    for open_last in [false, true] {
        let (outbox, gate) = (Outbox::new(), FirstCommit::new());
        let rx = outbox.open();
        let mic = Mic::spawn(outbox, Some("null".into()), gate.clone(), None);
        let t = Instant::now();
        for _ in 0..100 {
            if open_last { mic.close() } else { mic.open() }
        }
        if open_last { mic.open() } else { mic.close() }
        assert!(t.elapsed() < Duration::from_millis(50), "101 commands took {:?}", t.elapsed());
        gate.signal();
        sleep(Duration::from_millis(150));
        mic.close();
        sleep(Duration::from_millis(20)); // a period in flight at the close may still arrive
        assert_eq!(!drain(&rx).is_empty(), open_last, "the mic did not end on the latest command (open: {open_last})");
    }
}

/// M4: `ONEAUTO_MIC_CLOCK=wall` stamps the mic data with wall-clock µs since 1970, as LIVI does;
/// anything else keeps CLOCK_MONOTONIC µs (docs/protocol/input-audio-and-focus.md 4.4, 10.3).
#[test]
fn mic_clock_comes_from_oneauto_mic_clock() {
    let wall = || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_micros() as u64;
    // `after` is read after the clock's own reading, so `before <= t <= after` holds however long the thread waits in between.
    let (before, (clock, name)) = (wall(), mic_clock(Some("wall")));
    let (t, after) = (clock(), wall());
    assert!((before..=after).contains(&t), "wall-clock µs");
    assert!(name.contains("ONEAUTO_MIC_CLOCK=wall"), "{name}");
    for other in [None, Some(""), Some("monotonic")] {
        let (before, (clock, name)) = (now_us(), mic_clock(other));
        let (t, after) = (clock(), now_us());
        assert!((before..=after).contains(&t), "{other:?}: monotonic µs");
        assert!(name.starts_with("monotonic"), "{name}");
    }
}

#[test]
fn mic_device_picks_first_capture_card() {
    let card = |id: &str, capture: bool| oneauto::audio::out::Card { id: id.into(), driver: String::new(), name: String::new(), play: !capture, capture };
    let cards = [card("vc4hdmi0", false), card("Device", true)];
    assert_eq!(mic_device(&cards, "", None).as_deref(), Some("plughw:CARD=Device,DEV=0"));
    assert_eq!(mic_device(&cards[..1], "", None), None);
    assert_eq!(mic_device(&[], "", None), None);
}
