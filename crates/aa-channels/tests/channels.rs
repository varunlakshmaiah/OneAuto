// SPDX-License-Identifier: GPL-3.0-or-later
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

fn video(cfg: HeadUnitConfig) -> VideoChannel {
    VideoChannel::new(&cfg)
}

fn frame(pts: u64, nal: &[u8]) -> Message {
    let mut p = pts.to_be_bytes().to_vec();
    p.extend(nal);
    raw(CH_VIDEO, MSG_AV_MEDIA_WITH_TIMESTAMP, &p)
}

fn sensor_events(cfg: HeadUnitConfig, t: SensorType) -> (Vec<Message>, SensorEvent) {
    let mut s = SensorChannel::new(&cfg);
    let (replies, events) =
        s.on_message(&m(CH_SENSOR, MSG_SENSOR_START_REQUEST, &SensorStartRequest { sensor_type: t as i32, update_rate: 0 }));
    assert!(events.is_empty());
    let ev = SensorEvent::decode(replies[1].payload()).unwrap();
    (replies, ev)
}

#[test]
fn tiers_cover_the_display_without_upscaling() {
    assert_eq!(video_tier(1920, 1080), (1920, 1080));
    assert_eq!(video_tier(1024, 600), (1280, 720));
    assert_eq!(video_tier(800, 480), (800, 480));
    assert_eq!(video_tier(2560, 1440), (1920, 1080));
}

#[test]
fn video_descriptor_is_h264_1080p60_at_160_dpi() {
    let d = video(HeadUnitConfig::default()).descriptor();
    assert_eq!(d.id, CH_VIDEO as i32);
    let av = d.av.unwrap();
    assert_eq!(av.codec, Some(MediaCodec::CodecVideoH264Bp as i32));
    let c = &av.video_configs;
    assert_eq!(c.len(), 1);
    assert_eq!(c[0].resolution, Some(VideoResolution::Res1920x1080 as i32));
    assert_eq!(c[0].frame_rate, Some(VideoFrameRate::Fps60 as i32));
    assert_eq!(c[0].density_dpi, Some(160));
    assert_eq!((c[0].margin_width, c[0].margin_height), (Some(0), Some(0)));
    assert_eq!(c[0].codec, Some(MediaCodec::CodecVideoH264Bp as i32));
}

#[test]
fn video_setup_replies_ready_and_takes_focus() {
    let (replies, events) =
        video(HeadUnitConfig::default()).on_message(&m(CH_VIDEO, MSG_AV_SETUP_REQUEST, &AvSetupRequest { codec: 3 }));
    assert!(events.is_empty());
    assert!(replies.iter().all(|r| r.encrypted && !r.control && r.channel == CH_VIDEO));
    assert_eq!(replies[0].id(), Some(MSG_AV_SETUP_RESPONSE));
    let r = AvSetupResponse::decode(replies[0].payload()).unwrap();
    assert_eq!((r.status, r.max_unacked, r.config_indices), (AvSetupStatus::AvSetupReady as i32, Some(1), vec![0]));
    assert_eq!(replies[1].id(), Some(MSG_VIDEO_FOCUS_INDICATION));
    let f = VideoFocusIndication::decode(replies[1].payload()).unwrap();
    assert_eq!((f.mode, f.unrequested), (Some(VideoFocusMode::FocusProjected as i32), Some(false)));
}

#[test]
fn video_frames_are_acked_for_old_phones() {
    let mut v = video(HeadUnitConfig { phone_major: 5, ..Default::default() });
    let (r, e) = v.on_message(&m(CH_VIDEO, MSG_AV_START_INDICATION, &AvStartIndication { session_id: 7, config_index: 0, ack_mode: None }));
    assert!(r.is_empty());
    assert_eq!(e[0], Event::VideoStart { session: 7 });
    let (r, e) = v.on_message(&frame(1000, &[0, 0, 0, 1, 0x65]));
    assert_eq!(e, vec![Event::VideoFrame { pts_us: 1000, data: vec![0, 0, 0, 1, 0x65] }]);
    assert_eq!(r.len(), 1);
    assert!(r[0].encrypted && !r[0].control);
    assert_eq!(r[0].id(), Some(MSG_AV_MEDIA_ACK));
    let a = AvMediaAck::decode(r[0].payload()).unwrap();
    assert_eq!((a.session_id, a.value), (7, Some(1)));
}

fn start_events(cfg: HeadUnitConfig, config_index: u32) -> Vec<Event> {
    let start = AvStartIndication { session_id: 7, config_index, ack_mode: None };
    video(cfg).on_message(&m(CH_VIDEO, MSG_AV_START_INDICATION, &start)).1
}

#[test]
fn video_start_reports_the_accepted_config() {
    let info = |s: &str| vec![Event::VideoStart { session: 7 }, Event::Info(s.into())];
    assert_eq!(start_events(HeadUnitConfig::default(), 0), info("phone accepted video config 0: H.264 1920x1080@60"));
    let small = HeadUnitConfig { display_width: 1024, display_height: 600, fps: 30, ..Default::default() };
    assert_eq!(start_events(small, 0), info("phone accepted video config 0: H.264 1280x720@30"));
    // fps other than 30 is offered as 60, so it is reported as 60
    assert_eq!(start_events(HeadUnitConfig { fps: 25, ..Default::default() }, 1), info("phone accepted video config 1: H.264 1920x1080@60"));
}

#[test]
fn video_frames_are_not_acked_for_v6_phones() {
    let mut v = video(HeadUnitConfig { phone_major: 6, ..Default::default() });
    v.on_message(&m(CH_VIDEO, MSG_AV_START_INDICATION, &AvStartIndication { session_id: 7, config_index: 0, ack_mode: None }));
    let (r, e) = v.on_message(&frame(1000, &[0, 0, 0, 1, 0x65]));
    assert!(r.is_empty());
    assert_eq!(e, vec![Event::VideoFrame { pts_us: 1000, data: vec![0, 0, 0, 1, 0x65] }]);
}

#[test]
fn codec_config_becomes_a_config_event() {
    let mut v = video(HeadUnitConfig { phone_major: 5, ..Default::default() });
    let (r, e) = v.on_message(&raw(CH_VIDEO, MSG_AV_MEDIA, &[0, 0, 0, 1, 0x67, 1, 2]));
    assert_eq!(e, vec![Event::VideoConfig(vec![0, 0, 0, 1, 0x67, 1, 2])]);
    assert_eq!(r[0].id(), Some(MSG_AV_MEDIA_ACK));
}

#[test]
fn video_stop_is_an_event() {
    let (r, e) = video(HeadUnitConfig::default()).on_message(&m(CH_VIDEO, MSG_AV_STOP_INDICATION, &AvStopIndication {}));
    assert!(r.is_empty());
    assert_eq!(e, vec![Event::VideoStop]);
}

#[test]
fn sensors_report_driving_unless_bench_mode() {
    let (replies, ev) = sensor_events(HeadUnitConfig::default(), SensorType::SensorDrivingStatus);
    assert_eq!(replies[0].id(), Some(MSG_SENSOR_START_RESPONSE));
    assert_eq!(SensorStartResponse::decode(replies[0].payload()).unwrap().status, MessageStatus::StatusOk as i32);
    assert!(replies.iter().all(|r| r.encrypted && !r.control && r.channel == CH_SENSOR));
    assert_eq!(replies[1].id(), Some(MSG_SENSOR_EVENT));
    assert_eq!(ev.driving_status, vec![DrivingStatus { restrictions: 31 }]);
    let (_, ev) = sensor_events(HeadUnitConfig { bench_mode: true, ..Default::default() }, SensorType::SensorDrivingStatus);
    assert_eq!(ev.driving_status, vec![DrivingStatus { restrictions: 0 }]);
}

#[test]
fn night_mode_follows_the_setting() {
    let (_, ev) = sensor_events(HeadUnitConfig { night: true, ..Default::default() }, SensorType::SensorNightMode);
    assert_eq!(ev.night_mode, vec![NightModeData { night_mode: Some(true) }]);
    let (_, ev) = sensor_events(HeadUnitConfig::default(), SensorType::SensorNightMode);
    assert_eq!(ev.night_mode, vec![NightModeData { night_mode: Some(false) }]);
}

#[test]
fn input_descriptor_has_the_touch_size() {
    let d = InputChannel::new(&HeadUnitConfig::default()).descriptor();
    assert_eq!(d.id, CH_INPUT as i32);
    let t = &d.input.unwrap().touchscreens;
    assert_eq!((t[0].width, t[0].height), (1920, 1080));
}

/// The bytes written out from the field tables (M2 notes 5.2, 5.3), not from our encoder.
#[test]
fn touch_message_wire() {
    let msg = touch_message(1000, &[(614, 360, 0)], PointerAction::Down, 0);
    #[rustfmt::skip]
    let payload = [
        0x08, 0xe8, 0x07,             // InputReport.timestamp (1, varint) = 1000 µs
        0x1a, 0x0e,                   // InputReport.touch_event (3, length 14)
        0x0a, 0x08,                   //   TouchEvent.pointers (1, length 8)
        0x08, 0xe6, 0x04,             //     x (1) = 614
        0x10, 0xe8, 0x02,             //     y (2) = 360
        0x18, 0x00,                   //     pointer_id (3) = 0
        0x10, 0x00,                   //   action_index (2) = 0
        0x18, 0x00,                   //   action (3) = 0, down: set even though it is 0
    ];
    assert_eq!((msg.channel, msg.id(), msg.payload()), (CH_INPUT, Some(0x8001), &payload[..]));
    assert_eq!(frame_flags(&msg), 0x0b, "FIRST|LAST|ENCRYPTED, not CONTROL (5.2)");
    // The notes' own vector: a single down at (10, 20), id 0, ts 1000.
    let livi = [0x08, 0xe8, 0x07, 0x1a, 0x0c, 0x0a, 0x06, 0x08, 0x0a, 0x10, 0x14, 0x18, 0x00, 0x10, 0x00, 0x18, 0x00];
    assert_eq!(touch_message(1000, &[(10, 20, 0)], PointerAction::Down, 0).payload(), livi);
    let actions = [PointerAction::Down, PointerAction::Up, PointerAction::Moved, PointerAction::PointerDown, PointerAction::PointerUp];
    assert_eq!(actions.map(|a| a as i32), [0, 1, 2, 5, 6]);
}

/// M2 notes 5.5: InputReport {1 timestamp, 4 key_event {1 keys [{1 keycode, 2 down, 3 metastate 0,
/// 4 longpress false}]}}, written out from the field table.
#[test]
fn key_message_wire() {
    // The notes' own vector: HOME down at timestamp 0.
    let home = [0x08, 0x00, 0x22, 0x0a, 0x0a, 0x08, 0x08, 0x03, 0x10, 0x01, 0x18, 0x00, 0x20, 0x00];
    let msg = key_message(0, 3, true);
    assert_eq!((msg.channel, msg.id(), msg.payload()), (CH_INPUT, Some(0x8001), &home[..]));
    assert_eq!(frame_flags(&msg), 0x0b, "FIRST|LAST|ENCRYPTED, like touch");
    #[rustfmt::skip]
    let up = [
        0x08, 0xe8, 0x07, // InputReport.timestamp (1, varint) = 1000 µs
        0x22, 0x0a,       // InputReport.key_event (4, length 10)
        0x0a, 0x08,       //   KeyEvent.keys (1, length 8)
        0x08, 0x17,       //     keycode (1) = 23, DPAD_CENTER
        0x10, 0x00,       //     down (2) = false: set even though it is 0
        0x18, 0x00,       //     metastate (3) = 0
        0x20, 0x00,       //     longpress (4) = false
    ];
    assert_eq!(key_message(1000, 23, false).payload(), up);
}

/// O-14: a turn of the rotary: InputReport {1 timestamp, 6 relative_event {1 data [{1 keycode 65536, 2 delta}]}}, as LIVI
/// sends it (M2 notes 5.5); anticlockwise is -1, a zigzag-free int32 (ten bytes).
#[test]
fn rotary_turn_wire() {
    #[rustfmt::skip]
    let clockwise = [
        0x08, 0xe8, 0x07,       // timestamp (1) = 1000 µs
        0x32, 0x08,             // relative_event (6, length 8)
        0x0a, 0x06,             //   data (1, length 6)
        0x08, 0x80, 0x80, 0x04, //     keycode (1) = 65536
        0x10, 0x01,             //     delta (2) = 1
    ];
    assert_eq!(rotary_message(1000, 1).payload(), clockwise);
    let back = aa_proto::pb::InputReport::decode(rotary_message(1000, -1).payload()).unwrap().relative_event.unwrap();
    assert_eq!((back.data[0].keycode, back.data[0].delta), (KEYCODE_ROTARY, -1));
    assert_eq!(rotary_message(1000, 1).channel, CH_INPUT);
}

/// R42: the minimal LIVI list (M2 notes 5.5) and 65536, the rotary, in keycodes (field 1, packed); O-15: the rest of
/// the media keys (86 stop, 89 rewind, 90 fast forward, 126 play, 127 pause).
#[test]
fn discovery_keycodes_r42() {
    let d = InputChannel::new(&HeadUnitConfig::default()).descriptor();
    assert_eq!(d.input.as_ref().unwrap().keycodes, [3, 4, 19, 20, 21, 22, 23, 84, 85, 86, 87, 88, 89, 90, 126, 127, 65536]);
    #[rustfmt::skip]
    let wire = [
        0x08, 0x08,       // ChannelDescriptor.id (1) = 8
        0x22, 0x1d,       // input (4, length 29)
        0x0a, 0x13,       //   keycodes (1, packed, 19 bytes): one byte each up to 127
        0x03, 0x04, 0x13, 0x14, 0x15, 0x16, 0x17, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x7e, 0x7f,
        0x80, 0x80, 0x04, //     65536 = 4 << 14: 7-bit groups 0, 0, 4
        0x12, 0x06,       //   touchscreens (2, length 6)
        0x08, 0x80, 0x0f, //     width (1) = 1920
        0x10, 0xb8, 0x08, //     height (2) = 1080
    ];
    assert_eq!(d.encode_to_vec(), wire);
}

/// R34 (M2 notes 5.6): status 0 for any binding request, one that does not decode included.
#[test]
fn binding_request_gets_status_0() {
    let mut input = InputChannel::new(&HeadUnitConfig::default());
    // keycodes (1, packed) = [3, 4]; empty; a truncated varint.
    for body in [&[0x0a, 0x02, 0x03, 0x04][..], &[], &[0x0a, 0xff]] {
        let (r, _) = input.on_message(&raw(CH_INPUT, 0x8002, body));
        let r: Vec<_> = r.iter().map(|m| (m.channel, m.id(), m.payload().to_vec(), frame_flags(m))).collect();
        assert_eq!(r, [(CH_INPUT, Some(0x8003), vec![0x08, 0x00], 0x0b)], "body {body:02x?}");
    }
    // Input feedback (0x8004) is logged, not answered.
    let (r, e) = input.on_message(&raw(CH_INPUT, 0x8004, &[0x08, 0x01]));
    assert!(r.is_empty() && matches!(e.as_slice(), [Event::Info(_)]));
}

/// The fuzz suite's finding: every keycode went into the log line, so one 8 MiB request of 1-byte keycodes made a
/// log line of tens of MB. The line names the first 16 and counts the rest.
#[test]
fn binding_request_log_line_is_short_whatever_the_phone_sends() {
    let mut input = InputChannel::new(&HeadUnitConfig::default());
    let (r, e) = input.on_message(&m(CH_INPUT, 0x8002, &BindingRequest { keycodes: vec![127; 256 << 10] }));
    assert_eq!(r.len(), 1, "still answered");
    let [Event::Info(line)] = &e[..] else { panic!("{e:?}") };
    assert!(line.len() <= 256 && line.contains("127, 127") && line.contains("262144 keycodes"), "a {}-byte line: {line:.200}", line.len());
    let (_, e) = input.on_message(&m(CH_INPUT, 0x8002, &BindingRequest { keycodes: vec![3, 4] }));
    assert!(matches!(&e[..], [Event::Info(l)] if l.contains("([3, 4])")), "{e:?}");
}

#[test]
fn malformed_channel_messages_do_not_panic() {
    let cfg = HeadUnitConfig::default();
    let mut hs = handlers(&cfg);
    // (an undecodable SensorStartRequest still gets its OK: undecodable_sensor_start_still_gets_ok)
    let bad: [(u8, u16); 2] = [(CH_VIDEO, MSG_AV_SETUP_REQUEST), (CH_INPUT, 0x8001)];
    for (ch, id) in bad {
        let h = hs.iter_mut().find(|h| h.channel() == ch).unwrap();
        let (r, e) = h.on_message(&raw(ch, id, &[0x08]));
        assert!(r.is_empty(), "ch {ch}");
        assert!(matches!(e.as_slice(), [Event::Info(_)]), "ch {ch}");
    }
    let v = hs.iter_mut().find(|h| h.channel() == CH_VIDEO).unwrap();
    let (r, e) = v.on_message(&raw(CH_VIDEO, MSG_AV_MEDIA_WITH_TIMESTAMP, &[1, 2, 3]));
    assert!(r.is_empty() && matches!(e.as_slice(), [Event::Info(_)]));
}

fn margins(w: u32, h: u32) -> (Option<u32>, Option<u32>) {
    let cfg = HeadUnitConfig { display_width: w, display_height: h, ..Default::default() };
    let c = &VideoChannel::new(&cfg).descriptor().av.unwrap().video_configs[0];
    (c.margin_width, c.margin_height)
}

#[test]
fn margins_letterbox_wide_display() {
    assert_eq!(margins(1920, 720), (Some(0), Some(360)));
}

#[test]
fn margins_pillarbox_narrow_display() {
    // content width 2 * round(720 * 1024 / 600 / 2) = 1228
    assert_eq!(margins(1024, 600), (Some(52), Some(0)));
}

#[test]
fn channel_ids_match_livi() {
    assert_eq!([CH_SENSOR, CH_VIDEO, CH_INPUT], [1, 3, 8]);
}

#[test]
fn undecodable_sensor_start_still_gets_ok() {
    let mut s = SensorChannel::new(&HeadUnitConfig::default());
    let (replies, events) = s.on_message(&raw(CH_SENSOR, MSG_SENSOR_START_REQUEST, &[0x08]));
    assert!(matches!(events[..], [Event::Info(_)]), "only a log line");
    assert_eq!(replies.len(), 1, "an OK and no batch");
    assert_eq!(replies[0].id(), Some(MSG_SENSOR_START_RESPONSE));
    assert_eq!(SensorStartResponse::decode(replies[0].payload()).unwrap().status, MessageStatus::StatusOk as i32);
}

#[test]
fn sensor_descriptor_offers_13_and_10_only() {
    let d = SensorChannel::new(&HeadUnitConfig::default()).descriptor();
    // channel 1; field 2 (sensor) { sensors: {type 13}, {type 10} }; nothing in fields 2 to 4
    assert_eq!(d.encode_to_vec(), [0x08, 0x01, 0x12, 0x08, 0x0a, 0x02, 0x08, 0x0d, 0x0a, 0x02, 0x08, 0x0a]);
}

#[test]
fn sensor_start_reply_then_current_value() {
    for (t, want) in [(SensorType::SensorDrivingStatus, [0x6a, 0x02, 0x08, 0x1f]), (SensorType::SensorNightMode, [0x52, 0x02, 0x08, 0x01])] {
        let cfg = HeadUnitConfig { night: true, ..Default::default() };
        let (replies, _) = sensor_events(cfg.clone(), t);
        assert_eq!(replies[0].id(), Some(MSG_SENSOR_START_RESPONSE));
        assert_eq!(replies[1].id(), Some(MSG_SENSOR_EVENT));
        assert_eq!((replies[1].channel, replies[1].encrypted), (CH_SENSOR, true));
        assert_eq!(replies[1].payload(), want);
    }
    // the reply reads the live value, not the one at construction
    let cfg = HeadUnitConfig::default();
    let mut s = SensorChannel::new(&cfg);
    cfg.live.set(true, true);
    let req = m(CH_SENSOR, MSG_SENSOR_START_REQUEST, &SensorStartRequest { sensor_type: SensorType::SensorDrivingStatus as i32, update_rate: 0 });
    assert_eq!(s.on_message(&req).0[1].payload(), [0x6a, 0x02, 0x08, 0x00]);
    assert_eq!(sensor_batch(Some(false), None).payload(), [0x52, 0x02, 0x08, 0x00]);
}

fn bt_cfg(bonded: fn(&str) -> bool) -> HeadUnitConfig {
    HeadUnitConfig { bt_address: Some("DC:A6:32:00:00:01".into()), bt_bonded: bonded, ..Default::default() }
}

fn pairing(cfg: &HeadUnitConfig) -> BluetoothPairingResponse {
    let mut bt = BluetoothChannel::new(cfg);
    let req = BluetoothPairingRequest { phone_address: "AA:BB:CC:DD:EE:FF".into(), method: 2 };
    let (r, _) = bt.on_message(&m(CH_BLUETOOTH, MSG_BT_PAIRING_REQUEST, &req));
    assert_eq!(r.len(), 1);
    assert_eq!((r[0].channel, r[0].id(), r[0].encrypted, r[0].control), (CH_BLUETOOTH, Some(MSG_BT_PAIRING_RESPONSE), true, false));
    BluetoothPairingResponse::decode(r[0].payload()).unwrap()
}

#[test]
fn bluetooth_offered_only_with_address() {
    let offered = |cfg: &HeadUnitConfig| handlers(cfg).iter().any(|h| h.channel() == CH_BLUETOOTH);
    assert_eq!(CH_BLUETOOTH, 10);
    assert!(!offered(&HeadUnitConfig::default()), "no adapter: as M4");
    assert!(offered(&bt_cfg(|_| false)));
}

#[test]
fn bluetooth_descriptor_methods_numeric_comparison() {
    let d = BluetoothChannel::new(&bt_cfg(|_| false)).descriptor();
    assert_eq!(d.id, 10);
    let b = d.bluetooth.unwrap();
    assert_eq!((b.car_address.as_str(), b.pairing_methods), ("DC:A6:32:00:00:01", vec![2]));
}

#[test]
fn pairing_request_answered_already_paired_when_bonded() {
    let r = pairing(&bt_cfg(|a| a == "AA:BB:CC:DD:EE:FF"));
    assert_eq!((r.status, r.already_paired), (0, true));
}

#[test]
fn pairing_request_answered_not_bonded() {
    let r = pairing(&bt_cfg(|a| a == "11:22:33:44:55:66"));
    assert_eq!((r.status, r.already_paired), (0, false));
}

#[test]
fn bluetooth_garbage_is_logged_not_answered() {
    let mut bt = BluetoothChannel::new(&bt_cfg(|_| true));
    // (an empty body decodes, as prost does not enforce proto2 required: it is answered)
    for body in [&[0x0a, 0xff][..], &[0xff; 9]] {
        let (r, e) = bt.on_message(&raw(CH_BLUETOOTH, MSG_BT_PAIRING_REQUEST, body));
        assert!(r.is_empty() && matches!(e.as_slice(), [Event::Info(_)]), "body {body:02x?}");
    }
    let (r, _) = bt.on_message(&raw(CH_BLUETOOTH, 0x8005, &[]));
    assert!(r.is_empty());
}

/// R149: the unsolicited focus loss, as the phone sees it on the control channel.
#[test]
fn audio_focus_loss_wire() {
    let m = audio_focus_loss_message();
    assert_eq!((m.channel, m.id(), frame_flags(&m)), (0, Some(MSG_AUDIO_FOCUS_RESPONSE), 0x0b));
    assert_eq!(m.payload(), [0x08, 0x03, 0x10, 0x01]);
}
