// SPDX-License-Identifier: GPL-3.0-or-later
//! Session dispatch: answers control-channel messages and routes the rest to channel handlers.
//! Starts after the TLS handshake and `AuthComplete` (driven by the transport loop).

use std::collections::HashSet;

use aa_proto::ids::*;
use aa_proto::pb::*;
use prost::Message as _;

use crate::message::Message;

pub const CH_CONTROL: u8 = 0;

/// What the session reports upward to the application.
#[derive(Debug, PartialEq)]
pub enum Event {
    VideoStart { session: i32 },
    VideoConfig(Vec<u8>),
    VideoFrame { pts_us: u64, data: Vec<u8> },
    VideoStop,
    AudioStart { channel: u8 },
    /// Raw S16LE at the channel's offered format, the timestamp stripped.
    AudioData { channel: u8, pcm: Vec<u8> },
    AudioStop { channel: u8 },
    /// An audio focus request's type (M2 notes 3.1), for the focus ducking rule (`ONEAUTO_DUCK=focus`).
    AudioFocus { request: i32 },
    /// A voice session (control id 17) started (true, status 1) or ended (status 2): R149 pauses local music for it.
    VoiceSession(bool),
    /// The phone asked for mic data (channel 9); send it until `MicClose`.
    MicOpen,
    MicClose,
    Shutdown,
    Info(String),
    /// The phone's make and model from its service discovery (ui-shell's `seam(session)`): at most 64 bytes, no
    /// control characters; none when it sends nothing printable.
    Phone(String),
    /// One message from the navigation status channel (12).
    NavStatus(NavUpdate),
    /// One message from the media playback status channel (13).
    MediaStatus(MediaUpdate),
    /// The phone's battery (control message 23): its raw level (a percentage when 0 to 100; unconfirmed) and whether it
    /// is critical.
    Battery { level: u32, critical: bool },
    /// The phone took the screen back (video focus native, R40): show the head unit's own UI.
    NativeFocus,
    /// The phone asked for the screen (video focus projected, R50): its next video shows.
    ProjectedFocus,
}

/// What one message on channel 12 says, as the diagnostics page shows it (m3-protocol 3.2, 7): one
/// group per message kind, each replacing the last of its kind whole, so a value the newer message
/// leaves out is gone. `None`: not this kind. Enums are plain numbers (3.3); strings are at most 256 bytes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NavUpdate {
    /// Start (0x8001, true) or stop (0x8002, false) of guidance; a stop clears everything else.
    pub guidance: Option<bool>,
    /// 0x8003: 0 unavailable, 1 active, 2 inactive, 3 rerouting.
    pub status: Option<i32>,
    pub next_turn: Option<NextTurn>,
    pub turn_distance: Option<TurnDistance>,
    pub state: Option<RouteState>,
    pub position: Option<CurrentPosition>,
}

/// 0x8004.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NextTurn {
    /// The road after the turn.
    pub road: String,
    /// 1 left, 2 right, 3 unspecified.
    pub side: Option<i32>,
    /// The next-turn type (3.3).
    pub turn_type: Option<i32>,
    pub roundabout_exit: Option<i32>,
    /// The icon's size; its bytes are not kept.
    pub image_len: Option<usize>,
}

/// 0x8005.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TurnDistance {
    pub distance_m: i32,
    pub time_s: i32,
    /// The value shown to the driver, scale unconfirmed (3.2).
    pub display_e3: Option<i32>,
    /// The distance unit (3.3).
    pub unit: Option<i32>,
}

/// 0x8006: its first step, the step after it, and the first destination.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RouteState {
    /// The maneuver type (3.3 and 8).
    pub maneuver: Option<i32>,
    pub roundabout_exit: Option<i32>,
    pub road: Option<String>,
    pub destination: Option<String>,
    /// The second step's maneuver and road ("then ...").
    pub then_maneuver: Option<i32>,
    pub then_road: Option<String>,
    /// The first step's lanes, left to right: at most 8, each with at most 4 shapes.
    pub lanes: Vec<Lane>,
}

/// One lane: its arrows' shapes (1 straight, 2/3 slight left/right, 4/5 left/right, 6/7 sharp, 8/9 U-turn), and
/// whether the route goes along it (any of its arrows lit).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Lane {
    pub shapes: Vec<i32>,
    pub highlighted: bool,
}

/// 0x8007: the way to the next step, and the first destination's arrival time.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CurrentPosition {
    pub distance_m: Option<i32>,
    /// Preformatted, e.g. "300 m".
    pub display_distance: Option<String>,
    /// The distance unit (3.3).
    pub unit: Option<i32>,
    pub time_s: Option<i64>,
    /// Preformatted, e.g. "21:58".
    pub eta: Option<String>,
    /// What remains to the first destination: metres, the phone's text and its unit, seconds.
    pub remaining_m: Option<i32>,
    pub remaining_display: Option<String>,
    pub remaining_unit: Option<i32>,
    pub remaining_s: Option<i64>,
    /// The road you are on now.
    pub current_road: Option<String>,
}

/// What one message on channel 13 says: a status or a metadata message, each replacing only its
/// own kind (m3-protocol 4.2).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MediaUpdate {
    pub playback: Option<Playback>,
    pub track: Option<Track>,
}

/// A media status message (0x8001).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Playback {
    /// 1 stopped, 2 playing, 3 paused.
    pub state: Option<i32>,
    /// The playing app's name.
    pub source: Option<String>,
    pub position_s: Option<u32>,
    pub shuffle: Option<bool>,
    pub repeat: Option<bool>,
    pub repeat_one: Option<bool>,
}

/// Album art larger than this is not kept (its length still is).
pub const MAX_ART: usize = 1 << 20;

/// The album art's bytes as the phone sends them (PNG or JPEG), shared; Debug shows only their length, so no log line
/// carries them.
#[derive(Clone, PartialEq)]
pub struct ArtBytes(pub std::sync::Arc<[u8]>);

impl std::fmt::Debug for ArtBytes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} bytes of art", self.0.len())
    }
}

/// A media metadata message (0x8003).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Track {
    pub song: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    /// The album art's size, 0 for none; its bytes, kept up to `MAX_ART` (round 2: shown on Home).
    pub art_len: usize,
    pub art: Option<ArtBytes>,
    pub playlist: Option<String>,
    pub duration_s: Option<u32>,
    pub rating: Option<i32>,
}

pub trait ChannelHandler {
    fn channel(&self) -> u8;
    /// Listed in the service discovery response.
    fn descriptor(&self) -> ChannelDescriptor;
    fn on_message(&mut self, msg: &Message) -> (Vec<Message>, Vec<Event>);
}

pub struct HeadUnitInfo {
    pub name: String,
    pub model: String,
    pub make: String,
}

impl Default for HeadUnitInfo {
    fn default() -> Self {
        let s = || "OneAuto".to_string();
        Self { name: s(), model: s(), make: s() }
    }
}

pub struct Session {
    info: HeadUnitInfo,
    handlers: Vec<Box<dyn ChannelHandler>>,
    /// Channels whose `ChannelOpenRequest` got an OK.
    open: HashSet<u8>,
}

type Out = (Vec<Message>, Vec<Event>);

/// A phone's string for a log line: its first 64 bytes, so the line stays short however long the string is.
fn short(s: &Option<String>) -> Option<&str> {
    s.as_deref().map(|s| &s[..s.floor_char_boundary(64)])
}

/// The phone's name as a screen shows it: cut to 64 bytes, each run of control characters and spaces one space.
fn phone_name(s: &Option<String>) -> Option<String> {
    let name = short(s)?.split(|c: char| c.is_control() || c.is_whitespace()).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ");
    (!name.is_empty()).then_some(name)
}

fn info(text: String) -> Out {
    (vec![], vec![Event::Info(text)])
}

/// Encrypted reply on the control channel (never sets CONTROL).
/// pre2: the head unit ends the session (wireless Android Auto paused while the hotspot moves to a network's channel):
/// the phone answers, and the session ends on its answer.
pub fn shutdown_request() -> Message {
    let m = ShutdownRequest { reason: ShutdownReason::ShutdownUserSelection as i32 };
    Message::new(CH_CONTROL, true, false, MSG_SHUTDOWN_REQUEST, &m.encode_to_vec())
}

fn reply(id: u16, m: &impl prost::Message) -> Out {
    (vec![Message::new(CH_CONTROL, true, false, id, &m.encode_to_vec())], vec![])
}

impl Session {
    pub fn new(info: HeadUnitInfo, handlers: Vec<Box<dyn ChannelHandler>>) -> Self {
        Self { info, handlers, open: HashSet::new() }
    }

    /// True once the phone's `ChannelOpenRequest` for `channel` was answered OK.
    pub fn is_open(&self, channel: u8) -> bool {
        self.open.contains(&channel)
    }

    /// Answers `PingRequest` only. Sending periodic pings after service discovery
    /// is the transport loop's job (Task 7).
    pub fn on_message(&mut self, msg: &Message) -> Out {
        let Some(id) = msg.id() else {
            return info(format!("ch {}: message too short for an id", msg.channel));
        };
        if id == MSG_CHANNEL_OPEN_REQUEST {
            return self.channel_open(msg);
        }
        if msg.channel != CH_CONTROL {
            return match self.handlers.iter_mut().find(|h| h.channel() == msg.channel) {
                Some(h) => h.on_message(msg),
                None => info(format!("message {id:#06x} for unowned channel {}", msg.channel)),
            };
        }
        match self.control(id, msg.payload()) {
            Some(Ok(out)) => out,
            Some(Err(e)) => info(format!("undecodable control message {id}: {e}")),
            None => info(format!("unknown control message id {id}")),
        }
    }

    fn channel_open(&mut self, msg: &Message) -> Out {
        let status = if self.handlers.iter().any(|h| h.channel() == msg.channel) {
            MessageStatus::StatusOk
        } else {
            MessageStatus::StatusInvalidChannel
        };
        if let Err(e) = ChannelOpenRequest::decode(msg.payload()) {
            return info(format!("undecodable ChannelOpenRequest on ch {}: {e}", msg.channel));
        }
        if status == MessageStatus::StatusOk {
            self.open.insert(msg.channel);
        }
        let body = ChannelOpenResponse { status: status as i32 }.encode_to_vec();
        (vec![Message::new(msg.channel, true, true, MSG_CHANNEL_OPEN_RESPONSE, &body)], vec![])
    }

    /// None for an unknown id; Some(Err) for a protobuf that does not decode.
    fn control(&self, id: u16, p: &[u8]) -> Option<Result<Out, prost::DecodeError>> {
        Some(match id {
            MSG_SERVICE_DISCOVERY_REQUEST => ServiceDiscoveryRequest::decode(p).map(|r| {
                let mut out = reply(MSG_SERVICE_DISCOVERY_RESPONSE, &self.discovery());
                out.1.push(Event::Info(format!(
                    "service discovery from {:?} ({:?})",
                    short(&r.phone_make_and_model),
                    short(&r.head_unit_label)
                )));
                out.1.extend(phone_name(&r.phone_make_and_model).map(Event::Phone));
                out
            }),
            MSG_PING_REQUEST => PingRequest::decode(p)
                .map(|r| reply(MSG_PING_RESPONSE, &PingResponse { timestamp: r.timestamp, payload: None })),
            // Answers to the transport loop's own pings; nothing to do.
            MSG_PING_RESPONSE => PingResponse::decode(p).map(|_| (vec![], vec![])),
            // M2 notes 3.2: every request is answered, an undecodable one with a loss.
            // Logged, each one: what the phone asks around its prompts decides the ducking (M2 notes 10.2).
            MSG_AUDIO_FOCUS_REQUEST => {
                let request = AudioFocusRequest::decode(p).map(|r| r.request_type);
                let state = match request {
                    Ok(1) => AudioFocusState::AudioFocusGain,
                    Ok(2 | 3) => AudioFocusState::AudioFocusGainTransient,
                    _ => AudioFocusState::AudioFocusLoss,
                } as i32;
                let mut out = reply(MSG_AUDIO_FOCUS_RESPONSE, &AudioFocusResponse { focus_state: state, unsolicited: None });
                let asked = request.as_ref().map_or("undecodable".into(), i32::to_string);
                out.1.push(Event::Info(format!("audio focus request {asked}, answered {state}")));
                out.1.extend(request.ok().map(|request| Event::AudioFocus { request }));
                Ok(out)
            }
            // Logged, and an event for local music (R149); mic data is gated on the mic channel's open request (M2 notes 3.5).
            MSG_VOICE_SESSION_NOTIFICATION => VoiceSessionNotification::decode(p).map(|v| match v.status {
                Some(1) => (vec![], vec![Event::Info("voice session start".into()), Event::VoiceSession(true)]),
                Some(2) => (vec![], vec![Event::Info("voice session end".into()), Event::VoiceSession(false)]),
                s => info(format!("voice session status {s:?}")),
            }),
            MSG_NAV_FOCUS_REQUEST => NavFocusRequest::decode(p).map(|_| {
                reply(MSG_NAV_FOCUS_RESPONSE, &NavFocusResponse { focus_type: NavFocusType::NavFocusProjected as i32 })
            }),
            // Never answered; the raw level is logged, its unit unconfirmed (the research, round 2).
            MSG_BATTERY_STATUS => BatteryStatusNotification::decode(p).map(|b| match b.battery_level {
                Some(level) => {
                    let left = b.time_remaining_s.map_or(String::new(), |s| format!(", {s} s left"));
                    let critical = b.critical_battery.unwrap_or(false);
                    let line = format!("battery status: level {level} (raw){left}, critical {critical}");
                    (vec![], vec![Event::Info(line), Event::Battery { level, critical }])
                }
                None => info("battery status without a level".into()),
            }),
            MSG_SHUTDOWN_REQUEST => ShutdownRequest::decode(p).map(|_| {
                let mut out = reply(MSG_SHUTDOWN_RESPONSE, &ShutdownResponse {});
                out.1.push(Event::Shutdown);
                out
            }),
            // pre2: the phone's answer to our own request (`shutdown_request`): the session ends as when it asks.
            MSG_SHUTDOWN_RESPONSE => ShutdownResponse::decode(p).map(|_| (vec![], vec![Event::Shutdown])),
            _ => return None,
        })
    }

    fn discovery(&self) -> ServiceDiscoveryResponse {
        let i = &self.info;
        let year = "2026".to_string();
        let id = "oneauto-001".to_string();
        let build = "1".to_string();
        let version = "1.0".to_string();
        ServiceDiscoveryResponse {
            channels: self.handlers.iter().map(|h| h.descriptor()).collect(),
            manufacturer: Some(i.make.clone()),
            model: Some(i.model.clone()),
            model_year: Some(year.clone()),
            vehicle_id: Some(id.clone()),
            driver_position: Some(DriverPosition::DriverLeft as i32),
            head_unit_make: Some(i.make.clone()),
            head_unit_model: Some(i.model.clone()),
            head_unit_software_build: Some(build.clone()),
            head_unit_software_version: Some(version.clone()),
            can_play_native_media_during_vr: Some(true),
            session_flags: None,
            display_name: Some(i.name.clone()),
            probe_only: Some(false),
            car_info: Some(CarInfo {
                manufacturer: Some(i.make.clone()),
                model: Some(i.model.clone()),
                model_year: Some(year),
                vehicle_id: Some(id),
                head_unit_make: Some(i.make.clone()),
                head_unit_model: Some(i.model.clone()),
                head_unit_software_build: Some(build),
                head_unit_software_version: Some(version),
                vehicle_type: Some(0),
            }),
        }
    }
}
