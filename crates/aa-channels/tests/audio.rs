// SPDX-License-Identifier: GPL-3.0-or-later
// Audio sinks (4, 5, 6) and the microphone (9). Values from docs/protocol/input-audio-and-focus.md §2, §4, §7, §8.
use aa_channels::*;
use aa_proto::{ids::*, pb::*};
use aa_session::message::{Message, frame_flags};
use aa_session::session::{ChannelHandler, Event};
use prost::Message as _;

fn m(ch: u8, id: u16, p: &impl prost::Message) -> Message {
    Message::new(ch, true, false, id, &p.encode_to_vec())
}

fn raw(ch: u8, id: u16, p: &[u8]) -> Message {
    Message::new(ch, true, false, id, p)
}

fn media(ch: u8, ts: u64, pcm: &[u8]) -> Message {
    raw(ch, MSG_AV_MEDIA_WITH_TIMESTAMP, &[&ts.to_be_bytes()[..], pcm].concat())
}

fn start(ch: u8, session_id: i32) -> Message {
    m(ch, MSG_AV_START_INDICATION, &AvStartIndication { session_id, config_index: 0, ack_mode: None })
}

fn audio(ch: u8, phone_major: u16) -> AudioChannel {
    AudioChannel::new(ch, &HeadUnitConfig { phone_major, ..Default::default() })
}

/// Every reply is a single encrypted frame without CONTROL: flags 0x0b.
fn wire(r: &[Message]) -> Vec<(u8, Option<u16>, Vec<u8>)> {
    assert!(r.iter().all(|r| frame_flags(r) == 0x0b), "{r:?}");
    r.iter().map(|r| (r.channel, r.id(), r.payload().to_vec())).collect()
}

fn without_info(e: Vec<Event>) -> Vec<Event> {
    e.into_iter().filter(|e| !matches!(e, Event::Info(_))).collect()
}

#[test]
fn discovery_offers_m2_channels() {
    let ds: Vec<ChannelDescriptor> = handlers(&HeadUnitConfig::default()).iter().map(|h| h.descriptor()).collect();
    let mut ids: Vec<i32> = ds.iter().map(|d| d.id).collect();
    ids.sort();
    assert_eq!(ids, [1, 3, 4, 5, 6, 8, 9, 12, 13]);
    let find = |id| ds.iter().find(|d| d.id == id).unwrap().clone();
    let cfg = |sample_rate, channel_count| AudioConfiguration { sample_rate, bits_per_sample: 16, channel_count };
    let sink = |id, stream, c| ChannelDescriptor {
        id,
        av: Some(AvChannelDescriptor { codec: Some(1), audio_stream_type: Some(stream), audio_configs: vec![c], ..Default::default() }),
        ..Default::default()
    };
    assert_eq!(find(4), sink(4, 3, cfg(48000, 2)));
    assert_eq!(find(5), sink(5, 1, cfg(16000, 1)));
    assert_eq!(find(6), sink(6, 2, cfg(16000, 1)));
    let mic = ChannelDescriptor {
        id: 9,
        av_input: Some(AvInputChannelDescriptor { codec: Some(1), audio_config: Some(cfg(16000, 1)) }),
        ..Default::default()
    };
    assert_eq!(find(9), mic);
    assert_eq!([CH_MEDIA_AUDIO, CH_SPEECH_AUDIO, CH_SYSTEM_AUDIO, CH_MIC], [4, 5, 6, 9]);
}

#[test]
fn audio_setup_replies_ready() {
    for ch in [CH_MEDIA_AUDIO, CH_SPEECH_AUDIO, CH_SYSTEM_AUDIO] {
        let (r, e) = audio(ch, 6).on_message(&m(ch, MSG_AV_SETUP_REQUEST, &AvSetupRequest { codec: 1 }));
        assert!(e.is_empty());
        // {status 2 ready, max_unacked 1, config_indices [0]}, nothing after it (no focus, unlike video).
        assert_eq!(wire(&r), [(ch, Some(0x8003), vec![0x08, 0x02, 0x10, 0x01, 0x18, 0x00])]);
    }
}

#[test]
fn audio_start_data_stop_events() {
    let mut a = audio(4, 6);
    let mut events = vec![];
    for msg in [start(4, 1), media(4, 77, &[1, 2, 3, 4]), m(4, MSG_AV_STOP_INDICATION, &AvStopIndication {})] {
        let (r, e) = a.on_message(&msg);
        assert!(r.is_empty());
        events.extend(without_info(e));
    }
    let pcm = vec![1, 2, 3, 4];
    assert_eq!(events, [Event::AudioStart { channel: 4 }, Event::AudioData { channel: 4, pcm }, Event::AudioStop { channel: 4 }]);
    // Id 1 carries no timestamp; the whole payload is PCM.
    let (_, e) = a.on_message(&raw(4, MSG_AV_MEDIA, &[5, 6]));
    assert_eq!(without_info(e), [Event::AudioData { channel: 4, pcm: vec![5, 6] }]);
}

fn info(e: Vec<Event>) -> Vec<String> {
    e.into_iter().filter_map(|e| if let Event::Info(t) = e { Some(t) } else { None }).collect()
}

/// M2 notes 10.2 and 10.8: start, stop and the first 3 media messages of each channel are logged,
/// the media with its size and timestamp; nothing after the third.
#[test]
fn audio_logs_start_stop_and_the_first_3_media() {
    let mut a = audio(5, 6);
    let mut lines = info(a.on_message(&start(5, 3)).1);
    lines.extend(info(a.on_message(&media(5, 1000, &[0; 640])).1));
    lines.extend(info(a.on_message(&raw(5, MSG_AV_MEDIA, &[0; 2])).1));
    lines.extend(info(a.on_message(&media(5, 21000, &[0; 3])).1));
    for _ in 0..10 {
        lines.extend(info(a.on_message(&media(5, 41000, &[0; 640])).1));
    }
    lines.extend(info(a.on_message(&m(5, MSG_AV_STOP_INDICATION, &AvStopIndication {})).1));
    assert_eq!(lines, [
        "audio ch 5 start, session 3",
        "audio ch 5 media 1: 640 bytes of PCM, timestamp 1000",
        "audio ch 5 media 2: 2 bytes of PCM, timestamp none",
        "audio ch 5 media 3: 2 bytes of PCM, timestamp 21000",
        "audio ch 5 stop",
    ]);
}

/// M2 notes 4.5: the phone's acks on channel 9 are counted, and the count is logged at the close.
#[test]
fn mic_acks_are_counted_and_logged_at_the_close() {
    let mut mic = MicChannel::new(&HeadUnitConfig::default());
    let open = |open| m(CH_MIC, 0x8005, &AvInputOpenRequest { open, ..Default::default() });
    let ack = |value| m(CH_MIC, MSG_AV_MEDIA_ACK, &AvMediaAck { session_id: 1, value: Some(value), receive_times_ns: vec![] });
    mic.on_message(&open(true));
    for msg in [ack(1), ack(2), raw(CH_MIC, MSG_AV_MEDIA_ACK, &[0x08])] {
        assert_eq!(mic.on_message(&msg), (vec![], vec![]), "an ack gets no answer and no line of its own");
    }
    let lines = info(mic.on_message(&open(false)).1);
    assert!(lines.contains(&"mic: 3 acks from the phone since the open, for 3 messages".to_string()), "{lines:?}");
    // A new open counts afresh; the phone's stop closes too.
    mic.on_message(&open(true));
    mic.on_message(&ack(1));
    let lines = info(mic.on_message(&m(CH_MIC, MSG_AV_STOP_INDICATION, &AvStopIndication {})).1);
    assert_eq!(lines, ["mic: 1 acks from the phone since the open, for 1 messages"]);
}

#[test]
fn audio_acks_only_below_v5() {
    let mut a = audio(4, 4);
    a.on_message(&start(4, 1));
    let (r, _) = a.on_message(&media(4, 0, &[0, 0, 0, 0]));
    // AvMediaAck {session_id 1, value 1}.
    assert_eq!(wire(&r), [(4, Some(0x8004), vec![0x08, 0x01, 0x10, 0x01])]);
    for major in [5, 6] {
        let mut a = audio(4, major);
        a.on_message(&start(4, 1));
        assert!(a.on_message(&media(4, 0, &[0, 0, 0, 0])).0.is_empty(), "major {major}");
    }
}

#[test]
fn mic_open_replies_then_starts() {
    let mut mic = MicChannel::new(&HeadUnitConfig::default());
    let open = |open| m(CH_MIC, 0x8005, &AvInputOpenRequest { open, ..Default::default() });
    let response = (9, Some(0x8006), vec![0x08, 0x00, 0x10, 0x01]);
    let (r, e) = mic.on_message(&open(true));
    assert_eq!(wire(&r), [response.clone(), (9, Some(0x8001), vec![0x08, 0x01, 0x10, 0x00])]);
    assert_eq!(without_info(e), [Event::MicOpen]);
    let (r, e) = mic.on_message(&open(true));
    assert_eq!(wire(&r), std::slice::from_ref(&response));
    assert!(without_info(e).is_empty());
    let (r, e) = mic.on_message(&open(false));
    assert_eq!(wire(&r), std::slice::from_ref(&response));
    assert_eq!(without_info(e), [Event::MicClose]);
    mic.on_message(&open(true));
    let (r, e) = mic.on_message(&m(CH_MIC, MSG_AV_STOP_INDICATION, &AvStopIndication {}));
    assert!(r.is_empty());
    assert_eq!(without_info(e), [Event::MicClose]);
    // The mic's setup response is 0x8003, like the sinks (§9).
    let (r, _) = mic.on_message(&m(CH_MIC, MSG_AV_SETUP_REQUEST, &AvSetupRequest { codec: 1 }));
    assert_eq!(wire(&r), [(9, Some(0x8003), vec![0x08, 0x02, 0x10, 0x01, 0x18, 0x00])]);
}

#[test]
fn mic_message_layout() {
    let msg = mic_message(0x0102030405060708, &[9, 9]);
    assert_eq!(wire(std::slice::from_ref(&msg)), [(9, Some(0), vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 9])]);
    assert_eq!(frame_flags(&msg), 0x0b, "R27: FIRST|LAST|ENCRYPTED, not CONTROL");
}

/// Like LIVI: an undecodable start still starts the stream, and the acks keep the last good session id.
#[test]
fn undecodable_start_still_starts() {
    let mut a = audio(5, 4);
    a.on_message(&start(5, 9));
    assert_eq!(without_info(a.on_message(&raw(5, MSG_AV_START_INDICATION, &[0xff])).1), [Event::AudioStart { channel: 5 }]);
    assert_eq!(AvMediaAck::decode(a.on_message(&media(5, 0, &[0, 0])).0[0].payload()).unwrap().session_id, 9);
}

#[test]
fn audio_channel_survives_hostile_payloads() {
    for major in [4, 6] {
        let mut a = audio(5, major);
        assert!(without_info(a.on_message(&raw(5, MSG_AV_MEDIA_WITH_TIMESTAMP, &[])).1).is_empty(), "empty");
        assert!(without_info(a.on_message(&media(5, 0, &[])).1).is_empty(), "timestamp only");
        assert!(without_info(a.on_message(&raw(5, MSG_AV_MEDIA_WITH_TIMESTAMP, &[0; 7])).1).is_empty(), "7 bytes");
        assert!(without_info(a.on_message(&raw(5, MSG_AV_MEDIA, &[1])).1).is_empty(), "one byte, no timestamp");
        let (_, e) = a.on_message(&media(5, 0, &[1, 2, 3]));
        assert_eq!(e, [Event::AudioData { channel: 5, pcm: vec![1, 2] }]);
        let (r, e) = a.on_message(&raw(5, MSG_AV_SETUP_REQUEST, &[0x08]));
        assert!(r.is_empty() && matches!(e.as_slice(), [Event::Info(_)]));
        let (r, _) = a.on_message(&raw(5, MSG_AV_START_INDICATION, &[0xff]));
        assert!(r.is_empty());
        let (r, _) = a.on_message(&raw(5, 0x800b, &[1, 2, 3]));
        assert!(r.is_empty());
    }
    let mut mic = MicChannel::new(&HeadUnitConfig::default());
    for id in [MSG_AV_SETUP_REQUEST, 0x8005, MSG_AV_STOP_INDICATION, MSG_AV_MEDIA_ACK, 0x1234] {
        let (r, e) = mic.on_message(&raw(CH_MIC, id, &[0x08]));
        assert!(r.is_empty() && !e.contains(&Event::MicOpen), "id {id:#06x}");
    }
}
