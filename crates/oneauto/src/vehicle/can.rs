// SPDX-License-Identifier: GPL-3.0-or-later
//! vehnet: OneAuto's side of the vehicle networks (load tier 3: nothing here runs before ui-up, and only once a CAN
//! interface, the canbox or the simulator is added). The devices are `oneauto-can`'s (its own uid, which root starts
//! on request `c`, after bringing each interface up from OneAuto's `can` file: a car's listen-only); here, only its
//! socket: the settings sent as commands, and its lines (`oneauto_can::proto::Line`, untrusted, bounded) into this
//! model, and the decoded channels into the Drive store.

use std::io::Write;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use oneauto_can::proto::{Cmd, Iface, Line, Role};
use serde::{Deserialize, Serialize};

/// The process's socket (root's /run/oneauto-can, can:oneauto 0750).
pub const SOCKET: &str = "/run/oneauto-can/sock";
/// OneAuto's word to root about the interfaces to bring up (oneauto-canup reads it as oneauto): `<name> <car|bus>
/// <bit/s>` a line, only while "CAN interfaces" is added.
pub const CAN_PATH: &str = "/var/lib/oneauto/can";

/// One interface: its Linux name, its role ("car": listen-only, never written; "bus": OneAuto's own sensor bus;
/// "confirm": asked to become the sensor bus, still the car's until tapped again) and its bit rate.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CanIface {
    pub name: String,
    pub role: String,
    pub bitrate: u32,
}

pub const ROLES: [&str; 3] = ["car", "confirm", "bus"];

/// vehnet 4: a sensor-bus node as the maintainer named and mapped it, by its uid (its identifier may change): a name from
/// `NODE_NAMES` ("" its own), and each value's channel ("" the node's suggestion, "-" not published).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NodeCfg {
    pub uid: String,
    pub name: String,
    pub map: Vec<String>,
}

/// The names a node can be given on the Devices page (shortcut: presets, as the analogue inputs have, not a keyboard).
pub const NODE_NAMES: [&str; 9] = ["", "Engine bay", "Front", "Rear", "Cabin", "Boot", "Roof", "Under the car", "Trailer"];

/// vehnet: Settings › Vehicle › Devices' CAN, sensor bus and canbox settings (the `[can]` table).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CanSettings {
    /// The dual CAN HAT's two channels by default: can0 on the car's high-speed bus (OBD pins 6 and 14), can1 the
    /// maintainer's own sensor bus. Both start as the car's: a channel becomes the sensor bus only when the maintainer says so.
    pub ifaces: Vec<CanIface>,
    /// The simulator: the invented car on sim0 and fake sensor nodes on sim1, with no hardware.
    pub sim: bool,
    /// vehnet 4: the sensor-bus nodes the maintainer named or mapped (at most 64).
    pub nodes: Vec<NodeCfg>,
    /// vehnet 5: the canbox's profile ("raise" or "hiworld"), its port (one of `BOX_PORTS`; "auto" the header's UART,
    /// then USB serial adapters), and its logging mode (raw frames to the media partition for a day).
    pub canbox: String,
    pub canbox_port: String,
    pub canbox_log: bool,
    /// M2 (security review 0.12.0): the reverse camera takes the screen on the canbox's (or a DBC mapping's) reverse
    /// only once the maintainer says so on the canbox's panel; off by default (the canbox's frame types are unconfirmed).
    pub reverse: bool,
}

pub const BOX_PROFILES: [&str; 2] = ["raise", "hiworld"];
pub const BOX_PORTS: [&str; 5] = ["auto", "ttyS0", "ttyUSB0", "ttyUSB1", "ttyACM0"];

impl Default for CanSettings {
    fn default() -> Self {
        let i = |n: &str| CanIface { name: n.into(), role: "car".into(), bitrate: 500_000 };
        CanSettings { ifaces: vec![i("can0"), i("can1")], sim: false, nodes: Vec::new(), canbox: "raise".into(), canbox_port: "auto".into(), canbox_log: false, reverse: false }
    }
}

/// A change to `CanSettings`.
#[derive(Clone, Debug, PartialEq)]
pub enum CanChange {
    /// An interface's role: car to confirm to bus, and back to car.
    Role(usize),
    /// An interface's bit rate to the next preset.
    Bitrate(usize),
    Sim(bool),
    /// vehnet 4: a node (by uid) to the next preset name; one of its values (by index) to this channel ("" the
    /// suggestion, "-" not published).
    NodeName(u32),
    NodeMap(u32, u8, String),
    /// vehnet 5: the canbox's next profile, next port, and its logging mode.
    CanboxProfile,
    CanboxPort,
    CanboxLog(bool),
    /// M2: the reverse camera from the canbox's (or a DBC's) reverse, on or off.
    Reverse(bool),
    /// vehnet 7: the gear ratios learnt while driving, confirmed by the maintainer (they go to the Drive settings).
    Gears(Vec<f64>),
}

/// A change to the settings: the gears go to the Drive settings (five, rising, each 2 to 80 km/h per 1000 rpm, or
/// nothing changes); the rest to the `[can]` table.
pub fn apply(s: &mut crate::settings::Settings, c: CanChange) {
    match c {
        CanChange::Gears(g) => {
            if g.len() == 5 && g.iter().all(|x| x.is_finite() && (2.0..=80.0).contains(x)) && g.windows(2).all(|w| w[0] < w[1]) {
                s.drive.gears = g;
            }
        }
        c => s.can.apply(c),
    }
}

impl CanSettings {
    /// Holds every value in range; true if anything had to change.
    pub fn sanitize(&mut self) -> bool {
        let old = self.clone();
        let mut seen = Vec::new();
        self.ifaces.retain(|i| {
            let ok = oneauto_can::frame::iface_ok(&i.name) && !i.name.starts_with("sim") && !seen.contains(&i.name);
            seen.push(i.name.clone());
            ok
        });
        self.ifaces.truncate(4);
        for i in &mut self.ifaces {
            if !ROLES.contains(&i.role.as_str()) {
                i.role = "car".into();
            }
            if !oneauto_can::proto::BITRATES.contains(&i.bitrate) {
                i.bitrate = 500_000;
            }
        }
        if !BOX_PROFILES.contains(&self.canbox.as_str()) {
            self.canbox = "raise".into();
        }
        if !BOX_PORTS.contains(&self.canbox_port.as_str()) {
            self.canbox_port = "auto".into();
        }
        self.nodes.retain(|n| n.uid.len() == 8 && n.uid.bytes().all(|b| b.is_ascii_hexdigit()));
        self.nodes.truncate(64);
        for n in &mut self.nodes {
            if !NODE_NAMES.contains(&n.name.as_str()) {
                n.name.clear();
            }
            n.map.truncate(usize::from(oneauto_can::bus::MAX_VALUES));
            for m in &mut n.map {
                if !(m.is_empty() || m == "-" || oneauto_sensors::chan::Chan::by_name(m).is_some()) {
                    m.clear();
                }
            }
        }
        *self != old
    }

    fn node(&mut self, uid: u32) -> Option<&mut NodeCfg> {
        let key = format!("{uid:08x}");
        if !self.nodes.iter().any(|n| n.uid == key) && self.nodes.len() < 64 {
            self.nodes.push(NodeCfg { uid: key.clone(), name: String::new(), map: Vec::new() });
        }
        self.nodes.iter_mut().find(|n| n.uid == key)
    }

    /// The channel a node's value goes to: the maintainer's choice only (M2, security review 0.12.0: a node's own suggestion
    /// is offered on the Devices page, never used until the maintainer picks it); `None` not published.
    pub fn channel(&self, uid: u32, idx: u8) -> Option<oneauto_sensors::chan::Chan> {
        let key = format!("{uid:08x}");
        let chosen = self.nodes.iter().find(|n| n.uid == key).and_then(|n| n.map.get(usize::from(idx))).map(String::as_str).unwrap_or("");
        match chosen {
            "-" | "" => None,
            c => oneauto_sensors::chan::Chan::by_name(c),
        }
    }

    pub fn apply(&mut self, c: CanChange) {
        match c {
            CanChange::Role(n) => {
                if let Some(i) = self.ifaces.get_mut(n) {
                    let at = ROLES.iter().position(|r| *r == i.role).unwrap_or(0);
                    i.role = ROLES[(at + 1) % ROLES.len()].into();
                }
            }
            CanChange::Bitrate(n) => {
                if let Some(i) = self.ifaces.get_mut(n) {
                    let b = oneauto_can::proto::BITRATES;
                    i.bitrate = b[(b.iter().position(|x| *x == i.bitrate).unwrap_or(0) + 1) % b.len()];
                }
            }
            CanChange::Sim(on) => self.sim = on,
            CanChange::CanboxProfile => self.canbox = next(&BOX_PROFILES, &self.canbox),
            CanChange::CanboxPort => self.canbox_port = next(&BOX_PORTS, &self.canbox_port),
            CanChange::CanboxLog(on) => self.canbox_log = on,
            CanChange::Reverse(on) => self.reverse = on,
            CanChange::Gears(_) => {} // the Drive settings' (`apply`)
            CanChange::NodeName(uid) => {
                if let Some(n) = self.node(uid) {
                    let at = NODE_NAMES.iter().position(|x| *x == n.name).unwrap_or(0);
                    n.name = NODE_NAMES[(at + 1) % NODE_NAMES.len()].into();
                }
            }
            CanChange::NodeMap(uid, idx, to) => {
                let ok = to.is_empty() || to == "-" || oneauto_sensors::chan::Chan::by_name(&to).is_some();
                if let (Some(n), true) = (self.node(uid), ok && idx < oneauto_can::bus::MAX_VALUES) {
                    if n.map.len() <= usize::from(idx) {
                        n.map.resize(usize::from(idx) + 1, String::new());
                    }
                    n.map[usize::from(idx)] = to;
                }
            }
        }
    }

    /// An interface's role as the process gets it: only a confirmed "bus" is the sensor bus.
    pub fn role(i: &CanIface) -> Role {
        if i.role == "bus" { Role::Bus } else { Role::Car }
    }
}

fn next(list: &[&str], cur: &str) -> String {
    list[(list.iter().position(|x| *x == cur).unwrap_or(0) + 1) % list.len()].into()
}

/// The process's commands for these settings: what runs (`use`) and the canbox. `can` is "CAN interfaces" added,
/// `canbox` the canbox.
pub fn commands(s: &CanSettings, can: bool, canbox: bool) -> Vec<Cmd> {
    let ifaces = if can { s.ifaces.iter().map(|i| (i.name.clone(), CanSettings::role(i), i.bitrate)).collect() } else { Vec::new() };
    let profile = if canbox { s.canbox.clone() } else { "off".into() };
    vec![Cmd::Use { ifaces, sim: s.sim }, Cmd::Canbox { profile, port: s.canbox_port.clone(), log: canbox && s.canbox_log }]
}

/// Root's `can` file for these settings: the interfaces to bring up, a car's listen-only (empty: none).
pub fn can_file(s: &CanSettings, can: bool) -> String {
    if !can {
        return String::new();
    }
    s.ifaces.iter().map(|i| format!("{} {} {}\n", i.name, CanSettings::role(i).word(), i.bitrate)).collect()
}

/// What the Devices page shows: each interface's counters, each part's state and Detect's answers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Model {
    pub ifaces: Vec<Iface>,
    /// Each part's (an interface, "can", "canbox", "bus", "sniff", "capture", "dbc") last state and why.
    pub status: Vec<(String, String, String)>,
    pub found: Vec<(String, bool, String)>,
    pub detect_done: Option<Instant>,
    /// The link to the process, in words.
    pub link: String,
    /// vehnet 3: the sniffer's rows as last sent (identifier, length, rate, bytes in hex, the bytes that changed), and
    /// the ranking after a mark (position, identifier, score, the bytes).
    pub sniff: Vec<(String, u8, f64, String, u8)>,
    pub ranks: Vec<(u8, String, f64, u8)>,
    /// vehnet 4: the sensor bus's nodes as last heard, and the settings that map their values.
    pub nodes: Vec<NodeView>,
    pub cfg: CanSettings,
    /// vehnet 5: the canbox's last keys (name, pressed), newest last.
    pub keys: Vec<(String, bool)>,
}

/// A sensor-bus node: its identifier, state (online, offline, conflict), uid, firmware, announced name and values.
#[derive(Clone, Debug, PartialEq)]
pub struct NodeView {
    pub id: u8,
    pub state: String,
    pub uid: u32,
    pub fw: String,
    pub name: String,
    pub values: Vec<ValueView>,
}

/// One announced value: its unit, exponent, period, suggested channel ("-" none), name and last reading.
#[derive(Clone, Debug, PartialEq)]
pub struct ValueView {
    pub unit: String,
    pub exp: i8,
    pub rate_ms: u32,
    pub chan: String,
    pub name: String,
    pub last: Option<(f64, Instant)>,
}

/// The most sniffer rows kept.
pub const SNIFF_ROWS: usize = 512;

impl Model {
    /// A line from the process; a decoded value goes to `publish` (the Drive store).
    pub fn line(&mut self, l: Line, now: Instant, publish: &mut dyn FnMut(oneauto_sensors::chan::Chan, f64, oneauto_sensors::chan::Src)) {
        use oneauto_sensors::chan::Src as S;
        match l {
            Line::Value { src, chan, v } => publish(chan, v, match src {
                oneauto_can::proto::Src::Can => S::Can,
                oneauto_can::proto::Src::Canbox => S::Canbox,
                oneauto_can::proto::Src::Bus => S::Bus,
            }),
            Line::Iface(i) => {
                match self.ifaces.iter_mut().find(|x| x.name == i.name) {
                    Some(x) => *x = i,
                    None => self.ifaces.push(i),
                }
                self.ifaces.sort_by(|a, b| a.name.cmp(&b.name));
            }
            Line::Status { what, .. } if what == "detect" => self.detect_done = Some(now),
            Line::Status { what, state, text } if state == "found" || state == "none" => {
                self.found.retain(|f| f.0 != what);
                self.found.push((what, state == "found", text));
            }
            Line::Status { what, state, text } => {
                self.status.retain(|s| s.0 != what);
                self.status.push((what, state, text));
            }
            Line::Sniff { id, len, rate, data, changed, .. } => {
                if let Some(r) = self.sniff.iter_mut().find(|r| r.0 == id) {
                    *r = (id, len, rate, data, changed);
                } else if self.sniff.len() < SNIFF_ROWS {
                    self.sniff.push((id, len, rate, data, changed));
                    self.sniff.sort_by(|a, b| (a.0.len(), &a.0).cmp(&(b.0.len(), &b.0)));
                }
            }
            Line::Node { id, state, uid, fw, name } => {
                match self.nodes.iter().position(|n| n.id == id) {
                    // Another node on this identifier (a new uid, not a conflict): its values start afresh.
                    Some(k) if self.nodes[k].uid != uid && state != "conflict" => self.nodes[k] = NodeView { id, state, uid, fw, name, values: Vec::new() },
                    Some(k) => {
                        let n = &mut self.nodes[k];
                        (n.state, n.fw, n.name) = (state, fw, if name.is_empty() { n.name.clone() } else { name });
                    }
                    None if self.nodes.len() < 64 => self.nodes.push(NodeView { id, state, uid, fw, name, values: Vec::new() }),
                    None => {}
                }
                self.nodes.sort_by_key(|n| n.id);
            }
            Line::NodeValue { id, idx, unit, exp, rate_ms, chan, name } => {
                if let Some(n) = self.nodes.iter_mut().find(|n| n.id == id) {
                    let i = usize::from(idx);
                    if n.values.len() <= i {
                        n.values.resize(i + 1, ValueView { unit: "-".into(), exp: 0, rate_ms: 0, chan: "-".into(), name: String::new(), last: None });
                    }
                    let last = n.values[i].last;
                    n.values[i] = ValueView { unit, exp, rate_ms, chan, name, last };
                }
            }
            Line::Nv { id, idx, v } => {
                if let Some(n) = self.nodes.iter_mut().find(|n| n.id == id)
                    && let Some(x) = n.values.get_mut(usize::from(idx))
                {
                    x.last = Some((v, now));
                    if let Some(c) = self.cfg.channel(n.uid, idx) {
                        publish(c, v, S::Bus);
                    }
                }
            }
            Line::Key { name, down } => {
                send_key(&name, down);
                self.keys.push((name, down));
                if self.keys.len() > 6 {
                    self.keys.remove(0);
                }
            }
            Line::Rank { pos, id, score, bytes, .. } => {
                if pos == 1 {
                    self.ranks.clear();
                }
                if self.ranks.len() < 16 {
                    self.ranks.push((pos, id, score, bytes));
                }
            }
        }
    }

    pub fn status(&self, what: &str) -> Option<(&str, &str)> {
        self.status.iter().find(|s| s.0 == what).map(|s| (s.1.as_str(), s.2.as_str()))
    }
}

/// The link's state, held in `Vehicle`.
#[derive(Default)]
pub struct Can {
    pub model: Arc<Mutex<Model>>,
    out: Mutex<Option<UnixStream>>,
    started: AtomicBool,
    /// The commands for the settings now, sent at each connection and when they change.
    cmds: Mutex<Vec<Cmd>>,
    detect_pending: AtomicBool,
}

impl Can {
    fn send(&self, c: &Cmd) -> bool {
        let mut out = self.out.lock().unwrap_or_else(PoisonError::into_inner);
        let ok = out.as_mut().is_some_and(|o| o.write_all(format!("{}\n", c.encode()).as_bytes()).is_ok());
        if !ok {
            *out = None;
        }
        ok
    }

    /// New settings' commands: each that changed is sent now (if connected), and all at the next connection.
    pub fn set(&self, cmds: Vec<Cmd>) -> bool {
        let mut cur = self.cmds.lock().unwrap_or_else(PoisonError::into_inner);
        if *cur == cmds {
            return false;
        }
        let changed: Vec<Cmd> = cmds.iter().filter(|c| !cur.contains(c)).cloned().collect();
        *cur = cmds;
        drop(cur);
        for c in changed {
            self.send(&c);
        }
        true
    }

    /// A command now, if connected (the sniffer, a mark, a capture): dropped otherwise. Another interface sniffed,
    /// or none, starts the rows afresh.
    pub fn cmd(&self, c: Cmd) {
        if let Cmd::Sniff(_) = c {
            let mut m = self.model.lock().unwrap_or_else(PoisonError::into_inner);
            (m.sniff, m.ranks) = (Vec::new(), Vec::new());
        }
        self.send(&c);
    }

    pub fn detect(&self) {
        {
            let mut m = self.model.lock().unwrap_or_else(PoisonError::into_inner);
            (m.found, m.detect_done) = (Vec::new(), None);
        }
        self.detect_pending.store(true, SeqCst);
        if self.send(&Cmd::Detect) {
            self.detect_pending.store(false, SeqCst);
        }
    }

    pub fn snapshot(&self) -> Model {
        self.model.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Starts the link thread once (the caller checks ui-up).
    pub fn start(&self, run: impl FnOnce() + Send + 'static) {
        if self.started.swap(true, SeqCst) {
            return;
        }
        if let Err(e) = std::thread::Builder::new().name("can".into()).spawn(run) {
            log::error!("vehnet: cannot start the CAN link: {e}");
        }
    }
}

/// vehnet 5: the canbox's keys into OneAuto's key learning, as a keyboard named "Canbox" (Settings › Vehicle ›
/// Controls lists it once a key came, and any of its keys can be taught another action there).
static KEYS: Mutex<Option<std::sync::mpsc::Sender<(evdev::KeyCode, bool)>>> = Mutex::new(None);

/// A canbox key's evdev code: the media and call keys OneAuto already knows, the rest learnable.
pub fn key_code(name: &str) -> Option<evdev::KeyCode> {
    use evdev::KeyCode as K;
    Some(match name {
        "vol_up" => K::KEY_VOLUMEUP,
        "vol_down" => K::KEY_VOLUMEDOWN,
        "next" => K::KEY_NEXTSONG,
        "prev" => K::KEY_PREVIOUSSONG,
        "mute" => K::KEY_MUTE,
        "call" => K::KEY_PHONE,
        "hangup" => K::KEY_HANGUP_PHONE,
        "voice" => K::KEY_VOICECOMMAND,
        "source" => K::KEY_MEDIA,
        "mode" => K::KEY_MODE,
        "menu" => K::KEY_MENU,
        "up" => K::KEY_UP,
        "down" => K::KEY_DOWN,
        "ok" => K::KEY_OK,
        _ => return None,
    })
}

fn send_key(name: &str, down: bool) {
    if let (Some(k), Some(tx)) = (key_code(name), KEYS.lock().unwrap_or_else(PoisonError::into_inner).as_ref()) {
        let _ = tx.send((k, down));
    }
}

/// The canbox's key thread (input::devices starts it with a `KeyRoute`): presses and releases in, the route's own
/// repeats and long presses on time. The device is offered on the Controls page only once a key came.
pub fn serve_keys(keys: crate::input::keys::KeyRoute) {
    let (tx, rx) = std::sync::mpsc::channel::<(evdev::KeyCode, bool)>();
    *KEYS.lock().unwrap_or_else(PoisonError::into_inner) = Some(tx);
    let run = move || {
        let mut keys = Some(keys);
        let mut route: Option<crate::input::keys::KeyRoute> = None;
        loop {
            let wait = route.as_ref().and_then(|r| r.due()).map_or(Duration::from_secs(3600), |d| d.saturating_duration_since(Instant::now()));
            match rx.recv_timeout(wait) {
                Ok((k, down)) => {
                    let r = route.get_or_insert_with(|| keys.take().map(|k| k.for_device("Canbox")).expect("the route, once"));
                    r.feed_at(k, i32::from(down), Instant::now());
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    if let Some(r) = route.as_mut() {
                        r.tick(Instant::now());
                    }
                }
                Err(_) => return,
            }
        }
    };
    if let Err(e) = std::thread::Builder::new().name("canbox-keys".into()).spawn(run) {
        log::error!("vehnet: no canbox key thread: {e}");
    }
}

/// The link, for good: root asked to start the process (and bring the interfaces up), connect, send the commands,
/// read lines of at most `LINE` bytes (`Line::decode` refuses anything else), and connect again 10 s after it goes.
pub fn link(v: &super::Vehicle, request: &Path, socket: &Path) {
    use std::io::{BufRead, Read};
    use oneauto_can::proto::LINE;
    let c = v.can();
    let say = |s: String| c.model.lock().unwrap_or_else(PoisonError::into_inner).link = s;
    let mut reverse = false; // this link set Vehicle::reverse
    loop {
        if !socket.exists() {
            let _ = crate::power::request(request, crate::power::Request::StartCan);
            let end = Instant::now() + Duration::from_secs(3);
            while !socket.exists() && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        match UnixStream::connect(socket) {
            Err(e) => say(format!("No CAN process ({e}): the vehicle networks are off")),
            Ok(conn) => {
                say("CAN process connected".into());
                *c.out.lock().unwrap_or_else(PoisonError::into_inner) = conn.try_clone().ok();
                let cmds = c.cmds.lock().unwrap_or_else(PoisonError::into_inner).clone();
                for cmd in &cmds {
                    c.send(cmd);
                }
                if c.detect_pending.swap(false, SeqCst) && !c.send(&Cmd::Detect) {
                    c.detect_pending.store(true, SeqCst);
                }
                let mut r = std::io::BufReader::new(conn);
                let mut buf = Vec::new();
                loop {
                    buf.clear();
                    match (&mut r).take(LINE as u64 + 1).read_until(b'\n', &mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {}
                    }
                    if buf.last() != Some(&b'\n') {
                        let mut skip = Vec::new();
                        if (&mut r).take(64 * 1024).read_until(b'\n', &mut skip).map_or(true, |n| n == 0) {
                            break;
                        }
                        continue;
                    }
                    let Some(l) = std::str::from_utf8(&buf[..buf.len() - 1]).ok().and_then(Line::decode) else { continue };
                    let now = Instant::now();
                    let mut values = Vec::new();
                    c.model.lock().unwrap_or_else(PoisonError::into_inner).line(l, now, &mut |ch, x, src| values.push((ch, x, src)));
                    if !values.is_empty() {
                        let mut d = v.drive().lock().unwrap_or_else(PoisonError::into_inner);
                        for (ch, x, src) in values {
                            // The canbox's (or a DBC's) reverse is the reverse camera's too, as the wired input's (Vehicle::reverse),
                            // once the maintainer said so (M2: off by default).
                            if ch == oneauto_sensors::chan::Chan::Reverse && c.model.lock().unwrap_or_else(PoisonError::into_inner).cfg.reverse {
                                v.0.reverse.store(if x > 0.5 { 2 } else { 1 }, SeqCst);
                                reverse = true;
                            }
                            d.store.publish(ch, x, now, src);
                        }
                    }
                }
                if std::mem::take(&mut reverse) {
                    v.0.reverse.store(0, SeqCst); // no reading: the camera never stays on a dead link's reverse
                }
                *c.out.lock().unwrap_or_else(PoisonError::into_inner) = None;
                say("The CAN process stopped: starting it again".into());
            }
        }
        std::thread::sleep(Duration::from_secs(10));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_channel_becomes_the_sensor_bus_only_when_confirmed() {
        let mut s = CanSettings::default();
        assert_eq!(can_file(&s, true), "can0 car 500000\ncan1 car 500000\n");
        assert_eq!(can_file(&s, false), "");
        s.apply(CanChange::Role(1));
        assert_eq!(s.ifaces[1].role, "confirm");
        assert_eq!(can_file(&s, true), "can0 car 500000\ncan1 car 500000\n", "asked once: still the car's, listen-only");
        s.apply(CanChange::Role(1));
        assert_eq!(can_file(&s, true), "can0 car 500000\ncan1 bus 500000\n");
        s.apply(CanChange::Bitrate(0));
        s.apply(CanChange::Role(1));
        assert_eq!(can_file(&s, true), "can0 car 125000\ncan1 car 500000\n");
        assert_eq!(commands(&s, false, false), [Cmd::Use { ifaces: vec![], sim: false }, Cmd::Canbox { profile: "off".into(), port: "auto".into(), log: false }]);
        s.apply(CanChange::CanboxProfile);
        s.apply(CanChange::CanboxPort);
        s.apply(CanChange::CanboxLog(true));
        assert_eq!(commands(&s, false, true)[1], Cmd::Canbox { profile: "hiworld".into(), port: "ttyS0".into(), log: true });
        s.ifaces.push(CanIface { name: "sim0".into(), role: "bus".into(), bitrate: 1 });
        s.ifaces.push(CanIface { name: "can0".into(), role: "bus".into(), bitrate: 500_000 });
        s.ifaces[0].role = "owner".into();
        assert!(s.sanitize());
        assert_eq!(can_file(&s, true), "can0 car 125000\ncan1 car 500000\n");
    }

    #[test]
    fn lines_fill_the_model_and_values_are_published() {
        let mut m = Model::default();
        let mut got = Vec::new();
        let now = Instant::now();
        for l in ["if can0 car up 500000 100 0 0 0 12.5", "@can0 data the car's bus: listening only", "@can found can0 (up)", "v can fuel.level_pct 55", "@detect data "] {
            m.line(Line::decode(l).unwrap(), now, &mut |c, v, s| got.push((c, v, s)));
        }
        assert_eq!(m.ifaces.len(), 1);
        assert_eq!(m.status("can0"), Some(("data", "the car's bus: listening only")));
        assert_eq!(m.found, [("can".to_string(), true, "can0 (up)".to_string())]);
        assert_eq!(got, [(oneauto_sensors::chan::Chan::FuelPct, 55.0, oneauto_sensors::chan::Src::Can)]);
        assert_eq!(m.detect_done, Some(now));
    }

    /// The canbox's reverse drives the reverse camera's input (Vehicle::reverse) as the wired one does; a link that goes
    /// takes it away.
    #[test]
    fn the_canbox_reverse_is_the_cameras() {
        use std::io::Write as _;
        let dir = std::env::temp_dir().join(format!("oneauto-can-rev-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("sock");
        let l = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        let v = super::super::Vehicle::new(Default::default());
        let (v2, req, s2) = (v.clone(), dir.join("request"), sock.clone());
        std::thread::spawn(move || link(&v2, &req, &s2));
        let (mut conn, _) = l.accept().unwrap();
        let wait = |want: Option<bool>| (0..300).any(|_| {
            std::thread::sleep(Duration::from_millis(10));
            v.reverse() == want
        });
        // M2: not before the maintainer said so on the canbox's panel.
        conn.write_all(b"v box body.reverse 1\n").unwrap();
        conn.write_all(b"v box fuel.level_pct 50\n").unwrap();
        assert!((0..300).any(|_| {
            std::thread::sleep(Duration::from_millis(10));
            v.drive().lock().unwrap().store.get(oneauto_sensors::chan::Chan::FuelPct).is_some()
        }));
        assert_eq!(v.reverse(), None, "the canbox's reverse takes no screen until the maintainer turns it on");
        v.can().model.lock().unwrap().cfg.reverse = true;
        for (line, want) in [("v box body.reverse 1\n", true), ("v box body.reverse 0\n", false), ("v box body.reverse 1\n", true)] {
            conn.write_all(line.as_bytes()).unwrap();
            assert!(wait(Some(want)), "{line}");
        }
        drop(conn);
        assert!(wait(None), "the link gone: no reading, the camera not held on");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
