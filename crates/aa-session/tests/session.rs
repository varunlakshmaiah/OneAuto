// SPDX-License-Identifier: GPL-3.0-or-later
use aa_proto::{ids::*, pb::*};
use aa_session::message::{frame_flags, Message};
use aa_session::session::{ChannelHandler, Event, HeadUnitInfo, Session, CH_CONTROL};
use prost::Message as _;

struct StubHandler;

impl ChannelHandler for StubHandler {
    fn channel(&self) -> u8 {
        2
    }
    fn descriptor(&self) -> ChannelDescriptor {
        ChannelDescriptor { id: 2, ..Default::default() }
    }
    fn on_message(&mut self, msg: &Message) -> (Vec<Message>, Vec<Event>) {
        (vec![Message::new(2, true, false, 0x1234, msg.payload())], vec![])
    }
}

fn session() -> Session {
    Session::new(HeadUnitInfo::default(), vec![Box::new(StubHandler)])
}

fn req(ch: u8, id: u16, m: &impl prost::Message) -> Message {
    Message::new(ch, true, false, id, &m.encode_to_vec())
}

fn only(r: (Vec<Message>, Vec<Event>)) -> Message {
    assert_eq!(r.0.len(), 1, "{:?}", r);
    r.0.into_iter().next().unwrap()
}

#[test]
fn service_discovery_lists_every_handler() {
    let r = only(session().on_message(&req(CH_CONTROL, MSG_SERVICE_DISCOVERY_REQUEST, &ServiceDiscoveryRequest::default())));
    assert_eq!((r.channel, r.encrypted, r.id()), (CH_CONTROL, true, Some(MSG_SERVICE_DISCOVERY_RESPONSE)));
    let sd = ServiceDiscoveryResponse::decode(r.payload()).unwrap();
    assert_eq!(sd.head_unit_make.as_deref(), Some("OneAuto"));
    assert_eq!(sd.head_unit_model.as_deref(), Some("OneAuto"));
    assert_eq!(sd.display_name.as_deref(), Some("OneAuto"));
    assert_eq!(sd.channels, vec![StubHandler.descriptor()]);
}

/// The fuzz suite's finding: the phone's two strings went into the log line whole, Debug-escaped, so one 256 KiB
/// string of control characters made a 1.3 MB line. Each is cut to 64 bytes now.
#[test]
fn service_discovery_log_line_is_short_whatever_the_phone_sends() {
    let long = "\u{1}".repeat(256 << 10);
    let m = ServiceDiscoveryRequest { head_unit_label: Some(long.clone()), phone_make_and_model: Some(format!("Pixel 9 {long}")) };
    let (_, events) = session().on_message(&req(CH_CONTROL, MSG_SERVICE_DISCOVERY_REQUEST, &m));
    let [Event::Info(line), Event::Phone(name)] = &events[..] else { panic!("{events:?}") };
    assert!(line.len() <= 2048 && line.contains("Pixel 9"), "a {}-byte line: {line:.120}", line.len());
    assert_eq!(name, "Pixel 9", "the name: 64 bytes at most, no control characters");
}

/// ui-shell's seam(session): the phone's make and model goes up for the status bar and the Phone card; nothing
/// when the phone sends no name, or only blanks.
#[test]
fn service_discovery_names_the_phone() {
    let names = |m: Option<&str>| {
        let m = ServiceDiscoveryRequest { head_unit_label: None, phone_make_and_model: m.map(str::to_string) };
        let (_, events) = session().on_message(&req(CH_CONTROL, MSG_SERVICE_DISCOVERY_REQUEST, &m));
        events.into_iter().filter_map(|e| if let Event::Phone(n) = e { Some(n) } else { None }).collect::<Vec<_>>()
    };
    assert_eq!(names(Some("Google Pixel 9")), ["Google Pixel 9"]);
    assert_eq!(names(Some("  Galaxy\tS24\n Ultra ")), ["Galaxy S24 Ultra"]);
    assert_eq!(names(Some(&"é".repeat(100))), ["é".repeat(32)], "64 bytes, cut at a character");
    assert!(names(None).is_empty() && names(Some("")).is_empty() && names(Some(" \u{7}\n")).is_empty());
}

#[test]
fn channel_open_ok_only_for_owned_channels() {
    let open = |ch: u8| {
        let m = ChannelOpenRequest { priority: 0, channel_id: ch as i32 };
        only(session().on_message(&req(ch, MSG_CHANNEL_OPEN_REQUEST, &m)))
    };
    let ok = open(2);
    assert_eq!((ok.channel, ok.encrypted, ok.control, ok.id()), (2, true, true, Some(MSG_CHANNEL_OPEN_RESPONSE)));
    assert_eq!(frame_flags(&ok), 0x0f);
    assert_eq!(ChannelOpenResponse::decode(ok.payload()).unwrap().status, MessageStatus::StatusOk as i32);
    let bad = open(9);
    assert_eq!((bad.channel, bad.control), (9, true));
    assert_eq!(ChannelOpenResponse::decode(bad.payload()).unwrap().status, MessageStatus::StatusInvalidChannel as i32);
}

#[test]
fn a_channel_is_open_once_its_open_got_an_ok() {
    let open = |ch: u8| req(ch, MSG_CHANNEL_OPEN_REQUEST, &ChannelOpenRequest { priority: 0, channel_id: ch as i32 });
    let mut s = session();
    assert!(!s.is_open(2));
    s.on_message(&Message::new(2, true, false, MSG_CHANNEL_OPEN_REQUEST, &[0x08])); // truncated: no answer
    assert!(!s.is_open(2));
    s.on_message(&open(2));
    s.on_message(&open(9));
    assert!(s.is_open(2));
    assert!(!s.is_open(9), "refused: no handler owns channel 9");
}

#[test]
fn ping_echoes_the_timestamp() {
    let r = only(session().on_message(&req(CH_CONTROL, MSG_PING_REQUEST, &PingRequest { timestamp: 12345, ..Default::default() })));
    assert_eq!((r.id(), r.encrypted, r.control), (Some(MSG_PING_RESPONSE), true, false));
    assert_eq!(PingResponse::decode(r.payload()).unwrap().timestamp, 12345);
}

#[test]
fn ping_responses_are_silent() {
    // The head unit pings every 1.5 s; the answers must not become a log line each.
    let (replies, events) = session().on_message(&req(CH_CONTROL, MSG_PING_RESPONSE, &PingResponse { timestamp: 1, payload: None }));
    assert!(replies.is_empty() && events.is_empty(), "{replies:?} {events:?}");
}

#[test]
fn focus_requests_are_granted() {
    let mut s = session();
    let a = only(s.on_message(&req(CH_CONTROL, MSG_AUDIO_FOCUS_REQUEST, &AudioFocusRequest { request_type: AudioFocusRequestType::AudioFocusReqGain as i32 })));
    assert_eq!(a.id(), Some(MSG_AUDIO_FOCUS_RESPONSE));
    assert_eq!(AudioFocusResponse::decode(a.payload()).unwrap().focus_state, AudioFocusState::AudioFocusGain as i32);
    let n = only(s.on_message(&req(CH_CONTROL, MSG_NAV_FOCUS_REQUEST, &NavFocusRequest { focus_type: Some(NavFocusType::NavFocusProjected as i32) })));
    assert_eq!(n.id(), Some(MSG_NAV_FOCUS_RESPONSE));
    assert_eq!(NavFocusResponse::decode(n.payload()).unwrap().focus_type, NavFocusType::NavFocusProjected as i32);
}

#[test]
fn focus_reply_rule() {
    // docs/protocol/input-audio-and-focus.md 3.2: 1 -> gain, 2 or 3 -> gain transient, anything else (even undecodable) -> loss.
    let focus = |p: &[u8]| {
        let a = only(session().on_message(&Message::new(CH_CONTROL, true, false, MSG_AUDIO_FOCUS_REQUEST, p)));
        assert_eq!((a.id(), frame_flags(&a)), (Some(MSG_AUDIO_FOCUS_RESPONSE), 0x0b));
        let r = AudioFocusResponse::decode(a.payload()).unwrap();
        assert_eq!(r.unsolicited, None);
        r.focus_state
    };
    let req = |t: i32| AudioFocusRequest { request_type: t }.encode_to_vec();
    let states: Vec<i32> = [1, 2, 3, 4, 9].iter().map(|&t| focus(&req(t))).collect();
    assert_eq!(states, [1, 2, 2, 3, 3]);
    assert_eq!(focus(&[0x08]), 3, "undecodable");
}

/// M2 notes 10.2: every focus request is logged with its type and the answer.
#[test]
fn focus_requests_are_logged() {
    let focus = |p: &[u8]| session().on_message(&Message::new(CH_CONTROL, true, false, MSG_AUDIO_FOCUS_REQUEST, p)).1;
    assert!(focus(&AudioFocusRequest { request_type: 3 }.encode_to_vec()).contains(&Event::Info("audio focus request 3, answered 2".into())));
    assert!(focus(&[0x08]).contains(&Event::Info("audio focus request undecodable, answered 3".into())));
}

/// For ONEAUTO_DUCK=focus: the request's type goes up to the mixer, if it decodes.
#[test]
fn focus_request_type_is_an_event() {
    let focus = |p: &[u8]| session().on_message(&Message::new(CH_CONTROL, true, false, MSG_AUDIO_FOCUS_REQUEST, p)).1;
    assert!(focus(&AudioFocusRequest { request_type: 3 }.encode_to_vec()).contains(&Event::AudioFocus { request: 3 }));
    assert!(!focus(&[0x08]).iter().any(|e| matches!(e, Event::AudioFocus { .. })));
}

#[test]
fn voice_session_is_logged() {
    let (r, e) = session().on_message(&Message::new(CH_CONTROL, true, false, MSG_VOICE_SESSION_NOTIFICATION, &[0x08, 0x01]));
    assert!(r.is_empty());
    assert_eq!(e[0], Event::Info("voice session start".into()));
}

/// R149: a voice session's start and end are events, for local music; other statuses are only logged.
#[test]
fn voice_session_event() {
    let voice = |p: &[u8]| session().on_message(&Message::new(CH_CONTROL, true, false, MSG_VOICE_SESSION_NOTIFICATION, p)).1;
    assert_eq!(voice(&[0x08, 0x01]), [Event::Info("voice session start".into()), Event::VoiceSession(true)]);
    assert_eq!(voice(&[0x08, 0x02]), [Event::Info("voice session end".into()), Event::VoiceSession(false)]);
    assert_eq!(voice(&[0x08, 0x05]), [Event::Info("voice session status Some(5)".into())]);
    assert_eq!(voice(&[]), [Event::Info("voice session status None".into())]);
}

#[test]
fn shutdown_is_answered() {
    let (replies, events) = session().on_message(&req(CH_CONTROL, MSG_SHUTDOWN_REQUEST, &ShutdownRequest { reason: 1 }));
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0].id(), Some(MSG_SHUTDOWN_RESPONSE));
    assert_eq!(events, vec![Event::Shutdown]);
}

/// pre2: the head unit asks the phone to end the session (wireless Android Auto paused for a hotspot move); the
/// phone's answer ends it as its own request would.
#[test]
fn our_shutdown_request_and_its_answer() {
    let m = aa_session::session::shutdown_request();
    assert_eq!((m.channel, m.id()), (CH_CONTROL, Some(MSG_SHUTDOWN_REQUEST)));
    assert_eq!(ShutdownRequest::decode(m.payload()).unwrap().reason, 1, "the user's selection");
    let (replies, events) = session().on_message(&req(CH_CONTROL, MSG_SHUTDOWN_RESPONSE, &ShutdownResponse {}));
    assert!(replies.is_empty());
    assert_eq!(events, vec![Event::Shutdown]);
}

#[test]
fn other_channels_go_to_their_handler() {
    let m = Message::new(2, true, false, 0x8001, b"hi");
    let r = only(session().on_message(&m));
    assert_eq!((r.channel, r.id(), r.payload()), (2, Some(0x1234), &b"hi"[..]));
}

#[test]
fn unknown_or_malformed_messages_do_not_panic() {
    let mut s = session();
    let bad = [
        Message::new(CH_CONTROL, true, false, 0x7777, &[]),                                  // unknown id
        Message::new(9, true, false, 0x8001, &[]),                                           // unowned channel
        Message::new(CH_CONTROL, true, false, MSG_PING_REQUEST, &[0x08]),                    // truncated protobuf
        Message { channel: CH_CONTROL, encrypted: true, control: false, body: vec![1] },     // no full id
    ];
    for m in &bad {
        let (replies, events) = s.on_message(m);
        assert!(replies.is_empty());
        assert!(matches!(events.as_slice(), [Event::Info(_)]), "{events:?}");
    }
}

/// Round 2 (G, the research): the phone's battery, control message 23, which the realme sends during a session. The
/// raw level is logged (its unit isn't confirmed) and handed on; junk and a missing level are only logged.
#[test]
fn battery_status_is_an_event_and_logged_raw() {
    let battery = |p: &[u8]| session().on_message(&Message::new(CH_CONTROL, true, false, MSG_BATTERY_STATUS, p));
    let (r, e) = battery(&BatteryStatusNotification { battery_level: Some(82), time_remaining_s: Some(5400), critical_battery: Some(false) }.encode_to_vec());
    assert!(r.is_empty(), "never answered");
    assert_eq!(e, [Event::Info("battery status: level 82 (raw), 5400 s left, critical false".into()), Event::Battery { level: 82, critical: false }]);
    let (_, e) = battery(&BatteryStatusNotification { battery_level: Some(3), critical_battery: Some(true), ..Default::default() }.encode_to_vec());
    assert_eq!(e.last(), Some(&Event::Battery { level: 3, critical: true }));
    assert_eq!(battery(&[]).1, [Event::Info("battery status without a level".into())]);
    assert!(matches!(&battery(&[0x08]).1[..], [Event::Info(l)] if l.contains("undecodable")));
}
