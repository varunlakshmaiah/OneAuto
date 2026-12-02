// SPDX-License-Identifier: GPL-3.0-or-later
//! Bounded random-input ("fuzz") tests over every parser that takes outside data: the phone's frames and their
//! reassembly, its TLS records and the channels' protobufs, WPP and HFP from the Bluetooth link, the settings file,
//! the certificate loader and the H.264 the phone sends. They run in normal CI: each test is a fixed number of
//! seeded cases (a failure prints its seed and replays), and checks three things on each:
//! - no panic;
//! - bounded memory: a counting allocator measures the peak each call allocates, against a bound on its input;
//! - no infinite loop: every loop the test drives has an iteration cap, and the whole test runs under a hang detector.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use aa_channels::{CH_BLUETOOTH, CH_INPUT, CH_MEDIA_AUDIO, CH_MEDIA_STATUS, CH_MIC, CH_NAV, CH_SENSOR, CH_SPEECH_AUDIO, CH_SYSTEM_AUDIO, CH_VIDEO, HeadUnitConfig, handlers};
use aa_proto::ids::*;
use aa_proto::pb;
use aa_session::frame::{FLAG_CONTROL, FLAG_ENCRYPTED, FLAG_FIRST, FLAG_LAST, Frame, MAX_MESSAGE, decode};
use aa_session::message::{Message, Reassembler};
use aa_session::reader::FrameReader;
use aa_session::session::{Event, HeadUnitInfo, Session};
use aa_session::tls::TlsClient;
use aa_session::version::parse_version_response;
use aa_wireless::hfp::{HFP_MAX_LINE, Hf, LineReader};
use aa_wireless::wpp::{Ap, WPP_MAX_LEN, Wpp, WppIn, WppOut, WppReader, frame};
use oneauto::settings::{self, AUDIO_OUTS, TIERS};
use oneauto::video::gop::{self, GopCache};
use prost::Message as _;

// ---- the harness ---------------------------------------------------------------------------------------------------

/// Counts the bytes each thread has allocated now, and its peak, so a test can bound what one call allocates.
struct Counting;

thread_local! {
    static NOW: Cell<usize> = const { Cell::new(0) };
    static PEAK: Cell<usize> = const { Cell::new(0) };
}

fn grew(n: usize) {
    let _ = NOW.try_with(|now| {
        let v = now.get() + n;
        now.set(v);
        let _ = PEAK.try_with(|p| p.set(p.get().max(v)));
    });
}

fn shrank(n: usize) {
    let _ = NOW.try_with(|now| now.set(now.get().saturating_sub(n)));
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(l) };
        if !p.is_null() {
            grew(l.size());
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) };
        shrank(l.size());
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, new: usize) -> *mut u8 {
        let q = unsafe { System.realloc(p, l, new) };
        if !q.is_null() {
            grew(new); // the new block before the old one goes: a moving realloc holds both
            shrank(l.size());
        }
        q
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;

/// `f`'s result, and the most it had allocated at once (bytes still held from before the call not counted).
fn peak<R>(f: impl FnOnce() -> R) -> (R, usize) {
    let base = NOW.with(Cell::get);
    PEAK.with(|p| p.set(base));
    let r = f();
    (r, PEAK.with(Cell::get) - base)
}

/// The memory bound every parser here must keep: a fixed multiple of what it was given, plus a constant.
fn within(peak: usize, input: usize, factor: usize, what: &str) {
    let bound = factor * input + (1 << 20);
    assert!(peak <= bound, "{what}: {peak} bytes allocated for {input} bytes of input (bound {bound})");
}

/// Runs `f` on its own thread and fails if it hasn't finished within a minute: an infinite loop fails the test
/// instead of hanging CI. A panic in `f` is passed on as it is.
fn bounded(f: impl FnOnce() + Send + 'static) {
    within_time(Duration::from_secs(60), f)
}

fn within_time(hang: Duration, f: impl FnOnce() + Send + 'static) {
    let (tx, rx) = mpsc::channel();
    let t = std::thread::spawn(move || {
        f();
        let _ = tx.send(());
    });
    match rx.recv_timeout(hang) {
        Ok(()) => t.join().unwrap(),
        Err(RecvTimeoutError::Disconnected) => std::panic::resume_unwind(t.join().unwrap_err()),
        Err(RecvTimeoutError::Timeout) => panic!("no result within {hang:?}: an infinite loop"),
    }
}

/// The harness itself: the allocator sees an allocation, and the hang detector a loop that never ends.
#[test]
fn harness_measures_memory_and_catches_a_hang() {
    let (v, mem) = peak(|| vec![1u8; 3 << 20]);
    assert!(mem >= 3 << 20 && v.len() == 3 << 20, "{mem}");
    let hung = std::panic::catch_unwind(|| within_time(Duration::from_millis(100), || loop {
        std::thread::sleep(Duration::from_millis(10));
    }));
    assert!(hung.is_err());
}

/// xorshift64*: seeded, so a failing case replays. A `Cell`, so one call's arguments may draw from it too.
struct Rng(Cell<u64>);

impl Rng {
    fn new(seed: u64) -> Self {
        Rng(Cell::new(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1))
    }
    fn next(&self) -> u64 {
        let mut x = self.0.get();
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0.set(x);
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
    fn one_in(&self, n: usize) -> bool {
        self.below(n) == 0
    }
    fn bytes(&self, n: usize) -> Vec<u8> {
        (0..n).map(|_| self.next() as u8).collect()
    }
    fn pick<T: Copy>(&self, xs: &[T]) -> T {
        xs[self.below(xs.len())]
    }
}

fn varint(mut v: u64, out: &mut Vec<u8>) {
    while v >= 0x80 {
        out.push(v as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// A protobuf-shaped body: fields 1 to 16 of every wire type, nested messages, packed runs, strings with control
/// characters, and now and then a broken tag, a length past the end or a cut.
fn proto(r: &Rng, depth: u32, out: &mut Vec<u8>) {
    for _ in 0..r.below(8) {
        let field = 1 + r.below(16) as u64;
        match r.below(if depth < 4 { 7 } else { 5 }) {
            0 => {
                varint(field << 3, out);
                let v = match r.below(4) {
                    0 => r.below(4) as u64,
                    1 => u64::MAX - r.below(2) as u64, // negative int32s are 10-byte varints
                    _ => r.next() >> r.below(64),
                };
                varint(v, out);
            }
            1 => {
                varint(field << 3 | 5, out);
                out.extend(r.bytes(4));
            }
            2 => {
                varint(field << 3 | 1, out);
                out.extend(r.bytes(8));
            }
            3 => {
                varint(field << 3 | 2, out);
                let s: Vec<u8> = (0..r.below(48)).map(|_| if r.one_in(3) { r.below(32) as u8 } else { r.pick(b"aZ09 :.\xc3\xa9") }).collect();
                varint(s.len() as u64, out);
                out.extend(s);
            }
            4 => {
                // A packed run of varints, as BindingRequest's keycodes and AvMediaAck's receive times are.
                varint(field << 3 | 2, out);
                let n = r.below(64);
                varint(n as u64, out);
                out.extend((0..n).map(|_| r.below(128) as u8));
            }
            _ => {
                let mut inner = Vec::new();
                proto(r, depth + 1, &mut inner);
                varint(field << 3 | 2, out);
                varint(inner.len() as u64, out);
                out.extend(inner);
            }
        }
        match r.below(24) {
            0 => out.push(r.pick(&[0x03, 0x04, 0x06, 0x07, 0x0b, 0xff])), // groups and bad wire types
            1 => varint(r.next(), out),                                    // a length or tag past the end
            2 => out.truncate(r.below(out.len() + 1)),
            _ => {}
        }
    }
}

// ---- Android Auto frames and reassembly ----------------------------------------------------------------------------

/// One frame, mostly well formed: any channel and flags, a payload length that may claim more than is there.
fn wire_frame(r: &Rng) -> Vec<u8> {
    let flags = r.pick(&[FLAG_FIRST | FLAG_LAST, FLAG_FIRST, 0, FLAG_LAST, r.next() as u8]) | if r.one_in(2) { FLAG_ENCRYPTED } else { 0 } | if r.one_in(4) { FLAG_CONTROL } else { 0 };
    let len = if r.one_in(8) { r.below(65536) } else { r.below(300) };
    let mut f = vec![r.pick(&[0, 1, 3, 4, 8, 9, 12, 13, r.next() as u8]), flags];
    f.extend((len as u16).to_be_bytes());
    if flags & (FLAG_FIRST | FLAG_LAST) == FLAG_FIRST {
        let total = if r.one_in(6) { r.next() as u32 } else { r.below(4 * len + 16) as u32 };
        f.extend(total.to_be_bytes());
    }
    let have = if r.one_in(5) { r.below(len + 1) } else { len };
    f.extend(r.bytes(have));
    f
}

#[test]
fn fuzz_frames_decode_and_reader() {
    bounded(|| {
        for seed in 0..4000 {
            let r = Rng::new(seed);
            let mut stream = Vec::new();
            for _ in 0..r.below(6) {
                if r.one_in(5) {
                    stream.extend(r.bytes(r.below(12)));
                } else {
                    stream.extend(wire_frame(&r));
                }
            }
            // decode alone: never more than it was given, the frame's own bytes only.
            if let Ok(Some((f, used))) = decode(&stream) {
                assert!(used <= stream.len() && f.payload.len() + 4 <= used, "seed {seed}");
            }
            // The reader over random read sizes: each frame takes at least its 4-byte header, which bounds the loop.
            let mut reader = FrameReader::default();
            let (mut frames, mut pos) = (0, 0);
            let ((), mem) = peak(|| {
                while pos < stream.len() {
                    let n = 1 + r.below(stream.len() - pos);
                    reader.push(&stream[pos..pos + n]);
                    pos += n;
                    for _ in 0..=stream.len() / 4 {
                        match reader.next_frame() {
                            Ok(Some(_)) => frames += 1,
                            Ok(None) | Err(_) => break,
                        }
                    }
                }
            });
            assert!(frames <= stream.len() / 4, "seed {seed}: {frames} frames from {} bytes", stream.len());
            assert!(reader.buffered() <= stream.len(), "seed {seed}");
            within(mem, stream.len(), 8, &format!("FrameReader, seed {seed}"));
        }
    });
}

#[test]
fn fuzz_reassembly() {
    bounded(|| {
        for seed in 0..3000 {
            let r = Rng::new(seed);
            let mut re = Reassembler::default();
            let (mut fed, mut held_bound) = (0usize, 0usize);
            for _ in 0..r.below(40) {
                let channel = r.pick(&[0, 3, 4, 9, 255]);
                let flags = r.pick(&[FLAG_FIRST | FLAG_LAST, FLAG_FIRST, 0, FLAG_LAST]);
                // Now and then a big piece, so the 8 MiB cap is reached in a few frames.
                let len = if r.one_in(20) { 1 << 20 } else { r.below(200) };
                let frame = Frame { channel, flags, total_len: None, payload: Vec::new() };
                fed += len;
                let (got, mem) = peak(|| re.push(&frame, vec![0x5a; len]));
                within(mem, fed, 3, &format!("Reassembler, seed {seed}")); // a growing body reallocates what it holds
                match got {
                    Ok(Some(m)) => {
                        assert!(flags & FLAG_LAST != 0, "seed {seed}: a message from a frame without LAST");
                        assert!(m.body.len() <= MAX_MESSAGE as usize && m.body.len() <= fed, "seed {seed}");
                        held_bound = 0;
                    }
                    Ok(None) => held_bound += len,
                    Err(_) => assert!(held_bound + len > MAX_MESSAGE as usize || fed > MAX_MESSAGE as usize, "seed {seed}: an error under the cap"),
                }
            }
        }
    });
}

#[test]
fn fuzz_version_response() {
    for seed in 0..5000 {
        let r = Rng::new(seed);
        let mut p = r.bytes(r.below(12));
        if r.one_in(2) && p.len() >= 2 {
            p[..2].copy_from_slice(&MSG_VERSION_RESPONSE.to_be_bytes());
        }
        let v = parse_version_response(&p);
        assert!(v.is_none() || p.len() >= 8, "seed {seed}");
    }
}

// ---- TLS records and the certificate loader -----------------------------------------------------------------------

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../aa-session/tests/fixtures");

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!("{FIXTURES}/{name}")).unwrap()
}

#[test]
fn fuzz_tls_records() {
    bounded(|| {
        let (cert, key) = (fixture("headunit-v1.crt"), fixture("headunit-v1.key.txt"));
        for seed in 0..400 {
            let r = Rng::new(seed);
            let mut tls = TlsClient::from_pem(&cert, &key).unwrap();
            tls.start().unwrap();
            // Records that look like records now and then: a TLS header (handshake or app data) and a body.
            for _ in 0..1 + r.below(4) {
                let mut rec = if r.one_in(2) { vec![r.pick(&[22, 23, 21, 20]), 3, r.pick(&[1, 3, 4]), 0, 0] } else { Vec::new() };
                let body = r.bytes(r.below(600));
                if rec.len() == 5 {
                    rec[3..5].copy_from_slice(&(body.len() as u16).to_be_bytes());
                }
                rec.extend(body);
                let n = rec.len();
                let (res, mem) = peak(|| if r.one_in(2) { tls.on_handshake(&rec) } else { tls.decrypt(&rec) });
                within(mem, n, 8, &format!("TLS, seed {seed}"));
                if res.is_err() {
                    break;
                }
            }
        }
    });
}

/// PEM armour round random base64, a fixture with one byte changed or cut, or plain noise.
fn pem_like(r: &Rng, real: &[u8]) -> Vec<u8> {
    match r.below(4) {
        0 => r.bytes(r.below(2000)),
        1 => {
            let label = r.pick(&["CERTIFICATE", "PRIVATE KEY", "RSA PRIVATE KEY", "EC PRIVATE KEY", "X"]);
            let b64: String = (0..r.below(1200)).map(|_| r.pick(b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/=\n") as char).collect();
            format!("-----BEGIN {label}-----\n{b64}\n-----END {label}-----\n").into_bytes()
        }
        2 => {
            let mut m = real.to_vec();
            for _ in 0..1 + r.below(4) {
                let i = r.below(m.len());
                m[i] = r.next() as u8;
            }
            m
        }
        _ => real[..r.below(real.len())].to_vec(),
    }
}

#[test]
fn fuzz_certificate_loader() {
    bounded(|| {
        let (cert, key) = (fixture("headunit-v1.crt"), fixture("headunit-v1.key.txt"));
        for seed in 0..400 {
            let r = Rng::new(seed);
            let c = if r.one_in(3) { cert.clone() } else { pem_like(&r, &cert) };
            let k = if r.one_in(3) { key.clone() } else { pem_like(&r, &key) };
            let (_, mem) = peak(|| TlsClient::from_pem(&c, &k).map(drop));
            within(mem, c.len() + k.len(), 64, &format!("from_pem, seed {seed}"));
        }
    });
}

// ---- the channels' protobufs ---------------------------------------------------------------------------------------

/// Every channel a session offers, with the ids each one handles, and some it doesn't.
const CHANNEL_IDS: [(u8, &[u16]); 11] = [
    (0, &[MSG_SERVICE_DISCOVERY_REQUEST, MSG_PING_REQUEST, MSG_PING_RESPONSE, MSG_AUDIO_FOCUS_REQUEST, MSG_VOICE_SESSION_NOTIFICATION, MSG_NAV_FOCUS_REQUEST, MSG_SHUTDOWN_REQUEST, MSG_CHANNEL_OPEN_REQUEST, MSG_BATTERY_STATUS]),
    (CH_SENSOR, &[MSG_SENSOR_START_REQUEST, MSG_CHANNEL_OPEN_REQUEST]),
    (CH_VIDEO, &[MSG_AV_SETUP_REQUEST, MSG_AV_START_INDICATION, MSG_AV_STOP_INDICATION, MSG_AV_MEDIA_WITH_TIMESTAMP, MSG_AV_MEDIA, MSG_VIDEO_FOCUS_REQUEST]),
    (CH_MEDIA_AUDIO, &[MSG_AV_SETUP_REQUEST, MSG_AV_START_INDICATION, MSG_AV_STOP_INDICATION, MSG_AV_MEDIA_WITH_TIMESTAMP, MSG_AV_MEDIA]),
    (CH_SPEECH_AUDIO, &[MSG_AV_MEDIA_WITH_TIMESTAMP, MSG_AV_START_INDICATION]),
    (CH_SYSTEM_AUDIO, &[MSG_AV_MEDIA, MSG_AV_STOP_INDICATION]),
    (CH_INPUT, &[MSG_INPUT_BINDING_REQUEST, MSG_INPUT_FEEDBACK]),
    (CH_MIC, &[MSG_AV_SETUP_REQUEST, MSG_AV_INPUT_OPEN_REQUEST, MSG_AV_STOP_INDICATION, MSG_AV_MEDIA_ACK]),
    (CH_BLUETOOTH, &[MSG_BT_PAIRING_REQUEST]),
    (CH_NAV, &[MSG_NAV_START, MSG_NAV_STOP, MSG_NAV_STATUS, MSG_NAV_NEXT_TURN, MSG_NAV_NEXT_TURN_DISTANCE, MSG_NAV_STATE, MSG_NAV_CURRENT_POSITION]),
    (CH_MEDIA_STATUS, &[MSG_MEDIA_STATUS, MSG_MEDIA_INPUT, MSG_MEDIA_METADATA]),
];

/// The longest log line one message may make: the session logs every `Info` (m1.rs), to the ring and to the data partition. Two
/// 64-byte phone strings, Debug-escaped (up to 10 bytes a character), fit.
const MAX_INFO: usize = 2048;

fn session() -> Session {
    let cfg = HeadUnitConfig { bt_address: Some("DC:A6:32:01:1A:2B".into()), phone_major: 4, ..Default::default() };
    Session::new(HeadUnitInfo::default(), handlers(&cfg))
}

/// One message through the session, with the checks every message gets.
fn dispatch(s: &mut Session, m: &Message, what: &str) {
    let ((replies, events), mem) = peak(|| s.on_message(m));
    within(mem, m.body.len(), 32, what);
    for reply in &replies {
        assert!(reply.body.len() <= 64 << 10, "{what}: a {}-byte reply", reply.body.len());
    }
    for e in &events {
        match e {
            Event::Info(line) => assert!(line.len() <= MAX_INFO, "{what}: a {}-byte log line: {:.120}...", line.len(), line),
            Event::VideoFrame { data, .. } | Event::VideoConfig(data) => assert!(data.len() <= m.body.len(), "{what}"),
            Event::AudioData { pcm, .. } => assert!(pcm.len() <= m.body.len() && pcm.len() % 2 == 0, "{what}"),
            Event::NavStatus(u) => {
                let road = u.next_turn.as_ref().map_or(0, |t| t.road.len());
                assert!(road <= 256, "{what}: a {road}-byte road name");
                let state = u.state.as_ref().map_or(0, |s| s.road.as_ref().map_or(0, String::len).max(s.destination.as_ref().map_or(0, String::len)));
                let position = u.position.as_ref().map_or(0, |p| p.display_distance.as_ref().map_or(0, String::len).max(p.eta.as_ref().map_or(0, String::len)));
                assert!(state <= 256 && position <= 256, "{what}: a {state}/{position}-byte route string");
                // Home's next-turn card from it: never a panic, and no string longer than the phone's.
                let card = oneauto::ui::nav_view(u);
                assert!(card.distance.len() <= 260 && card.road.len() <= 256, "{what}: {card:?}");
            }
            Event::MediaStatus(u) => {
                let song = u.track.as_ref().and_then(|t| t.song.as_ref()).map_or(0, String::len);
                assert!(song <= 256, "{what}: a {song}-byte song title");
            }
            _ => {}
        }
    }
}

#[test]
fn fuzz_channel_protobufs() {
    bounded(|| {
        for seed in 0..6000 {
            let r = Rng::new(seed);
            let mut s = session();
            for _ in 0..1 + r.below(8) {
                let (channel, ids) = CHANNEL_IDS[r.below(CHANNEL_IDS.len())];
                let channel = if r.one_in(30) { r.next() as u8 } else { channel };
                let id = if r.one_in(10) { r.next() as u16 } else { r.pick(ids) };
                let mut body = Vec::new();
                proto(&r, 0, &mut body);
                if r.one_in(10) {
                    body = r.bytes(r.below(64));
                }
                let m = if r.one_in(40) {
                    Message { channel, encrypted: true, control: false, body: r.bytes(r.below(2)) } // too short for an id
                } else {
                    Message::new(channel, true, r.one_in(4), id, &body)
                };
                dispatch(&mut s, &m, &format!("seed {seed}, ch {channel} id {id:#06x}"));
            }
        }
    });
}

/// One big field per message: what a phone could send to make a log line, or a decode, grow with the message.
#[test]
fn fuzz_channel_protobufs_big_fields() {
    bounded(|| {
        const BIG: usize = 256 << 10;
        let mut s = session();
        for (channel, ids) in CHANNEL_IDS {
            for &id in ids {
                for field in 1..=8u64 {
                    // A string of control characters (Debug writes each as \u{1}) and a packed run of 1-byte varints.
                    for fill in [0x01u8, 0x7f] {
                        let mut body = Vec::new();
                        varint(field << 3 | 2, &mut body);
                        varint(BIG as u64, &mut body);
                        body.resize(body.len() + BIG, fill);
                        let m = Message::new(channel, true, false, id, &body);
                        dispatch(&mut s, &m, &format!("ch {channel} id {id:#06x} field {field}, {BIG} bytes of {fill:#04x}"));
                    }
                }
            }
        }
    });
}

/// Real messages, each with a few bytes changed: closer to what a buggy phone sends than noise is.
#[test]
fn fuzz_channel_protobufs_mutated() {
    let real: Vec<(u8, u16, Vec<u8>)> = vec![
        (0, MSG_SERVICE_DISCOVERY_REQUEST, pb::ServiceDiscoveryRequest { head_unit_label: Some("car".into()), phone_make_and_model: Some("Pixel 9".into()) }.encode_to_vec()),
        (0, MSG_AUDIO_FOCUS_REQUEST, pb::AudioFocusRequest { request_type: 3 }.encode_to_vec()),
        (CH_INPUT, MSG_INPUT_BINDING_REQUEST, pb::BindingRequest { keycodes: vec![3, 4, 19, 20, 84, 65536] }.encode_to_vec()),
        (CH_MIC, MSG_AV_MEDIA_ACK, pb::AvMediaAck { session_id: 1, value: Some(1), receive_times_ns: vec![1, 2, u64::MAX] }.encode_to_vec()),
        (CH_MIC, MSG_AV_INPUT_OPEN_REQUEST, pb::AvInputOpenRequest { open: true, ..Default::default() }.encode_to_vec()),
        (CH_VIDEO, MSG_VIDEO_FOCUS_REQUEST, pb::VideoFocusRequest { mode: Some(2), reason: Some(1) }.encode_to_vec()),
        (CH_MEDIA_STATUS, MSG_MEDIA_METADATA, pb::MediaMetadata { song: Some("S".into()), album_art: Some(vec![0x89; 300]), ..Default::default() }.encode_to_vec()),
        (CH_BLUETOOTH, MSG_BT_PAIRING_REQUEST, pb::BluetoothPairingRequest { phone_address: "00:11:22:33:44:55".into(), method: 2 }.encode_to_vec()),
    ];
    bounded(move || {
        for seed in 0..4000 {
            let r = Rng::new(seed);
            let (channel, id, msg) = &real[r.below(real.len())];
            let mut body = msg.clone();
            for _ in 0..1 + r.below(3) {
                match r.below(3) {
                    0 if !body.is_empty() => {
                        let i = r.below(body.len());
                        body[i] = r.next() as u8;
                    }
                    1 => body.insert(r.below(body.len() + 1), r.next() as u8),
                    _ => body.truncate(r.below(body.len() + 1)),
                }
            }
            dispatch(&mut session(), &Message::new(*channel, true, false, *id, &body), &format!("seed {seed}, mutated {id:#06x}"));
        }
    });
}

// ---- WPP and HFP ---------------------------------------------------------------------------------------------------

const PSK: &str = "QZ7XKP2MVA4TR9WBC3HD";

fn ap() -> Ap {
    Ap { ip: "10.77.0.1".into(), port: 5277, ssid: "OneAuto-1a2b".into(), psk: PSK.into(), bssid: "DC:A6:32:01:1A:2B".into(), freq_mhz: 5180 }
}

/// A body for a WPP id: a real message with random values, noise, or nothing.
fn wpp_body(r: &Rng, id: u16) -> Vec<u8> {
    let status = Some(r.pick(&[0, 0, -3, -12, i32::MIN, r.next() as i32]));
    let text = |r: &Rng| -> String { (0..r.below(40)).map(|_| r.pick(b"Pixel \x01\xc2\xa9z") as char).collect() };
    match (id, r.below(4)) {
        (WPP_VERSION_RESPONSE, 0 | 1) => pb::WifiVersionResponse { major: Some(r.below(10) as i32), minor: Some(0), device_serial: Some(text(r)), status, ..Default::default() }.encode_to_vec(),
        (WPP_CONNECT_STATUS, 0 | 1) => pb::WifiConnectStatus { status, error_message_hint: Some(text(r)) }.encode_to_vec(),
        (WPP_START_RESPONSE, 0 | 1) => pb::WifiStartResponse { status, ..Default::default() }.encode_to_vec(),
        (_, 2) => {
            let mut b = Vec::new();
            proto(r, 0, &mut b);
            b
        }
        _ => r.bytes(r.below(32)),
    }
}

/// What the head unit has sent over WPP so far, from its output.
fn sent_frames(out: &[WppOut]) -> Vec<(u16, Vec<u8>)> {
    let mut frames = Vec::new();
    for o in out {
        if let WppOut::Send(b) = o {
            let mut rd = WppReader::default();
            rd.push(b);
            let f = rd.next().unwrap().expect("every Send is one whole frame");
            assert!(f.1.len() <= WPP_MAX_LEN && rd.next().unwrap().is_none(), "a Send of more than one frame");
            frames.push(f);
        }
    }
    frames
}

/// The state machine driven through every input in random order, with the phone's messages framed and split as a
/// Bluetooth socket splits them. The passphrase leaves only in an InfoResponse, only after the StartRequest.
#[test]
fn fuzz_wpp_state_machine() {
    bounded(|| {
        const IDS: [u16; 11] = [WPP_START_REQUEST, WPP_INFO_REQUEST, WPP_INFO_RESPONSE, WPP_VERSION_REQUEST, WPP_VERSION_RESPONSE, WPP_CONNECT_STATUS, WPP_START_RESPONSE, WPP_PING_REQUEST, WPP_PING_RESPONSE, WPP_CONNECTION_REJECTION, WPP_SETUP_INFO];
        for seed in 0..4000 {
            let r = Rng::new(seed);
            let t0 = Instant::now();
            let (mut w, mut now) = (Wpp::new(t0), t0);
            let (mut reader, mut started, mut done, mut ap_known) = (WppReader::default(), false, false, false);
            for _ in 0..r.below(30) {
                let mut out = Vec::new();
                match r.below(6) {
                    0 => out = w.step(WppIn::Started),
                    1 => {
                        ap_known = true;
                        out = w.step(WppIn::ApReady(ap()));
                    }
                    2 => out = w.step(WppIn::Wired(r.one_in(4))),
                    3 => {
                        now += Duration::from_millis(r.pick(&[0, 100, 5_000, 11_000, 31_000]));
                        out = w.step(WppIn::Tick(now));
                    }
                    _ => {
                        // The phone's bytes: whole frames, cut frames, or a too-long len.
                        let id = if r.one_in(8) { r.next() as u16 } else { r.pick(&IDS) };
                        let mut bytes = frame(id, &wpp_body(&r, id));
                        if r.one_in(15) {
                            bytes[..2].copy_from_slice(&((WPP_MAX_LEN + 1 + r.below(60000)) as u16).to_be_bytes());
                        }
                        reader.push(&bytes[..bytes.len() - r.below(if r.one_in(5) { bytes.len() + 1 } else { 1 })]);
                        for _ in 0..8 {
                            match reader.next() {
                                Ok(Some((id, body))) => {
                                    let o = w.step(WppIn::Message(id, &body));
                                    if id == WPP_PING_REQUEST && !done {
                                        assert_eq!(sent_frames(&o), [(WPP_PING_RESPONSE, body.clone())], "seed {seed}: a ping is echoed");
                                    }
                                    out.extend(o);
                                }
                                Ok(None) => break,
                                Err(_) => {
                                    reader = WppReader::default(); // the run loop drops the link here
                                    break;
                                }
                            }
                        }
                    }
                }
                if done {
                    assert!(out.is_empty(), "seed {seed}: output after Done: {out:?}");
                }
                for (id, body) in sent_frames(&out) {
                    started |= id == WPP_START_REQUEST;
                    let leaks = body.windows(PSK.len()).any(|x| x == PSK.as_bytes());
                    assert!(!leaks || id == WPP_INFO_RESPONSE, "seed {seed}: the passphrase in a {id} frame");
                    if id == WPP_INFO_RESPONSE {
                        assert!(started && ap_known, "seed {seed}: an InfoResponse before the StartRequest");
                    }
                }
                done |= out.iter().any(|o| *o == WppOut::Done);
            }
        }
    });
}

/// What the HF ever sends without a user's command: the SLC's own commands, the ones after it (M5b, CVSD only), a codec
/// confirmation, and its answers to the AG's.
const HF_SENDS: [&str; 13] = [
    "AT+CIND=?\r", "AT+CIND?\r", "AT+CMER=3,0,0,1\r", "AT+CLIP=1\r", "AT+VGS=15\r", "AT+VGM=15\r", "AT+CLCC\r", "AT+BCS=1\r", "AT+BAC=1\r",
    "\r\n+BRSF: 52\r\n", "\r\n+CHLD: (0)\r\n", "\r\nOK\r\n", "\r\nERROR\r\n",
];

/// The AG's side of an SLC: its replies, its own commands, unsolicited results and noise, split anywhere.
#[test]
fn fuzz_hfp_slc() {
    bounded(|| {
        const LINES: [&str; 16] = ["OK", "ERROR", "+BRSF: 871", "+CIND: (\"service\",(0,1))", "+CIND: 1,0", "AT+BRSF=1023", "AT+CHLD=?", "AT+BAC=1,2", "RING", "+CIEV: 2,1", " OK ", "AT", "ATD123;", "+CME ERROR: 3", "+BCS: 1", "+CLIP: \"123\",129"];
        for seed in 0..5000 {
            let r = Rng::new(seed);
            let mut bytes = Vec::new();
            for _ in 0..r.below(24) {
                match r.below(10) {
                    0 => bytes.extend(r.bytes(r.below(40))),
                    1 => bytes.resize(bytes.len() + r.below(2 * HFP_MAX_LINE), b'A'), // a line near or over the cap
                    _ => bytes.extend(r.pick(&LINES).as_bytes()),
                }
                bytes.extend(r.pick(&[&b"\r\n"[..], b"\r", b"\n", b"\r\r\n", b""]));
            }
            let t = std::time::Instant::now();
            let (mut slc, mut lines, mut oks, mut run) = (Hf::new(false, t), LineReader::default(), 0, 0usize);
            slc.hello();
            let mut pos = 0;
            while pos < bytes.len() {
                let n = 1 + r.below(bytes.len() - pos);
                let chunk = &bytes[pos..pos + n];
                pos += n;
                let longest = chunk.iter().fold(run, |acc, &b| match b {
                    b'\r' => 0,
                    b'\n' => acc,
                    _ => acc + 1,
                });
                let peak_run = chunk.iter().scan(run, |acc, &b| {
                    *acc = match b {
                        b'\r' => 0,
                        b'\n' => *acc,
                        _ => *acc + 1,
                    };
                    Some(*acc)
                });
                let over = peak_run.max().unwrap_or(0) > HFP_MAX_LINE;
                run = longest;
                match lines.push(chunk) {
                    Ok(ls) => {
                        assert!(!over, "seed {seed}: a line over the cap was taken");
                        for l in ls {
                            assert!(!l.is_empty() && !l.contains('\r') && l.chars().count() <= HFP_MAX_LINE, "seed {seed}: line {l:?}");
                            oks += usize::from(l.trim() == "OK");
                            for reply in slc.on_line(&l, t) {
                                assert!(HF_SENDS.contains(&reply.as_str()), "seed {seed}: sent {reply:?}");
                            }
                            assert!(!slc.established() || oks >= 4, "seed {seed}: up after {oks} OKs");
                        }
                    }
                    Err(_) => {
                        assert!(over, "seed {seed}: TooLong with no line over the cap");
                        break; // the run loop drops the link
                    }
                }
            }
        }
    });
}

// ---- the settings file ---------------------------------------------------------------------------------------------

#[test]
fn fuzz_settings_toml() {
    const KEYS: [&str; 11] = ["display_mode", "video_tier", "dpi", "volume", "night", "audio_out", "mic", "wireless", "wifi_country", "other", "dpi.x"];
    let dir = std::env::temp_dir().join(format!("oneauto-fuzz-settings-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // Each input on its own clock: a loop on any one still fails within the minute, but 1500 file writes on a loaded
    // host (build-server under four Buildroot and CI jobs took this past a minute; alone it takes half a second) don't add up.
    for seed in 0..1500 {
        let path = dir.join("settings.toml");
        bounded(move || {
            let r = Rng::new(seed);
            let mut text = String::new();
            for _ in 0..r.below(12) {
                let value = match r.below(9) {
                    0 => r.pick(&["\"auto\"", "\"1280x720\"", "\"0x0\"", "\"99999x1\"", "\"720p\"", "\"usb\"", "\"IN\"", "\"in\"", "\"\""]).to_string(),
                    1 => (r.next() as i64 >> r.below(64)).to_string(),
                    2 => r.pick(&["true", "false", "1.5", "-0", "nan", "inf", "0x10", "1979-05-27"]).to_string(),
                    3 => format!("\"{}\"", "x".repeat(r.below(600))),
                    4 => format!("[{}]", "1,".repeat(r.below(20))),
                    5 => "{ a = 1, b = [2] }".to_string(),
                    6 => format!("\"\\u{:04x}\"", r.below(0x10000)),
                    _ => String::from_utf8_lossy(&r.bytes(r.below(20))).into_owned(),
                };
                text.push_str(&format!("{} = {value}\n", r.pick(&KEYS)));
                if r.one_in(6) {
                    text.push_str(r.pick(&["[table]\n", "[[a]]\n", "# comment\n", "=\n", "\u{feff}", "\"k\" = 1\n"]));
                }
            }
            std::fs::write(&path, &text).unwrap();
            let (s, mem) = peak(|| settings::load(&path));
            within(mem, text.len(), 64, &format!("settings, seed {seed}"));
            let _ = settings::check_strict(&path);
            assert!((120..=240).contains(&s.dpi) && s.volume <= 100, "seed {seed}: {s:?}");
            assert!(TIERS.contains(&s.video_tier.as_str()) && AUDIO_OUTS.contains(&s.audio_out.as_str()), "seed {seed}: {s:?}");
            assert!(settings::valid_country(&s.wifi_country), "seed {seed}: {s:?}");
            assert!(s.display_mode == "auto" || settings::wanted_mode(&s.display_mode).is_some(), "seed {seed}: {s:?}");
            assert!(s.mic.len() <= 256 && s.display_mode.len() <= 256, "seed {seed}");
        });
    }
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- H.264 NAL units and the SPS -----------------------------------------------------------------------------------

/// An Annex-B-ish buffer: NAL units of the types the phone sends (and others) behind 3- and 4-byte start codes, with
/// zero runs, cut units and noise.
fn annexb(r: &Rng) -> Vec<u8> {
    let mut b = if r.one_in(6) { r.bytes(r.below(8)) } else { Vec::new() };
    for _ in 0..r.below(10) {
        b.extend(r.pick(&[&[0u8, 0, 0, 1][..], &[0, 0, 1], &[0, 0, 0, 0, 1], &[0, 1]]));
        let t = r.pick(&[1, 5, 7, 8, 9, 6, r.below(32) as u8]);
        b.push(0x60 | t);
        if t == 7 {
            b.extend([r.pick(&[0, 66, 77, 100]), r.next() as u8, r.pick(&[0, 30, 42, 43, 51, 255])]);
        }
        let n = r.below(if r.one_in(10) { 3000 } else { 40 });
        b.extend((0..n).map(|_| if r.one_in(4) { 0 } else { r.next() as u8 }));
    }
    b
}

#[test]
fn fuzz_h264_nal_and_sps() {
    bounded(|| {
        for seed in 0..5000 {
            let r = Rng::new(seed);
            let data = annexb(&r);
            // The spans: inside the buffer, non-empty, in order, never overlapping; at most one per 4 bytes.
            let spans: Vec<_> = gop::nal_spans(&data).take(data.len() + 1).collect();
            assert!(spans.len() <= data.len() / 4 + 1, "seed {seed}");
            assert!(spans.iter().all(|s| s.start < s.end && s.end <= data.len()), "seed {seed}: {spans:?}");
            assert!(spans.windows(2).all(|w| w[0].end <= w[1].start), "seed {seed}: {spans:?}");
            // The level clamp changes level bytes only, and only down to the cap.
            if let Some((out, was)) = gop::clamp_sps_level(&data) {
                assert_eq!(out.len(), data.len(), "seed {seed}");
                assert!(was > gop::MAX_LEVEL, "seed {seed}");
                assert!(out.iter().zip(&data).all(|(o, d)| o == d || (*o == gop::MAX_LEVEL && *d > gop::MAX_LEVEL)), "seed {seed}");
            }
            // Access units cut the buffer without losing or adding a byte; with no delimiter there are none.
            let aus = gop::access_units(&data);
            let delimited = spans.iter().any(|s| data[s.start] & 0x1f == 9);
            assert_eq!(aus.concat(), if delimited { data.clone() } else { Vec::new() }, "seed {seed}");
            let _ = (gop::is_picture(&data), gop::sps_profile_level(&data));
            // One log line (R93): its size must not follow the buffer's.
            let line = gop::describe(&data);
            assert!(line.len() <= 512, "seed {seed}: a {}-byte describe line", line.len());
        }
    });
}

/// The GOP cache over a stream of random access units: inside its caps, and a replay gives back only what it took.
#[test]
fn fuzz_gop_cache() {
    bounded(|| {
        for seed in 0..1500 {
            let r = Rng::new(seed);
            let mut cache = GopCache::default();
            let mut fed = 0usize;
            for pts in 0..r.below(80) as u64 {
                let au = annexb(&r);
                fed += au.len();
                let ((), mem) = peak(|| cache.push(pts, &au));
                within(mem, au.len(), 4, &format!("GopCache::push, seed {seed}"));
                if r.one_in(10) {
                    let replay: Vec<(u64, usize)> = cache.replay().take(gop::CAP + 3).map(|(p, a)| (p, a.len())).collect();
                    assert!(replay.len() <= gop::CAP + 2, "seed {seed}");
                    assert!(replay.iter().map(|x| x.1).sum::<usize>() <= gop::MAX_BYTES + fed, "seed {seed}");
                }
            }
            assert!(cache.config().len() <= fed + 8, "seed {seed}");
        }
    });
}
