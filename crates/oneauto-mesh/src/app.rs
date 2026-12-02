// SPDX-License-Identifier: GPL-3.0-or-later
//! OneAuto's side of the messenger: the state the Messages page shows, kept on the data partition within bounds, and the
//! calls to the `oneauto-mesh` process through a [`Backend`] (a socket on the Pi, the in-process simulator elsewhere).
//! No UI types here: the page reads [`Mesh`] and calls its methods.

use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::proto::{BROADCAST, Delivery, Event, Me, Node, REGION_IN, REGION_UNSET};
use crate::wire::{self, Line, Server, SimOpener, hx, unhx};

/// Messages kept (all conversations together); the oldest go first.
pub const MAX_HISTORY: usize = 500;
pub const MAX_QUICK: usize = 8;
pub const QUICK_LEN: usize = 60;
const HISTORY_FILE: &str = "mesh-history.txt";
const QUICK_FILE: &str = "mesh-quick.txt";
const FILE_MAX: u64 = 256 * 1024;
/// L7 (security review 0.12.0): a message's text is kept to Meshtastic's own 228 bytes, so `MAX_HISTORY` of the longest
/// lines (about 490 bytes) always fit `FILE_MAX` and the history reads back.
pub const TEXT_MAX: usize = 228;

/// `t` cut to `TEXT_MAX` bytes at a character's edge.
fn capped(t: String) -> String {
    if t.len() <= TEXT_MAX {
        return t;
    }
    let mut n = TEXT_MAX;
    while !t.is_char_boundary(n) {
        n -= 1;
    }
    t[..n].to_string()
}
pub const DEFAULT_QUICK: [&str; 3] = ["I am safe", "Need help at my position", "On my way"];

/// A request line in, reply lines out: the socket, or the simulator in this process.
pub trait Backend: Send {
    fn call(&mut self, line: &str) -> io::Result<Vec<String>>;
}

/// The simulator in-process (OneAuto's demo mode, the tests): the same [`Server`] the process runs.
pub struct SimBackend(Server<SimOpener>, Instant);

impl SimBackend {
    pub fn new(region: u32) -> Self {
        SimBackend(Server::new(SimOpener(region), 42), Instant::now())
    }
}

impl Backend for SimBackend {
    fn call(&mut self, line: &str) -> io::Result<Vec<String>> {
        let now = self.1 + Duration::from_millis(0);
        self.1 += Duration::from_secs(1); // each call is a second of the sim's world
        Ok(self.0.handle(line, now))
    }
}

#[cfg(unix)]
pub struct SocketBackend(std::io::BufReader<std::os::unix::net::UnixStream>);

#[cfg(unix)]
impl SocketBackend {
    pub fn connect(path: &str) -> io::Result<Self> {
        let s = std::os::unix::net::UnixStream::connect(path)?;
        s.set_read_timeout(Some(Duration::from_secs(5)))?;
        s.set_write_timeout(Some(Duration::from_secs(5)))?;
        Ok(SocketBackend(std::io::BufReader::new(s)))
    }
}

#[cfg(unix)]
impl Backend for SocketBackend {
    fn call(&mut self, line: &str) -> io::Result<Vec<String>> {
        use std::io::{BufRead, Read, Write};
        self.0.get_mut().write_all(format!("{line}\n").as_bytes())?;
        let mut out = Vec::new();
        loop {
            let mut l = String::new();
            // Bounded: no reply line is longer than a few hundred bytes, and a reply has at most a few hundred lines.
            if (&mut self.0).take(4096).read_line(&mut l)? == 0 || out.len() > 1000 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            let l = l.trim_end().to_string();
            let end = l == "OK" || l.starts_with("E ");
            out.push(l);
            if end {
                return Ok(out);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Pending,
    Sent(Delivery),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    /// The packet id for ours (acks name it); 0 for received.
    pub id: u32,
    /// The other end: a node, or [`BROADCAST`] for the channel.
    pub peer: u32,
    pub mine: bool,
    pub text: String,
    pub time: u64,
    pub state: State,
    pub read: bool,
}

/// What the page's position setting means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Share {
    Off,
    OnRequest,
    Periodic,
}

pub const SHARE_EVERY: Duration = Duration::from_secs(15 * 60);
pub const SOS_EVERY: Duration = Duration::from_secs(120);
pub const SOS_MAX: u32 = 30;
pub const SOS_TEXT: &str = "Need help at my position";

#[derive(Clone, Debug, PartialEq)]
pub struct Sos {
    pub sent: u32,
    next: Instant,
}

/// A node as the page and the map see it.
#[derive(Clone, Debug, PartialEq)]
pub struct MapNode {
    pub id: u32,
    pub name: String,
    pub lat: f64,
    pub lon: f64,
    pub age_s: u64,
}

/// A row of the node list.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub id: u32,
    pub name: String,
    pub heard: String,
    pub snr: String,
    /// "3.2 km NE" when both positions are known.
    pub away: String,
}

/// A new message worth a strip alert.
#[derive(Clone, Debug, PartialEq)]
pub struct Notice {
    pub title: String,
    pub text: String,
}

pub struct Mesh {
    backend: Box<dyn Backend>,
    dir: Option<PathBuf>,
    pub me: Option<Me>,
    pub nodes: BTreeMap<u32, Node>,
    pub history: Vec<Message>,
    pub quick: Vec<String>,
    pub share: Share,
    pub sos: Option<Sos>,
    pub error: Option<String>,
    shared_at: Option<Instant>,
    /// The unit's own position (degrees), from the channel store, set by the caller.
    pub position: Option<(f64, f64)>,
    pub config_done: bool,
    /// L7: the history file's size as last written, for appending (a line a message) until it would pass `FILE_MAX`.
    file_bytes: u64,
}

pub fn lat_lon_e7(p: (f64, f64)) -> (i32, i32) {
    ((p.0 * 1e7).round() as i32, (p.1 * 1e7).round() as i32)
}

/// Kilometres and compass bearing (0 = north) from `a` to `b`, both degrees.
pub fn distance_bearing(a: (f64, f64), b: (f64, f64)) -> (f64, f64) {
    let (p1, p2, dl) = (a.0.to_radians(), b.0.to_radians(), (b.1 - a.1).to_radians());
    let h = ((p2 - p1) / 2.0).sin().powi(2) + p1.cos() * p2.cos() * (dl / 2.0).sin().powi(2);
    let km = 2.0 * 6371.0 * h.sqrt().min(1.0).asin();
    let y = dl.sin() * p2.cos();
    let x = p1.cos() * p2.sin() - p1.sin() * p2.cos() * dl.cos();
    (km, (y.atan2(x).to_degrees() + 360.0) % 360.0)
}

pub fn compass(deg: f64) -> &'static str {
    ["N", "NE", "E", "SE", "S", "SW", "W", "NW"][((deg / 45.0).round() as usize) % 8]
}

fn deg(e7: i32) -> f64 {
    f64::from(e7) / 1e7
}

pub fn ago(secs: u64) -> String {
    match secs {
        0..=59 => "now".into(),
        60..=3599 => format!("{} min ago", secs / 60),
        3600..=86399 => format!("{} h ago", secs / 3600),
        _ => format!("{} d ago", secs / 86400),
    }
}

impl Mesh {
    /// `dir`: the data partition's directory for the history and the quick messages (None: kept in memory only).
    pub fn new(backend: Box<dyn Backend>, dir: Option<PathBuf>) -> Self {
        let mut m = Mesh { backend, dir, me: None, nodes: BTreeMap::new(), history: Vec::new(), quick: Vec::new(), share: Share::OnRequest, sos: None, error: None, shared_at: None, position: None, config_done: false, file_bytes: 0 };
        m.load();
        m
    }

    fn load(&mut self) {
        let Some(d) = &self.dir else {
            self.quick = DEFAULT_QUICK.map(String::from).to_vec();
            return;
        };
        self.quick = oneauto_data::read_text(&d.join(QUICK_FILE), FILE_MAX).map(|t| t.lines().filter(|l| !l.is_empty()).take(MAX_QUICK).map(|l| l.chars().take(QUICK_LEN).collect()).collect()).unwrap_or_default();
        if self.quick.is_empty() {
            self.quick = DEFAULT_QUICK.map(String::from).to_vec();
        }
        if let Ok(t) = oneauto_data::read_text(&d.join(HISTORY_FILE), FILE_MAX) {
            self.file_bytes = t.len() as u64;
            for l in t.lines() {
                let p: Vec<&str> = l.split(' ').collect();
                if let [id, peer, mine, time, state, text] = p[..]
                    && let (Ok(id), Ok(peer), Ok(time)) = (u32::from_str_radix(id, 16), u32::from_str_radix(peer, 16), time.parse())
                    && let Some(text) = unhx(text, 600)
                {
                    let state = match state { "a" => State::Sent(Delivery::Acked), "f" => State::Sent(Delivery::Failed), "s" => State::Sent(Delivery::Sent), _ => State::Pending };
                    // A message still pending when the unit shut down will never be acked.
                    let state = if state == State::Pending && mine == "1" { State::Sent(Delivery::Failed) } else { state };
                    // L7: a later line for one of ours (its delivery state, appended) replaces the earlier one.
                    if mine == "1"
                        && id != 0
                        && let Some(m) = self.history.iter_mut().find(|m| m.mine && m.id == id)
                    {
                        m.state = state;
                        continue;
                    }
                    self.history.push(Message { id, peer, mine: mine == "1", text: capped(text), time, state, read: true });
                }
            }
            let over = self.history.len().saturating_sub(MAX_HISTORY);
            self.history.drain(..over);
        }
    }

    /// L2 (security review 0.12.0): the stored messages' texts, for the support bundle's private words.
    pub fn history_texts(dir: &std::path::Path) -> Vec<String> {
        oneauto_data::read_text(&dir.join(HISTORY_FILE), FILE_MAX)
            .map(|t| t.lines().filter_map(|l| l.rsplit(' ').next().and_then(|h| unhx(h, 600))).collect())
            .unwrap_or_default()
    }

    fn line(m: &Message) -> String {
        format!("{:08x} {:08x} {} {} {} {}\n", m.id, m.peer, u8::from(m.mine), m.time, match m.state { State::Pending => 'p', State::Sent(Delivery::Acked) => 'a', State::Sent(Delivery::Failed) => 'f', State::Sent(Delivery::Sent) => 's' }, hx(&m.text))
    }

    /// The whole history, written atomically: only when an append would pass `FILE_MAX` (L7).
    fn save_history(&mut self) {
        let Some(d) = &self.dir else { return };
        let body: String = self.history.iter().map(Self::line).collect();
        match std::fs::create_dir_all(d).and_then(|()| oneauto_data::write_atomic(&d.join(HISTORY_FILE), body.as_bytes())) {
            Ok(()) => self.file_bytes = body.len() as u64,
            Err(e) => self.error = Some(format!("cannot save messages: {e}")),
        }
    }

    /// L7 (security review 0.12.0): one message's line (a new one, or one of ours with its new delivery state) appended,
    /// no fsync: a stranger's broadcast costs a line, not a rewrite of the whole file with two fsyncs. The file is
    /// written whole again only when the line would take it past `FILE_MAX`.
    fn append_history(&mut self, m: &Message) {
        let Some(d) = self.dir.clone() else { return };
        let line = Self::line(m);
        if self.file_bytes + line.len() as u64 > FILE_MAX {
            return self.save_history();
        }
        let r = std::fs::create_dir_all(&d).and_then(|()| {
            use std::io::Write;
            oneauto_data::open(&d.join(HISTORY_FILE), std::fs::OpenOptions::new().append(true).create(true))?.write_all(line.as_bytes())
        });
        match r {
            Ok(()) => self.file_bytes += line.len() as u64,
            Err(e) => self.error = Some(format!("cannot save messages: {e}")),
        }
    }

    pub fn set_quick(&mut self, list: Vec<String>) {
        self.quick = list.into_iter().map(|s| s.trim().chars().take(QUICK_LEN).collect::<String>()).filter(|s| !s.is_empty()).take(MAX_QUICK).collect();
        if let Some(d) = &self.dir {
            let _ = std::fs::create_dir_all(d).and_then(|()| oneauto_data::write_atomic(&d.join(QUICK_FILE), self.quick.join("\n").as_bytes()));
        }
    }

    fn call(&mut self, line: &str) -> Result<Vec<String>, String> {
        let r = self.backend.call(line).map_err(|e| format!("mesh process: {e}"))?;
        match r.last() {
            Some(l) if l == "OK" => Ok(r),
            Some(l) => Err(l.strip_prefix("E ").unwrap_or(l).to_string()),
            None => Err("no reply".into()),
        }
    }

    /// The ports a board could be on.
    pub fn ports(&mut self) -> Vec<String> {
        self.call("PORTS").ok().and_then(|r| r.iter().find_map(|l| l.strip_prefix("PORTS ").map(|p| p.split(' ').filter(|s| !s.is_empty()).map(String::from).collect()))).unwrap_or_default()
    }

    /// Connects to the board on `port` (or `sim`).
    pub fn open(&mut self, port: &str) -> Result<(), String> {
        self.me = None;
        self.nodes.clear();
        self.config_done = false;
        self.call(&format!("OPEN {port}")).map(|_| ())
    }

    /// Asks the process for what has come in and folds it in; returns the notices for new messages, `now_s` the Unix time.
    pub fn poll(&mut self, now_s: u64, now: Instant) -> Vec<Notice> {
        let mut notices = Vec::new();
        match self.call("POLL") {
            Err(e) => {
                self.error = Some(e);
                return notices;
            }
            Ok(r) => {
                self.error = None;
                for l in r.iter().flat_map(|l| l.split('\n')) {
                    match wire::parse_line(l) {
                        Some(Line::Me(m)) => self.me = Some(m),
                        Some(Line::Done) => self.config_done = true,
                        Some(Line::Event(e)) => self.fold(e, now_s, &mut notices),
                        _ => {}
                    }
                }
            }
        }
        self.periodic(now_s, now);
        notices
    }

    fn name(&self, num: u32) -> String {
        self.nodes.get(&num).map(|n| if n.long.is_empty() { n.short.clone() } else { n.long.clone() }).filter(|s| !s.is_empty()).unwrap_or_else(|| format!("!{num:08x}"))
    }

    fn fold(&mut self, e: Event, now_s: u64, notices: &mut Vec<Notice>) {
        match e {
            Event::Node(n) => {
                self.nodes.insert(n.num, n);
            }
            Event::Position { from, lat, lon, time } => {
                if let Some(n) = self.nodes.get_mut(&from) {
                    n.pos = Some((lat, lon));
                    n.last_heard = n.last_heard.max(time);
                }
            }
            Event::Text { from, to, text, .. } => {
                if Some(from) == self.me.as_ref().map(|m| m.num) {
                    return;
                }
                let peer = if to == BROADCAST { BROADCAST } else { from };
                let who = self.name(from);
                let text = capped(text);
                notices.push(Notice { title: if to == BROADCAST { format!("{who} (channel)") } else { who }, text: text.clone() });
                self.push(Message { id: 0, peer, mine: false, text, time: now_s, state: State::Sent(Delivery::Sent), read: false });
            }
            Event::Ack { id, state, .. } => {
                if let Some(m) = self.history.iter_mut().find(|m| m.mine && m.id == id) {
                    // A late failure must not undo an ack.
                    if m.state != State::Sent(Delivery::Acked) {
                        m.state = State::Sent(state);
                    }
                    let m = m.clone();
                    self.append_history(&m);
                }
            }
            _ => {}
        }
    }

    fn push(&mut self, m: Message) {
        self.history.push(m.clone());
        let over = self.history.len().saturating_sub(MAX_HISTORY);
        self.history.drain(..over);
        self.append_history(&m);
    }

    /// Sends `text` to `peer` ([`BROADCAST`] for the channel).
    pub fn send(&mut self, peer: u32, text: &str, now_s: u64) -> Result<(), String> {
        let to = if peer == BROADCAST { "all".to_string() } else { format!("{peer:08x}") };
        let r = self.call(&format!("SEND {to} {}", hx(text)))?;
        let id = r.iter().find_map(|l| match wire::parse_line(l) { Some(Line::Id(i)) => Some(i), _ => None }).unwrap_or(0);
        self.push(Message { id, peer, mine: true, text: text.chars().take(200).collect(), time: now_s, state: State::Pending, read: true });
        Ok(())
    }

    /// The messages with `peer`, oldest first.
    pub fn conversation(&self, peer: u32) -> Vec<&Message> {
        self.history.iter().filter(|m| m.peer == peer).collect()
    }

    pub fn unread(&self) -> usize {
        self.history.iter().filter(|m| !m.read).count()
    }

    pub fn mark_read(&mut self, peer: u32) {
        // The file keeps no read state (a restart reads every message as read): nothing to write (L7).
        for m in self.history.iter_mut().filter(|m| m.peer == peer && !m.read) {
            m.read = true;
        }
    }

    /// The node list, the most recently heard first. `now_s`: Unix time.
    pub fn rows(&self, now_s: u64) -> Vec<Row> {
        let my = self.me.as_ref().map(|m| m.num);
        let mut v: Vec<&Node> = self.nodes.values().filter(|n| Some(n.num) != my).collect();
        v.sort_by_key(|n| std::cmp::Reverse(n.last_heard));
        v.into_iter()
            .map(|n| Row {
                id: n.num,
                name: self.name(n.num),
                heard: if n.last_heard == 0 { "never".into() } else { ago(now_s.saturating_sub(u64::from(n.last_heard))) },
                snr: if n.last_heard == 0 { "–".into() } else { format!("{:+.1} dB", n.snr) },
                away: match (self.position, n.pos) {
                    (Some(a), Some(b)) => {
                        let (km, br) = distance_bearing(a, (deg(b.0), deg(b.1)));
                        format!("{} {}", if km < 10.0 { format!("{km:.1} km") } else { format!("{km:.0} km") }, compass(br))
                    }
                    _ => "–".into(),
                },
            })
            .collect()
    }

    /// The interface for the map (f-maps): the other nodes with a known position.
    pub fn map_nodes(&self, now_s: u64) -> Vec<MapNode> {
        let my = self.me.as_ref().map(|m| m.num);
        self.nodes.values().filter(|n| Some(n.num) != my).filter_map(|n| n.pos.map(|p| MapNode { id: n.num, name: self.name(n.num), lat: deg(p.0), lon: deg(p.1), age_s: if n.last_heard == 0 { u64::MAX } else { now_s.saturating_sub(u64::from(n.last_heard)) } })).collect()
    }

    /// Sends our position to the mesh now (the "on request" press, and the periodic and SOS paths).
    pub fn share_position(&mut self, now_s: u64, now: Instant) -> Result<(), String> {
        let p = self.position.ok_or("no GNSS position yet")?;
        let (la, lo) = lat_lon_e7(p);
        self.call(&format!("POS {la} {lo} {now_s}"))?;
        self.shared_at = Some(now);
        Ok(())
    }

    fn periodic(&mut self, now_s: u64, now: Instant) {
        if self.share == Share::Periodic && self.position.is_some() && self.shared_at.is_none_or(|t| now.saturating_duration_since(t) >= SHARE_EVERY) {
            let _ = self.share_position(now_s, now);
            self.shared_at = Some(now); // a failure waits for the next interval too: the air is shared
        }
        if let Some(s) = &self.sos
            && now >= s.next
        {
            self.sos_send(now_s, now);
        }
    }

    /// Starts the SOS: the caller has asked for confirmation. Sends at once, then every [`SOS_EVERY`] until cancelled
    /// or [`SOS_MAX`] sends.
    pub fn sos_start(&mut self, now_s: u64, now: Instant) {
        self.sos = Some(Sos { sent: 0, next: now });
        self.sos_send(now_s, now);
    }

    pub fn sos_cancel(&mut self) {
        self.sos = None;
    }

    fn sos_send(&mut self, now_s: u64, now: Instant) {
        let Some(s) = &mut self.sos else { return };
        s.sent += 1;
        s.next = now + SOS_EVERY;
        let stop = s.sent >= SOS_MAX;
        // The position first, so the text and the position arrive together; no fix is said in the text.
        let text = match self.position {
            Some((la, lo)) => {
                let _ = self.share_position(now_s, now);
                format!("SOS: {SOS_TEXT} {la:.5},{lo:.5}")
            }
            None => format!("SOS: {SOS_TEXT} (position unknown)"),
        };
        if let Err(e) = self.send(BROADCAST, &text, now_s) {
            self.error = Some(e);
        }
        if stop {
            self.sos = None;
        }
    }

    /// The on-screen state of the SOS.
    pub fn sos_line(&self) -> String {
        match &self.sos {
            None => String::new(),
            Some(s) => format!("SOS ACTIVE: sent {} of {} (every {} min). Cancel to stop.", s.sent, SOS_MAX, SOS_EVERY.as_secs() / 60),
        }
    }

    /// Detection for the Devices page: what the board says about itself, and warnings.
    pub fn device_lines(&self) -> Vec<String> {
        let Some(m) = &self.me else { return vec!["No board connected".into()] };
        let mut v = vec![format!("{} ({}) !{:08x}", m.long, m.short, m.num), format!("Firmware {}", m.firmware)];
        if let Some(b) = m.battery {
            v.push(if b > 100 { "Powered".into() } else { format!("Battery {b}%") });
        }
        v.push(region_text(m.region));
        v
    }

    pub fn set_name(&mut self, long: &str, short: &str) -> Result<(), String> {
        self.call(&format!("NAME {} {}", hx(long), hx(short))).map(|_| ())
    }

    /// Sets the region to India's band; call only after the maintainer confirmed.
    pub fn set_region_india(&mut self) -> Result<(), String> {
        self.call(&format!("REGION {REGION_IN}")).map(|_| ())
    }
}

/// The region in words, with the warning when it is not India's band (865-867 MHz).
pub fn region_text(r: u32) -> String {
    match r {
        REGION_IN => "Region India (865-867 MHz)".into(),
        REGION_UNSET => "Region NOT SET: the board will not transmit. Set it to India (865-867 MHz).".into(),
        n => format!("WARNING: region code {n} is not India (865-867 MHz). Using another band may be illegal here; you are responsible for the band and power."),
    }
}

pub fn region_ok(r: u32) -> bool {
    r == REGION_IN
}

#[cfg(test)]
mod history_tests {
    use super::*;

    /// L7 (security review 0.12.0): strangers' long broadcasts cost a line each (appended, not the file rewritten),
    /// each kept to Meshtastic's 228 bytes, and a flood still reads back at the next start.
    #[test]
    fn a_flood_of_long_broadcasts_appends_and_reads_back() {
        let dir = std::env::temp_dir().join(format!("mesh-flood-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join(HISTORY_FILE);
        let mut m = Mesh::new(Box::new(SimBackend::new(10)), Some(dir.clone()));
        let mut notices = Vec::new();
        let text = |k: usize| format!("{k:04} {}", "é".repeat(400));
        m.fold(Event::Text { from: 7, to: BROADCAST, id: 0, time: 0, text: text(0) }, 1, &mut notices);
        assert!(m.history[0].text.len() <= TEXT_MAX && m.history[0].text.starts_with("0000 é"));
        let one = std::fs::metadata(&file).unwrap().len();
        m.fold(Event::Text { from: 7, to: BROADCAST, id: 0, time: 0, text: text(1) }, 2, &mut notices);
        assert_eq!(std::fs::metadata(&file).unwrap().len(), 2 * one, "one line appended");
        for k in 2..700 {
            m.fold(Event::Text { from: 7, to: BROADCAST, id: 0, time: 0, text: text(k) }, k as u64, &mut notices);
        }
        assert!(std::fs::metadata(&file).unwrap().len() <= FILE_MAX);
        let again = Mesh::new(Box::new(SimBackend::new(10)), Some(dir.clone()));
        assert_eq!(again.history.len(), MAX_HISTORY, "the flood reads back");
        assert!(again.history.last().unwrap().text.starts_with("0699"), "the newest kept");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
