// SPDX-License-Identifier: GPL-3.0-or-later
//! The HFP hands-free side (docs/protocol/wireless.md section 2.4, docs/design/bluetooth-calls-and-music.md section 3, RB3–RB5). No I/O.
//!
//! The service-level connection (`AT+BRSF`, `AT+BAC` with mSBC, `AT+CIND`, `AT+CMER`), then calls: indicators,
//! `RING`, `+CLIP`, `+CLCC`, codec selection (`+BCS`), gains (`+VGS`, `+VGM`), answer, hang up, dial, DTMF, and the
//! phone's call history over `AT+CPBR`. Tier 2: it runs on the HFP link M5 already has, after `ui-up`.
//! The phone is untrusted: nothing here panics on what it sends, and every field is bounded. No phone number is logged.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// The longest line OneAuto accepts; a longer one drops the link.
pub const HFP_MAX_LINE: usize = 512;
/// HFP's codec ids (`AT+BAC`, `+BCS`).
pub const CODEC_CVSD: u8 = 1;
pub const CODEC_MSBC: u8 = 2;
/// A command the AG never answers counts as ERROR after this, so the queue can't stall.
pub const COMMAND_TIMEOUT: Duration = Duration::from_secs(10);
pub const MAX_QUEUE: usize = 16;
pub const MAX_NUMBER: usize = 32;
pub const MAX_NAME: usize = 64;
pub const MAX_RECENTS: usize = 20;
const MAX_INDICATORS: usize = 20;
const MAX_CALLS: usize = 7;
const MAX_FIELDS: usize = 16;
/// OneAuto's own speaker and mic gains: full. The car's volume setting is the master (RB10).
const FULL_GAIN: u8 = 15;

/// `PhoneState::recents` indexes: the phone's missed, received and dialled lists.
pub const MISSED: usize = 0;
pub const RECEIVED: usize = 1;
pub const DIALLED: usize = 2;
const STORES: [&str; 3] = ["MC", "RC", "DC"];

/// HF features (`AT+BRSF` bits, RB3): CLI presentation, remote volume control, enhanced call status, and codec
/// negotiation only when mSBC is offered.
pub fn features(msbc: bool) -> u32 {
    (1 << 2) | (1 << 4) | (1 << 5) | if msbc { 1 << 7 } else { 0 }
}

/// The same set in SDP's SupportedFeatures numbering (BlueZ's `Features` option): CLI, remote volume, wideband speech.
pub fn sdp_features(msbc: bool) -> u16 {
    (1 << 2) | (1 << 4) | if msbc { 1 << 5 } else { 0 }
}

/// AG feature bits: enhanced call status (`AT+CLCC`) and codec negotiation.
const AG_ECS: u32 = 1 << 6;
const AG_CODECS: u32 = 1 << 9;

const OK: &str = "\r\nOK\r\n";
const ERROR: &str = "\r\nERROR\r\n";

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum HfpError {
    #[error("HFP line over the {HFP_MAX_LINE}-byte cap")]
    TooLong,
}

/// Splits the RFCOMM byte stream into lines: ends on `\r`, drops `\n`, skips empty lines.
#[derive(Default)]
pub struct LineReader {
    buf: Vec<u8>,
}

impl LineReader {
    pub fn push(&mut self, b: &[u8]) -> Result<Vec<String>, HfpError> {
        let mut out = Vec::new();
        for &c in b {
            match c {
                b'\r' => {
                    if !self.buf.is_empty() {
                        out.push(String::from_utf8_lossy(&self.buf).into_owned());
                        self.buf.clear();
                    }
                }
                b'\n' => {}
                _ if self.buf.len() == HFP_MAX_LINE => return Err(HfpError::TooLong),
                _ => self.buf.push(c),
            }
        }
        Ok(out)
    }
}

/// The `callsetup` indicator.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Setup {
    #[default]
    None,
    Incoming,
    Dialling,
    Alerting,
}

/// The phone's call, from its indicators, `+CLIP`, `+CLCC` and our own `ATD`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Call {
    pub active: bool,
    pub setup: Setup,
    pub held: bool,
    pub number: Option<String>,
    pub name: Option<String>,
}

impl Call {
    pub fn idle(&self) -> bool {
        !self.active && self.setup == Setup::None
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recent {
    pub number: String,
    pub name: Option<String>,
}

/// Whether the phone shares its call history, as the last fetch found (the maintainer's O-6). Android reads the lists' sizes
/// to anyone, but their entries only with the phonebook access its user granted the car (the pairing dialog's
/// "contacts and call history", or the device's Bluetooth settings later); not decided yet, it asks and answers nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum History {
    /// Not fetched yet.
    #[default]
    Unknown,
    /// A list was read (or answered empty).
    Shared,
    /// Every read was refused: access not granted on the phone.
    NotShared,
    /// A read had no answer: the phone may be asking its user.
    NoAnswer,
    /// The phone offers no call list (no MC, RC or DC memory, or each one refused).
    NotOffered,
}

/// What the Phone screen shows. `audio` and `muted` come from the SCO side, the rest from the HF.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PhoneState {
    /// A phone's HFP service-level connection is up.
    pub connected: bool,
    pub call: Call,
    /// The call plays in the car: an SCO link is up.
    pub audio: bool,
    /// The car's mic sends silence.
    pub muted: bool,
    /// The codec the phone selected (`CODEC_CVSD`, `CODEC_MSBC`); 0 with no phone.
    pub codec: u8,
    /// `MISSED`, `RECEIVED`, `DIALLED`, newest first as the phone lists them; empty until fetched. Never stored here
    /// (the car's own call log is `calllog`, merged in by `Wireless::phone`).
    pub recents: [Vec<Recent>; 3],
    /// Whether the phone shares those lists.
    pub history: History,
}

/// What the user asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Answer,
    HangUp,
    Dial(String),
    Dtmf(char),
    FetchRecents,
    /// Wideband failed: the car's SCO setup for mSBC didn't go through (the controller's transparent eSCO, or the
    /// phone's): only CVSD is offered from now (`AT+BAC=1`), and the phone selects it for the next audio link.
    CvsdOnly,
}

impl Command {
    /// For the log: never the number.
    fn what(&self) -> &'static str {
        match self {
            Command::Answer => "answer",
            Command::HangUp => "hang up",
            Command::Dial(_) => "dial",
            Command::Dtmf(_) => "DTMF",
            Command::FetchRecents => "recents",
            Command::CvsdOnly => "CVSD only",
        }
    }
}

/// A dialable number: `0-9 * #`, an optional leading `+`, at most 32 characters. Nothing else reaches `ATD`.
pub fn valid_number(n: &str) -> bool {
    let digits = n.strip_prefix('+').unwrap_or(n);
    !digits.is_empty() && n.len() <= MAX_NUMBER && digits.chars().all(|c| c.is_ascii_digit() || c == '*' || c == '#')
}

/// What each command waits for, so its answer lines are read right.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Brsf,
    Bac,
    CindTest,
    CindRead,
    Cmer,
    Clcc,
    Bcs(u8),
    Dial,
    Other,
    CpbsTest,
    Cpbs(usize),
    CpbrRange(usize),
    CpbrRead(usize),
}

impl Kind {
    fn recents(self) -> bool {
        matches!(self, Kind::CpbsTest | Kind::Cpbs(_) | Kind::CpbrRange(_) | Kind::CpbrRead(_))
    }
}

/// What one fetch of the call lists found (`History`): the memories the phone said it has (`AT+CPBS=?`, indexes into
/// STORES; `None` without an answer), a list read or answered empty, a read refused, a read never answered.
#[derive(Default)]
struct Fetch {
    offered: Option<Vec<usize>>,
    read: bool,
    refused: bool,
    unanswered: bool,
}

struct Pending {
    kind: Kind,
    since: Instant,
}

/// The HF side. Send `hello()`, then feed each line from `LineReader` to `on_line`, user commands to `command` and
/// the clock to `tick`; each returns the commands to write to the phone, one at a time.
pub struct Hf {
    msbc: bool,
    ag: u32,
    up: bool,
    /// The AG's indicators, by name in its order (`AT+CIND=?`), with their latest values; `+CIEV` indexes them from 1.
    inds: Vec<(String, u8)>,
    call: Call,
    codec: u8,
    gains: (u8, u8),
    recents: [Vec<Recent>; 3],
    queue: VecDeque<(String, Kind)>,
    pending: Option<Pending>,
    /// The `+CLCC` list being read (status, number, name), and whether the call changed again since it was asked for.
    calls: Vec<(u32, Option<String>, Option<String>)>,
    clcc_again: bool,
    /// The index range `AT+CPBR=?` gave.
    range: Option<(u32, u32)>,
    fetch: Fetch,
    history: History,
    /// The answer being taken is a timeout (`tick`), not an ERROR.
    timed_out: bool,
    now: Instant,
}

impl Hf {
    /// `msbc`: offer mSBC (codec negotiation) as well as CVSD (RB5).
    pub fn new(msbc: bool, now: Instant) -> Hf {
        Hf {
            msbc,
            ag: 0,
            up: false,
            inds: Vec::new(),
            call: Call::default(),
            codec: CODEC_CVSD,
            gains: (FULL_GAIN, FULL_GAIN),
            recents: Default::default(),
            queue: VecDeque::new(),
            pending: None,
            calls: Vec::new(),
            clcc_again: false,
            range: None,
            fetch: Fetch::default(),
            history: History::Unknown,
            timed_out: false,
            now,
        }
    }

    /// The first command: `AT+BRSF=<features>`.
    pub fn hello(&mut self) -> String {
        self.pending = Some(Pending { kind: Kind::Brsf, since: self.now });
        format!("AT+BRSF={}\r", features(self.msbc))
    }

    pub fn established(&self) -> bool {
        self.up
    }

    /// The codec the AG selected (`+BCS`); CVSD until then.
    pub fn codec(&self) -> u8 {
        self.codec
    }

    /// The AG's speaker and mic gains, 0–15.
    pub fn gains(&self) -> (u8, u8) {
        self.gains
    }

    /// An indicator's latest value by its name ("signal", "battchg", "call", "callsetup", ...): Home's signal bars and
    /// call state (round 2, G).
    pub fn indicator(&self, name: &str) -> Option<u8> {
        self.inds.iter().find(|(n, _)| n == name).map(|&(_, v)| v)
    }

    pub fn indicators(&self) -> &[(String, u8)] {
        &self.inds
    }

    /// Commands waiting behind the one sent.
    pub fn queued(&self) -> usize {
        self.queue.len()
    }

    /// The call as of the last line or command (each one, for the car's call log: a link's published state may skip
    /// some, several lines arriving at once).
    pub fn call(&self) -> &Call {
        &self.call
    }

    pub fn state(&self) -> PhoneState {
        PhoneState { connected: self.up, call: self.call.clone(), codec: self.codec, recents: self.recents.clone(), history: self.history, ..PhoneState::default() }
    }

    /// The commands to send for one line from the AG.
    pub fn on_line(&mut self, line: &str, now: Instant) -> Vec<String> {
        self.now = now;
        let line = line.trim();
        if let Some(cmd) = line.strip_prefix("AT") {
            return self.answer(cmd);
        }
        if line == "OK" {
            self.done(true);
        } else if line == "ERROR" || line.starts_with("+CME ERROR") {
            self.done(false);
        } else if line == "RING" {
            if self.call.idle() {
                self.set_call(false, Setup::Incoming);
            }
        } else if let Some(v) = result(line, "+BRSF") {
            self.ag = v.parse().unwrap_or(0);
        } else if let Some(v) = result(line, "+CIND") {
            self.cind(v);
        } else if let Some(v) = result(line, "+CIEV") {
            let f = fields(v);
            if let (Some(i), Some(v)) = (num(&f, 0), num(&f, 1)) {
                self.set_indicator(i as usize, v);
            }
        } else if let Some(v) = result(line, "+CLIP") {
            let f = fields(v);
            if let Some(n) = f.first().and_then(|n| number(n)) {
                self.call.number = Some(n);
            }
            if let Some(n) = f.get(4).and_then(|n| name(n)) {
                self.call.name = Some(n);
            }
        } else if let Some(v) = result(line, "+CLCC") {
            let f = fields(v);
            if self.waiting(Kind::Clcc) && self.calls.len() < MAX_CALLS && let Some(status) = num(&f, 2) {
                self.calls.push((status, f.get(5).and_then(|n| number(n)), f.get(7).and_then(|n| name(n))));
            }
        } else if let Some(v) = result(line, "+BCS") {
            if let Ok(id) = v.parse::<u8>() {
                self.select(id);
            }
        } else if let Some(v) = result(line, "+VGS") {
            if let Ok(g) = v.parse::<u8>() {
                self.gains.0 = g.min(FULL_GAIN);
                log::info!("hfp: speaker gain {}", self.gains.0);
            }
        } else if let Some(v) = result(line, "+VGM") {
            if let Ok(g) = v.parse::<u8>() {
                self.gains.1 = g.min(FULL_GAIN);
            }
        } else if let Some(v) = result(line, "+CPBR") {
            self.cpbr(v);
        } else if let Some(v) = result(line, "+CPBS")
            && self.waiting(Kind::CpbsTest)
        {
            // ("ME","SM","DC","RC","MC"): the names are every other piece between quotes.
            let names: Vec<&str> = v.split('"').skip(1).step_by(2).take(MAX_FIELDS).collect();
            self.fetch.offered = Some((0..STORES.len()).filter(|&k| names.contains(&STORES[k])).collect());
            log::info!("hfp: the phone's memories: {}", names.iter().map(|n| n.chars().filter(char::is_ascii_alphanumeric).take(4).collect::<String>()).collect::<Vec<_>>().join(" "));
        }
        self.pump()
    }

    /// The commands to send for what the user asked; one that means nothing now is dropped.
    pub fn command(&mut self, c: Command, now: Instant) -> Vec<String> {
        self.now = now;
        let (up, idle, active) = (self.up, self.call.idle(), self.call.active);
        let incoming = self.call.setup == Setup::Incoming;
        match c {
            _ if !up => log::info!("hfp: {} with no phone connected: dropped", c.what()),
            Command::Answer if incoming => self.push("ATA\r".into(), Kind::Other),
            Command::HangUp if !idle => self.push("AT+CHUP\r".into(), Kind::Other),
            Command::Dial(n) if idle && valid_number(&n) => {
                self.push(format!("ATD{n};\r"), Kind::Dial);
                self.call.number = Some(n);
            }
            Command::Dtmf(d) if active && matches!(d, '0'..='9' | '*' | '#' | 'A'..='D') => self.push(format!("AT+VTS={d}\r"), Kind::Other),
            // O-6: which memories it offers first, then the call lists among them (`done`).
            Command::FetchRecents if !self.fetching() => {
                self.fetch = Fetch::default();
                self.push("AT+CPBS=?\r".into(), Kind::CpbsTest);
            }
            // Without codec negotiation (the AG has none, or mSBC wasn't offered) the link is CVSD already.
            Command::CvsdOnly if self.msbc => {
                self.msbc = false;
                if self.ag & AG_CODECS != 0 {
                    self.push("AT+BAC=1\r".into(), Kind::Other);
                }
            }
            c => log::info!("hfp: {} means nothing now: dropped", c.what()),
        }
        self.pump()
    }

    /// A command the AG didn't answer in `COMMAND_TIMEOUT` counts as ERROR.
    pub fn tick(&mut self, now: Instant) -> Vec<String> {
        self.now = now;
        if self.pending.as_ref().is_some_and(|p| now.saturating_duration_since(p.since) >= COMMAND_TIMEOUT) {
            log::info!("hfp: no answer in {} s; going on", COMMAND_TIMEOUT.as_secs());
            self.timed_out = true;
            self.done(false);
            self.timed_out = false;
        }
        self.pump()
    }

    /// Our answer to a command the AG sends us (the text after `AT`), as M5 had it.
    fn answer(&self, cmd: &str) -> Vec<String> {
        if cmd.starts_with("+BRSF=") {
            vec![format!("\r\n+BRSF: {}\r\n", features(self.msbc)), OK.into()]
        } else if cmd == "+CHLD=?" {
            vec!["\r\n+CHLD: (0)\r\n".into(), OK.into()]
        } else {
            vec![ERROR.into()]
        }
    }

    fn waiting(&self, kind: Kind) -> bool {
        self.pending.as_ref().is_some_and(|p| p.kind == kind)
    }

    fn fetching(&self) -> bool {
        self.pending.as_ref().is_some_and(|p| p.kind.recents()) || self.queue.iter().any(|q| q.1.recents())
    }

    fn push(&mut self, text: String, kind: Kind) {
        if self.queue.len() < MAX_QUEUE {
            self.queue.push_back((text, kind));
        } else {
            log::warn!("hfp: {MAX_QUEUE} commands already wait; one dropped");
        }
    }

    /// The next step of a sequence goes before anything the user queued.
    fn next(&mut self, text: String, kind: Kind) {
        self.queue.push_front((text, kind));
        self.queue.truncate(MAX_QUEUE);
    }

    /// Sends the next command if none waits for its answer.
    fn pump(&mut self) -> Vec<String> {
        if self.pending.is_some() {
            return Vec::new();
        }
        let Some((text, kind)) = self.queue.pop_front() else { return Vec::new() };
        self.pending = Some(Pending { kind, since: self.now });
        vec![text]
    }

    fn codecs(&self) -> &'static str {
        if self.msbc { "1,2" } else { "1" }
    }

    /// The answer to the command sent: `OK`, or `ERROR` (and `+CME ERROR`, and a timeout).
    // shortcut: an ERROR during the SLC leaves it where it is; the link's SLC_TIMEOUT drops it (R131).
    fn done(&mut self, ok: bool) {
        let Some(p) = self.pending.take() else { return };
        match p.kind {
            Kind::Brsf | Kind::Bac | Kind::CindTest | Kind::CindRead | Kind::Cmer if !ok => {}
            Kind::Brsf if self.msbc && self.ag & AG_CODECS != 0 => self.next(format!("AT+BAC={}\r", self.codecs()), Kind::Bac),
            Kind::Brsf | Kind::Bac => self.next("AT+CIND=?\r".into(), Kind::CindTest),
            Kind::CindTest => self.next("AT+CIND?\r".into(), Kind::CindRead),
            Kind::CindRead => self.next("AT+CMER=3,0,0,1\r".into(), Kind::Cmer),
            Kind::Cmer => {
                self.up = true;
                self.push("AT+CLIP=1\r".into(), Kind::Other);
                self.push(format!("AT+VGS={FULL_GAIN}\r"), Kind::Other);
                self.push(format!("AT+VGM={FULL_GAIN}\r"), Kind::Other);
                if self.ag & AG_ECS != 0 {
                    self.push("AT+CLCC\r".into(), Kind::Clcc);
                }
            }
            Kind::Clcc => {
                if ok {
                    self.take_calls();
                }
                self.calls.clear();
                if std::mem::take(&mut self.clcc_again) && !self.call.idle() {
                    self.push("AT+CLCC\r".into(), Kind::Clcc);
                }
            }
            Kind::Bcs(id) if ok => {
                self.codec = id;
                log::info!("hfp: codec {id} selected");
            }
            Kind::Dial if !ok && self.call.idle() => self.call = Call::default(),
            // The lists it offers, in STORES' order; every one when it didn't say (not every AG has the test command).
            Kind::CpbsTest => {
                let offered = self.fetch.offered.clone().filter(|_| ok).unwrap_or_else(|| (0..STORES.len()).collect());
                for &k in offered.iter().rev() {
                    self.next(format!("AT+CPBS=\"{}\"\r", STORES[k]), Kind::Cpbs(k));
                }
            }
            Kind::Cpbs(k) if ok => {
                self.range = None;
                self.next("AT+CPBR=?\r".into(), Kind::CpbrRange(k));
            }
            Kind::Cpbs(k) => log::info!("hfp: the phone refused its {} list", STORES[k]),
            Kind::CpbrRange(k) => {
                self.recents[k].clear();
                match self.range.filter(|&(a, b)| ok && a >= 1 && b >= a) {
                    Some((a, b)) => {
                        let end = b.min(a + MAX_RECENTS as u32 - 1);
                        self.next(format!("AT+CPBR={a},{end}\r"), Kind::CpbrRead(k));
                    }
                    None if ok => self.fetch.read = true, // an empty list (Android answers (1-1) instead, and is read)
                    None => {}
                }
            }
            Kind::CpbrRead(_) if ok => self.fetch.read = true,
            Kind::CpbrRead(_) if self.timed_out => self.fetch.unanswered = true,
            Kind::CpbrRead(_) => self.fetch.refused = true,
            Kind::Bcs(_) | Kind::Dial | Kind::Other => {}
        }
        if p.kind.recents() && !self.fetching() {
            let f = &self.fetch;
            self.history = match () {
                _ if f.read => History::Shared,
                _ if f.unanswered => History::NoAnswer,
                _ if f.refused => History::NotShared,
                _ => History::NotOffered,
            };
            let [m, r, d] = &self.recents;
            log::info!("hfp: recents {} missed, {} received, {} dialled; the phone's call history: {:?}", m.len(), r.len(), d.len(), self.history);
        }
    }

    fn cind(&mut self, v: &str) {
        if self.waiting(Kind::CindTest) {
            // ("call",(0,1)),("callsetup",(0-3)),…: the names are every other piece between quotes.
            self.inds = v.split('"').skip(1).step_by(2).take(MAX_INDICATORS).map(|n| (n.chars().take(16).collect::<String>().to_ascii_lowercase(), 0)).collect();
        } else if self.waiting(Kind::CindRead) {
            for (i, f) in fields(v).iter().enumerate() {
                if let Ok(value) = f.parse() {
                    self.set_indicator(i + 1, value);
                }
            }
        }
    }

    fn set_indicator(&mut self, i: usize, v: u32) {
        let (Some(slot), Ok(value)) = (i.checked_sub(1).and_then(|i| self.inds.get_mut(i)), u8::try_from(v)) else { return };
        slot.1 = value;
        let name = slot.0.clone();
        let (mut active, mut setup) = (self.call.active, self.call.setup);
        match name.as_str() {
            "call" => active = v == 1,
            "callsetup" | "call_setup" => {
                setup = match v {
                    1 => Setup::Incoming,
                    2 => Setup::Dialling,
                    3 => Setup::Alerting,
                    _ => Setup::None,
                }
            }
            "callheld" => {
                self.call.held = v > 0;
                return;
            }
            _ => return,
        }
        self.set_call(active, setup);
    }

    /// A new call state; idle forgets the call. With enhanced call status, `AT+CLCC` asks for its number.
    fn set_call(&mut self, active: bool, setup: Setup) {
        if (active, setup) == (self.call.active, self.call.setup) {
            return;
        }
        (self.call.active, self.call.setup) = (active, setup);
        log::debug!("hfp: call {active}, setup {setup:?}");
        if self.call.idle() {
            self.call = Call::default();
            return;
        }
        if self.up && self.ag & AG_ECS != 0 {
            if self.waiting(Kind::Clcc) {
                self.clcc_again = true;
            } else if !self.queue.iter().any(|q| q.1 == Kind::Clcc) {
                self.push("AT+CLCC\r".into(), Kind::Clcc);
            }
        }
    }

    /// The `+CLCC` entry that is the call we show: its number and name, when it has them.
    fn take_calls(&mut self) {
        let want: &[u32] = match self.call.setup {
            Setup::Incoming => &[4, 5],
            Setup::Dialling | Setup::Alerting => &[2, 3],
            Setup::None if self.call.active => &[0, 1],
            Setup::None => &[],
        };
        if let Some((_, n, nm)) = self.calls.iter().find(|c| want.contains(&c.0)) {
            if n.is_some() {
                self.call.number.clone_from(n);
            }
            if nm.is_some() {
                self.call.name.clone_from(nm);
            }
        }
    }

    /// `+BCS`: confirm a codec we offered, or offer ours again.
    fn select(&mut self, id: u8) {
        if id == CODEC_CVSD || (id == CODEC_MSBC && self.msbc) {
            self.next(format!("AT+BCS={id}\r"), Kind::Bcs(id));
        } else {
            self.next(format!("AT+BAC={}\r", self.codecs()), Kind::Other);
        }
    }

    fn cpbr(&mut self, v: &str) {
        let f = fields(v);
        match self.pending.as_ref().map(|p| p.kind) {
            Some(Kind::CpbrRange(_)) => {
                // (1-30): the first and last index.
                let r = f.first().map(|r| r.trim_matches(|c| c == '(' || c == ')')).unwrap_or_default();
                let mut ends = r.split(['-', ',']).map(|n| n.trim().parse::<u32>().ok());
                if let (Some(Some(a)), Some(Some(b))) = (ends.next(), ends.next()) {
                    self.range = Some((a, b));
                }
            }
            Some(Kind::CpbrRead(k)) if self.recents[k].len() < MAX_RECENTS => {
                if let Some(n) = f.get(1).and_then(|n| number(n)) {
                    self.recents[k].push(Recent { number: n, name: f.get(3).and_then(|n| name(n)) });
                }
            }
            _ => {}
        }
    }
}

/// The value of a result code `+XYZ: v` (or `+XYZ=v`), trimmed.
fn result<'a>(line: &'a str, code: &str) -> Option<&'a str> {
    let rest = line.strip_prefix(code)?;
    rest.strip_prefix(':').or_else(|| rest.strip_prefix('=')).map(str::trim)
}

/// Comma-separated fields, a comma inside quotes kept; at most `MAX_FIELDS`.
fn fields(s: &str) -> Vec<&str> {
    let (mut out, mut start, mut quoted) = (Vec::new(), 0, false);
    for (i, c) in s.char_indices() {
        match c {
            '"' => quoted = !quoted,
            ',' if !quoted => {
                out.push(s[start..i].trim());
                start = i + 1;
                if out.len() == MAX_FIELDS {
                    return out;
                }
            }
            _ => {}
        }
    }
    out.push(s[start..].trim());
    out
}

fn num(f: &[&str], i: usize) -> Option<u32> {
    f.get(i)?.parse().ok()
}

fn unquote(s: &str) -> &str {
    s.strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or(s)
}

/// A phone number as the phone gave it, kept to dial characters and `MAX_NUMBER`.
fn number(f: &str) -> Option<String> {
    let n: String = unquote(f).chars().filter(|c| c.is_ascii_digit() || matches!(c, '+' | '*' | '#')).take(MAX_NUMBER).collect();
    (!n.is_empty()).then_some(n)
}

/// A name, without control characters, at most `MAX_NAME` characters.
fn name(f: &str) -> Option<String> {
    let n: String = unquote(f).chars().filter(|c| !c.is_control()).take(MAX_NAME).collect();
    let n = n.trim();
    (!n.is_empty()).then(|| n.to_string())
}
