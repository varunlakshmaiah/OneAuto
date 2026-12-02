// SPDX-License-Identifier: GPL-3.0-or-later
use aa_proto::pb::*;
use prost::Message;

// Values from docs/protocol/transport-and-session.md.
const CH_SENSOR: i32 = 1;
const CH_VIDEO: i32 = 3;
const CH_INPUT: i32 = 8;
const SENSOR_NIGHT_MODE: i32 = 10; // 6.8
const SENSOR_DRIVING_STATUS: i32 = 13;
const CODEC_H264: i32 = 3; // 6.2
const TIER_1080P: i32 = 3; // 6.3
const FPS_60: i32 = 1; // 6.4

fn sample_service_discovery_response() -> ServiceDiscoveryResponse {
    ServiceDiscoveryResponse {
        channels: vec![
            ChannelDescriptor {
                id: CH_SENSOR,
                sensor: Some(SensorChannelDescriptor {
                    sensors: vec![
                        SupportedSensor { sensor_type: SENSOR_DRIVING_STATUS },
                        SupportedSensor { sensor_type: SENSOR_NIGHT_MODE },
                    ],
                    ..Default::default()
                }),
                ..Default::default()
            },
            ChannelDescriptor {
                id: CH_VIDEO,
                av: Some(AvChannelDescriptor {
                    codec: Some(CODEC_H264),
                    video_configs: vec![VideoConfig {
                        resolution: Some(TIER_1080P),
                        frame_rate: Some(FPS_60),
                        margin_width: Some(0),
                        margin_height: Some(0),
                        density_dpi: Some(160),
                        pixel_aspect_ratio_e4: Some(10000),
                        codec: Some(CODEC_H264),
                        ..Default::default()
                    }],
                    ..Default::default()
                }),
                ..Default::default()
            },
            ChannelDescriptor {
                id: CH_INPUT,
                input: Some(InputChannelDescriptor {
                    touchscreens: vec![Touchscreen { width: 1920, height: 1080, r#type: None }],
                    ..Default::default()
                }),
                ..Default::default()
            },
        ],
        manufacturer: Some("OneAuto".into()),
        ..Default::default()
    }
}

fn channel_open_status_ok() -> i32 {
    0 // 6.1: success
}

fn expected_channel_open_ok_bytes() -> Vec<u8> {
    vec![0x08, 0x00] // 5.9: status is field 1, varint wire type (1<<3|0), value 0
}

#[test]
fn service_discovery_round_trips_a_1080p60_video_channel() {
    let resp = sample_service_discovery_response();
    let bytes = resp.encode_to_vec();
    assert_eq!(ServiceDiscoveryResponse::decode(bytes.as_slice()).unwrap(), resp);
}

#[test]
fn field_numbers_match_the_protocol_notes() {
    let bytes = ChannelOpenResponse { status: channel_open_status_ok() }.encode_to_vec();
    assert_eq!(bytes, expected_channel_open_ok_bytes());
}

#[test]
fn truncated_input_is_an_error_not_a_panic() {
    let bytes = sample_service_discovery_response().encode_to_vec();
    for cut in 0..bytes.len() {
        let _ = ServiceDiscoveryResponse::decode(&bytes[..cut]);
    }
}

// Byte-literal tests. Every expected byte is worked out by hand from the
// field numbers in docs/protocol/transport-and-session.md (tag = number << 3 | wire type; wire
// type 0 varint, 2 length-delimited), not taken from the encoder.

#[test]
fn channel_open_request_uses_zigzag_priority() {
    // 5.9: priority = field 1 sint32, -1 zigzags to 1 -> 08 01; channel_id = field 2 -> 10 03.
    let m = ChannelOpenRequest { priority: -1, channel_id: 3 };
    assert_eq!(m.encode_to_vec(), [0x08, 0x01, 0x10, 0x03]);
}

#[test]
fn sensor_event_field_numbers_equal_sensor_types() {
    // 5.17: driving_status = field 13 (tag 0x6a), len 2, DrivingStatus.restrictions = field 1 = 31 (6.9).
    let m = SensorEvent { driving_status: vec![DrivingStatus { restrictions: 31 }], ..Default::default() };
    assert_eq!(m.encode_to_vec(), [0x6a, 0x02, 0x08, 0x1f]);
    // 5.17: night_mode = field 10 (tag 0x52), len 2, NightModeData.night_mode = field 1 = true.
    let m = SensorEvent { night_mode: vec![NightModeData { night_mode: Some(true) }], ..Default::default() };
    assert_eq!(m.encode_to_vec(), [0x52, 0x02, 0x08, 0x01]);
}

#[test]
fn av_setup_response_bytes() {
    // 5.13: status = 1 (value 2 ready), max_unacked = 2 (value 1), config_indices = 3 (unpacked, value 0).
    let m = AvSetupResponse { status: 2, max_unacked: Some(1), config_indices: vec![0] };
    assert_eq!(m.encode_to_vec(), [0x08, 0x02, 0x10, 0x01, 0x18, 0x00]);
}

#[test]
fn negative_status_is_a_ten_byte_varint() {
    // 6.1: status -1 in field 1 (tag 08) is nine 0xff bytes then 0x01.
    let m = ChannelOpenResponse { status: -1 };
    assert_eq!(m.encode_to_vec(), [0x08, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01]);
}

#[test]
fn service_discovery_video_nesting_and_video_config_numbers() {
    let m = ServiceDiscoveryResponse {
        channels: vec![ChannelDescriptor {
            id: 3,
            av: Some(AvChannelDescriptor {
                codec: Some(3),
                video_configs: vec![VideoConfig {
                    resolution: Some(3),
                    frame_rate: Some(1),
                    density_dpi: Some(160),
                    codec: Some(3),
                    ..Default::default()
                }],
                ..Default::default()
            }),
            ..Default::default()
        }],
        ..Default::default()
    };
    let expected = [
        0x0a, 0x11, // 5.3 channels = field 1, len 17
        0x08, 0x03, // 5.4 id = field 1, channel 3
        0x1a, 0x0d, // 5.4 av = field 3, len 13
        0x08, 0x03, // 5.6 codec = field 1, H.264 (6.2)
        0x22, 0x09, // 5.6 video_configs = field 4, len 9
        0x08, 0x03, // 5.7 resolution = field 1, tier 3 (6.3)
        0x10, 0x01, // 5.7 frame_rate = field 2, 60 fps (6.4)
        0x28, 0xa0, 0x01, // 5.7 density_dpi = field 5, 160 (varint a0 01)
        0x50, 0x03, // 5.7 codec = field 10 (tag 0x50), H.264
    ];
    assert_eq!(m.encode_to_vec(), expected);
}

#[test]
fn input_channel_touchscreen_bytes() {
    let ts = Touchscreen { width: 1920, height: 1080, r#type: None };
    // 5.8: ChannelDescriptor id = 8 (field 1), input = field 4 (tag 0x22);
    // InputChannelDescriptor.touchscreens = field 2 (tag 0x12);
    // Touchscreen width = field 1 (1920 = 80 0f), height = field 2 (1080 = b8 08).
    let m = ChannelDescriptor {
        id: 8,
        input: Some(InputChannelDescriptor { touchscreens: vec![ts], ..Default::default() }),
        ..Default::default()
    };
    let expected = [0x08, 0x08, 0x22, 0x08, 0x12, 0x06, 0x08, 0x80, 0x0f, 0x10, 0xb8, 0x08];
    assert_eq!(m.encode_to_vec(), expected);
}

#[test]
fn car_info_wire_numbers() {
    let c = CarInfo {
        manufacturer: Some("A".into()),
        model: Some("B".into()),
        head_unit_make: Some("C".into()),
        head_unit_software_version: Some("D".into()),
        vehicle_type: Some(0),
        ..Default::default()
    };
    assert_eq!(c.encode_to_vec(), [0x0a, 1, 0x41, 0x12, 1, 0x42, 0x2a, 1, 0x43, 0x42, 1, 0x44, 0x48, 0x00]);
}

// M2 byte literals, worked out by hand from docs/protocol/input-audio-and-focus.md.

#[test]
fn media_audio_descriptor_bytes() {
    // §7: {1 id 4, 3 av {1 codec 1, 2 audio_stream_type 3, 3 audio_configs [{48000, 16, 2}]}}.
    let m = ChannelDescriptor {
        id: 4,
        av: Some(AvChannelDescriptor {
            codec: Some(1),
            audio_stream_type: Some(3),
            audio_configs: vec![AudioConfiguration { sample_rate: 48000, bits_per_sample: 16, channel_count: 2 }],
            ..Default::default()
        }),
        ..Default::default()
    };
    let expected = [
        0x08, 0x04, // §1.1 id 4
        0x1a, 0x0e, // §1.1 av = field 3, len 14
        0x08, 0x01, // §2.1 codec PCM
        0x10, 0x03, // §2.2 stream type 3 media
        0x1a, 0x08, // §2.1 audio_configs = field 3, len 8
        0x08, 0x80, 0xf7, 0x02, // §2.3 sample_rate 48000
        0x10, 0x10, // bits_per_sample 16
        0x18, 0x02, // channel_count 2
    ];
    assert_eq!(m.encode_to_vec(), expected);
}

#[test]
fn mic_descriptor_is_field_5_with_a_single_config() {
    // §7: {1 id 9, 5 av_input {1 codec 1, 2 audio_config {16000, 16, 1}}}.
    let m = ChannelDescriptor {
        id: 9,
        av_input: Some(AvInputChannelDescriptor {
            codec: Some(1),
            audio_config: Some(AudioConfiguration { sample_rate: 16000, bits_per_sample: 16, channel_count: 1 }),
        }),
        ..Default::default()
    };
    let expected = [
        0x08, 0x09, // id 9
        0x2a, 0x0b, // §4.1 av_input = field 5 (5 << 3 | 2), len 11
        0x08, 0x01, // codec PCM
        0x12, 0x07, // audio_config = field 2, singular, len 7
        0x08, 0x80, 0x7d, // 16000
        0x10, 0x10, 0x18, 0x01,
    ];
    assert_eq!(m.encode_to_vec(), expected);
}

#[test]
fn mic_open_messages_bytes() {
    // §4.2: response {status 0, session_id 1} and the HU's start {session_id 1, config_index 0}.
    assert_eq!(AvInputOpenResponse { status: 0, session_id: Some(1) }.encode_to_vec(), [0x08, 0x00, 0x10, 0x01]);
    assert_eq!(AvStartIndication { session_id: 1, config_index: 0, ack_mode: None }.encode_to_vec(), [0x08, 0x01, 0x10, 0x00]);
    // §4.3: open = 1, anc_enabled = 2, ec_enabled = 3, max_unacked = 4.
    let r = AvInputOpenRequest::decode(&[0x08, 0x01, 0x10, 0x01, 0x18, 0x00, 0x20, 0x04][..]).unwrap();
    assert_eq!((r.open, r.anc_enabled, r.ec_enabled, r.max_unacked), (true, Some(true), Some(false), Some(4)));
    // §2.7: the audio ack for session 1.
    assert_eq!(AvMediaAck { session_id: 1, value: Some(1), receive_times_ns: vec![] }.encode_to_vec(), [0x08, 0x01, 0x10, 0x01]);
    // §1.4: voice session status = field 1.
    assert_eq!(VoiceSessionNotification::decode(&[0x08, 0x02][..]).unwrap().status, Some(2));
}

// M3 byte literals, from docs/protocol/sensors-navigation-and-media.md.

#[test]
fn nav_and_media_status_wire_numbers() {
    // §6: {1 id 12, 8 navigation_status {1 500, 2 type 1, 3 image_options {1 height 256, 2 width 256, 3 depth 32}}}.
    let nav = ChannelDescriptor {
        id: 12,
        navigation_status: Some(NavStatusChannelDescriptor {
            minimum_interval_ms: 500,
            r#type: 1,
            image_options: Some(NavImageOptions { height: 256, width: 256, colour_depth_bits: 32 }),
        }),
        ..Default::default()
    };
    let expected = [
        0x08, 0x0c, // id 12
        0x42, 0x0f, // §1.1 navigation_status = field 8, len 15
        0x08, 0xf4, 0x03, // §3.1 minimum_interval_ms 500
        0x10, 0x01, // type 1, turn images
        0x1a, 0x08, // image_options = field 3, len 8
        0x08, 0x80, 0x02, 0x10, 0x80, 0x02, // height 256, then width 256
        0x18, 0x20, // colour depth 32
    ];
    assert_eq!(nav.encode_to_vec(), expected);
    // §4.1: media_playback = field 9, an empty message that must still be present.
    let media = ChannelDescriptor { id: 13, media_playback: Some(MediaPlaybackChannelDescriptor {}), ..Default::default() };
    assert_eq!(media.encode_to_vec(), [0x08, 0x0d, 0x4a, 0x00]);
    // §4.2: LIVI's two test vectors.
    let m = MediaMetadata::decode(&[0x0a, 0x01, 0x53, 0x22, 0x02, 0x01, 0x02, 0x30, 0xb4, 0x01, 0x38, 0x05][..]).unwrap();
    assert_eq!((m.song.as_deref(), m.album_art.as_deref(), m.duration_seconds, m.rating), (Some("S"), Some(&[1u8, 2][..]), Some(180), Some(5)));
    let s = MediaPlaybackStatus::decode(&[0x08, 0x02, 0x12, 0x01, 0x4d, 0x18, 0x0a, 0x20, 0x01, 0x28, 0x00, 0x30, 0x01][..]).unwrap();
    let want = MediaPlaybackStatus { state: Some(2), media_source: Some("M".into()), playback_seconds: Some(10), shuffle: Some(true), repeat: Some(false), repeat_one: Some(true) };
    assert_eq!(s, want);
    // §4.4: one invalid UTF-8 byte rejects the whole message.
    assert!(MediaMetadata::decode(&[0x0a, 0x01, 0xff][..]).is_err());
}

// M5 section 4 (WPP) and m3-protocol 5.2 (Bluetooth channel).
#[test]
fn wifi_version_request_bytes() {
    let m = WifiVersionRequest { major: Some(6), minor: Some(0), supported_channel_frequencies_mhz: vec![5180], ..Default::default() };
    assert_eq!(m.encode_to_vec(), [0x08, 0x06, 0x10, 0x00, 0x20, 0xbc, 0x28]);
}

#[test]
fn wifi_info_response_field_numbers() {
    let m = WifiInfoResponse { ssid: Some("a".into()), password: Some("b".into()), bssid: Some("c".into()), security_mode: Some(8), access_point_type: Some(0) };
    assert_eq!(m.encode_to_vec(), [0x0a, 1, b'a', 0x12, 1, b'b', 0x1a, 1, b'c', 0x20, 8, 0x28, 0]);
}

#[test]
fn wifi_start_request_fields() {
    let m = WifiStartRequest { ip_address: Some("10.77.0.1".into()), port: Some(5277), reason: None };
    let mut want = vec![0x0a, 9];
    want.extend_from_slice(b"10.77.0.1");
    want.extend_from_slice(&[0x10, 0x9d, 0x29]);
    assert_eq!(m.encode_to_vec(), want);
}

#[test]
fn version_response_identity_decodes() {
    // 1 major 1, 3 serial "S", 4 status -1 (ten-byte varint), 6 identity {3 name "N", 4 address "A"}.
    let mut b = vec![0x08, 1, 0x1a, 1, b'S', 0x20];
    b.extend_from_slice(&[0xff; 9]);
    b.push(0x01);
    b.extend_from_slice(&[0x32, 6, 0x1a, 1, b'N', 0x22, 1, b'A']);
    let m = WifiVersionResponse::decode(&b[..]).unwrap();
    assert_eq!((m.major, m.device_serial.as_deref(), m.status), (Some(1), Some("S"), Some(-1)));
    let id = m.mobile_device_identity.unwrap();
    assert_eq!((id.bluetooth_name.as_deref(), id.bluetooth_address.as_deref()), (Some("N"), Some("A")));
    let c = WifiConnectStatus { status: Some(-3), error_message_hint: Some("x".into()) };
    assert_eq!(WifiConnectStatus::decode(&c.encode_to_vec()[..]).unwrap(), c);
}

#[test]
fn bluetooth_descriptor_packed_methods() {
    let d = ChannelDescriptor {
        id: 10,
        bluetooth: Some(BluetoothChannelDescriptor { car_address: "AA:BB".into(), pairing_methods: vec![2, 4] }),
        ..Default::default()
    };
    // field 6 (0x32), then {1 address, 2 packed [2, 4]}.
    assert_eq!(d.encode_to_vec(), [0x08, 10, 0x32, 11, 0x0a, 5, b'A', b'A', b':', b'B', b'B', 0x12, 2, 2, 4]);
}

#[test]
fn pairing_response_fields() {
    let r = BluetoothPairingResponse { status: 0, already_paired: true };
    assert_eq!(r.encode_to_vec(), [0x08, 0, 0x10, 1]);
    let q = BluetoothPairingRequest { phone_address: "P".into(), method: 2 };
    assert_eq!(q.encode_to_vec(), [0x0a, 1, b'P', 0x10, 2]);
    assert_eq!(aa_proto::ids::MSG_BT_PAIRING_REQUEST, 0x8001);
    assert_eq!(aa_proto::ids::MSG_BT_PAIRING_RESPONSE, 0x8002);
    assert_eq!(aa_proto::ids::WPP_VERSION_REQUEST, 4);
}
