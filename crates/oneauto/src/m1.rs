// SPDX-License-Identifier: GPL-3.0-or-later
//! M1 session: version exchange, TLS inside `SslHandshake` messages, `AuthComplete`, then the
//! encrypted session (docs/protocol/transport-and-session.md section 4). Video events go to a `VideoSink`, audio to an
//! `AudioSink`, the phone's mic open and close to the `Mic`; other threads' messages (the mic's
//! among them) come in through the `Outbox`.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use aa_channels::{CH_INPUT, CH_MEDIA_AUDIO, CH_MIC, CH_SENSOR, HeadUnitConfig, handlers, sensor_batch};
use aa_proto::ids::{MSG_AUTH_COMPLETE, MSG_PING_REQUEST, MSG_SERVICE_DISCOVERY_REQUEST, MSG_SSL_HANDSHAKE};
use aa_proto::pb::{AuthComplete, PingRequest};
use aa_session::frame::{FLAG_ENCRYPTED, encode};
use aa_session::message::{Message, Reassembler, frame_flags};
use aa_session::reader::FrameReader;
use aa_session::session::{CH_CONTROL, Event, HeadUnitInfo, Session};
use aa_session::tls::TlsClient;
use aa_session::version::{PROTOCOL_VERSION, parse_version_response, version_request};
use aa_transport::error::TransportError;
use aa_transport::usb::Link;
use prost::Message as _;

use crate::audio::mic::Mic;
use crate::audio::{AudioSink, Stream};
use crate::media::arbiter::{ArbIn, MediaEvents};
use crate::metadata::Metadata;
use crate::outbox::{Outbox, OutboxRx};
use crate::screen::SessionProjection;
use crate::session::SessionError;
use crate::settings::SettingsHub;
use crate::video::VideoSink;
use crate::video::gop::describe;

/// LIVI's interval; well inside the 8 s timeout phones ask for (docs/protocol/transport-and-session.md 5.12).
pub const PING_INTERVAL: Duration = Duration::from_millis(1500);
const VERSION_MISMATCH: u16 = 0xffff;

/// Says when the next ping is due. Silent until `start`, which comes after service discovery.
pub struct PingTimer {
    interval: Duration,
    last: Option<Instant>,
}

impl PingTimer {
    pub fn new(interval: Duration) -> Self {
        Self { interval, last: None }
    }

    pub fn start(&mut self, now: Instant) {
        self.last = Some(now);
    }

    /// True once `interval` has passed since `start` or the last true.
    pub fn due(&mut self, now: Instant) -> bool {
        match self.last {
            Some(last) if now.saturating_duration_since(last) >= self.interval => {
                self.last = Some(now);
                true
            }
            _ => false,
        }
    }
}

struct Wire<'a, L> {
    link: &'a mut L,
    tls: TlsClient,
    frames: FrameReader,
    reasm: Reassembler,
}

impl<L: Link> Wire<'_, L> {
    /// The next whole message, decrypted; `None` when a read timed out with nothing buffered.
    fn next(&mut self) -> Result<Option<Message>, SessionError> {
        loop {
            crate::health::SESSION.beat(); // each read: the link's 10 ms timeout keeps it coming while the phone is quiet
            while let Some(mut f) = self.frames.next_frame()? {
                let payload = std::mem::take(&mut f.payload);
                let plain = if f.flags & FLAG_ENCRYPTED != 0 { self.tls.decrypt(&payload)? } else { payload };
                if let Some(m) = self.reasm.push(&f, plain)? {
                    return Ok(Some(m));
                }
            }
            match self.link.read() {
                Ok(bytes) => self.frames.push(&bytes),
                Err(TransportError::TimedOut) => return Ok(None),
                Err(e) => return Err(e.into()),
            }
        }
    }

    /// One frame per message; encrypted messages are sealed by TLS first.
    fn send(&mut self, m: &Message) -> Result<(), SessionError> {
        let payload = if m.encrypted { self.tls.encrypt(&m.body)? } else { m.body.clone() };
        Ok(self.link.write(&encode(m.channel, frame_flags(m), &payload)?)?)
    }

    /// Feeds the phone's TLS records (if any) and sends back whatever TLS answers.
    fn handshake(&mut self, records: Option<&[u8]>) -> Result<(), SessionError> {
        let out = match records {
            Some(r) => self.tls.on_handshake(r)?,
            None => self.tls.start()?,
        };
        if out.is_empty() {
            return Ok(());
        }
        self.send(&Message::new(CH_CONTROL, false, false, MSG_SSL_HANDSHAKE, &out))
    }
}

fn is_handshake(m: &Message) -> bool {
    m.channel == CH_CONTROL && !m.encrypted && m.id() == Some(MSG_SSL_HANDSHAKE)
}

fn unexpected(what: &str, m: &Message) -> String {
    format!("expected {what}, got message {:?} on channel {}", m.id(), m.channel)
}

/// What a session talks to besides the phone.
pub struct SessionIo<'a> {
    pub video: &'a mut dyn VideoSink,
    /// Open while the session runs; it sends what other threads queue on channels the phone opened.
    pub outbox: Outbox,
    /// The session's projection while it runs, `None` once it returns.
    pub projection: SessionProjection,
    /// The session's audio, for the audio thread; it is told when the session ends, however it ends.
    pub audio: Option<AudioSink>,
    /// The mic thread: opened and closed as the phone asks, and closed when the session ends, however it ends.
    pub mic: Option<Mic>,
    /// Night and bench mode for the sensors, at the start and as they change. `None`: defaults, no pushes.
    pub settings: Option<SettingsHub>,
    /// The phone's nav and media values while the session runs; cleared when it ends, however it ends.
    pub metadata: Metadata,
    /// The music arbiter (R149): the session's up and down, the phone's focus requests, its media channel's start
    /// and stop, and voice sessions. Told the session ended, however it ends.
    pub media: Option<MediaEvents>,
}

/// Runs one session until the phone shuts it down (`Ok`) or something fails. Calls
/// `io.video.stop()` before returning either way.
pub fn run_m1<L: Link>(link: &mut L, tls: TlsClient, cfg: HeadUnitConfig, io: &mut SessionIo) -> Result<(), SessionError> {
    run_m1_within(link, tls, cfg, io, VERSION_TIMEOUT, TLS_TIMEOUT)
}

/// How long the phone gets to answer the version request: its first-connect consent dialog can hold the answer.
pub const VERSION_TIMEOUT: Duration = Duration::from_secs(60);
/// How long the phone gets to finish the TLS handshake.
pub const TLS_TIMEOUT: Duration = Duration::from_secs(10);

/// `run_m1` with `version` and `tls_timeout` in place of `VERSION_TIMEOUT` and `TLS_TIMEOUT`.
pub fn run_m1_within<L: Link>(
    link: &mut L,
    tls: TlsClient,
    cfg: HeadUnitConfig,
    io: &mut SessionIo,
    version: Duration,
    tls_timeout: Duration,
) -> Result<(), SessionError> {
    io.projection.set(Some(cfg.projection()));
    let _ended = Ended(io.projection.clone(), io.outbox.clone(), io.audio.clone(), io.mic.clone(), io.metadata.clone(), io.media.clone());
    io.metadata.set_wireless(link.wireless());
    let mut out = Drain { rx: io.outbox.open(), sent: 0, dropped: 0 };
    let mut wire = Wire { link, tls, frames: FrameReader::default(), reasm: Reassembler::default() };
    let result = session(&mut wire, cfg, io, &mut out, version, tls_timeout);
    io.video.stop();
    log::info!("outbox: sent {}, dropped {}", out.sent, out.dropped);
    result
}

/// Clears the session's projection and metadata, closes its outbox and mic, ends its audio and tells the music
/// arbiter however `run_m1` ends, a panic included.
struct Ended(SessionProjection, Outbox, Option<AudioSink>, Option<Mic>, Metadata, Option<MediaEvents>);

impl Drop for Ended {
    fn drop(&mut self) {
        self.0.set(None);
        self.1.close();
        self.2.iter().for_each(AudioSink::end_session);
        self.3.iter().for_each(Mic::close);
        self.4.clear();
        self.5.iter().for_each(|m| m.send(ArbIn::Session(false)));
    }
}

/// The session's end of the outbox, with counts for the closing log line.
struct Drain {
    rx: OutboxRx,
    sent: u32,
    dropped: u32,
}

fn session<L: Link>(
    w: &mut Wire<L>,
    mut cfg: HeadUnitConfig,
    io: &mut SessionIo,
    out: &mut Drain,
    version_timeout: Duration,
    tls_timeout: Duration,
) -> Result<(), SessionError> {
    let silent = |what: &str, within: Duration| SessionError::Protocol(format!("phone did not {what} within {within:?}"));
    w.link.write(&version_request())?;
    let deadline = Instant::now() + version_timeout;
    let version = loop {
        if let Some(m) = w.next()? {
            break parse_version_response(&m.body).ok_or_else(|| SessionError::Protocol(unexpected("a version response", &m)))?;
        }
        if Instant::now() >= deadline {
            return Err(silent("answer the version request", version_timeout));
        }
    };
    if version.status == VERSION_MISMATCH {
        let (major, minor) = PROTOCOL_VERSION;
        let msg = format!("phone rejected protocol {major}.{minor} (it speaks {}.{})", version.major, version.minor);
        return Err(SessionError::Protocol(msg));
    }
    log::info!("phone speaks protocol {}.{}", version.major, version.minor);
    cfg.phone_major = version.major; // before handlers(): video and audio acks depend on it
    // The version first, then the values: a racing update can only make the loop re-read, never miss.
    let mut seen = io.settings.as_ref().map(SettingsHub::version);
    if let Some(h) = &io.settings {
        (cfg.night, cfg.bench_mode) = (h.get().night, h.bench());
    }

    w.handshake(None)?;
    let deadline = Instant::now() + tls_timeout;
    while w.tls.is_handshaking() {
        if Instant::now() >= deadline {
            return Err(silent("finish the TLS handshake", tls_timeout));
        }
        match w.next()? {
            Some(m) if is_handshake(&m) => w.handshake(Some(m.payload()))?,
            Some(m) => log::info!("ignored during the TLS handshake: {}", unexpected("SslHandshake", &m)),
            None => {}
        }
    }
    let auth = AuthComplete { status: 0 }.encode_to_vec();
    w.send(&Message::new(CH_CONTROL, false, false, MSG_AUTH_COMPLETE, &auth))?;
    log::info!("TLS handshake complete ({})", w.tls.version().as_deref().unwrap_or("version unknown"));
    w.link.established();

    let mut session = Session::new(HeadUnitInfo::default(), handlers(&cfg));
    let mut ping = PingTimer::new(PING_INTERVAL);
    let mut unhandled = Unhandled::default();
    let (sink, mic) = (&mut *io.video, io.mic.as_ref());
    // Whether the phone has the mic open. Mic data queued before its close is dropped here, not sent
    // after the close's answer (M2 notes 4.6); the mic thread stops on its own within a period.
    let mut mic_open = false;
    // What the sensors report now: the start reply reads `cfg.live`, so it is updated before any push.
    let (mut night, mut bench) = (cfg.night, cfg.bench_mode);
    let audio = |channel| io.audio.as_ref().zip(Stream::from_channel(channel));
    let media = |i| io.media.iter().for_each(|m| m.send(i));
    // One-shot stream diagnostics (R93): the first codec config and the first 3 media messages.
    let (mut config_logged, mut media_logged) = (false, 0);
    loop {
        match w.next()? {
            // TLS 1.3 records sent after our Finished (session tickets) still come as SslHandshake.
            Some(m) if is_handshake(&m) => w.handshake(Some(m.payload()))?,
            Some(m) => {
                let input_was_open = session.is_open(CH_INPUT);
                let (replies, events) = session.on_message(&m);
                // Round 2 (G): what this phone sends that nothing here uses, for the next hardware log.
                if replies.is_empty() && events.iter().all(|e| matches!(e, Event::Info(_)))
                    && let Some(line) = unhandled.seen(m.channel, m.id(), m.payload().len())
                {
                    log::debug!("{line}");
                }
                // A touch queued before the phone opened the input channel never reached it: a new queue
                // drops it and moves the generation on, so the input gate drops that gesture until it lifts.
                // Before the replies: the phone may send its first touch-ready traffic as soon as it has them.
                if !input_was_open && session.is_open(CH_INPUT) {
                    let before = std::mem::replace(&mut out.rx, io.outbox.open());
                    out.dropped += std::iter::from_fn(|| before.try_recv()).count() as u32;
                }
                for r in &replies {
                    w.send(r)?;
                }
                if m.channel == CH_CONTROL && m.id() == Some(MSG_SERVICE_DISCOVERY_REQUEST) {
                    ping.start(Instant::now());
                    media(ArbIn::Session(true)); // after discovery's answer: the phone knows our channels
                }
                for e in events {
                    match e {
                        Event::VideoStart { .. } => sink.start(&cfg.projection()),
                        Event::VideoConfig(c) => {
                            if !std::mem::replace(&mut config_logged, true) {
                                log::info!("video config (id 1): {}", describe(&c));
                            }
                            sink.config(&c)
                        }
                        Event::VideoFrame { pts_us, data } => {
                            if media_logged < 3 {
                                media_logged += 1;
                                log::info!("video media {media_logged} (id 0, pts {pts_us}): {}", describe(&data));
                            }
                            sink.frame(pts_us, &data)
                        }
                        Event::VideoStop => sink.stop(),
                        Event::NativeFocus => sink.native(),
                        Event::ProjectedFocus => sink.projected(),
                        Event::Info(text) => log::info!("{text}"),
                        Event::AudioStart { channel } => {
                            if channel == CH_MEDIA_AUDIO {
                                media(ArbIn::PhoneMedia(true));
                            }
                            if let Some((a, s)) = audio(channel) {
                                a.start(s)
                            }
                        }
                        Event::AudioData { channel, pcm } => {
                            if let Some((a, s)) = audio(channel) {
                                a.data(s, pcm)
                            }
                        }
                        Event::AudioStop { channel } => {
                            if channel == CH_MEDIA_AUDIO {
                                media(ArbIn::PhoneMedia(false));
                            }
                            if let Some((a, s)) = audio(channel) {
                                a.stop(s)
                            }
                        }
                        Event::AudioFocus { request } => {
                            io.audio.iter().for_each(|a| a.focus(request));
                            media(ArbIn::PhoneFocus(request));
                        }
                        Event::VoiceSession(on) => media(ArbIn::Voice(on)),
                        Event::MicOpen => {
                            mic_open = true;
                            mic.iter().for_each(|m| m.open())
                        }
                        Event::MicClose => {
                            mic_open = false;
                            mic.iter().for_each(|m| m.close())
                        }
                        Event::Shutdown => return Ok(()),
                        Event::NavStatus(u) => io.metadata.apply_nav(u),
                        Event::MediaStatus(u) => io.metadata.apply_media(u),
                        Event::Phone(name) => io.metadata.set_phone(name),
                        Event::Battery { level, critical } => io.metadata.set_battery(level, critical),
                    }
                }
            }
            None => {}
        }
        // Bench mode has no version (it is not saved), so it is read on every pass; the rest only when the version moves.
        if let Some(h) = &io.settings {
            let version = h.version();
            let (n, b) = if Some(version) == seen { (night, h.bench()) } else { (h.get().night, h.bench()) };
            seen = Some(version);
            if (n, b) != (night, bench) {
                cfg.live.set(n, b);
                if session.is_open(CH_SENSOR) {
                    if n != night {
                        w.send(&sensor_batch(Some(n), None))?;
                    }
                    if b != bench {
                        w.send(&sensor_batch(None, Some(if b { 0 } else { 31 })))?;
                    }
                }
                (night, bench) = (n, b);
            }
        }
        // A message for a channel the phone has not opened (yet) would be refused: drop it. The control channel is
        // never opened, and always there (R149's focus loss).
        while let Some(m) = out.rx.try_recv() {
            if (m.channel == CH_CONTROL || session.is_open(m.channel)) && (m.channel != CH_MIC || mic_open) {
                w.send(&m)?;
                out.sent += 1;
            } else {
                out.dropped += 1;
            }
        }
        if ping.due(Instant::now()) {
            // Opaque to the phone; wall-clock nanoseconds like LIVI.
            let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos() as i64);
            let body = PingRequest { timestamp, ..Default::default() }.encode_to_vec();
            w.send(&Message::new(CH_CONTROL, true, false, MSG_PING_REQUEST, &body))?;
        }
    }
}

/// Messages the phone sends that nothing here acts on (no reply, no event but a log line): one debug line per channel
/// and id at its 1st, 2nd, 4th, 8th ... arrival, with the channel's name and the payload's length; at most
/// `UNHANDLED_IDS` pairs are counted (a phone inventing ids can't grow it).
#[derive(Default)]
pub struct Unhandled(std::collections::HashMap<(u8, Option<u16>), u32>);

const UNHANDLED_IDS: usize = 256;

impl Unhandled {
    pub fn seen(&mut self, channel: u8, id: Option<u16>, len: usize) -> Option<String> {
        if self.0.len() >= UNHANDLED_IDS && !self.0.contains_key(&(channel, id)) {
            return None;
        }
        let n = self.0.entry((channel, id)).or_insert(0);
        *n = n.saturating_add(1);
        let name = match channel {
            0 => "control",
            1 => "sensor",
            3 => "video",
            4 => "media audio",
            5 => "speech audio",
            6 => "system audio",
            8 => "input",
            9 => "mic",
            10 => "bluetooth",
            12 => "navigation",
            13 => "media status",
            _ => "unknown",
        };
        let id = id.map_or("no id".to_string(), |id| format!("{id:#06x}"));
        n.is_power_of_two().then(|| format!("unhandled: ch {channel} ({name}) {id}, {len} bytes (#{n})"))
    }
}

#[cfg(test)]
mod unhandled_tests {
    use super::Unhandled;

    /// Round 2 (G): each unhandled channel and id is logged at its 1st, 2nd, 4th ... arrival, named; the counts are
    /// bounded however many ids a phone sends.
    #[test]
    fn unhandled_ids_logged_thinned_and_bounded() {
        let mut u = Unhandled::default();
        let lines: Vec<String> = (0..10).filter_map(|_| u.seen(12, Some(0x8008), 40)).collect();
        assert_eq!(lines.len(), 4, "the 1st, 2nd, 4th and 8th");
        assert_eq!(lines[0], "unhandled: ch 12 (navigation) 0x8008, 40 bytes (#1)");
        assert_eq!(u.seen(13, Some(0x8002), 3).as_deref(), Some("unhandled: ch 13 (media status) 0x8002, 3 bytes (#1)"));
        for id in 0..2000u16 {
            u.seen(7, Some(id), 1);
        }
        assert!(u.0.len() <= 256);
        assert!(u.seen(12, Some(0x8008), 40).is_none(), "the 11th: not a power of two");
    }
}
