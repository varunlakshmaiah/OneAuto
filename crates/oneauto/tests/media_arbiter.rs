// SPDX-License-Identifier: GPL-3.0-or-later
//! M6 Task 11 (R149): one music source at a time, local or the phone's, and prompts still duck it.

use std::time::{Duration, Instant};

use aa_proto::pb::AudioFocusResponse;
use oneauto::audio::Stream;
use oneauto::audio::mixer::{Duck, Mixer};
use oneauto::media::arbiter::{ArbIn::*, ArbOut::*, Arbiter, MediaEvents, MusicOwner, Owner};
use prost::Message as _;

/// An arbiter with a session up and local music playing; what that took is checked in its own test.
fn local_with_session() -> Arbiter {
    let mut a = Arbiter::default();
    a.step(Session(true));
    a.step(LocalPlay);
    a
}

#[test]
fn local_start_sends_unsolicited_loss() {
    let mut a = Arbiter::default();
    assert_eq!(a.step(Session(true)), []);
    assert_eq!(a.step(LocalPlay), [MutePhoneMedia(true), SendFocusLoss]);
    assert_eq!(a.owner(), Owner::Local);
    assert_eq!(a.step(LocalPlay), [], "already playing: nothing again");
    a.step(LocalPause);
    assert_eq!(a.step(LocalPlay), [SendFocusLoss], "playing again after a pause tells the phone again");
    let mut alone = Arbiter::default();
    assert_eq!(alone.step(LocalPlay), [MutePhoneMedia(true)], "no session: nobody to tell");
    // What the media thread sends for it (m2-protocol 3, research 7).
    let m = aa_channels::audio_focus_loss_message();
    assert_eq!(AudioFocusResponse::decode(m.payload()).unwrap(), AudioFocusResponse { focus_state: 3, unsolicited: Some(true) });
}

#[test]
fn media_pause_key_after_1s_if_phone_still_plays() {
    let mut a = Arbiter::default();
    a.step(Session(true));
    a.step(PhoneMedia(true));
    assert_eq!(a.owner(), Owner::Phone);
    a.step(LocalPlay);
    let t0 = Instant::now();
    let at = |ms| Tick(t0 + Duration::from_millis(ms));
    assert_eq!(a.step(at(0)), []);
    assert_eq!(a.step(at(900)), []);
    assert_eq!(a.step(at(1000)), [SendMediaPause], "the phone ignored the focus loss");
    assert_eq!(a.step(at(3000)), [], "once");

    let mut a = Arbiter::default();
    a.step(Session(true));
    a.step(PhoneMedia(true));
    a.step(LocalPlay);
    a.step(at(0));
    assert_eq!(a.step(PhoneMedia(false)), [], "the phone honoured it");
    assert_eq!(a.step(at(1500)), []);
    assert_eq!(a.owner(), Owner::Local);
}

#[test]
fn phone_gain_pauses_local() {
    let mut a = local_with_session();
    assert_eq!(a.step(PhoneFocus(1)), [PauseLocal, MutePhoneMedia(false)]);
    assert_eq!(a.owner(), Owner::Phone);
    assert_eq!(a.step(PhoneFocus(1)), [], "already the phone's");
    assert_eq!(a.step(LocalPlay), [MutePhoneMedia(true), SendFocusLoss], "a tap takes it back");
}

#[test]
fn phone_media_start_pauses_local() {
    let mut a = local_with_session();
    assert_eq!(a.step(PhoneMedia(true)), [PauseLocal, MutePhoneMedia(false)]);
    assert_eq!(a.owner(), Owner::Phone);
    let mut paused = local_with_session();
    paused.step(LocalPause);
    assert_eq!(paused.step(PhoneMedia(true)), [MutePhoneMedia(false)], "paused already: only the maintainer changes");
}

#[test]
fn guidance_request_does_not_pause_local() {
    let mut a = local_with_session();
    for t in [2, 3, 4] {
        assert_eq!(a.step(PhoneFocus(t)), [], "type {t}");
    }
    assert_eq!(a.owner(), Owner::Local);
}

/// Spec 7.7: guidance and system audio duck local music to 30 % as they duck the phone's.
#[test]
fn guidance_ducks_local() {
    let mut m = Mixer::with_rate(Duck::Streams, 48_000);
    let v = 20_000 << 16;
    let mut out = vec![0i32; 960];
    m.start(Stream::Speech); // guidance on the speech channel
    m.push(Stream::Speech, &[0; 640]);
    for _ in 0..30 {
        m.push_local(0, &vec![v; 960]);
        m.fill(&mut out);
    }
    let level = out[out.len() - 1] as f64 / v as f64;
    assert!((level - 0.3).abs() < 0.01, "{level}");
}

#[test]
fn voice_pauses_and_resumes_local() {
    let mut a = local_with_session();
    assert_eq!(a.step(Voice(true)), [PauseLocal]);
    assert_eq!(a.step(Voice(false)), [ResumeLocal]);
    a.step(LocalPause);
    assert_eq!((a.step(Voice(true)), a.step(Voice(false))), (vec![], vec![]), "paused by hand: the assistant's end does not start it");
    let mut phone = Arbiter::default();
    phone.step(Session(true));
    assert_eq!((phone.step(Voice(true)), phone.step(Voice(false))), (vec![], vec![]));
}

#[test]
fn session_end_never_starts_local() {
    let mut a = local_with_session();
    a.step(PhoneFocus(1));
    assert_eq!(a.step(Session(false)), []);
    assert_eq!(a.owner(), Owner::None);
    let mut a = local_with_session();
    assert_eq!(a.step(Session(false)), [], "local plays on, at 48 kHz until its next track");
    assert_eq!(a.owner(), Owner::Local);
    let mut voice = local_with_session();
    voice.step(Voice(true));
    assert_eq!(voice.step(Session(false)), [], "paused by the assistant: still paused");
}

#[test]
fn session_start_while_96k_rebuilds_48k() {
    let mut a = Arbiter::default();
    a.step(LocalPlay);
    assert_eq!(a.step(Session(true)), [MutePhoneMedia(true), SendFocusLoss, Rebuild48k]);
    let mut paused = Arbiter::default();
    paused.step(LocalPlay);
    paused.step(LocalPause);
    assert_eq!(paused.step(Session(true)), [MutePhoneMedia(true)], "paused: rebuilt at its next play, by the rate rule");
}

#[test]
fn phone_media_muted_while_local() {
    let mut a = Arbiter::default();
    assert_eq!(a.step(LocalPlay), [MutePhoneMedia(true)]);
    assert_eq!(a.step(LocalStop), [MutePhoneMedia(false)]);
    assert_eq!(a.owner(), Owner::None);
    let shared = MusicOwner::default();
    assert_eq!(shared.get(), Owner::None);
    for o in [Owner::Local, Owner::Phone, Owner::None] {
        shared.clone().set(o);
        assert_eq!(shared.get(), o);
    }
}

/// The session's side never waits on the media thread.
#[test]
fn media_events_never_block() {
    let (events, rx) = MediaEvents::channel();
    let t = Instant::now();
    for _ in 0..1000 {
        events.send(Session(true));
    }
    assert!(t.elapsed() < Duration::from_secs(1));
    assert_eq!(rx.try_iter().count(), 64);
    drop(rx);
    events.send(Session(false)); // gone: no panic
}

/// O-3: Bluetooth music is one more source: the newest to play has the music, and local's play pauses it.
#[test]
fn bluetooth_music_takes_from_local_and_yields_to_it() {
    let mut a = Arbiter::default();
    a.step(LocalPlay);
    assert_eq!(a.step(Bluetooth(true)), [PauseLocal]);
    assert_eq!(a.owner(), Owner::Bluetooth);
    assert_eq!(a.step(Bluetooth(true)), [], "already its");
    assert_eq!(a.step(LocalPlay), [MutePhoneMedia(true), PauseBluetooth]);
    assert_eq!(a.owner(), Owner::Local);
    // Paused on the phone, Bluetooth keeps the music, and local's play has nothing to pause.
    a.step(Bluetooth(true));
    assert_eq!(a.step(Bluetooth(false)), []);
    assert_eq!(a.owner(), Owner::Bluetooth);
    assert_eq!(a.step(LocalPlay), [MutePhoneMedia(true)]);
}

/// O-3: Android Auto running on another phone: Bluetooth starting tells it (its media muted, focus lost); a
/// navigation prompt only ducks (the mixer's rule); its media taking the music back pauses Bluetooth.
#[test]
fn bluetooth_and_android_auto_on_another_phone() {
    let mut a = Arbiter::default();
    a.step(Session(true));
    assert_eq!(a.step(Bluetooth(true)), [MutePhoneMedia(true), SendFocusLoss]);
    assert_eq!(a.owner(), Owner::Bluetooth);
    assert_eq!(a.step(PhoneFocus(3)), [], "a prompt: ducking only");
    assert_eq!(a.step(PhoneFocus(1)), [PauseBluetooth, MutePhoneMedia(false)]);
    assert_eq!(a.owner(), Owner::Phone);
    // A session coming up under Bluetooth music: the phone is told at once.
    let mut b = Arbiter::default();
    b.step(Bluetooth(true));
    assert_eq!(b.step(Session(true)), [MutePhoneMedia(true), SendFocusLoss]);
}

/// O-3: the assistant pauses Bluetooth music, and its end plays it again.
#[test]
fn voice_pauses_and_resumes_bluetooth() {
    let mut a = Arbiter::default();
    a.step(Bluetooth(true));
    assert_eq!(a.step(Voice(true)), [PauseBluetooth]);
    a.step(Bluetooth(false));
    assert_eq!(a.step(Voice(false)), [ResumeBluetooth]);
    assert_eq!(MusicOwner::default().get(), Owner::None);
    let o = MusicOwner::default();
    o.set(Owner::Bluetooth);
    assert_eq!(o.get(), Owner::Bluetooth);
}

/// O-3: Bluetooth music plays through the mixer as music: a guidance prompt ducks it like the phone's media.
#[test]
fn bluetooth_music_ducks_under_guidance() {
    let mut m = Mixer::with_duck(Duck::Streams);
    let feed = oneauto_btmusic::Feed::new(48_000);
    feed.push(&[8000i16; 48_000]);
    m.set_bt(Some(feed));
    let mut out = vec![0i32; 2 * 48 * 200];
    m.fill(&mut out);
    assert_eq!(out[out.len() - 1] >> 16, 8000);
    m.start(Stream::Speech);
    m.push(Stream::Speech, &[0u8; 2 * 16 * 300]);
    m.fill(&mut out);
    assert_eq!(out[out.len() - 1] >> 16, 2400, "30 %");
}

/// 0.12 integration: the radio (f-radio) is one more source under the same rule: the newest to start has the music.
/// It takes it from local and Bluetooth music and from Android Auto's phone; each of them takes it back (the display
/// thread then stops the radio, seeing the maintainer leave `Owner::Radio`).
#[test]
fn the_radio_is_one_more_source() {
    let mut a = local_with_session();
    let took = a.step(Radio);
    assert!(took.contains(&PauseLocal) && took.contains(&SendFocusLoss), "{took:?}");
    assert!(!took.contains(&MutePhoneMedia(false)));
    assert_eq!(a.owner(), Owner::Radio);
    assert_eq!(a.step(Radio), [], "already the radio's");
    assert_eq!(a.step(LocalPlay).first(), Some(&MutePhoneMedia(true)), "local takes it back");
    assert_eq!(a.owner(), Owner::Local);
    let mut b = Arbiter::default();
    b.step(Bluetooth(true));
    assert_eq!(b.step(Radio), [PauseBluetooth]);
    b.step(Bluetooth(false));
    b.step(Bluetooth(true));
    assert_eq!(b.owner(), Owner::Bluetooth, "the phone played again: Bluetooth's");
    let mut c = Arbiter::default();
    c.step(Session(true));
    assert_eq!(c.step(Radio), [MutePhoneMedia(true), SendFocusLoss]);
    assert_eq!(c.step(PhoneMedia(true)), [MutePhoneMedia(false)], "Android Auto's music takes it");
    assert_eq!(c.owner(), Owner::Phone);
    let o = MusicOwner::default();
    o.set(Owner::Radio);
    assert_eq!(o.get(), Owner::Radio);
}

/// g-batch: with the radio the maintainer, the voice assistant pauses it and its end resumes it (the radio keeps a pause
/// the maintainer made); local music's rule is unchanged.
#[test]
fn the_assistant_pauses_the_radio() {
    let mut a = Arbiter::default();
    a.step(Radio);
    assert_eq!(a.step(Voice(true)), [RadioVoice(true)]);
    assert_eq!(a.step(Voice(false)), [RadioVoice(false)]);
    assert_eq!(a.owner(), Owner::Radio);
}
