// SPDX-License-Identifier: GPL-3.0-or-later
//! WPP on the RFCOMM link (docs/protocol/wireless.md section 4, R117).
use std::sync::{Mutex, Once};
use std::time::{Duration, Instant};

use aa_proto::ids::*;
use aa_proto::pb;
use aa_wireless::wpp::*;
use prost::Message as _;

static RECORDS: Mutex<Vec<String>> = Mutex::new(Vec::new());

struct Capture;
impl log::Log for Capture {
    fn enabled(&self, _: &log::Metadata) -> bool { true }
    fn log(&self, r: &log::Record) { RECORDS.lock().unwrap().push(r.args().to_string()); }
    fn flush(&self) {}
}

/// All log lines so far; the first call installs the capture.
fn logs() -> Vec<String> {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        log::set_logger(&Capture).unwrap();
        log::set_max_level(log::LevelFilter::Trace);
    });
    RECORDS.lock().unwrap().clone()
}

const PSK: &str = "QZ7XKP2MVA4TR9WBC3HD";

fn ap() -> Ap {
    Ap {
        ip: "10.77.0.1".into(),
        port: 5277,
        ssid: "OneAuto-1a2b".into(),
        psk: PSK.into(),
        bssid: "DC:A6:32:01:1A:2B".into(),
        freq_mhz: 5180,
    }
}

/// The (id, body) of every frame sent.
fn sent(out: &[WppOut]) -> Vec<(u16, Vec<u8>)> {
    let mut r = WppReader::default();
    for o in out {
        if let WppOut::Send(b) = o {
            r.push(b);
        }
    }
    let mut frames = Vec::new();
    while let Some(f) = r.next().unwrap() {
        frames.push(f);
    }
    frames
}

fn ids(out: &[WppOut]) -> Vec<u16> { sent(out).into_iter().map(|(id, _)| id).collect() }

fn version_response() -> Vec<u8> {
    pb::WifiVersionResponse { major: Some(6), minor: Some(0), device_serial: Some("R5CT".into()), ..Default::default() }.encode_to_vec()
}

fn msg(w: &mut Wpp, id: u16, body: &[u8]) -> Vec<WppOut> { w.step(WppIn::Message(id, body)) }

/// A machine that has sent StartRequest, at t0.
fn serving(t0: Instant) -> Wpp {
    let mut w = Wpp::new(t0);
    w.step(WppIn::ApReady(ap()));
    w.step(WppIn::Started);
    let out = msg(&mut w, WPP_VERSION_RESPONSE, &version_response());
    assert_eq!(ids(&out), [WPP_START_REQUEST]);
    w
}

fn connect_status(status: i32) -> Vec<u8> { pb::WifiConnectStatus { status: Some(status), error_message_hint: None }.encode_to_vec() }

#[test]
fn frame_len_counts_body_only() {
    assert_eq!(frame(WPP_PING_RESPONSE, &[0xaa, 0xbb, 0xcc]), [0, 3, 0, 9, 0xaa, 0xbb, 0xcc]);
    assert_eq!(frame(WPP_INFO_REQUEST, &[]), [0, 0, 0, 2]);
}

#[test]
fn reader_splits_two_frames_and_waits_for_partial() {
    let mut bytes = frame(8, b"ab");
    bytes.extend(frame(2, b""));
    bytes.extend(&frame(5, b"xyz")[..5]);
    let mut r = WppReader::default();
    r.push(&bytes);
    assert_eq!(r.next().unwrap(), Some((8, b"ab".to_vec())));
    assert_eq!(r.next().unwrap(), Some((2, vec![])));
    assert_eq!(r.next().unwrap(), None);
    r.push(b"yz");
    assert_eq!(r.next().unwrap(), Some((5, b"xyz".to_vec())));
    assert_eq!(r.next().unwrap(), None);
}

#[test]
fn wpp_reader_rejects_len_over_4096() {
    let mut r = WppReader::default();
    r.push(&frame(3, &[0; WPP_MAX_LEN]));
    assert_eq!(r.next().unwrap().map(|(id, b)| (id, b.len())), Some((3, WPP_MAX_LEN)));
    r.push(&[0x10, 0x01, 0, 3]); // len 4097, header only: rejected before the body arrives
    assert_eq!(r.next(), Err(WppError::TooLong(4097)));
}

#[test]
fn wpp_random_bytes_never_panic() {
    let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut rnd = move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    let t0 = Instant::now();
    for _ in 0..10_000 {
        let n = (rnd() % 64) as usize;
        let mut buf: Vec<u8> = (0..n).map(|_| rnd() as u8).collect();
        // Small lens and ids often, so bodies reach the decoders.
        if n >= 4 && rnd() % 2 == 0 {
            buf[0] = 0;
            buf[1] %= 40;
            buf[2] = 0;
            buf[3] %= 12;
        }
        let mut w = serving(t0);
        let mut r = WppReader::default();
        for chunk in buf.chunks(1 + (rnd() % 7) as usize) {
            r.push(chunk);
            while let Ok(Some((id, body))) = r.next() {
                w.step(WppIn::Message(id, &body));
            }
        }
    }
}

#[test]
fn version_request_first() {
    let mut w = Wpp::new(Instant::now());
    w.step(WppIn::ApReady(ap()));
    let out = w.step(WppIn::Started);
    // major 6, minor 0, channel 36's 5180 MHz in field 4 (m5-protocol 4).
    assert_eq!(out, [WppOut::Send(vec![0x00, 0x07, 0x00, 0x04, 0x08, 0x06, 0x10, 0x00, 0x20, 0xbc, 0x28])]);
}

/// Hardware run 2: VersionRequest went out at once, then StartRequest waited 10 s for the AP, and the phone, which expects
/// StartRequest right after its VersionResponse, gave up. Now nothing goes out until the AP is up, then the exchange runs
/// straight through, on the AP's own channel.
#[test]
fn version_request_waits_for_ap_ready() {
    let t0 = Instant::now();
    let mut w = Wpp::new(t0);
    assert!(w.step(WppIn::Started).is_empty(), "nothing before the AP is up");
    assert!(w.step(WppIn::Tick(t0 + Duration::from_secs(5))).is_empty());
    let ap = Ap { freq_mhz: 5200, ..ap() };
    let frames = sent(&w.step(WppIn::ApReady(ap)));
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].0, WPP_VERSION_REQUEST);
    let req = pb::WifiVersionRequest::decode(&frames[0].1[..]).unwrap();
    assert_eq!(req.supported_channel_frequencies_mhz, [5200], "the AP's own frequency");
    let frames = sent(&msg(&mut w, WPP_VERSION_RESPONSE, &version_response()));
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].0, WPP_START_REQUEST, "StartRequest right after the VersionResponse");
    let req = pb::WifiStartRequest::decode(&frames[0].1[..]).unwrap();
    assert_eq!((req.ip_address.as_deref(), req.port, req.reason), (Some("10.77.0.1"), Some(5277), None));
}

#[test]
fn ap_wait_10s_ends_with_nothing_sent() {
    let t0 = Instant::now();
    let mut w = Wpp::new(t0);
    assert!(w.step(WppIn::Started).is_empty());
    assert!(w.step(WppIn::Tick(t0 + Duration::from_millis(9_999))).is_empty());
    let out = w.step(WppIn::Tick(t0 + Duration::from_secs(10)));
    assert!(matches!(out.as_slice(), [WppOut::Failed(_), WppOut::Done]), "{out:?}");
    assert!(w.step(WppIn::ApReady(ap())).is_empty());
}

#[test]
fn info_response_only_after_start_request() {
    logs();
    let mut w = Wpp::new(Instant::now());
    w.step(WppIn::ApReady(ap()));
    w.step(WppIn::Started);
    assert!(msg(&mut w, WPP_INFO_REQUEST, &[]).is_empty());
    assert!(logs().iter().any(|l| l.contains("InfoRequest before StartRequest")));
    assert_eq!(ids(&msg(&mut w, WPP_VERSION_RESPONSE, &version_response())), [WPP_START_REQUEST]);
    assert_eq!(ids(&msg(&mut w, WPP_INFO_REQUEST, &[])), [WPP_INFO_RESPONSE]);
}

#[test]
fn info_response_carries_lowercase_bssid_mode_8_type_0() {
    let mut w = serving(Instant::now());
    let frames = sent(&msg(&mut w, WPP_INFO_REQUEST, &[]));
    assert_eq!(frames[0].0, WPP_INFO_RESPONSE);
    let r = pb::WifiInfoResponse::decode(&frames[0].1[..]).unwrap();
    assert_eq!(r.ssid.as_deref(), Some("OneAuto-1a2b"));
    assert_eq!(r.password.as_deref(), Some(PSK));
    assert_eq!(r.bssid.as_deref(), Some("dc:a6:32:01:1a:2b"));
    assert_eq!((r.security_mode, r.access_point_type), (Some(8), Some(0)));
}

#[test]
fn ping_echoed_with_body() {
    let mut w = serving(Instant::now());
    assert_eq!(msg(&mut w, WPP_PING_REQUEST, &[1, 2, 3]), [WppOut::Send(frame(WPP_PING_RESPONSE, &[1, 2, 3]))]);
}

#[test]
fn connect_status_0_is_joined() {
    let mut w = serving(Instant::now());
    assert_eq!(msg(&mut w, WPP_CONNECT_STATUS, &connect_status(0)), [WppOut::Joined]);
}

#[test]
fn connect_status_negative_named() {
    logs();
    let mut w = serving(Instant::now());
    let out = msg(&mut w, WPP_CONNECT_STATUS, &connect_status(-3));
    assert!(!out.contains(&WppOut::Joined) && !out.contains(&WppOut::Done), "{out:?}");
    assert!(logs().iter().any(|l| l.contains("incorrect credentials")));
    assert_eq!(status_name(-11), Some("network unavailable"));
    assert_eq!(status_name(-42), None);
}

#[test]
fn rejection_ends() {
    let mut w = serving(Instant::now());
    let out = msg(&mut w, WPP_CONNECTION_REJECTION, &[]);
    assert!(matches!(out.as_slice(), [WppOut::Failed(_), WppOut::Done]), "{out:?}");
    assert!(msg(&mut w, WPP_PING_REQUEST, &[]).is_empty());
}

#[test]
fn version_timeout_10s() {
    let t0 = Instant::now();
    let mut w = Wpp::new(t0);
    w.step(WppIn::ApReady(ap()));
    w.step(WppIn::Started);
    assert!(w.step(WppIn::Tick(t0 + Duration::from_millis(9_999))).is_empty());
    let out = w.step(WppIn::Tick(t0 + Duration::from_secs(10)));
    assert!(matches!(out.as_slice(), [WppOut::Failed(_), WppOut::Done]), "{out:?}");
}

#[test]
fn silence_30s_ends() {
    let t0 = Instant::now();
    let mut w = serving(t0);
    w.step(WppIn::Session(true)); // the phone came over Wi-Fi: no join wait
    w.step(WppIn::Tick(t0 + Duration::from_secs(20)));
    msg(&mut w, WPP_PING_REQUEST, &[]);
    assert!(w.step(WppIn::Tick(t0 + Duration::from_secs(49))).is_empty());
    assert_eq!(w.step(WppIn::Tick(t0 + Duration::from_secs(50))).last(), Some(&WppOut::Done));
}

#[test]
fn no_start_request_while_wired() {
    let mut w = Wpp::new(Instant::now());
    w.step(WppIn::ApReady(ap()));
    w.step(WppIn::Wired(true));
    w.step(WppIn::Started);
    let out = msg(&mut w, WPP_VERSION_RESPONSE, &version_response());
    assert!(ids(&out).is_empty(), "{out:?}");
    assert_eq!(out.last(), Some(&WppOut::Done));
}

#[test]
fn psk_never_logged() {
    logs();
    let mut w = serving(Instant::now());
    msg(&mut w, WPP_INFO_REQUEST, &[]);
    msg(&mut w, WPP_INFO_REQUEST, &[0xff]);
    msg(&mut w, WPP_CONNECT_STATUS, &connect_status(-3));
    msg(&mut w, WPP_CONNECT_STATUS, &connect_status(0));
    msg(&mut w, WPP_CONNECTION_REJECTION, &[]);
    let lines = logs();
    assert!(!lines.is_empty());
    assert!(lines.iter().all(|l| !l.contains(PSK)), "{lines:?}");
}

#[test]
fn connect_status_before_start_request_not_joined() {
    let mut w = Wpp::new(Instant::now());
    w.step(WppIn::Started);
    assert!(msg(&mut w, WPP_CONNECT_STATUS, &connect_status(0)).is_empty());
}

/// The maintainer's Pi (round 2): after a wireless session ended, the phone kept its Android Auto link open, pinging, with no
/// session; the link counted as alive, so no fresh page came and no StartRequest, ever ("connected" on Bluetooth
/// only). The link now closes when the session that followed its StartRequest ends, so the phone starts afresh.
#[test]
fn the_link_closes_when_its_session_ends() {
    logs(); // the capture, before the line
    let t0 = Instant::now();
    let mut w = serving(t0);
    assert!(w.step(WppIn::Session(false)).is_empty(), "no session yet: the phone is joining");
    assert!(w.step(WppIn::Session(true)).is_empty());
    for s in [20, 40, 60] {
        assert!(w.step(WppIn::Tick(t0 + Duration::from_secs(s))).is_empty());
        msg(&mut w, WPP_PING_REQUEST, &[]); // the phone pings on: the link stays open
        assert!(w.step(WppIn::Session(true)).is_empty(), "the session runs: the link stays");
    }
    assert_eq!(w.step(WppIn::Session(false)).last(), Some(&WppOut::Done), "the session ended: the link closes");
    assert!(logs().iter().any(|l| l.contains("session over Wi-Fi ended")));
}

/// StartRequest sent, the phone pinging but never coming over Wi-Fi: after 30 s the link fails, with its reason.
#[test]
fn no_session_within_30s_of_start_request_fails() {
    let t0 = Instant::now();
    let mut w = serving(t0);
    for s in [10, 20, 29] {
        w.step(WppIn::Tick(t0 + Duration::from_secs(s)));
        msg(&mut w, WPP_PING_REQUEST, &[]);
        assert!(w.step(WppIn::Session(false)).is_empty(), "{s} s");
    }
    w.step(WppIn::Tick(t0 + Duration::from_secs(30)));
    let out = w.step(WppIn::Session(false));
    assert!(matches!(&out[..], [WppOut::Failed(r), WppOut::Done] if r.contains("Wi-Fi")), "{out:?}");
}

/// A phone on the cable while the wireless link serves: the link closes (no wireless beside a cable session).
#[test]
fn the_link_closes_when_the_cable_takes_over() {
    let t0 = Instant::now();
    let mut w = serving(t0);
    w.step(WppIn::Session(true));
    assert_eq!(w.step(WppIn::Wired(true)).last(), Some(&WppOut::Done));
}
