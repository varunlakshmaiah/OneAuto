// SPDX-License-Identifier: GPL-3.0-or-later
//! Bluetooth music (the maintainer's O-3; docs/design/bluetooth-calls-and-music.md section 9, RB14–RB16): OneAuto is an A2DP sink. It registers a
//! `MediaEndpoint1` per codec with BlueZ's `Media1`, BlueZ hands it each stream's `MediaTransport1`, and when the phone
//! starts playing (the transport goes `pending`) the wireless thread acquires the transport's socket and a reader
//! thread decodes its packets into a `Feed` that OneAuto's mixer plays (`MusicAudio`).
//!
//! Tier 2 like the HFP profile: the endpoints are registered with it, after the first frame; nothing else runs until a
//! phone streams. A phone projecting Android Auto doesn't stream too: its media is Android Auto's (RB14).

use std::collections::HashMap;
use std::io::{ErrorKind, Read};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use oneauto_btmusic::caps::{self, AAC, Config, SBC};
use oneauto_btmusic::sbc::SbcPayload;
use oneauto_btmusic::{Codec, Feed, FeedStats, Receiver};
use zbus::blocking::Connection;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

use crate::avrcp::{Avrcp, MusicCmd, Track, absolute, percent};
use crate::bluez::BluezError;
use crate::run::Shared;

pub const A2DP_SINK_UUID: &str = "0000110b-0000-1000-8000-00805f9b34fb";
pub const A2DP_SOURCE_UUID: &str = "0000110a-0000-1000-8000-00805f9b34fb";
pub const SBC_PATH: &str = "/org/oneauto/a2dp/sbc";
pub const AAC_PATH: &str = "/org/oneauto/a2dp/aac";
const TRANSPORT: &str = "org.bluez.MediaTransport1";
const BLUEZ: &str = "org.bluez";
/// The largest media packet read: an EDR link's L2CAP MTU is under 1 KB; 4 KB leaves room.
const PACKET: usize = 4096;
/// At most this many configured transports are followed (one a phone; a few phones).
const MAX_TRANSPORTS: usize = 4;

/// Where Bluetooth music plays: OneAuto's mixer, a fake in tests.
pub trait MusicAudio: Send + Sync {
    /// A stream starts: the mixer plays `feed` from now (as music, ducked and arbitrated like it).
    fn start(&self, feed: Feed);
    /// The stream is over.
    fn stop(&self);
    /// AAC is offered (its decoder is on this system): a cheap check, made at registration, before any decoder.
    fn aac_offered(&self) -> bool {
        false
    }
    /// An AAC decoder for a stream at `rate`, for `decode`'s default.
    fn aac(&self, _rate: u32, _channels: u8) -> Option<Box<dyn Codec>> {
        None
    }
    /// The stream's decoding: the transport's packets (`config`) into `feed`, until stopped or the transport ends.
    /// M5 (security review 0.12.0): OneAuto's own hands the socket to its restricted `oneauto-btaudio` process and
    /// copies the PCM it sends back; this default decodes in this process (the tests' fake mixer).
    fn decode(&self, transport: std::os::fd::OwnedFd, config: Config, feed: Feed) -> Result<Box<dyn Decoding>, String> {
        let codec: Box<dyn Codec> = match config.codec {
            AAC => self.aac(config.rate, config.channels).ok_or("no AAC decoder could be made")?,
            _ => Box::new(SbcPayload::default()),
        };
        let stop = Arc::new(AtomicBool::new(false));
        let rx = Receiver::new(codec, feed.clone());
        let (s, halt) = (UnixStream::from(transport), stop.clone());
        let thread = std::thread::Builder::new().name("bt-a2dp".into()).spawn(move || read(s, rx, feed, &halt)).map_err(|e| format!("no reader thread: {e}"))?;
        Ok(Box::new(InProcess { stop, thread: Some(thread) }))
    }
}

/// One stream's decoding while it runs.
pub trait Decoding: Send {
    /// Ends it, and returns once it has.
    fn stop(self: Box<Self>);
}

/// `MusicAudio::decode`'s default: a reader thread here.
struct InProcess {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Decoding for InProcess {
    fn stop(mut self: Box<Self>) {
        self.stop.store(true, Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// A transport BlueZ configured on one of our endpoints, and its reader while it streams.
struct Transport {
    path: String,
    device: String,
    config: Config,
    reader: Option<Reader>,
    /// Its A2DP link was dropped once for not being allowed to stream.
    refused: bool,
}

struct Reader {
    decoding: Box<dyn Decoding>,
    feed: Feed,
}

impl Reader {
    fn end(self) {
        self.decoding.stop();
    }
}

/// The music side's state, in `Shared`.
#[derive(Default)]
pub(crate) struct Music {
    transports: Mutex<Vec<Transport>>,
    /// Said once: this BlueZ has no `Media1` (built without its audio plugins).
    missing: AtomicBool,
    /// AVRCP: the controller, the wireless thread's alone (its D-Bus calls are made without the UI's locks); what it
    /// last showed; and what the UI asked for its next tick.
    avrcp: Mutex<Avrcp>,
    shown: Mutex<Avrcp>,
    asked: Mutex<(Vec<MusicCmd>, Option<u8>)>,
}

/// What the UI shows of the stream (the Now Playing model, Diagnostics).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MusicView {
    /// The phone's address, and its configuration ("SBC · 44.1 kHz").
    pub address: String,
    pub format: String,
    /// Its audio plays now.
    pub streaming: bool,
    pub stats: FeedStats,
    /// AVRCP: the phone's name, its player ("Spotify") and status ("playing", "paused", "stopped"), the track and
    /// where it is.
    pub name: String,
    pub app: String,
    pub status: String,
    pub track: Track,
    pub position_ms: u64,
    /// Absolute volume, as a percent, and how many times the phone changed it (its volume keys): OneAuto's volume
    /// follows each change.
    pub volume: Option<u8>,
    pub volume_seq: u64,
}

/// Registers the endpoints with BlueZ's `Media1` on hci0: SBC always, AAC when OneAuto can decode it. A BlueZ without
/// its audio plugins has no `Media1`: said once, and calls go on without music.
pub(crate) fn register(conn: &Connection, sh: &Arc<Shared>) -> zbus::Result<()> {
    let Some(audio) = sh.music_audio() else { return Ok(()) };
    let server = conn.object_server();
    let mut ends = vec![(SBC_PATH, SBC, caps::SBC_CAPS.to_vec())];
    if audio.aac_offered() {
        ends.push((AAC_PATH, AAC, caps::AAC_CAPS.to_vec()));
    }
    for (path, codec, capabilities) in ends {
        server.at(path, Endpoint { codec, sh: sh.clone() })?;
        let props: HashMap<&str, Value> = HashMap::from([
            ("UUID", Value::from(A2DP_SINK_UUID)),
            ("Codec", Value::from(codec)),
            ("Capabilities", Value::from(capabilities)),
        ]);
        let obj = OwnedObjectPath::try_from(path).map_err(zbus::Error::from)?;
        match conn.call_method(Some(BLUEZ), crate::bluez::ADAPTER, Some("org.bluez.Media1"), "RegisterEndpoint", &(obj, props)) {
            Ok(_) => log::info!("music: A2DP sink endpoint {path} registered"),
            Err(zbus::Error::MethodError(name, _, _)) if name.as_str() == "org.bluez.Error.AlreadyExists" => {}
            Err(zbus::Error::MethodError(name, _, _)) if name.as_str().starts_with("org.freedesktop.DBus.Error.Unknown") => {
                if !sh.music.missing.swap(true, Relaxed) {
                    log::warn!("music: this BlueZ has no Media1 (its audio plugins aren't built in): no Bluetooth music");
                }
                return Ok(());
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// `org.bluez.MediaEndpoint1` for one codec.
struct Endpoint {
    codec: u8,
    sh: Arc<Shared>,
}

#[zbus::interface(name = "org.bluez.MediaEndpoint1")]
impl Endpoint {
    /// BlueZ configured a stream with a phone: remembered until it streams. Refused if the configuration isn't one
    /// OneAuto offered, or there are already MAX_TRANSPORTS.
    fn set_configuration(&self, #[zbus(header)] h: zbus::message::Header<'_>, transport: OwnedObjectPath, props: HashMap<String, OwnedValue>) -> Result<(), BluezError> {
        let sender = h.sender().map(|s| s.to_string());
        if !self.sh.sent_by_bluez(sender.as_deref()) {
            return Err(BluezError::Rejected("not from BlueZ".into()));
        }
        let bytes = props.get("Configuration").and_then(|v| Vec::<u8>::try_from(v.try_clone().ok()?).ok()).unwrap_or_default();
        let device = props.get("Device").and_then(|v| OwnedObjectPath::try_from(v.try_clone().ok()?).ok()).map(|p| p.to_string()).unwrap_or_default();
        if self.sh.no_music(&crate::run::device_address(&device)) {
            log::info!("music: {device} isn't used for music (its setting); its stream refused");
            return Err(BluezError::Rejected("not used for music".into()));
        }
        let Some(config) = caps::parse(self.codec, &bytes) else {
            log::warn!("music: {device} asked for a configuration OneAuto didn't offer ({bytes:02x?}); refused");
            return Err(BluezError::Rejected("configuration not offered".into()));
        };
        let mut t = self.sh.music.transports.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        t.retain(|t| t.path != transport.as_str());
        if t.len() >= MAX_TRANSPORTS {
            return Err(BluezError::Rejected("too many streams".into()));
        }
        log::info!("music: {device} configured {} ({})", transport.as_str(), config.label());
        t.push(Transport { path: transport.to_string(), device, config, reader: None, refused: false });
        Ok(())
    }

    /// OneAuto starts the stream (rare for a sink): our choice from the phone's capabilities.
    fn select_configuration(&self, capabilities: Vec<u8>) -> Result<Vec<u8>, BluezError> {
        let chosen = if self.codec == AAC { caps::select_aac(&capabilities).map(|c| c.to_vec()) } else { caps::select_sbc(&capabilities).map(|c| c.to_vec()) };
        chosen.ok_or_else(|| BluezError::Rejected("no configuration in common".into()))
    }

    fn clear_configuration(&self, transport: OwnedObjectPath) {
        let gone: Vec<Transport> = {
            let mut t = self.sh.music.transports.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let (gone, kept) = std::mem::take(&mut *t).into_iter().partition(|t| t.path == transport.as_str());
            *t = kept;
            gone
        };
        for t in gone {
            log::info!("music: {} cleared", t.path);
            stop(&self.sh, t.reader);
        }
    }

    fn release(&self) {
        log::info!("music: BlueZ released the endpoint");
    }
}

/// The transport's state and the phone: whether it may stream to the car. A phone projecting Android Auto doesn't
/// (its music is Android Auto's), nor one whose "Use for music" is off.
fn allowed(sh: &Shared, device: &str) -> bool {
    let address = crate::run::device_address(device);
    !sh.projecting(&address) && !sh.no_music(&address)
}

/// The phones with a stream configured now (connected for music), by address.
pub(crate) fn configured(sh: &Shared) -> Vec<String> {
    let t = sh.music.transports.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    t.iter().map(|t| crate::run::device_address(&t.device)).collect()
}

/// Each tick, with BlueZ registered: each transport's state read; a pending one acquired (if allowed), an idle one
/// released. A transport that isn't allowed is left pending: the phone keeps its music.
pub(crate) fn tick(conn: &Connection, sh: &Arc<Shared>) {
    transports_tick(conn, sh);
    avrcp_tick(conn, sh);
}

/// AVRCP for the phone heard (else the newest configured): its volume read from the transport, the UI's commands
/// and volume sent, its player read; then shown.
fn avrcp_tick(conn: &Connection, sh: &Shared) {
    let current = {
        let t = sh.music.transports.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        t.iter().rev().find(|t| t.reader.is_some()).or_else(|| t.last()).map(|t| (t.path.clone(), t.device.clone()))
    };
    let Some((path, device)) = current else { return };
    let (cmds, volume) = std::mem::take(&mut *sh.music.asked.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
    let mut a = sh.music.avrcp.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if a.follow(&device) {
        a.name = device_alias(conn, &device);
    }
    if let Some(v) = transport_props(conn, &path).and_then(|p| u16::try_from(p.get("Volume")?).ok()) {
        a.volume_read(v);
    }
    a.want.extend(cmds);
    a.want_volume = volume.map(absolute).or(a.want_volume);
    a.tick(conn, Some(&path), sh.now());
    *sh.music.shown.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = a.clone();
}

fn device_alias(conn: &Connection, device: &str) -> String {
    let props = Some("org.freedesktop.DBus.Properties");
    let alias = conn.call_method(Some(BLUEZ), device, props, "Get", &("org.bluez.Device1", "Alias")).ok().and_then(|r| r.body().deserialize::<OwnedValue>().ok());
    alias.and_then(|v| String::try_from(v).ok()).map(|s| s.chars().filter(|c| !c.is_control()).take(40).collect()).unwrap_or_default()
}

/// The UI's command for the phone's player, sent at the next tick.
pub(crate) fn command(sh: &Shared, c: MusicCmd) {
    sh.music.asked.lock().unwrap_or_else(std::sync::PoisonError::into_inner).0.push(c);
}

/// OneAuto's volume (a percent) for the phone, as absolute volume, at the next tick.
pub(crate) fn volume(sh: &Shared, pct: u8) {
    sh.music.asked.lock().unwrap_or_else(std::sync::PoisonError::into_inner).1 = Some(pct);
}

fn transports_tick(conn: &Connection, sh: &Arc<Shared>) {
    let paths: Vec<(String, String, bool)> = {
        let t = sh.music.transports.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        t.iter().map(|t| (t.path.clone(), t.device.clone(), t.reader.is_some())).collect()
    };
    for (path, device, reading) in paths {
        let Some(props) = transport_props(conn, &path) else { continue };
        let state = props.get("State").and_then(|v| String::try_from(v.try_clone().ok()?).ok()).unwrap_or_default();
        let ok = allowed(sh, &device);
        if !ok && !reading && state != "idle" && refuse_once(sh, &path) {
            // Its music goes back to its own speaker: the A2DP link is dropped (RB14), once a stream.
            log::info!("music: {device} isn't to stream to the car now; its A2DP link is dropped");
            let _ = conn.call_method(Some(BLUEZ), device.as_str(), Some("org.bluez.Device1"), "DisconnectProfile", &(A2DP_SOURCE_UUID,));
        }
        if state == "pending" && !reading && ok {
            // One stream plays: the phone that starts last takes over, and the other's is released (it pauses).
            let others: Vec<String> = {
                let t = sh.music.transports.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                t.iter().filter(|t| t.path != path && t.reader.is_some()).map(|t| t.path.clone()).collect()
            };
            for other in others {
                log::info!("music: {device} starts playing; {other} is released");
                stop(sh, take_reader(sh, &other));
                let _ = conn.call_method(Some(BLUEZ), other.as_str(), Some(TRANSPORT), "Release", &());
            }
            acquire(conn, sh, &path);
        } else if reading && (state == "idle" || !ok) {
            if !ok {
                log::info!("music: {device} projects Android Auto now; its A2DP stream is released");
            }
            let reader = take_reader(sh, &path);
            stop(sh, reader);
            let _ = conn.call_method(Some(BLUEZ), path.as_str(), Some(TRANSPORT), "Release", &());
        }
    }
}

/// BlueZ went away: its transports with it.
pub(crate) fn reset(sh: &Shared) {
    let gone = std::mem::take(&mut *sh.music.transports.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
    gone.into_iter().for_each(|t| stop(sh, t.reader));
}

fn transport_props(conn: &Connection, path: &str) -> Option<HashMap<String, OwnedValue>> {
    let props = Some("org.freedesktop.DBus.Properties");
    let reply = conn.call_method(Some(BLUEZ), path, props, "GetAll", &(TRANSPORT,)).ok()?;
    reply.body().deserialize().ok()
}

/// True the first time for `path`.
fn refuse_once(sh: &Shared, path: &str) -> bool {
    let mut t = sh.music.transports.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    t.iter_mut().find(|t| t.path == path).is_some_and(|t| !std::mem::replace(&mut t.refused, true))
}

fn take_reader(sh: &Shared, path: &str) -> Option<Reader> {
    let mut t = sh.music.transports.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    t.iter_mut().find(|t| t.path == path).and_then(|t| t.reader.take())
}

/// The stream's reader stopped, and the mixer told.
fn stop(sh: &Shared, reader: Option<Reader>) {
    let Some(r) = reader else { return };
    r.feed.end();
    r.end();
    if let Some(a) = sh.music_audio() {
        a.stop();
    }
}

/// `TryAcquire`: the socket, and a reader thread decoding it into a new feed for the mixer.
fn acquire(conn: &Connection, sh: &Arc<Shared>, path: &str) {
    let Some(audio) = sh.music_audio() else { return };
    let Some(config) = sh.music.transports.lock().unwrap_or_else(std::sync::PoisonError::into_inner).iter().find(|t| t.path == path).map(|t| t.config) else { return };
    let reply = match conn.call_method(Some(BLUEZ), path, Some(TRANSPORT), "TryAcquire", &()) {
        Ok(r) => r,
        Err(e) => {
            log::info!("music: acquiring {path}: {e}");
            return;
        }
    };
    let (fd, mtu, _): (zbus::zvariant::OwnedFd, u16, u16) = match reply.body().deserialize() {
        Ok(v) => v,
        Err(e) => {
            log::warn!("music: {path}'s acquire reply: {e}");
            return;
        }
    };
    let feed = Feed::new(config.rate);
    let decoding = match audio.decode(std::os::fd::OwnedFd::from(fd), config, feed.clone()) {
        Ok(d) => d,
        Err(e) => {
            log::warn!("music: {path} ({}) can't be decoded: {e}", config.label());
            let _ = conn.call_method(Some(BLUEZ), path, Some(TRANSPORT), "Release", &());
            return;
        }
    };
    log::info!("music: {path} streams ({}, MTU {mtu})", config.label());
    audio.start(feed.clone());
    let mut t = sh.music.transports.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    match t.iter_mut().find(|t| t.path == path) {
        Some(t) => t.reader = Some(Reader { decoding, feed }),
        None => {
            drop(t);
            decoding.stop(); // cleared meanwhile
        }
    }
}

/// The reader thread: packets until the socket closes or `stop`, each decoded into the feed. A packet is read whole
/// (L2CAP is a packet socket), into one buffer: nothing allocated per packet.
fn read(mut s: UnixStream, mut rx: Receiver, feed: Feed, stop: &AtomicBool) {
    if let Err(e) = s.set_nonblocking(false).and_then(|()| s.set_read_timeout(Some(Duration::from_millis(100)))) {
        log::warn!("music: the transport's socket: {e}");
        return;
    }
    let mut buf = [0u8; PACKET];
    while !stop.load(Relaxed) {
        match s.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => rx.packet(&buf[..n]),
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => {}
            Err(e) => {
                log::info!("music: read: {e}");
                break;
            }
        }
    }
    feed.end();
    let s = feed.stats();
    log::info!(
        "music: stream over; {} bad packets, {} undecodable, {} underruns, {} overruns, {} frames concealed, {} packets lost",
        rx.bad,
        rx.codec().errors(),
        s.underruns,
        s.overruns,
        s.concealed,
        s.lost
    );
}

/// The stream the UI shows: the one playing, else the newest configured.
pub(crate) fn view(sh: &Shared) -> Option<MusicView> {
    let t = sh.music.transports.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let t = t.iter().rev().find(|t| t.reader.is_some()).or_else(|| t.last())?;
    let a = sh.music.shown.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let ours = a.device() == t.device;
    Some(MusicView {
        address: crate::run::device_address(&t.device),
        format: t.config.label(),
        streaming: t.reader.is_some(),
        stats: t.reader.as_ref().map(|r| r.feed.stats()).unwrap_or_default(),
        name: if ours && !a.name.is_empty() { a.name.clone() } else { crate::run::device_address(&t.device) },
        app: if ours { a.app.clone() } else { String::new() },
        status: if ours { a.status.clone() } else { String::new() },
        track: if ours { a.track.clone() } else { Track::default() },
        position_ms: if ours { a.position_ms(sh.now()) } else { 0 },
        volume: a.volume.filter(|_| ours).map(percent),
        volume_seq: if ours { a.volume_seq } else { 0 },
    })
}
