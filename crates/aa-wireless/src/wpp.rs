// SPDX-License-Identifier: GPL-3.0-or-later
//! WPP framing and the head unit's WPP state machine (docs/protocol/wireless.md section 4, R117). No I/O.
//!
//! The phone is untrusted: nothing here panics on what it sends, and the passphrase is never logged.

use std::time::{Duration, Instant};

use aa_proto::ids::*;
use aa_proto::pb;
use prost::Message as _;

/// The largest body OneAuto accepts; a larger len drops the link.
pub const WPP_MAX_LEN: usize = 4096;

const VERSION_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the link stays quiet waiting for the AP; then it ends, and the wireless thread tries again once the AP is up.
const AP_TIMEOUT: Duration = Duration::from_secs(10);
const SILENCE_TIMEOUT: Duration = Duration::from_secs(30);
/// After StartRequest, the phone's session over Wi-Fi must start within this.
const JOIN_WAIT: Duration = Duration::from_secs(30);
/// Channel 36 (R118): the VersionRequest's frequency should the AP not say its own.
const CHANNEL_36_MHZ: u32 = 5180;
const SECURITY_WPA2_PERSONAL: i32 = 8;
const AP_TYPE_STATIC: i32 = 0;

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum WppError {
    #[error("WPP frame of {0} bytes is over the {WPP_MAX_LEN}-byte cap")]
    TooLong(usize),
}

/// `[len u16 BE][id u16 BE][body]`, where len counts the body only.
pub fn frame(id: u16, body: &[u8]) -> Vec<u8> {
    // Bodies are ours or an echoed ping (at most WPP_MAX_LEN), far under 64 KiB.
    let len = u16::try_from(body.len()).expect("WPP body fits a u16 len");
    let mut out = Vec::with_capacity(4 + body.len());
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&id.to_be_bytes());
    out.extend_from_slice(body);
    out
}

/// Splits an RFCOMM byte stream (a read may hold several frames, or part of one) into frames.
#[derive(Default)]
pub struct WppReader {
    buf: Vec<u8>,
}

impl WppReader {
    pub fn push(&mut self, b: &[u8]) {
        self.buf.extend_from_slice(b);
    }

    /// The next whole frame as (id, body), `Ok(None)` until it has arrived, or an error that ends the link.
    // The brief's interface (task 2) fixes the name `next`.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Result<Option<(u16, Vec<u8>)>, WppError> {
        let Some(&[l0, l1, i0, i1]) = self.buf.get(..4) else { return Ok(None) };
        let len = usize::from(u16::from_be_bytes([l0, l1]));
        if len > WPP_MAX_LEN {
            return Err(WppError::TooLong(len));
        }
        if self.buf.len() < 4 + len {
            return Ok(None);
        }
        let body = self.buf[4..4 + len].to_vec();
        self.buf.drain(..4 + len);
        Ok(Some((u16::from_be_bytes([i0, i1]), body)))
    }
}

/// The name of a WPP status value (m5-protocol 4), or `None` for one we don't know.
pub fn status_name(status: i32) -> Option<&'static str> {
    Some(match status {
        0 => "success",
        1 => "unsolicited message",
        -1 => "no compatible version",
        -2 => "inaccessible channel",
        -3 => "incorrect credentials",
        -4 => "projection already started",
        -5 => "Wi-Fi disabled",
        -6 => "Wi-Fi not yet started",
        -7 => "invalid host",
        -8 => "no supported Wi-Fi channels",
        -9 => "instruct the user to check the phone",
        -10 => "phone Wi-Fi disabled",
        -11 => "network unavailable",
        _ => return None,
    })
}

/// A status for a log line: by name, else as a number.
fn status_text(status: Option<i32>) -> String {
    match status {
        None => "no status".into(),
        Some(s) => match status_name(s) {
            Some(name) => format!("{name} ({s})"),
            None => s.to_string(),
        },
    }
}

/// The access point the phone is sent to. No `Debug`, so the psk can't reach a log line by accident.
#[derive(Clone)]
pub struct Ap {
    pub ip: String,
    pub port: u16,
    pub ssid: String,
    pub psk: String,
    pub bssid: String,
    pub freq_mhz: u32,
}

pub enum WppIn<'a> {
    /// The RFCOMM link is up.
    Started,
    /// A frame from the phone, as (id, body).
    Message(u16, &'a [u8]),
    /// `/run/oneauto-wireless/ap-ready` exists.
    ApReady(Ap),
    /// Whether a USB session is running, or a cable phone holds the wireless side back (R123).
    Wired(bool),
    /// Whether a session (the one this link's StartRequest brought, over Wi-Fi) is running.
    Session(bool),
    Tick(Instant),
}

#[derive(Debug, PartialEq, Eq)]
pub enum WppOut {
    /// Bytes to write to the RFCOMM link.
    Send(Vec<u8>),
    /// The phone joined the AP; its TCP connection follows.
    Joined,
    /// Something went wrong. Not terminal on its own: `Done` follows when the link should close.
    Failed(String),
    /// WPP is over; close the link. Every later input is ignored.
    Done,
}

enum State {
    Idle,
    /// The link is up, and VersionRequest waits for the AP since this instant: the phone expects StartRequest right
    /// after its VersionResponse (it gave up after about 5 s on hardware), so the exchange starts only once it can run
    /// straight through, as LIVI's does.
    AwaitAp(Instant),
    /// VersionRequest sent at this instant.
    AwaitVersion(Instant),
    /// StartRequest sent.
    Serving,
    Done,
}

pub struct Wpp {
    state: State,
    now: Instant,
    last_rx: Instant,
    ap: Option<Ap>,
    wired: bool,
    joined: bool,
    /// When StartRequest went, and whether a session has run since.
    started: Instant,
    projected: bool,
}

impl Wpp {
    pub fn new(now: Instant) -> Self {
        Wpp { state: State::Idle, now, last_rx: now, ap: None, wired: false, joined: false, started: now, projected: false }
    }

    pub fn step(&mut self, input: WppIn) -> Vec<WppOut> {
        let mut out = Vec::new();
        if matches!(self.state, State::Done) {
            return out;
        }
        match input {
            WppIn::Started => {
                if matches!(self.state, State::Idle) {
                    if self.ap.is_some() {
                        self.send_version(&mut out);
                    } else {
                        log::info!("WPP: waiting up to 10 s for the access point before VersionRequest");
                        self.state = State::AwaitAp(self.now);
                    }
                }
            }
            WppIn::Message(id, body) => {
                self.last_rx = self.now;
                self.on_message(id, body, &mut out);
            }
            WppIn::ApReady(ap) => {
                self.ap = Some(ap);
                if matches!(self.state, State::AwaitAp(_)) {
                    self.send_version(&mut out);
                }
            }
            WppIn::Wired(wired) => {
                self.wired = wired;
                if wired && matches!(self.state, State::Serving) {
                    log::info!("WPP: a phone on the cable; closing the wireless link (R123)");
                    self.end(&mut out);
                }
            }
            // The maintainer's Pi: a link left open after its session ended kept the phone from ever starting another.
            WppIn::Session(on) if matches!(self.state, State::Serving) => {
                if on {
                    self.projected = true;
                } else if self.projected {
                    log::info!("WPP: the session over Wi-Fi ended; closing the link so the phone starts afresh");
                    self.end(&mut out);
                } else if self.now.saturating_duration_since(self.started) >= JOIN_WAIT {
                    self.fail("the phone didn't come over Wi-Fi within 30 s of StartRequest".into(), &mut out);
                }
            }
            WppIn::Session(_) => {}
            WppIn::Tick(now) => {
                self.now = now;
                self.check_timeouts(&mut out);
            }
        }
        out
    }

    fn send_version(&mut self, out: &mut Vec<WppOut>) {
        let freq = self.ap.as_ref().map_or(CHANNEL_36_MHZ, |ap| ap.freq_mhz);
        let req = pb::WifiVersionRequest {
            major: Some(6),
            minor: Some(0),
            supported_channel_frequencies_mhz: vec![i32::try_from(freq).unwrap_or(i32::MAX)],
            ..Default::default()
        };
        out.push(WppOut::Send(frame(WPP_VERSION_REQUEST, &req.encode_to_vec())));
        log::info!("WPP: VersionRequest sent (6.0, {freq} MHz)");
        self.state = State::AwaitVersion(self.now);
    }

    /// Sends StartRequest (the AP is up: VersionRequest waited for it), unless a wired session runs.
    fn start(&mut self, out: &mut Vec<WppOut>) {
        if self.wired {
            log::info!("WPP: a wired session is running, so no StartRequest (R123)");
            self.end(out);
            return;
        }
        let Some(ap) = &self.ap else { return self.fail("no access point for StartRequest".into(), out) };
        let req = pb::WifiStartRequest { ip_address: Some(ap.ip.clone()), port: Some(i32::from(ap.port)), reason: None };
        out.push(WppOut::Send(frame(WPP_START_REQUEST, &req.encode_to_vec())));
        log::info!("WPP: StartRequest sent ({}:{})", ap.ip, ap.port);
        self.state = State::Serving;
        self.started = self.now;
        self.last_rx = self.now;
    }

    fn on_message(&mut self, id: u16, body: &[u8], out: &mut Vec<WppOut>) {
        match id {
            WPP_VERSION_RESPONSE => {
                match pb::WifiVersionResponse::decode(body) {
                    Ok(r) => log::info!(
                        "WPP: VersionResponse {}.{}, serial {:?}, device id {:?}, {}",
                        r.major(),
                        r.minor(),
                        r.device_serial(),
                        r.mobile_device_identity.as_ref().map(|i| i.mobile_device_id()),
                        status_text(r.status),
                    ),
                    Err(e) => log::warn!("WPP: VersionResponse didn't decode ({e})"),
                }
                if matches!(self.state, State::AwaitVersion(_)) {
                    self.start(out);
                }
            }
            WPP_INFO_REQUEST => match (&self.state, &self.ap) {
                (State::Serving, Some(ap)) => {
                    let resp = pb::WifiInfoResponse {
                        ssid: Some(ap.ssid.clone()),
                        password: Some(ap.psk.clone()),
                        bssid: Some(ap.bssid.to_ascii_lowercase()),
                        security_mode: Some(SECURITY_WPA2_PERSONAL),
                        access_point_type: Some(AP_TYPE_STATIC),
                    };
                    out.push(WppOut::Send(frame(WPP_INFO_RESPONSE, &resp.encode_to_vec())));
                    log::info!("WPP: InfoResponse sent (SSID {}, WPA2)", ap.ssid);
                }
                _ => log::warn!("WPP: InfoRequest before StartRequest, ignored"),
            },
            WPP_PING_REQUEST => out.push(WppOut::Send(frame(WPP_PING_RESPONSE, body))),
            WPP_CONNECT_STATUS => match pb::WifiConnectStatus::decode(body) {
                Ok(r) if r.status == Some(0) && !matches!(self.state, State::Serving) => {
                    log::warn!("WPP: ConnectStatus success before StartRequest, ignored");
                }
                Ok(r) if r.status == Some(0) => {
                    log::info!("WPP: the phone joined the access point");
                    self.joined = true;
                    out.push(WppOut::Joined);
                }
                Ok(r) => {
                    let text = status_text(r.status);
                    log::warn!("WPP: ConnectStatus {text}, hint {:?}", r.error_message_hint());
                    out.push(WppOut::Failed(format!("ConnectStatus {text}")));
                }
                Err(e) => log::warn!("WPP: ConnectStatus didn't decode ({e})"),
            },
            WPP_START_RESPONSE => match pb::WifiStartResponse::decode(body) {
                Ok(r) => log::info!("WPP: StartResponse {}", status_text(r.status)),
                Err(e) => log::warn!("WPP: StartResponse didn't decode ({e})"),
            },
            WPP_CONNECTION_REJECTION => self.fail("the phone rejected the connection".into(), out),
            _ => log::debug!("WPP: message {id} ({} bytes) ignored", body.len()),
        }
    }

    fn check_timeouts(&mut self, out: &mut Vec<WppOut>) {
        let now = self.now;
        let since = |t: Instant| now.saturating_duration_since(t);
        match self.state {
            State::AwaitVersion(t) if since(t) >= VERSION_TIMEOUT => self.fail("no VersionResponse within 10 s".into(), out),
            State::AwaitAp(t) if since(t) >= AP_TIMEOUT => self.fail("the access point wasn't ready within 10 s".into(), out),
            State::Serving if since(self.last_rx) >= SILENCE_TIMEOUT => {
                if self.joined {
                    log::info!("WPP: link quiet for 30 s after the join; closing it");
                    self.end(out);
                } else {
                    self.fail("30 s of silence from the phone".into(), out);
                }
            }
            _ => {}
        }
    }

    fn fail(&mut self, reason: String, out: &mut Vec<WppOut>) {
        log::warn!("WPP: {reason}; ending");
        out.push(WppOut::Failed(reason));
        self.end(out);
    }

    fn end(&mut self, out: &mut Vec<WppOut>) {
        out.push(WppOut::Done);
        self.state = State::Done;
    }
}
