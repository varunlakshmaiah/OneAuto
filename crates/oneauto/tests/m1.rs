// SPDX-License-Identifier: GPL-3.0-or-later
//! `run_m1` against a fake phone: a rustls server that demands the head unit's client
//! certificate, and a scripted reaction to each message the head unit sends.
use std::io::{Read, Write};
use std::sync::{Arc, Mutex, Once};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use aa_channels::{CH_INPUT, CH_MEDIA_AUDIO, CH_MEDIA_STATUS, CH_MIC, CH_NAV, CH_SENSOR, CH_VIDEO, HeadUnitConfig, NavUpdate, Projection, focus_projected_message, projection};
use aa_proto::{ids::*, pb::*};
use aa_session::frame::{FLAG_ENCRYPTED, FLAG_FIRST, FLAG_LAST, encode};
use aa_session::message::Message;
use aa_session::reader::FrameReader;
use aa_session::tls::{TlsClient, TlsError};
use aa_transport::{error::TransportError, usb::Link, usb::READ_TIMEOUT};
use oneauto::audio::mic::Mic;
use oneauto::audio::{AudioMsg, AudioSink, Stream};
use oneauto::m1::{PingTimer, SessionIo, TLS_TIMEOUT, VERSION_TIMEOUT, run_m1, run_m1_within};
use oneauto::media::arbiter::{ArbIn, MediaEvents};
use oneauto::metadata::{Metadata, MetadataView};
use oneauto::outbox::Outbox;
use oneauto::settings::{Settings, SettingsHub};
use oneauto::screen::{FirstCommit, SessionProjection};
use oneauto::session::{RETRY_PERMISSION, SessionError, run_once};
use oneauto::video::{FileSink, VideoSink};
use prost::Message as _;
use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::WebPkiClientVerifier;
use rustls::{RootCertStore, ServerConfig, ServerConnection, SupportedProtocolVersion};

const SPS_PPS: &[u8] = &[0, 0, 0, 1, 0x67, 0x42, 0xc0, 0x28, 0, 0, 0, 1, 0x68, 0xce, 0x3c, 0x80];
const TLS12: &[&SupportedProtocolVersion] = &[&rustls::version::TLS12];
const TLS13: &[&SupportedProtocolVersion] = &[&rustls::version::TLS13];
/// The input channel's `InputReport` (docs/protocol/input-audio-and-focus.md 5.2); its contents don't matter here.
const INPUT_REPORT: u16 = 0x8001;
/// The media audio the fake phone plays: two S16LE stereo frames.
const PCM: &[u8] = &[1, 0, 2, 0, 3, 0, 4, 0];

fn touch() -> Message {
    Message::new(CH_INPUT, true, false, INPUT_REPORT, &[])
}

fn nal(i: usize) -> Vec<u8> {
    vec![0, 0, 0, 1, 0x65, i as u8]
}

/// A 50 to 64 KB access unit, as a phone sends at 1080p.
fn big_au(i: usize) -> Vec<u8> {
    [nal(i), (0..50_000 + i * 7000).map(|k| (k % 251) as u8).collect()].concat()
}

/// Plaintext per frame when the fake phone splits a message, as real phones do.
const CHUNK: usize = 16 * 1024;

#[derive(Clone, Copy, PartialEq)]
enum End {
    /// ShutdownRequest right after the last video frame.
    Shutdown,
    /// The link reports `Disconnected` once the video frames are delivered.
    Unplug,
    /// Idle reads (`TimedOut`) until the head unit pings, then ShutdownRequest.
    AwaitPing,
    /// No answer to this message id; idle reads from then on.
    SilentAt(u16),
    /// Idle reads until an `InputReport` arrives, then ShutdownRequest.
    AwaitInput,
    /// Opens the mic too; idle reads until mic data arrives or the head unit pings, then ShutdownRequest.
    Mic,
    /// Opens the mic and closes it at the first mic data; the head unit's write of the close's answer
    /// stalls 50 ms (as a USB write can) while the mic still captures. Idle reads until the head unit
    /// pings, then ShutdownRequest.
    MicClose,
    /// Opens the media audio (4) and the mic (9) too, plays one media stream (start, data, stop) and opens
    /// the mic. Idle reads until both mic data and an `InputReport` have arrived, then ShutdownRequest.
    RoundTrip,
    /// Opens the sensor channel (1) too and subscribes to driving status (13) and night mode (10); idles
    /// until an `InputReport` arrives, then ShutdownRequest.
    Sensor,
    /// Streams video once it is set up, so no read times out; ShutdownRequest at an `InputReport`.
    Stream,
    /// Opens navigation (12) and media status (13) too, sends a next turn on 12 and a song on 13, then
    /// ShutdownRequest.
    Metadata,
    /// After the video frames, a `VideoFocusRequest` for this mode (m1-protocol 6.6), then ShutdownRequest.
    Focus(i32),
    /// M3 end to end: `Sensor` and `Metadata`'s channels and messages, without their ShutdownRequest, and a
    /// native `VideoFocusRequest` after the video setup; idles until an `InputReport` arrives, then ShutdownRequest.
    G5,
}

/// One message the head unit sent, decrypted: channel, frame flags, id, payload after the id.
type Sent = (u8, u8, u16, Vec<u8>);

struct FakePhone {
    tls: ServerConnection,
    major: u16,
    frames: usize,
    end: End,
    /// The access unit for frame `i`.
    au: fn(usize) -> Vec<u8>,
    /// Bytes one read hands over at most.
    read_max: usize,
    /// Frames sent as part of a split message.
    fragments: usize,
    from_hu: FrameReader,
    to_hu: Vec<u8>,
    got: Vec<Sent>,
    /// Told the channel and id of each message from the head unit, and when it reached the link.
    tell: Option<Sender<(u8, u16, Instant)>>,
    give_up: Instant,
    /// Runs when the head unit's AuthComplete arrives, before the session has its sensors seeded.
    on_auth: Option<Box<dyn FnOnce() + Send>>,
}

impl FakePhone {
    fn queue_plain(&mut self, id: u16, payload: &[u8]) {
        let body = [&id.to_be_bytes()[..], payload].concat();
        self.to_hu.extend(encode(0, 0x03, &body).unwrap());
    }

    fn seal(&mut self, plain: &[u8]) -> Vec<u8> {
        self.tls.writer().write_all(plain).unwrap();
        let mut records = Vec::new();
        while self.tls.wants_write() {
            self.tls.write_tls(&mut records).unwrap();
        }
        records
    }

    /// A message over `CHUNK` on a service channel goes the way real phones send it, split.
    fn queue(&mut self, ch: u8, flags: u8, id: u16, payload: &[u8]) {
        let body = [&id.to_be_bytes()[..], payload].concat();
        if ch != 0 && body.len() > CHUNK {
            return self.queue_split(ch, flags, &body);
        }
        let records = self.seal(&body);
        self.to_hu.extend(encode(ch, flags, &records).unwrap());
    }

    /// FIRST, middle and LAST frames of `CHUNK` plaintext bytes, each encrypted on its own, the
    /// FIRST carrying the message's total size; a ping on channel 0 goes between FIRST and the rest.
    fn queue_split(&mut self, ch: u8, flags: u8, body: &[u8]) {
        let pieces: Vec<&[u8]> = body.chunks(CHUNK).collect();
        for (i, piece) in pieces.iter().enumerate() {
            let (first, last) = (i == 0, i == pieces.len() - 1);
            let records = self.seal(piece);
            let flags = flags & !(FLAG_FIRST | FLAG_LAST) | if first { FLAG_FIRST } else { 0 } | if last { FLAG_LAST } else { 0 };
            self.to_hu.extend([ch, flags]);
            self.to_hu.extend(u16::try_from(records.len()).unwrap().to_be_bytes());
            if first {
                self.to_hu.extend(u32::try_from(body.len()).unwrap().to_be_bytes());
            }
            self.to_hu.extend(records);
            self.fragments += 1;
            if first {
                self.queue_pb(0, 0x0b, MSG_PING_REQUEST, &PingRequest { timestamp: 42, ..Default::default() });
            }
        }
    }

    fn queue_pb(&mut self, ch: u8, flags: u8, id: u16, m: &impl prost::Message) {
        self.queue(ch, flags, id, &m.encode_to_vec());
    }

    fn shutdown(&mut self) {
        self.queue_pb(0, 0x0b, MSG_SHUTDOWN_REQUEST, &ShutdownRequest { reason: ShutdownReason::ShutdownUserSelection as i32 });
    }

    /// Feeds TLS records to the phone's side; returns what it wants to send back.
    fn pump(&mut self, mut records: &[u8]) -> Vec<u8> {
        while !records.is_empty() {
            self.tls.read_tls(&mut records).unwrap();
            self.tls.process_new_packets().unwrap();
        }
        let mut out = Vec::new();
        while self.tls.wants_write() {
            self.tls.write_tls(&mut out).unwrap();
        }
        out
    }

    fn decrypt(&mut self, records: &[u8]) -> Vec<u8> {
        assert!(self.pump(records).is_empty());
        let mut plain = Vec::new();
        // Ends with WouldBlock once the buffered plaintext is read; the bytes are kept.
        let _ = self.tls.reader().read_to_end(&mut plain);
        plain
    }

    fn react(&mut self, ch: u8, id: u16, p: &[u8]) {
        if self.end == End::SilentAt(id) {
            return;
        }
        match (ch, id) {
            (0, MSG_VERSION_REQUEST) => {
                let words = [self.major, 1, 0].map(u16::to_be_bytes).concat();
                self.queue_plain(MSG_VERSION_RESPONSE, &words);
            }
            (0, MSG_SSL_HANDSHAKE) => {
                let out = self.pump(p);
                if !out.is_empty() {
                    self.queue_plain(MSG_SSL_HANDSHAKE, &out);
                }
            }
            (0, MSG_AUTH_COMPLETE) => {
                self.on_auth.take().into_iter().for_each(|f| f());
                let sd = ServiceDiscoveryRequest { head_unit_label: None, phone_make_and_model: Some("Fake Phone".into()) };
                self.queue_pb(0, 0x0b, MSG_SERVICE_DISCOVERY_REQUEST, &sd);
            }
            (0, MSG_SERVICE_DISCOVERY_RESPONSE) => {
                let mic = matches!(self.end, End::Mic | End::MicClose | End::RoundTrip).then_some(CH_MIC);
                let media = (self.end == End::RoundTrip).then_some(CH_MEDIA_AUDIO);
                let sensor = matches!(self.end, End::Sensor | End::G5).then_some(CH_SENSOR);
                let metadata = matches!(self.end, End::Metadata | End::G5).then_some([CH_NAV, CH_MEDIA_STATUS]).into_iter().flatten();
                for ch in [CH_VIDEO, CH_INPUT].into_iter().chain(mic).chain(media).chain(sensor).chain(metadata) {
                    self.queue_pb(ch, 0x0f, MSG_CHANNEL_OPEN_REQUEST, &ChannelOpenRequest { priority: 0, channel_id: ch as i32 });
                }
            }
            (CH_NAV, MSG_CHANNEL_OPEN_RESPONSE) => {
                self.queue_pb(CH_NAV, 0x0b, MSG_NAV_NEXT_TURN, &NavNextTurn { road_name: "Main St".into(), ..Default::default() });
            }
            (CH_MEDIA_STATUS, MSG_CHANNEL_OPEN_RESPONSE) => {
                self.queue_pb(CH_MEDIA_STATUS, 0x0b, MSG_MEDIA_METADATA, &MediaMetadata { song: Some("Song".into()), ..Default::default() });
                if self.end == End::Metadata {
                    self.shutdown();
                }
            }
            (CH_VIDEO, MSG_CHANNEL_OPEN_RESPONSE) => {
                let setup = AvSetupRequest { codec: MediaCodec::CodecVideoH264Bp as i32 };
                self.queue_pb(CH_VIDEO, 0x0b, MSG_AV_SETUP_REQUEST, &setup);
            }
            (CH_VIDEO, MSG_AV_SETUP_RESPONSE) => {
                let start = AvStartIndication { session_id: 7, config_index: 0, ack_mode: None };
                self.queue_pb(CH_VIDEO, 0x0b, MSG_AV_START_INDICATION, &start);
                self.queue(CH_VIDEO, 0x0b, MSG_AV_MEDIA, SPS_PPS);
                for i in 0..self.frames {
                    let payload = [&(1000 * i as u64).to_be_bytes()[..], &(self.au)(i)].concat();
                    self.queue(CH_VIDEO, 0x0b, MSG_AV_MEDIA_WITH_TIMESTAMP, &payload);
                }
                if self.end == End::Shutdown {
                    self.shutdown();
                }
                let reason = Some(VideoFocusReason::FocusReasonLaunchNative as i32);
                if let End::Focus(mode) = self.end {
                    self.queue_pb(CH_VIDEO, 0x0b, MSG_VIDEO_FOCUS_REQUEST, &VideoFocusRequest { mode: Some(mode), reason });
                    self.shutdown();
                }
                if self.end == End::G5 {
                    self.queue_pb(CH_VIDEO, 0x0b, MSG_VIDEO_FOCUS_REQUEST, &VideoFocusRequest { mode: Some(VideoFocusMode::FocusNative as i32), reason });
                }
            }
            (CH_MEDIA_AUDIO, MSG_CHANNEL_OPEN_RESPONSE) => {
                self.queue_pb(CH_MEDIA_AUDIO, 0x0b, MSG_AV_SETUP_REQUEST, &AvSetupRequest { codec: MediaCodec::CodecAudioPcm as i32 });
            }
            (CH_MEDIA_AUDIO, MSG_AV_SETUP_RESPONSE) => {
                self.queue_pb(0, 0x0b, MSG_AUDIO_FOCUS_REQUEST, &AudioFocusRequest { request_type: 1 });
                let start = AvStartIndication { session_id: 4, config_index: 0, ack_mode: None };
                self.queue_pb(CH_MEDIA_AUDIO, 0x0b, MSG_AV_START_INDICATION, &start);
                self.queue(CH_MEDIA_AUDIO, 0x0b, MSG_AV_MEDIA_WITH_TIMESTAMP, &[&[0; 8][..], PCM].concat());
                self.queue_pb(CH_MEDIA_AUDIO, 0x0b, MSG_AV_STOP_INDICATION, &AvStopIndication {});
            }
            (CH_SENSOR, MSG_CHANNEL_OPEN_RESPONSE) => {
                for t in [SensorType::SensorDrivingStatus, SensorType::SensorNightMode] {
                    self.queue_pb(CH_SENSOR, 0x0b, MSG_SENSOR_START_REQUEST, &SensorStartRequest { sensor_type: t as i32, update_rate: 0 });
                }
            }
            (CH_MIC, MSG_CHANNEL_OPEN_RESPONSE) => {
                self.queue_pb(CH_MIC, 0x0b, MSG_AV_SETUP_REQUEST, &AvSetupRequest { codec: MediaCodec::CodecAudioPcm as i32 });
            }
            (CH_MIC, MSG_AV_SETUP_RESPONSE) => {
                let open = AvInputOpenRequest { open: true, anc_enabled: None, ec_enabled: None, max_unacked: None };
                self.queue_pb(CH_MIC, 0x0b, MSG_AV_INPUT_OPEN_REQUEST, &open);
            }
            (CH_MIC, MSG_AV_MEDIA_WITH_TIMESTAMP) if self.end == End::Mic => self.shutdown(),
            (CH_MIC, MSG_AV_MEDIA_WITH_TIMESTAMP) if self.end == End::MicClose && self.sent(CH_MIC, id).len() == 1 => {
                self.queue_pb(CH_MIC, 0x0b, MSG_AV_MEDIA_ACK, &AvMediaAck { session_id: 1, value: Some(1), receive_times_ns: vec![] });
                let close = AvInputOpenRequest { open: false, anc_enabled: None, ec_enabled: None, max_unacked: None };
                self.queue_pb(CH_MIC, 0x0b, MSG_AV_INPUT_OPEN_REQUEST, &close);
            }
            (CH_MIC, MSG_AV_INPUT_OPEN_RESPONSE) if self.end == End::MicClose && self.sent(CH_MIC, id).len() == 2 => {
                std::thread::sleep(Duration::from_millis(50));
            }
            (0, MSG_PING_REQUEST) if matches!(self.end, End::AwaitPing | End::Mic | End::MicClose) => self.shutdown(),
            (CH_INPUT, INPUT_REPORT) if matches!(self.end, End::AwaitInput | End::Stream | End::Sensor | End::G5) => self.shutdown(),
            // Mic data that follows may queue more ShutdownRequests; the first ends the session.
            (CH_MIC, MSG_AV_MEDIA_WITH_TIMESTAMP) | (CH_INPUT, INPUT_REPORT)
                if self.end == End::RoundTrip && [(CH_MIC, MSG_AV_MEDIA_WITH_TIMESTAMP), (CH_INPUT, INPUT_REPORT)].iter().all(|&(c, i)| !self.sent(c, i).is_empty()) =>
            {
                self.shutdown()
            }
            _ => {}
        }
    }

    fn sent(&self, ch: u8, id: u16) -> Vec<&Sent> {
        self.got.iter().filter(|m| (m.0, m.2) == (ch, id)).collect()
    }
}

impl Link for FakePhone {
    /// Hands over up to `read_max` queued bytes in one read: one USB bulk read may carry many
    /// frames, or part of one.
    fn read(&mut self) -> Result<Vec<u8>, TransportError> {
        let streaming = self.end == End::Stream && !self.sent(CH_VIDEO, MSG_AV_SETUP_RESPONSE).is_empty();
        if self.to_hu.is_empty() && streaming && Instant::now() < self.give_up {
            std::thread::sleep(Duration::from_millis(1)); // a stream's pace: every read gets data, well within READ_TIMEOUT
            self.queue(CH_VIDEO, 0x0b, MSG_AV_MEDIA_WITH_TIMESTAMP, &[&[0; 8][..], &nal(0)].concat());
        }
        if !self.to_hu.is_empty() {
            let n = self.to_hu.len().min(self.read_max);
            return Ok(self.to_hu.drain(..n).collect());
        }
        let idles = matches!(self.end, End::AwaitPing | End::SilentAt(_) | End::AwaitInput | End::Mic | End::MicClose | End::RoundTrip | End::Stream | End::Sensor | End::G5);
        if idles && Instant::now() < self.give_up {
            std::thread::sleep(READ_TIMEOUT); // as an idle USB read
            return Err(TransportError::TimedOut);
        }
        Err(TransportError::Disconnected)
    }

    fn write(&mut self, bytes: &[u8]) -> Result<(), TransportError> {
        self.from_hu.push(bytes);
        while let Some(f) = self.from_hu.next_frame().unwrap() {
            let body = if f.flags & FLAG_ENCRYPTED != 0 { self.decrypt(&f.payload) } else { f.payload };
            let id = u16::from_be_bytes([body[0], body[1]]);
            self.got.push((f.channel, f.flags, id, body[2..].to_vec()));
            if let Some(tell) = &self.tell {
                let _ = tell.send((f.channel, id, Instant::now()));
            }
            self.react(f.channel, id, &body[2..]);
        }
        Ok(())
    }
}

/// A phone that requires a client certificate signed by its test CA, and the head unit's TLS client.
fn phone(versions: &[&'static SupportedProtocolVersion], major: u16, frames: usize, end: End) -> (FakePhone, TlsClient) {
    let ca_key = KeyPair::generate().unwrap();
    let mut ca_params = CertificateParams::new(vec![]).unwrap();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca = ca_params.self_signed(&ca_key).unwrap();
    let hu_key = KeyPair::generate().unwrap();
    let hu = CertificateParams::new(vec!["headunit".into()]).unwrap().signed_by(&hu_key, &Issuer::from_params(&ca_params, &ca_key)).unwrap();
    let srv_key = KeyPair::generate().unwrap();
    let srv = CertificateParams::new(vec!["android-auto".into()]).unwrap().self_signed(&srv_key).unwrap();

    let mut roots = RootCertStore::empty();
    roots.add(ca.der().clone()).unwrap();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let verifier = WebPkiClientVerifier::builder_with_provider(roots.into(), provider.clone()).build().unwrap();
    let config = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(versions)
        .unwrap()
        .with_client_cert_verifier(verifier)
        .with_single_cert(
            vec![CertificateDer::from(srv.der().to_vec())],
            PrivateKeyDer::try_from(srv_key.serialize_der()).unwrap(),
        )
        .unwrap();
    let fake = FakePhone {
        tls: ServerConnection::new(Arc::new(config)).unwrap(),
        major,
        frames,
        end,
        au: nal,
        read_max: usize::MAX,
        fragments: 0,
        from_hu: FrameReader::default(),
        to_hu: Vec::new(),
        got: Vec::new(),
        tell: None,
        give_up: Instant::now() + Duration::from_secs(10),
        on_auth: None,
    };
    let client = TlsClient::from_pem(hu.pem().as_bytes(), hu_key.serialize_pem().as_bytes()).unwrap();
    (fake, client)
}

#[derive(Default)]
struct Recorder(Vec<String>);

impl VideoSink for Recorder {
    fn start(&mut self, _: &Projection) {
        self.0.push("start".into());
    }
    fn config(&mut self, c: &[u8]) {
        self.0.push(format!("config {c:02x?}"));
    }
    fn frame(&mut self, pts_us: u64, h264: &[u8]) {
        self.0.push(format!("frame {pts_us} {h264:02x?}"));
    }
    fn stop(&mut self) {
        self.0.push("stop".into());
    }
    fn native(&mut self) {
        self.0.push("native".into());
    }
    fn projected(&mut self) {
        self.0.push("projected".into());
    }
}

fn video_seen(frames: usize) -> Vec<String> {
    video_seen_with(frames, nal)
}

fn video_seen_with(frames: usize, au: fn(usize) -> Vec<u8>) -> Vec<String> {
    let mut v = vec!["start".to_string(), format!("config {SPS_PPS:02x?}")];
    v.extend((0..frames).map(|i| format!("frame {} {:02x?}", 1000 * i, au(i))));
    v.push("stop".into());
    v
}

fn run(versions: &[&'static SupportedProtocolVersion], major: u16, frames: usize, end: End) -> (Result<(), SessionError>, FakePhone, Vec<String>) {
    let (fake, tls) = phone(versions, major, frames, end);
    run_phone(fake, tls)
}

/// A session's I/O with its own outbox and projection.
fn io(video: &mut dyn VideoSink) -> SessionIo<'_> {
    SessionIo { video, outbox: Outbox::new(), projection: SessionProjection::new(), audio: None, mic: None, settings: None, metadata: Metadata::new(), media: None }
}

fn run_phone(mut fake: FakePhone, tls: TlsClient) -> (Result<(), SessionError>, FakePhone, Vec<String>) {
    let mut sink = Recorder::default();
    let r = run_m1(&mut fake, tls, HeadUnitConfig::default(), &mut io(&mut sink));
    (r, fake, sink.0)
}

#[test]
fn full_handshake_then_video_reaches_the_sink() {
    for versions in [TLS12, TLS13] {
        let (r, phone, seen) = run(versions, 5, 3, End::Shutdown);
        assert!(r.is_ok(), "{r:?}");
        assert_eq!(seen, video_seen(3));
        assert!(phone.tls.peer_certificates().is_some(), "phone saw no client certificate");

        let auth = phone.sent(0, MSG_AUTH_COMPLETE);
        assert_eq!(auth.len(), 1);
        assert_eq!(auth[0].1, 0x03, "AuthComplete goes in plaintext");
        assert_eq!(AuthComplete::decode(&auth[0].3[..]).unwrap().status, 0);
        let sd = phone.sent(0, MSG_SERVICE_DISCOVERY_RESPONSE);
        assert_eq!((sd.len(), sd[0].1), (1, 0x0b));
        let mut ids: Vec<i32> = ServiceDiscoveryResponse::decode(&sd[0].3[..]).unwrap().channels.iter().map(|c| c.id).collect();
        ids.sort();
        assert_eq!(ids, [1, 3, 4, 5, 6, 8, 9, 12, 13]);
        assert_eq!(phone.sent(CH_VIDEO, MSG_CHANNEL_OPEN_RESPONSE)[0].1, 0x0f);
        let setup = phone.sent(CH_VIDEO, MSG_AV_SETUP_RESPONSE);
        assert_eq!((setup.len(), setup[0].1), (1, 0x0b));
        // Major 5 is below 6, so media is acked: the 3 frames, and the codec config too
        // (VideoChannel acks AvMedia as well, see codec_config_becomes_a_config_event).
        let acks = phone.sent(CH_VIDEO, MSG_AV_MEDIA_ACK);
        assert_eq!(acks.len(), 4, "3 frames + 1 codec config");
        assert!(acks.iter().all(|a| a.1 == 0x0b && AvMediaAck::decode(&a.3[..]).unwrap().session_id == 7));
        assert_eq!(phone.sent(0, MSG_SHUTDOWN_RESPONSE).len(), 1);
    }
}

/// Real phones split a 1080p access unit into 16 KiB frames, each encrypted on its own, can put
/// a ping between them, and one USB read carries part of a frame.
#[test]
fn split_video_with_an_interleaved_ping_reassembles() {
    for versions in [TLS12, TLS13] {
        let (mut fake, tls) = phone(versions, 5, 3, End::Shutdown);
        (fake.au, fake.read_max) = (big_au, 1777);
        let (r, phone, seen) = run_phone(fake, tls);
        assert!(r.is_ok(), "{r:?}");
        assert!(seen == video_seen_with(3, big_au), "the access units did not come through whole");
        assert!(phone.fragments >= 3 * 4, "{} fragments: the AUs were not split", phone.fragments);
        assert_eq!(phone.sent(0, MSG_PING_RESPONSE).len(), 3, "the pings between fragments were answered");
        assert_eq!(phone.sent(CH_VIDEO, MSG_AV_MEDIA_ACK).len(), 4, "3 frames + 1 codec config");
    }
}

/// The payloads of the head unit's `VideoFocusIndication`s.
fn focus_sent(phone: &FakePhone) -> Vec<Vec<u8>> {
    phone.sent(CH_VIDEO, MSG_VIDEO_FOCUS_INDICATION).iter().map(|m| m.3.clone()).collect()
}

/// R40, R45: the phone asking for native focus (2, or 3 transient) is answered native, mode 2 with
/// unrequested false (m1-protocol 5.16: field 1 mode, field 2 unrequested), and the display is told.
#[test]
fn native_focus_request_is_answered_native() {
    for mode in [VideoFocusMode::FocusNative, VideoFocusMode::FocusNativeTransient] {
        let (r, phone, seen) = run(TLS13, 6, 1, End::Focus(mode as i32));
        assert!(r.is_ok(), "{r:?}");
        assert_eq!(focus_sent(&phone), [[0x08, 1, 0x10, 0], [0x08, 2, 0x10, 0]], "{mode:?}: setup's projected, then native");
        assert_eq!(seen[seen.len() - 2..], ["native", "stop"], "{mode:?}");
    }
    // R50: projected asked for is answered projected, as in M1, and the display is told: Home gives way.
    let (r, phone, seen) = run(TLS13, 6, 1, End::Focus(VideoFocusMode::FocusProjected as i32));
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(focus_sent(&phone), [[0x08, 1, 0x10, 0]; 2]);
    assert_eq!(seen[seen.len() - 2..], ["projected", "stop"]);
}

/// R40's fallback: with ONEAUTO_NATIVE_FOCUS=0 (main reads it into the config each session) every
/// request is answered projected, as in M1.
#[test]
fn native_focus_disabled_by_env_keeps_projected() {
    for mode in [VideoFocusMode::FocusNative, VideoFocusMode::FocusProjected] {
        let (mut fake, tls) = phone(TLS13, 6, 1, End::Focus(mode as i32));
        let mut sink = Recorder::default();
        let cfg = HeadUnitConfig { native_focus: false, ..Default::default() };
        let r = run_m1(&mut fake, tls, cfg, &mut io(&mut sink));
        assert!(r.is_ok(), "{r:?}");
        assert_eq!(focus_sent(&fake), [[0x08, 1, 0x10, 0]; 2]);
        assert_eq!(sink.0, video_seen(1), "{mode:?}: the display is told nothing");
    }
}

#[test]
fn v6_phone_gets_no_acks() {
    let (r, phone, seen) = run(TLS13, 6, 3, End::Shutdown);
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(seen, video_seen(3));
    assert!(phone.sent(CH_VIDEO, MSG_AV_MEDIA_ACK).is_empty());
}

#[test]
fn unplug_stops_the_sink() {
    let (r, _, seen) = run(TLS13, 5, 2, End::Unplug);
    assert!(matches!(r, Err(SessionError::Transport(TransportError::Disconnected))), "{r:?}");
    assert_eq!(seen, video_seen(2));
}

#[test]
fn idle_link_sends_encrypted_pings() {
    let (r, phone, _) = run(TLS13, 6, 1, End::AwaitPing);
    assert!(r.is_ok(), "{r:?}");
    let pings = phone.sent(0, MSG_PING_REQUEST);
    assert_eq!(pings.len(), 1);
    assert_eq!(pings[0].1, 0x0b);
    assert!(PingRequest::decode(&pings[0].3[..]).unwrap().timestamp > 0);
}

/// A phone that stays plugged in but does not answer must not hold the session for ever.
#[test]
fn silent_phone_ends_the_session_after_the_deadline() {
    for (silent_at, what) in [(MSG_VERSION_REQUEST, "answer the version request"), (MSG_SSL_HANDSHAKE, "finish the TLS handshake")] {
        let (mut fake, tls) = phone(TLS13, 6, 0, End::SilentAt(silent_at));
        let mut sink = Recorder::default();
        let start = Instant::now();
        let r = run_m1_within(&mut fake, tls, HeadUnitConfig::default(), &mut io(&mut sink), Duration::from_millis(200), Duration::from_millis(200));
        let want = format!("protocol error: phone did not {what} within 200ms");
        assert!(matches!(&r, Err(e @ SessionError::Protocol(_)) if e.to_string() == want), "{r:?}");
        assert!(start.elapsed() < Duration::from_secs(2), "took {:?}", start.elapsed());
        assert_eq!(sink.0, ["stop"]);
    }
}

/// Notes, at video start, the projection given and the one the session published.
struct Peek(SessionProjection, Option<(Projection, Option<Projection>)>);

impl VideoSink for Peek {
    fn start(&mut self, p: &Projection) {
        self.1 = Some((*p, self.0.get()));
    }
    fn config(&mut self, _: &[u8]) {}
    fn frame(&mut self, _: u64, _: &[u8]) {}
    fn stop(&mut self) {}
}

/// The projection is published and the outbox open while the session runs; both are cleared,
/// and the audio thread told the session ended, however it ends.
#[test]
fn session_projection_set_and_cleared() {
    let cfg = HeadUnitConfig { display_width: 1024, display_height: 600, ..Default::default() };
    let p = projection(1024, 600);
    for end in [End::Shutdown, End::Unplug] {
        let (mut fake, tls) = phone(TLS13, 6, 1, end);
        let (current, outbox, (audio, audio_rx)) = (SessionProjection::new(), Outbox::new(), AudioSink::new());
        let mut sink = Peek(current.clone(), None);
        let io = &mut SessionIo { video: &mut sink, outbox: outbox.clone(), projection: current.clone(), audio: Some(audio), mic: None, settings: None, metadata: Metadata::new(), media: None };
        let r = run_m1(&mut fake, tls, cfg.clone(), io);
        assert_eq!(r.is_ok(), end == End::Shutdown, "{r:?}");
        assert_eq!(sink.1, Some((p, Some(p))), "the cfg's projection, to the sink and published during the session");
        assert_eq!(current.get(), None, "cleared when the session ends");
        assert!(!outbox.send(touch()), "the outbox closes when the session ends");
        assert_eq!(audio_rx.try_recv(), Ok(AudioMsg::EndSession));
    }
    // An error before any video: set at the start all the same, and cleared.
    let (mut fake, tls) = phone(TLS13, 6, 0, End::SilentAt(MSG_VERSION_REQUEST));
    let (current, outbox, (audio, audio_rx)) = (SessionProjection::new(), Outbox::new(), AudioSink::new());
    let mut io = SessionIo { video: &mut Peek(current.clone(), None), outbox: outbox.clone(), projection: current.clone(), audio: Some(audio), mic: None, settings: None, metadata: Metadata::new(), media: None };
    let r = run_m1_within(&mut fake, tls, cfg, &mut io, Duration::from_millis(50), Duration::from_millis(50));
    assert!(r.is_err());
    assert_eq!(current.get(), None);
    assert!(!outbox.send(touch()));
    assert_eq!(audio_rx.try_recv(), Ok(AudioMsg::EndSession));
}

/// R39: a session's config takes the DPI and video tier from the settings. The phone is offered that
/// tier's `VideoConfig` (m1-protocol 6.3), and the touchscreen, the crop and the touch mapping all come
/// from the same projection (R31). A tier larger than the display is scaled down.
#[test]
fn session_config_uses_settings_dpi_and_tier() {
    let cases = [
        ("720p", (1920, 1080), VideoResolution::Res1280x720, (0, 0), (1280, 720)),
        ("1080p", (1024, 600), VideoResolution::Res1920x1080, (76, 0), (1844, 1080)),
        ("auto", (1024, 600), VideoResolution::Res1280x720, (52, 0), (1228, 720)),
    ];
    for (tier, display, res, margins, touch) in cases {
        // Full: the tier and DPI rules on the whole screen (the layouts' regions: `layout_setting_offers_the_regions_margins`).
        let s = Settings { dpi: 200, video_tier: tier.into(), aa_layout: oneauto::display::geometry::LayoutMode::Full, ..Default::default() };
        let cfg = oneauto::settings::session_config(&s, display);
        let (mut fake, tls) = phone(TLS13, 6, 1, End::Shutdown);
        let current = SessionProjection::new();
        let mut sink = Peek(current.clone(), None);
        let io = &mut SessionIo { video: &mut sink, outbox: Outbox::new(), projection: current, audio: None, mic: None, settings: None, metadata: Metadata::new(), media: None };
        let r = run_m1(&mut fake, tls, cfg, io);
        assert!(r.is_ok(), "{r:?}");
        let sd = fake.sent(0, MSG_SERVICE_DISCOVERY_RESPONSE);
        let channels = ServiceDiscoveryResponse::decode(&sd[0].3[..]).unwrap().channels;
        let video = channels.iter().find(|c| c.id == i32::from(CH_VIDEO)).unwrap().av.clone().unwrap();
        let v = &video.video_configs[0];
        assert_eq!((v.resolution, v.density_dpi, (v.margin_width(), v.margin_height())), (Some(res as i32), Some(200), margins), "{tier} on {display:?}");
        let input = channels.iter().find(|c| c.id == i32::from(CH_INPUT)).unwrap().input.clone().unwrap();
        assert_eq!((input.touchscreens[0].width as u32, input.touchscreens[0].height as u32), touch, "{tier} on {display:?}");
        let (p, published) = sink.1.expect("the video never started");
        assert_eq!((p.content.w, p.content.h, p.margins), (touch.0, touch.1, margins), "{tier} on {display:?}: the sink's projection");
        assert_eq!(published, Some(p), "touches are mapped with the projection the video is cropped with");
    }
}

/// The Android Auto layout, taken at each connection like the tier (R39): the fake phone is offered
/// the region's margins (M1 5.7) in the screen's own tier, and a touchscreen the region's size, so
/// its content fills the region. Full offers what it always has.
#[test]
fn layout_setting_offers_the_regions_margins() {
    use oneauto::display::geometry::LayoutMode::*;
    let cases = [
        (Full, (1920, 1080), VideoResolution::Res1920x1080, (0, 0), (1920, 1080)),
        (Split, (1920, 1080), VideoResolution::Res1920x1080, (480, 0), (1440, 1080)),
        (Strip, (1920, 1080), VideoResolution::Res1920x1080, (0, 180), (1920, 900)),
        (Split, (800, 480), VideoResolution::Res800x480, (200, 0), (600, 480)),
        // Shell, the default: the page area, offered exactly (both margins), so the phone draws it 1:1.
        (Shell, (1920, 1080), VideoResolution::Res1920x1080, (234, 154), (1686, 926)),
        (Shell, (800, 480), VideoResolution::Res800x480, (104, 68), (696, 412)),
        (Strip, (1280, 720), VideoResolution::Res1280x720, (0, 120), (1280, 600)),
    ];
    for (mode, display, res, margins, touch) in cases {
        let cfg = oneauto::settings::session_config(&Settings { aa_layout: mode, ..Default::default() }, display);
        let (mut fake, tls) = phone(TLS13, 6, 1, End::Shutdown);
        let current = SessionProjection::new();
        let mut sink = Peek(current.clone(), None);
        let io = &mut SessionIo { video: &mut sink, outbox: Outbox::new(), projection: current, audio: None, mic: None, settings: None, metadata: Metadata::new(), media: None };
        assert!(run_m1(&mut fake, tls, cfg, io).is_ok());
        let sd = fake.sent(0, MSG_SERVICE_DISCOVERY_RESPONSE);
        let channels = ServiceDiscoveryResponse::decode(&sd[0].3[..]).unwrap().channels;
        let video = channels.iter().find(|c| c.id == i32::from(CH_VIDEO)).unwrap().av.clone().unwrap();
        let v = &video.video_configs[0];
        assert_eq!((v.resolution, (v.margin_width(), v.margin_height())), (Some(res as i32), margins), "{mode:?} on {display:?}");
        let input = channels.iter().find(|c| c.id == i32::from(CH_INPUT)).unwrap().input.clone().unwrap();
        assert_eq!((input.touchscreens[0].width as u32, input.touchscreens[0].height as u32), touch, "{mode:?} on {display:?}");
        let (p, published) = sink.1.expect("the video never started");
        assert_eq!(((p.content.w, p.content.h), published), (touch, Some(p)), "{mode:?} on {display:?}: crop and touches from the one projection");
    }
}

/// Notes the metadata when the session stops the video, just before `run_m1` returns.
struct LastSeen(Metadata, Option<MetadataView>);

impl VideoSink for LastSeen {
    fn start(&mut self, _: &Projection) {}
    fn config(&mut self, _: &[u8]) {}
    fn frame(&mut self, _: u64, _: &[u8]) {}
    fn stop(&mut self) {
        self.1 = Some(self.0.snapshot());
    }
}

/// The phone's nav and media values reach the shared `Metadata` while the session runs, unanswered
/// (m3-protocol 3.4, 4.3), and are gone once it ends, however it ends.
#[test]
fn metadata_cleared_at_session_end() {
    let (mut fake, tls) = phone(TLS13, 6, 0, End::Metadata);
    let metadata = Metadata::new();
    let mut sink = LastSeen(metadata.clone(), None);
    let r = run_m1(&mut fake, tls, HeadUnitConfig::default(), &mut SessionIo { metadata: metadata.clone(), ..io(&mut sink) });
    assert!(r.is_ok(), "{r:?}");
    let sent: Vec<_> = fake.got.iter().filter(|m| [CH_NAV, CH_MEDIA_STATUS].contains(&m.0)).map(|m| (m.0, m.2, m.3.clone())).collect();
    let ok = ChannelOpenResponse { status: 0 }.encode_to_vec();
    assert_eq!(sent, [(CH_NAV, MSG_CHANNEL_OPEN_RESPONSE, ok.clone()), (CH_MEDIA_STATUS, MSG_CHANNEL_OPEN_RESPONSE, ok)], "only the opens are answered");
    let during = sink.1.expect("the video was never stopped");
    assert!(!during.wireless, "a session on the cable");
    assert_eq!(during.nav.next_turn.map(|t| t.road).as_deref(), Some("Main St"));
    assert_eq!(during.media.track.and_then(|t| t.song).as_deref(), Some("Song"));
    assert_eq!(metadata.snapshot(), MetadataView::default(), "cleared when the session ends");
    // An error before any channel opens: cleared all the same.
    metadata.apply_nav(NavUpdate { status: Some(1), ..Default::default() });
    let (mut fake, tls) = phone(TLS13, 6, 0, End::SilentAt(MSG_VERSION_REQUEST));
    let mut sink = Recorder::default();
    let s = &mut SessionIo { metadata: metadata.clone(), ..io(&mut sink) };
    assert!(run_m1_within(&mut fake, tls, HeadUnitConfig::default(), s, Duration::from_millis(50), Duration::from_millis(50)).is_err());
    assert_eq!(metadata.snapshot(), MetadataView::default());
}

/// The same phone over TCP (`TcpLink`'s `wireless()`).
struct OverAir(FakePhone);

impl Link for OverAir {
    fn read(&mut self) -> Result<Vec<u8>, TransportError> {
        self.0.read()
    }
    fn write(&mut self, bytes: &[u8]) -> Result<(), TransportError> {
        self.0.write(bytes)
    }
    fn wireless(&self) -> bool {
        true
    }
}

/// The maintainer's Pi: a session over Wi-Fi showed "USB". The session says how its phone is connected while it runs,
/// and nothing once it ends.
#[test]
fn metadata_says_the_session_is_over_the_air() {
    let (fake, tls) = phone(TLS13, 6, 0, End::Metadata);
    let metadata = Metadata::new();
    let mut sink = LastSeen(metadata.clone(), None);
    let r = run_m1(&mut OverAir(fake), tls, HeadUnitConfig::default(), &mut SessionIo { metadata: metadata.clone(), ..io(&mut sink) });
    assert!(r.is_ok(), "{r:?}");
    assert!(sink.1.expect("the video was never stopped").wireless, "over TCP");
    assert!(!metadata.snapshot().wireless, "cleared when the session ends");
}

/// A phone on the cable still in an earlier session (OneAuto restarted under it): what it sends answers no version
/// request, until its device is reset; then it is a fresh phone.
struct Replug {
    phone: FakePhone,
    stale: aa_transport::usb::Stale,
    attaches: aa_transport::usb::Attaches,
    resets: usize,
}

struct OnCable<'a>(&'a mut Replug);

impl Link for OnCable<'_> {
    fn read(&mut self) -> Result<Vec<u8>, TransportError> {
        if self.0.resets > 0 {
            return self.0.phone.read();
        }
        self.0.stale.data = true;
        Ok(encode(0, FLAG_FIRST | FLAG_LAST, &[0x00, 0x03, 0x17, 0x03, 0x03, 0x00, 0x10]).unwrap()) // TLS application data
    }
    fn write(&mut self, bytes: &[u8]) -> Result<(), TransportError> {
        if self.0.resets > 0 { self.0.phone.write(bytes) } else { Ok(()) }
    }
    fn established(&mut self) {
        self.0.stale.established = true;
    }
    fn reset_stale(&mut self) -> bool {
        let r = &mut *self.0;
        let reset = r.stale.should_reset("1:004", &mut r.attaches, Instant::now());
        if reset {
            r.resets += 1;
            r.stale = aa_transport::usb::Stale { found: true, ..Default::default() }; // it re-enumerates, still an accessory
        }
        reset
    }
}

/// The controller on the Pi: after a restart under a running USB session every session failed for ever ("got
/// ApplicationData when expecting Handshake"). Stale bytes first: the session fails and its device is reset, once;
/// the next session is clean; another failure on the same attach resets nothing.
#[test]
fn a_stale_accessory_is_reset_then_starts_clean() {
    let (fake, tls) = phone(TLS13, 6, 0, End::Shutdown);
    let (_, stale_tls) = phone(TLS13, 6, 0, End::Shutdown);
    let mut r = Replug { phone: fake, stale: aa_transport::usb::Stale { found: true, ..Default::default() }, attaches: Default::default(), resets: 0 };
    let mut sink = Recorder::default();
    let wait = run_once(|| Ok(OnCable(&mut r)), |l| run_m1(l, stale_tls, HeadUnitConfig::default(), &mut io(&mut sink)));
    assert_eq!((r.resets, wait), (1, oneauto::session::RETRY_NO_PHONE), "reset once, then the usual wait");
    let mut sink = Recorder::default();
    let mut clean = None;
    run_once(|| Ok(OnCable(&mut r)), |l| {
        let result = run_m1(l, tls, HeadUnitConfig::default(), &mut io(&mut sink));
        clean = Some(result.is_ok());
        result
    });
    assert_eq!(clean, Some(true), "the session after the reset is clean");
    assert!(r.stale.established, "it got past the handshake");
    r.stale = aa_transport::usb::Stale { found: true, data: true, established: false };
    assert!(!OnCable(&mut r).reset_stale(), "the same attach is not reset twice");
    assert_eq!(r.resets, 1);
}

/// Runs a session on its own thread. Once the head unit has answered the phone's open of channel 8
/// and gone idle, `poke` gets the outbox and the head unit's messages as they reach the link
/// (channel, id, when). The phone shuts the session down on an `InputReport`.
fn idle_with_input_open(poke: impl FnOnce(&Outbox, &Receiver<(u8, u16, Instant)>)) -> (Result<(), SessionError>, FakePhone) {
    with_input_open(End::AwaitInput, None, None, poke)
}

/// `idle_with_input_open` with `end`'s phone, the session's `audio`, and a mic thread on `mic` if given.
fn with_input_open(
    end: End,
    audio: Option<AudioSink>,
    mic: Option<&str>,
    poke: impl FnOnce(&Outbox, &Receiver<(u8, u16, Instant)>),
) -> (Result<(), SessionError>, FakePhone) {
    with_input_open_after(Duration::from_millis(100), end, audio, mic, None, poke)
}

/// `with_input_open`, poking `settle` after the phone has the input channel's open response.
fn with_input_open_after(
    settle: Duration,
    end: End,
    audio: Option<AudioSink>,
    mic: Option<&str>,
    settings: Option<SettingsHub>,
    poke: impl FnOnce(&Outbox, &Receiver<(u8, u16, Instant)>),
) -> (Result<(), SessionError>, FakePhone) {
    with_media(settle, end, audio, mic, settings, None, poke)
}

/// `with_input_open_after`, with the music arbiter's events going to `media`.
fn with_media(
    settle: Duration,
    end: End,
    audio: Option<AudioSink>,
    mic: Option<&str>,
    settings: Option<SettingsHub>,
    media: Option<MediaEvents>,
    poke: impl FnOnce(&Outbox, &Receiver<(u8, u16, Instant)>),
) -> (Result<(), SessionError>, FakePhone) {
    let (mut fake, tls) = phone(TLS13, 6, 0, end);
    let (tx, seen) = mpsc::channel();
    fake.tell = Some(tx);
    let outbox = Outbox::new();
    let mic = mic.map(|device| {
        let gate = FirstCommit::new();
        gate.signal();
        Mic::spawn(outbox.clone(), Some(device.into()), gate, None)
    });
    let hu_outbox = outbox.clone();
    let hu = std::thread::spawn(move || {
        let mut sink = Recorder::default();
        let io = &mut SessionIo { video: &mut sink, outbox: hu_outbox, projection: SessionProjection::new(), audio, mic, settings, metadata: Metadata::new(), media };
        (run_m1(&mut fake, tls, HeadUnitConfig::default(), io), fake)
    });
    let opened = std::iter::from_fn(|| seen.recv_timeout(Duration::from_secs(5)).ok()).any(|(ch, id, _)| (ch, id) == (CH_INPUT, MSG_CHANNEL_OPEN_RESPONSE));
    assert!(opened, "the head unit never answered the input channel's open");
    std::thread::sleep(settle); // the phone's setup is over: from now on it idles or streams
    poke(&outbox, &seen);
    hu.join().unwrap()
}

/// Queues a touch and returns how long it took to reach the link.
fn touch_latency(outbox: &Outbox, seen: &Receiver<(u8, u16, Instant)>) -> Duration {
    let sent = Instant::now();
    assert!(outbox.send(touch()));
    let at = std::iter::from_fn(|| seen.recv_timeout(Duration::from_secs(2)).ok())
        .find_map(|(ch, id, at)| ((ch, id) == (CH_INPUT, INPUT_REPORT)).then_some(at))
        .expect("the input report never reached the link");
    let took = at - sent;
    println!("outbox to link: {took:?}");
    took
}

/// G4: a touch waits for one idle read at most, not for the phone to send something.
#[test]
fn queued_message_reaches_the_phone_within_20ms() {
    let (r, _) = idle_with_input_open(|outbox, seen| {
        let took = touch_latency(outbox, seen);
        assert!(took < Duration::from_millis(20), "took {took:?}");
    });
    assert!(r.is_ok(), "{r:?}");
}

/// G4 while the phone streams, so no read ever times out: the outbox is drained on every pass, not
/// only after an idle read.
#[test]
fn outbox_drains_while_the_phone_streams() {
    let (r, _) = with_input_open(End::Stream, None, None, |outbox, seen| {
        let took = touch_latency(outbox, seen);
        assert!(took < Duration::from_millis(20), "took {took:?}");
    });
    assert!(r.is_ok(), "{r:?}");
}

/// M2 end to end: the phone's media audio reaches the audio thread's queue, and the car's mic and a
/// touch reach the phone.
#[test]
fn fake_phone_audio_mic_touch_round_trip() {
    logs("audio");
    let (audio, audio_rx) = AudioSink::new();
    let (r, phone) = with_input_open(End::RoundTrip, Some(audio), Some("null"), |outbox, _| assert!(outbox.send(touch())));
    assert!(r.is_ok(), "{r:?}");
    let (media, pcm) = (Stream::Media, PCM.to_vec());
    let played: Vec<AudioMsg> = std::iter::from_fn(|| audio_rx.try_recv().ok()).collect();
    let focus = AudioMsg::Focus(1); // the phone's focus request before it plays, for ONEAUTO_DUCK=focus
    assert_eq!(played, [focus, AudioMsg::Start(media), AudioMsg::Data(media, pcm), AudioMsg::Stop(media), AudioMsg::EndSession]);
    assert_eq!(phone.sent(CH_MIC, MSG_AV_INPUT_OPEN_RESPONSE).len(), 1);
    assert!(!phone.sent(CH_MIC, MSG_AV_MEDIA_WITH_TIMESTAMP).is_empty(), "no mic data reached the phone");
    assert_eq!(phone.sent(CH_INPUT, INPUT_REPORT).len(), 1, "the touch did not reach the phone");
    // M2 notes 10.2, 10.8: the lines the hardware run greps for (the hardware test plan item 10).
    let lines: Vec<String> = logs("audio").into_iter().map(|(_, m)| m).collect();
    for want in ["audio focus request 1, answered 1", "audio ch 4 start, session 4", "audio ch 4 media 1: 8 bytes of PCM, timestamp 0", "audio ch 4 stop"] {
        assert!(lines.iter().any(|l| l == want), "no {want:?} in {lines:?}");
    }
}

/// R149: the music arbiter hears the session come up (after discovery) and go, the phone's focus requests and its
/// media channel's start and stop; and the unsolicited focus loss it asks for reaches the phone on the control channel.
#[test]
fn session_events_reach_the_music_arbiter() {
    let (audio, _audio_rx) = AudioSink::new();
    let (events, rx) = MediaEvents::channel();
    let (r, phone) = with_media(Duration::from_millis(100), End::RoundTrip, Some(audio), Some("null"), None, Some(events), |outbox, _| {
        assert!(outbox.send(aa_channels::audio_focus_loss_message()));
        assert!(outbox.send(touch()));
    });
    assert!(r.is_ok(), "{r:?}");
    let got: Vec<ArbIn> = rx.try_iter().collect();
    assert_eq!(got, [ArbIn::Session(true), ArbIn::PhoneFocus(1), ArbIn::PhoneMedia(true), ArbIn::PhoneMedia(false), ArbIn::Session(false)]);
    let focus = phone.sent(0, MSG_AUDIO_FOCUS_RESPONSE);
    assert!(focus.iter().any(|m| m.3 == [0x08, 0x03, 0x10, 0x01]), "the focus loss never reached the phone: {focus:?}");
}

/// T9: a touch queued before the phone opened the input channel never reached it, so the session
/// renews the outbox at that open: the queue goes and the generation moves on (1 at the session's
/// start, 2 at channel 8's open), and the input gate drops that gesture until it lifts.
#[test]
fn input_channel_open_renews_the_outbox() {
    let (r, phone) = idle_with_input_open(|outbox, _| {
        assert_eq!(outbox.generation(), 2, "the input channel's open did not renew the outbox");
        assert!(outbox.send_in(2, touch()));
    });
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(phone.sent(CH_INPUT, INPUT_REPORT).len(), 1);
}

/// R36: the renewal comes before the reply is written, so a poke on the reply sees the new generation.
#[test]
fn input_channel_open_renews_the_outbox_before_the_reply() {
    for _ in 0..50 {
        let (r, _) = with_input_open_after(Duration::ZERO, End::AwaitInput, None, None, None, |outbox, _| {
            assert_eq!(outbox.generation(), 2, "the open's reply reached the phone before the outbox was renewed");
            assert!(outbox.send_in(2, touch())); // ends the session
        });
        assert!(r.is_ok(), "{r:?}");
    }
}

#[test]
fn message_for_unopened_channel_is_dropped() {
    let (r, phone) = idle_with_input_open(|outbox, _| {
        assert!(outbox.send(Message::new(9, true, false, 0x8001, &[]))); // the mic's channel; the phone never opened it
        assert!(outbox.send(touch())); // queued after it, and it ends the session
    });
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(phone.sent(CH_INPUT, INPUT_REPORT).len(), 1);
    assert!(phone.got.iter().all(|m| m.0 != 9), "sent on channel 9, which is not open");
}

#[test]
fn version_deadline_is_60s_and_tls_10s() {
    assert_eq!(VERSION_TIMEOUT, Duration::from_secs(60));
    assert_eq!(TLS_TIMEOUT, Duration::from_secs(10));
}

/// Holds every read back for `delay`, like a phone waiting on its first-connect consent dialog.
struct Slow(FakePhone, Instant);
impl Link for Slow {
    fn read(&mut self) -> Result<Vec<u8>, TransportError> {
        if Instant::now() < self.1 {
            std::thread::sleep(Duration::from_millis(10));
            return Err(TransportError::TimedOut);
        }
        self.0.read()
    }
    fn write(&mut self, b: &[u8]) -> Result<(), TransportError> {
        self.0.write(b)
    }
}

#[test]
fn slow_version_answer_within_its_deadline_is_accepted() {
    let (fake, tls) = phone(TLS13, 6, 1, End::Shutdown);
    let mut slow = Slow(fake, Instant::now() + Duration::from_millis(150));
    let mut sink = Recorder::default();
    // Version 300 ms, TLS 100 ms: the 150 ms answer only fits the version deadline.
    let r = run_m1_within(&mut slow, tls, HeadUnitConfig::default(), &mut io(&mut sink), Duration::from_millis(300), Duration::from_millis(100));
    assert!(r.is_ok(), "{r:?}");
}

#[test]
fn ping_timer_fires_every_interval_after_start() {
    let (t0, i) = (Instant::now(), Duration::from_millis(1500));
    let mut p = PingTimer::new(i);
    assert!(!p.due(t0 + i * 10), "no pings before service discovery");
    p.start(t0);
    assert!(!p.due(t0 + i / 2));
    assert!(p.due(t0 + i));
    assert!(!p.due(t0 + i + i / 2));
    assert!(p.due(t0 + i * 2 + i / 10));
    assert!(!p.due(t0 + i * 3), "the interval counts from the last ping");
}

struct NoLink;
impl Link for NoLink {
    fn read(&mut self) -> Result<Vec<u8>, TransportError> {
        unreachable!()
    }
    fn write(&mut self, _: &[u8]) -> Result<(), TransportError> {
        unreachable!()
    }
}

#[test]
fn missing_cert_is_retried_not_fatal() {
    let missing = || Err(SessionError::Tls(TlsError::MissingFile { path: "/etc/oneauto/headunit.crt".into() }));
    assert_eq!(run_once(|| Ok(NoLink), |_| missing()), RETRY_PERMISSION);
}

#[test]
fn file_sink_appends_config_then_frames() {
    let path = std::env::temp_dir().join(format!("oneauto_capture_{}.h264", std::process::id()));
    let mut sink = FileSink::new(&path).unwrap();
    sink.start(&projection(1920, 1080));
    sink.config(SPS_PPS);
    sink.frame(0, &nal(0));
    sink.frame(1000, &nal(1));
    sink.stop();
    assert_eq!(std::fs::read(&path).unwrap(), [SPS_PPS, &nal(0), &nal(1)].concat());
    std::fs::remove_file(&path).unwrap();
}

static RECORDS: Mutex<Vec<(log::Level, String)>> = Mutex::new(Vec::new());

struct Capture;
impl log::Log for Capture {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }
    fn log(&self, r: &log::Record) {
        RECORDS.lock().unwrap().push((r.level(), r.args().to_string()));
    }
    fn flush(&self) {}
}

/// The log lines so far that mention `about`.
fn logs(about: &str) -> Vec<(log::Level, String)> {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        log::set_logger(&Capture).unwrap();
        log::set_max_level(log::LevelFilter::Info);
    });
    RECORDS.lock().unwrap().iter().filter(|(_, m)| m.contains(about)).cloned().collect()
}

/// A session with a phone that opens the mic (`End::Mic` or `End::MicClose`), and a mic thread on
/// `device`. The outbox and a `Mic` come back too: while one is held, the thread runs on, so only a
/// close stops it.
fn run_with_mic(end: End, device: &str) -> (Result<(), SessionError>, FakePhone, Outbox, Mic) {
    logs(device);
    let (mut fake, tls) = phone(TLS13, 6, 0, end);
    let (outbox, gate) = (Outbox::new(), FirstCommit::new());
    gate.signal();
    let mic = Mic::spawn(outbox.clone(), Some(device.into()), gate, None);
    let mut sink = Recorder::default();
    let io = &mut SessionIo { video: &mut sink, outbox: outbox.clone(), projection: SessionProjection::new(), audio: None, mic: Some(mic.clone()), settings: None, metadata: Metadata::new(), media: None };
    (run_m1(&mut fake, tls, HeadUnitConfig::default(), io), fake, outbox, mic)
}

#[test]
fn session_end_closes_the_mic() {
    let (r, phone, outbox, _mic) = run_with_mic(End::Mic, "null");
    assert!(r.is_ok(), "{r:?}");
    assert!(!phone.sent(CH_MIC, MSG_AV_MEDIA_WITH_TIMESTAMP).is_empty(), "the mic data never reached the phone");
    std::thread::sleep(Duration::from_millis(20)); // a period in flight at the end may still be sent
    let next = outbox.open(); // as the next session does
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(next.try_recv(), None, "the mic still sends after its session ended");
}

#[test]
fn missing_mic_answers_open_and_logs() {
    let (r, phone, ..) = run_with_mic(End::Mic, "hw:CARD=nosuch");
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(phone.sent(CH_MIC, MSG_AV_INPUT_OPEN_RESPONSE).len(), 1);
    assert_eq!(phone.sent(CH_MIC, MSG_AV_START_INDICATION).len(), 1);
    assert!(phone.sent(CH_MIC, MSG_AV_MEDIA_WITH_TIMESTAMP).is_empty());
    let errors: Vec<_> = logs("nosuch").into_iter().filter(|(l, _)| *l == log::Level::Error).collect();
    assert_eq!(errors.len(), 1, "one error for the one open: {errors:?}");
}

/// M2 notes 4.6: once the head unit answers the phone's close, no more mic data follows it, however
/// many periods were queued, and the mic thread stops.
#[test]
fn phone_close_stops_mic_data() {
    // plug:null is the null PCM under a name no other test uses, so its log lines are this test's.
    let (r, phone, _, _mic) = run_with_mic(End::MicClose, "plug:null");
    assert!(r.is_ok(), "{r:?}");
    let mic: Vec<u16> = phone.got.iter().filter(|m| m.0 == CH_MIC).map(|m| m.2).collect();
    let answered = mic.iter().enumerate().filter(|(_, id)| **id == MSG_AV_INPUT_OPEN_RESPONSE).nth(1).map(|(i, _)| i);
    let answered = answered.expect("the head unit never answered the close");
    assert!(mic[..answered].contains(&MSG_AV_MEDIA_WITH_TIMESTAMP), "no mic data before the close");
    let late = mic[answered..].iter().filter(|id| **id == MSG_AV_MEDIA_WITH_TIMESTAMP).count();
    assert_eq!(late, 0, "mic data after the close's answer");
    // The phone idled for a ping (1.5 s) after its close: a thread closed by it has long said so.
    let closed = logs("plug:null").iter().any(|(_, m)| m.contains("closed"));
    assert!(closed, "the mic thread still ran when the session ended: {:?}", logs("plug:null"));
    // M2 notes 4.5: the phone's one ack, counted and logged at its close (the hardware test plan item 11).
    let acks = logs("acks from the phone");
    assert!(acks.iter().any(|(_, m)| m == "mic: 1 acks from the phone since the open, for 1 messages"), "{acks:?}");
}

/// The sensor batches the head unit sent, in order: (night, restrictions), one of them set.
fn batches(phone: &FakePhone) -> Vec<(Option<bool>, Option<i32>)> {
    phone
        .sent(CH_SENSOR, MSG_SENSOR_EVENT)
        .iter()
        .map(|m| {
            let e = SensorEvent::decode(&m.3[..]).unwrap();
            assert_eq!(m.1, 0x0b);
            (e.night_mode.first().and_then(|n| n.night_mode), e.driving_status.first().map(|d| d.restrictions))
        })
        .collect()
}

fn hub() -> SettingsHub {
    SettingsHub::new(Settings::default(), std::env::temp_dir().join(format!("oneauto_m1_sensor_{}.toml", std::process::id())))
}

const SETTLE: Duration = Duration::from_millis(150);

/// m3-protocol 2.5: one batch per real night or bench change, none for anything else.
#[test]
fn toggle_pushes_one_batch_only_on_change() {
    let hub = hub();
    let h = hub.clone();
    let (r, phone) = with_input_open_after(SETTLE, End::Sensor, None, None, Some(hub), move |outbox, _| {
        let step = |f: &dyn Fn()| {
            f();
            std::thread::sleep(SETTLE);
        };
        step(&|| h.update(|s| s.night = true));
        step(&|| h.update(|s| s.night = true));
        step(&|| h.set_bench(true));
        step(&|| h.update(|s| s.volume = 10));
        step(&|| h.update(|s| s.dpi = 200));
        assert!(outbox.send(touch())); // ends the session
    });
    assert!(r.is_ok(), "{r:?}");
    // the two start replies (driving 31, night off), then the two pushes
    assert_eq!(batches(&phone), [(None, Some(31)), (Some(false), None), (Some(true), None), (None, Some(0))]);
}

/// A start request after a toggle gets the toggled value (same source as the push).
#[test]
fn session_starts_from_the_hub() {
    let hub = hub();
    hub.update(|s| s.night = true);
    hub.set_bench(true);
    let (r, phone) = with_input_open_after(SETTLE, End::Sensor, None, None, Some(hub), |outbox, _| assert!(outbox.send(touch())));
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(batches(&phone), [(None, Some(0)), (Some(true), None)]);
}

/// Before the phone opens channel 1 nothing is pushed, and the subscription still gets the value.
#[test]
fn no_push_before_channel_1_opens() {
    let hub = hub();
    let h = hub.clone();
    let (r, phone) = with_input_open_after(SETTLE, End::AwaitInput, None, None, Some(hub), move |outbox, _| {
        h.update(|s| s.night = true);
        h.set_bench(true);
        std::thread::sleep(SETTLE);
        assert!(outbox.send(touch()));
    });
    assert!(r.is_ok(), "{r:?}");
    assert!(phone.sent(CH_SENSOR, MSG_SENSOR_EVENT).is_empty());
}

/// A night change between the start values and the session's version snapshot must not be lost.
#[test]
fn night_change_during_handshake_is_pushed() {
    let hub = hub();
    let h = hub.clone();
    let (mut fake, tls) = phone(TLS13, 6, 0, End::Sensor);
    fake.on_auth = Some(Box::new(move || h.update(|s| s.night = true)));
    let (tx, seen) = mpsc::channel();
    fake.tell = Some(tx);
    let outbox = Outbox::new();
    let hu_outbox = outbox.clone();
    let hu = std::thread::spawn(move || {
        let mut sink = Recorder::default();
        let io = &mut SessionIo { video: &mut sink, outbox: hu_outbox, projection: SessionProjection::new(), audio: None, mic: None, settings: Some(hub), metadata: Metadata::new(), media: None };
        (run_m1(&mut fake, tls, HeadUnitConfig::default(), io), fake)
    });
    let opened = std::iter::from_fn(|| seen.recv_timeout(Duration::from_secs(5)).ok()).any(|(ch, id, _)| (ch, id) == (CH_INPUT, MSG_CHANNEL_OPEN_RESPONSE));
    assert!(opened);
    std::thread::sleep(SETTLE);
    assert!(outbox.send(touch()));
    let (r, phone) = hu.join().unwrap();
    assert!(r.is_ok(), "{r:?}");
    let night: Vec<_> = batches(&phone).into_iter().filter_map(|b| b.0).collect();
    assert_eq!(night.iter().filter(|n| **n).count(), 1, "{night:?}");
    assert_eq!(night.last(), Some(&true), "the phone was left with a stale night value: {night:?}");
}

/// G5, M3 end to end: the phone opens the sensors (1), navigation (12) and media status (13); its next
/// turn (0x8004) and song (0x8003) reach the metadata, a night toggle in the hub reaches it as a sensor
/// batch, its native focus request is answered native (`08 02 10 00`), and the Android Auto button's
/// projected message (`08 01 10 01`) reaches it through the outbox.
#[test]
fn fake_phone_g5_round_trip() {
    let (hub, metadata, outbox) = (hub(), Metadata::new(), Outbox::new());
    let (mut fake, tls) = phone(TLS13, 6, 0, End::G5);
    let (tx, seen) = mpsc::channel();
    fake.tell = Some(tx);
    let (h, m, o) = (hub.clone(), metadata.clone(), outbox.clone());
    let hu = std::thread::spawn(move || {
        let mut sink = Recorder::default();
        let io = &mut SessionIo { video: &mut sink, outbox: o, projection: SessionProjection::new(), audio: None, mic: None, settings: Some(h), metadata: m, media: None };
        (run_m1(&mut fake, tls, HeadUnitConfig::default(), io), fake, sink.0)
    });
    // The setup's projected indication, then the native answer: by then the phone's setup is over.
    let focus = std::iter::from_fn(|| seen.recv_timeout(Duration::from_secs(5)).ok()).filter(|&(ch, id, _)| (ch, id) == (CH_VIDEO, MSG_VIDEO_FOCUS_INDICATION));
    assert_eq!(focus.take(2).count(), 2, "the native focus request was never answered");
    let during = metadata.snapshot();
    assert_eq!(during.nav.next_turn.map(|t| t.road).as_deref(), Some("Main St"));
    assert_eq!(during.media.track.and_then(|t| t.song).as_deref(), Some("Song"));
    hub.update(|s| s.night = true);
    std::thread::sleep(SETTLE);
    assert!(outbox.send(focus_projected_message())); // the Android Auto button
    assert!(outbox.send(touch())); // ends the session
    let (r, phone, video) = hu.join().unwrap();
    assert!(r.is_ok(), "{r:?}");
    // the two start replies (driving 31, night off), then the toggle's push
    assert_eq!(batches(&phone), [(None, Some(31)), (Some(false), None), (Some(true), None)]);
    assert_eq!(focus_sent(&phone), [[0x08, 1, 0x10, 0], [0x08, 2, 0x10, 0], [0x08, 1, 0x10, 1]], "setup's projected, native, the button's");
    assert!(video.iter().any(|v| v == "native"), "the display was not told: {video:?}");
}
