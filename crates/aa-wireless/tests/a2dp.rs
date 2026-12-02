// SPDX-License-Identifier: GPL-3.0-or-later
//! Bluetooth music against the fake BlueZ (O-3): the sink endpoints, a stream's configuration, acquire, decode and
//! release, a projecting phone kept off A2DP, and two phones at once.
mod common;
use common::*;

use aa_wireless::a2dp::{A2DP_SINK_UUID, AAC_PATH, SBC_PATH};
use oneauto_btmusic::rtp::packet;
use oneauto_btmusic::sbc::Header;

const SBC_44K: [u8; 4] = [0x21, 0x15, 2, 53];
const MUSIC: Setup = Setup { devices: &[(A, true, true), (B, true, true)], music: true, ..PLAIN };
/// Two tones encoded by libsbc: joint stereo, 44.1 kHz, 16 blocks, 8 subbands, bitpool 53 (oneauto-btmusic's fixture).
const J44: &[u8] = include_bytes!("../../oneauto-btmusic/tests/fixtures/j44.sbc");

/// The fixture as a phone sends it: RTP packets of five frames.
fn packets() -> Vec<Vec<u8>> {
    let len = Header::parse(J44).unwrap().bytes();
    J44.chunks(5 * len)
        .enumerate()
        .map(|(i, frames)| {
            let mut p = Vec::new();
            packet(i as u16, (i * 5 * 128) as u32, &[&[(frames.len() / len) as u8][..], frames].concat(), &mut p);
            p
        })
        .collect()
}

fn endpoint(r: &Rig, path: &str) -> Option<HashMap<String, OwnedValue>> {
    let rec = r.rec.lock().unwrap();
    rec.endpoints.iter().find(|(p, _)| p == path).map(|(_, props)| props.iter().map(|(k, v)| (k.clone(), v.try_clone().unwrap())).collect())
}

#[test]
fn the_sink_endpoints_are_registered_with_media1() {
    let r = rig(MUSIC);
    r.wait("SBC endpoint", |r| endpoint(r, SBC_PATH).is_some());
    let props = endpoint(&r, SBC_PATH).unwrap();
    assert_eq!(opt::<String>(&props, "UUID"), A2DP_SINK_UUID);
    assert_eq!(opt::<u8>(&props, "Codec"), 0);
    assert_eq!(opt::<Vec<u8>>(&props, "Capabilities"), [0xff, 0xff, 2, 64]);
    assert!(endpoint(&r, AAC_PATH).is_none(), "no AAC decoder, no AAC endpoint");
    // AAC is offered when OneAuto can decode it.
    let r = rig(Setup { aac: true, ..MUSIC });
    r.wait("AAC endpoint", |r| endpoint(r, AAC_PATH).is_some());
    assert_eq!(opt::<u8>(&endpoint(&r, AAC_PATH).unwrap(), "Codec"), 2);
    // Without music, nothing.
    let r = rig(Setup { devices: &[(A, true, true)], ..PLAIN });
    sleep(Duration::from_millis(300));
    assert!(r.rec.lock().unwrap().endpoints.is_empty());
}

#[test]
fn a_stream_is_acquired_decoded_and_released() {
    let r = rig(MUSIC);
    r.wait("SBC endpoint", |r| endpoint(r, SBC_PATH).is_some());
    let (t, ok) = r.configure(SBC_PATH, A, &SBC_44K);
    ok.unwrap();
    assert_eq!(r.w.music().map(|m| (m.format, m.streaming)), Some(("SBC · 44.1 kHz".into(), false)));
    sleep(Duration::from_millis(300));
    assert!(r.media().is_empty(), "idle: not acquired");
    r.stream(&t, "pending");
    r.wait("acquired", |r| r.media() == [format!("acquire {t}")]);
    r.wait("the mixer's feed", |r| r.music.log.lock().unwrap().as_slice() == ["start 44100"]);
    let phone = r.phone_socket(&t);
    for p in packets() {
        assert_eq!(std::io::Write::write(&mut &phone, &p).unwrap(), p.len());
    }
    let feed = r.music.feed.lock().unwrap().clone().unwrap();
    r.wait("decoded into the feed", |_| feed.stats().fill_ms >= 90);
    let m = r.w.music().unwrap();
    assert_eq!((m.address.as_str(), m.streaming, m.stats.concealed), (A, true, 0));
    // The phone pauses: the transport goes idle, OneAuto releases it and the mixer stops.
    r.stream(&t, "idle");
    r.wait("released", |r| r.media().last() == Some(&format!("release {t}")));
    r.wait("stopped", |r| r.music.log.lock().unwrap().last().map(String::as_str) == Some("stop"));
    assert!(!r.w.music().unwrap().streaming);
}

#[test]
fn a_configuration_not_offered_is_refused() {
    let r = rig(MUSIC);
    r.wait("SBC endpoint", |r| endpoint(r, SBC_PATH).is_some());
    let (_, two_rates) = r.configure(SBC_PATH, A, &[0x31, 0x15, 2, 53]);
    assert!(rejected(two_rates));
    // BlueZ asking OneAuto to choose: its choice from the phone's capabilities.
    let to = r.oneauto();
    let reply = r.fake.call_method(Some(to.as_str()), SBC_PATH, Some("org.bluez.MediaEndpoint1"), "SelectConfiguration", &(vec![0x3fu8, 0xff, 2, 53],)).unwrap();
    assert_eq!(reply.body().deserialize::<Vec<u8>>().unwrap(), SBC_44K);
    // A stranger on the bus can't configure one.
    let stranger = zbus::blocking::connection::Builder::address(r.bus.addr.as_str()).unwrap().build().unwrap();
    let obj = OwnedObjectPath::try_from(format!("{}/fd9", dev_path(A))).unwrap();
    let props: HashMap<&str, Value> = HashMap::from([("Configuration", Value::from(SBC_44K.to_vec()))]);
    let r2 = stranger.call_method(Some(to.as_str()), SBC_PATH, Some("org.bluez.MediaEndpoint1"), "SetConfiguration", &(obj, props)).map(drop);
    assert!(rejected(r2));
    assert!(r.w.music().is_none());
}

/// RB14: the phone projecting Android Auto plays its music through it, not A2DP: its transport isn't acquired.
#[test]
fn a_projecting_phone_doesnt_stream_a2dp() {
    let r = rig(Setup { ap: true, ..MUSIC });
    r.wait("SBC endpoint", |r| endpoint(r, SBC_PATH).is_some());
    r.wait("listening", |r| !r.listened.lock().unwrap().is_empty());
    let mut phone = r.connect(AA_PATH);
    play_phone(&r, &mut phone);
    let (t, ok) = r.configure(SBC_PATH, A, &SBC_44K);
    ok.unwrap();
    r.stream(&t, "pending");
    r.wait("its A2DP link dropped", |r| r.count("disconnect-profile") == 1);
    assert_eq!(r.calls().last().unwrap(), &format!("disconnect-profile {A} {}", aa_wireless::a2dp::A2DP_SOURCE_UUID));
    sleep(Duration::from_millis(300));
    assert!(r.media().is_empty(), "{:?}", r.media());
    assert!(r.music.log.lock().unwrap().is_empty());
    assert_eq!(r.count("disconnect-profile"), 1, "once");
}

/// Two phones: the one that starts playing last is heard, and the other's stream is released.
#[test]
fn two_phones_the_last_to_play_is_heard() {
    let r = rig(MUSIC);
    r.wait("SBC endpoint", |r| endpoint(r, SBC_PATH).is_some());
    let (ta, _) = r.configure(SBC_PATH, A, &SBC_44K);
    let (tb, _) = r.configure(SBC_PATH, B, &[0x11, 0x15, 2, 35]);
    r.stream(&ta, "pending");
    r.wait("A acquired", |r| r.media().contains(&format!("acquire {ta}")));
    r.stream(&tb, "pending");
    r.wait("B acquired", |r| r.media().contains(&format!("acquire {tb}")));
    assert!(r.media().contains(&format!("release {ta}")), "{:?}", r.media());
    r.wait("B's feed", |r| r.music.log.lock().unwrap().last().map(String::as_str) == Some("start 48000"));
    assert_eq!(r.music.log.lock().unwrap().as_slice(), ["start 44100", "stop", "start 48000"]);
    assert_eq!(r.w.music().map(|m| m.address), Some(B.to_string()));
}

/// Sub-feature 2: an AAC stream configured on the AAC endpoint is acquired and decoded by OneAuto's AAC decoder (here
/// the fake's stand-in); a configuration AAC doesn't allow is refused.
#[test]
fn an_aac_stream_uses_the_aac_decoder() {
    let r = rig(Setup { aac: true, ..MUSIC });
    r.wait("AAC endpoint", |r| endpoint(r, AAC_PATH).is_some());
    assert_eq!(opt::<Vec<u8>>(&endpoint(&r, AAC_PATH).unwrap(), "Capabilities"), [0xc0, 0x01, 0x8c, 0x84, 0xe2, 0x00]);
    let (bad, refused) = r.configure(AAC_PATH, A, &[0x40, 0x01, 0x84, 0x84, 0xe2, 0x00]);
    assert!(rejected(refused), "{bad}: two rates");
    let (t, ok) = r.configure(AAC_PATH, A, &[0x40, 0x00, 0x84, 0x84, 0xe2, 0x00]);
    ok.unwrap();
    assert_eq!(r.w.music().map(|m| m.format), Some("AAC · 48 kHz".into()));
    r.stream(&t, "pending");
    r.wait("acquired", |r| r.media().contains(&format!("acquire {t}")));
    r.wait("the mixer's feed", |r| r.music.log.lock().unwrap().as_slice() == ["start 48000"]);
}

/// Sub-feature 3, AVRCP through BlueZ's objects: the phone's track, status and position for Now Playing; play, pause,
/// next and a seek (fast-forward held, then play); absolute volume both ways, the phone's changes counted and
/// OneAuto's own write not taken for one.
#[test]
fn avrcp_metadata_controls_and_volume_both_ways() {
    let r = rig(MUSIC);
    r.wait("SBC endpoint", |r| endpoint(r, SBC_PATH).is_some());
    let (t, ok) = r.configure(SBC_PATH, A, &SBC_44K);
    ok.unwrap();
    let track = ("Song".to_string(), "Artist".to_string(), "Album".to_string(), 200_000);
    r.fake.object_server().at(format!("{}/player0", dev_path(A)), Player { status: "playing".into(), position: 61_000, track, rec: r.rec.clone() }).unwrap();
    r.stream(&t, "pending");
    r.wait("the track", |r| r.w.music().is_some_and(|m| m.track.title == "Song" && m.status == "playing"));
    let m = r.w.music().unwrap();
    assert_eq!((m.track.artist.as_str(), m.track.album.as_str(), m.track.duration_ms, m.name.as_str(), m.app.as_str()), ("Artist", "Album", 200_000, "Phone 01", "Music"));
    assert_eq!(m.position_ms, 61_000);
    r.w.music_cmd(MusicCmd::Pause);
    r.w.music_cmd(MusicCmd::Next);
    r.w.music_cmd(MusicCmd::SeekBy(10_000));
    let player = |r: &Rig| r.media().into_iter().filter(|c| c.starts_with("player ")).collect::<Vec<_>>();
    r.wait("controls sent", |r| player(r).len() == 3);
    assert_eq!(player(&r), ["player Pause", "player Next", "player FastForward"]);
    r.at(2.0);
    r.wait("play after the seek's hold", |r| player(r).len() == 4);
    assert_eq!(player(&r)[3], "player Play");
    // The phone's volume keys: OneAuto sees each change (64 of 127 is 50 %).
    r.wait("volume read", |r| r.w.music().unwrap().volume == Some(50));
    let seq = r.w.music().unwrap().volume_seq;
    r.transport(&t).get_mut().volume = 100;
    r.wait("the phone's change", |r| r.w.music().unwrap().volume_seq == seq + 1);
    assert_eq!(r.w.music().unwrap().volume, Some(79));
    // OneAuto's volume to the phone: 30 % is 38 of 127; its echo isn't a change of the phone's.
    r.w.music_volume(30);
    r.wait("written", |r| r.media().contains(&format!("volume {t} 38")));
    sleep(Duration::from_millis(300));
    assert_eq!(r.w.music().unwrap().volume_seq, seq + 1);
    assert_eq!(r.w.music().unwrap().volume, Some(30));
}

/// The maintainer's tablet (no Android Auto), with "Use for music" on, simply plays; any device the maintainer hasn't turned it on
/// for (M5: the default) is refused, as is one turned off (it plays on its own speaker), kept across a restart, and on
/// again it streams. The paired list says what each is connected for.
#[test]
fn use_for_music_per_device() {
    let r = rig(MUSIC);
    r.wait("SBC endpoint", |r| endpoint(r, SBC_PATH).is_some());
    let (_, refused) = r.configure(SBC_PATH, "CC:CC:CC:CC:CC:03", &SBC_44K);
    assert!(rejected(refused), "M5: a device never turned on for music doesn't stream");
    let (_, ok) = r.configure(SBC_PATH, B, &SBC_44K);
    ok.unwrap();
    r.wait("listed", |r| r.w.phones().iter().any(|p| p.address == B && p.music));
    r.w.use_for_music(A, false);
    assert_eq!(std::fs::read_to_string(r.dir.join("music")).unwrap(), format!("{B}\n"));
    let (_, refused) = r.configure(SBC_PATH, A, &SBC_44K);
    assert!(rejected(refused));
    r.wait("listed", |r| r.w.phones().iter().any(|p| p.address == A && p.music_off && !p.music));
    r.w.use_for_music(A, true);
    let (t, ok) = r.configure(SBC_PATH, A, &SBC_44K);
    ok.unwrap();
    r.stream(&t, "pending");
    r.wait("acquired", |r| r.media().contains(&format!("acquire {t}")));
    assert_eq!(std::fs::read_to_string(r.dir.join("music")).unwrap(), format!("{B}\n{A}\n"));
}
