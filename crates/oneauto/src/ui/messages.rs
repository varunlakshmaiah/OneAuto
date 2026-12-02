// SPDX-License-Identifier: GPL-3.0-or-later
//! f-mesh: the Messages page (load tier 3: nothing here runs until the page is first opened). Its model: a list of
//! conversations (the SOS, the channel, each node), a conversation, the quick messages, the SOS's confirmation and the
//! radio's set-up, all as rows of the generic rows page, each saying what a tap does (`Go`). The radio is reached through
//! `oneauto-mesh`'s process (a socket); with no process or no board it is the simulator, and the page says so.

use std::path::Path;
use std::time::{Duration, Instant};

use oneauto_mesh::app::{Backend, Mesh, Notice, SOS_EVERY, SOS_MAX, Share, SimBackend, State, ago, region_ok, region_text};
use oneauto_mesh::proto::{BROADCAST, Delivery, REGION_IN};

/// Where the history and the quick messages live.
pub const DIR: &str = "/var/lib/oneauto/mesh";
/// A message's strip stays this long.
const STRIP_FOR: Duration = Duration::from_secs(12);
/// The conversation shows the newest of these.
const SHOWN: usize = 12;
/// No process answered in this long: the simulator.
const WAIT_FOR: Duration = Duration::from_secs(4);
const NOT_EMERGENCY: &str = "SOS reaches only other mesh users in radio range, not the emergency services.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    List,
    Chat(u32),
    Quick(u32),
    Sos,
    Radio,
    RegionAsk,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Go {
    Nothing,
    Open(u32),
    Write(u32),
    Send(u32, usize),
    To(Mode),
    SosGo,
    SosCancel,
    RegionYes,
    Share,
    ShareNow,
    Rename,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub text: String,
    pub note: String,
    pub bad: bool,
    pub info: bool,
    pub go: Go,
}

fn row(text: impl Into<String>, note: impl Into<String>, go: Go) -> Row {
    Row { text: text.into(), note: note.into(), bad: false, info: false, go }
}

pub struct Page {
    pub mode: Mode,
    mesh: Option<Mesh>,
    simulated: bool,
    started: Option<Instant>,
    asked: bool,
    last: Option<Instant>,
    pub strip: Option<(Notice, Instant)>,
    /// What the keyboard is typing for: a peer, or the device name (`u32::MAX - 1`).
    pub compose: u32,
    pub unread: usize,
    /// The unit's GNSS position, from the channel store.
    pub position: Option<(f64, f64)>,
    /// g-batch: "Share my position", from the settings store (`mesh_share`); a tap changes it here and `Ui` saves it.
    pub share: Share,
    /// g-batch 7: the USB serial ports' roles (settings::DriveSettings::serial), from the store like `share`.
    pub roles: std::collections::BTreeMap<String, String>,
    /// g-batch: no process answering falls back to the simulator only once Messages itself is opened: the Map starts
    /// the link for its Mesh layer, and shows real nodes or none.
    simulate: bool,
    /// Backend used by tests (instead of the process).
    test: Option<Box<dyn FnOnce() -> Box<dyn Backend>>>,
}

pub const NAME_TARGET: u32 = u32::MAX - 1;

impl Page {
    pub fn new() -> Self {
        Page { mode: Mode::List, mesh: None, simulated: false, started: None, asked: false, last: None, strip: None, compose: BROADCAST, unread: 0, position: None, share: Share::Off, roles: Default::default(), simulate: true, test: None }
    }

    /// g-batch: made by the Map for its Mesh layer: the radio's link, never the simulator (until Messages opens).
    pub fn for_map() -> Self {
        Page { simulate: false, ..Page::new() }
    }

    /// The simulator at once, in memory only (the tests, the renders).
    pub fn simulated(region: u32) -> Self {
        let mut p = Page::new();
        p.test = Some(Box::new(move || Box::new(SimBackend::new(region))));
        p
    }

    fn connect(&mut self, now: Instant, request: &Path, socket: &Path) {
        if self.mesh.is_some() {
            return;
        }
        if let Some(t) = self.test.take() {
            self.attach(t(), true, None);
            return;
        }
        let started = *self.started.get_or_insert(now);
        if !self.asked {
            self.asked = true;
            let _ = crate::power::request(request, crate::power::Request::StartMesh);
        }
        #[cfg(unix)]
        if let Ok(b) = oneauto_mesh::app::SocketBackend::connect(&socket.to_string_lossy()) {
            self.attach(Box::new(b), false, Some(Path::new(DIR).to_path_buf()));
            return;
        }
        let _ = socket;
        if self.simulate && now.saturating_duration_since(started) >= WAIT_FOR {
            self.attach(Box::new(SimBackend::new(REGION_IN)), true, None);
        }
    }

    fn attach(&mut self, b: Box<dyn Backend>, simulated: bool, dir: Option<std::path::PathBuf>) {
        let mut m = Mesh::new(b, dir);
        if simulated {
            let _ = m.open("sim");
        } else {
            open_board(&mut m, &self.roles);
        }
        self.simulated = simulated;
        self.mesh = Some(m);
    }

    /// One pass of the display thread: connect, poll (every second on the page, every five elsewhere) and note a new
    /// message for the strip. `unix` is the clock's seconds.
    pub fn tick(&mut self, now: Instant, unix: u64, on_page: bool, request: &Path, socket: &Path) {
        self.connect(now, request, socket);
        let every = Duration::from_secs(if on_page { 1 } else { 5 });
        if self.last.is_some_and(|t| now.saturating_duration_since(t) < every) {
            return;
        }
        self.last = Some(now);
        let (pos, share) = (self.position, self.share);
        let Some(m) = self.mesh.as_mut() else { return };
        (m.position, m.share) = (pos, share);
        // A board plugged in after the page opened: look again for a port while none is open.
        if m.me.is_none() && !self.simulated && m.error.is_none() {
            open_board(m, &self.roles);
        }
        let notices = m.poll(unix, now);
        self.unread = m.unread();
        if let Some(n) = notices.into_iter().last() {
            self.strip = Some((n, now));
        }
        if on_page && let Mode::Chat(p) = self.mode {
            m.mark_read(p);
            self.unread = m.unread();
        }
        self.strip = self.strip.take().filter(|(_, t)| now.saturating_duration_since(*t) < STRIP_FOR);
    }

    pub fn open(&mut self, now: Instant) {
        self.mode = Mode::List;
        self.last = None;
        self.simulate = true;
        let _ = now;
    }

    pub fn is_up(&self) -> bool {
        self.mesh.is_some()
    }

    fn who(&self, peer: u32) -> String {
        match (peer, &self.mesh) {
            (BROADCAST, _) => "Channel (everyone in range)".into(),
            (p, Some(m)) => m.rows(0).into_iter().find(|r| r.id == p).map_or(format!("!{p:08x}"), |r| r.name),
            (p, None) => format!("!{p:08x}"),
        }
    }

    /// The rows, the line beside Back and the top button.
    pub fn page(&self, unix: u64) -> (Vec<Row>, String, &'static str) {
        let Some(m) = &self.mesh else {
            return (vec![Row { info: true, ..row("Starting the radio process…", "", Go::Nothing) }], "Messages over a LoRa mesh radio".into(), "");
        };
        let sim = if self.simulated { "SIMULATED mesh, no radio board. " } else { "" };
        let sos = m.sos.is_some();
        match self.mode {
            Mode::List => {
                let mut rows = vec![if sos {
                    Row { bad: true, ..row("SOS ACTIVE: tap to see or cancel", m.sos_line(), Go::To(Mode::Sos)) }
                } else {
                    Row { bad: true, ..row("SOS: ask for help", "asks first", Go::To(Mode::Sos)) }
                }];
                let new = m.history.iter().filter(|x| x.peer == BROADCAST && !x.read).count();
                rows.push(row("Channel (everyone in range)", if new > 0 { format!("{new} new") } else { String::new() }, Go::Open(BROADCAST)));
                for r in m.rows(unix) {
                    let new = m.history.iter().filter(|x| x.peer == r.id && !x.read).count();
                    let name = if r.away == "–" { r.name } else { format!("{} · {}", r.name, away(&r.away, crate::units::cur())) };
                    let detail = if new > 0 { format!("{new} new · {}", r.heard) } else { format!("{} · {}", r.heard, r.snr) };
                    rows.push(row(name, detail, Go::Open(r.id)));
                }
                rows.push(row("Radio", m.me.as_ref().map_or("no board".to_string(), |x| format!("{} · {}", x.short, if region_ok(x.region) { "India" } else { "region?" })), Go::To(Mode::Radio)));
                let note = if let Some(e) = &m.error { format!("{sim}{e}") } else if m.me.is_none() { format!("{sim}No board found: plug a Meshtastic board in (Radio)") } else { format!("{sim}{} unread", self.unread) };
                (rows, note, "Quick")
            }
            Mode::Chat(p) => {
                let mut rows = vec![row("Write a message…", "on-screen keyboard", Go::Write(p))];
                for x in m.conversation(p).into_iter().rev().take(SHOWN) {
                    let st = match (x.mine, x.state) {
                        (false, _) => "received".to_string(),
                        (true, State::Pending) => "sending".into(),
                        (true, State::Sent(Delivery::Sent)) => "sent".into(),
                        (true, State::Sent(Delivery::Acked)) => "acknowledged".into(),
                        (true, State::Sent(Delivery::Failed)) => "failed".into(),
                    };
                    let mut r = row(format!("{}{}", if x.mine { "You: " } else { "" }, x.text), format!("{st} · {}", ago(unix.saturating_sub(x.time))), Go::Nothing);
                    r.bad = x.mine && x.state == State::Sent(Delivery::Failed);
                    r.info = true;
                    rows.push(r);
                }
                (rows, format!("{}{}", sim, self.who(p)), "Quick")
            }
            Mode::Quick(p) => {
                let rows = m.quick.iter().enumerate().map(|(i, q)| row(q.clone(), "tap to send", Go::Send(p, i))).collect();
                (rows, format!("Send to: {}", self.who(p)), "")
            }
            Mode::Sos if sos => (vec![Row { bad: true, ..row("Cancel the SOS", m.sos_line(), Go::SosCancel) }], NOT_EMERGENCY.into(), ""),
            Mode::Sos => (
                vec![
                    Row { bad: true, ..row("Send the SOS now", format!("with your position, every {} min, up to {SOS_MAX} times, until cancelled", SOS_EVERY.as_secs() / 60), Go::SosGo) },
                    row("Cancel", "nothing is sent", Go::To(Mode::List)),
                ],
                NOT_EMERGENCY.into(),
                "",
            ),
            Mode::Radio => {
                let mut rows: Vec<Row> = m.device_lines().into_iter().map(|l| Row { bad: l.starts_with("WARNING") || l.contains("NOT SET"), info: true, ..row(l, "", Go::Nothing) }).collect();
                if let Some(x) = &m.me {
                    if !region_ok(x.region) {
                        rows.push(row("Set the region to India (865-867 MHz)…", "asks first", Go::To(Mode::RegionAsk)));
                    }
                    rows.push(row("Rename this device…", x.long.clone(), Go::Rename));
                }
                let share = match m.share { Share::Off => "off", Share::OnRequest => "on request", Share::Periodic => "every 15 min" };
                rows.push(row(format!("Share my position: {share}"), "tap to change", Go::Share));
                rows.push(row("Send my position now", if m.position.is_some() { "to everyone in range" } else { "no GNSS fix yet" }, Go::ShareNow));
                (rows, "You are responsible for the band and power you use.".into(), "")
            }
            Mode::RegionAsk => (
                vec![Row { bad: true, ..row("Yes, set the region to India", "865-867 MHz; the board restarts", Go::RegionYes) }, row("Cancel", "nothing is changed", Go::To(Mode::Radio))],
                format!("Current: {}", m.me.as_ref().map_or(String::new(), |x| region_text(x.region))),
                "",
            ),
        }
    }

    /// A row tapped. Returns the text the keyboard should open for, if any: (peer, initial text).
    pub fn go(&mut self, go: Go, now: Instant, unix: u64) -> Option<u32> {
        let m = self.mesh.as_mut()?;
        let mut keyboard = None;
        match go {
            Go::Nothing => {}
            Go::Open(p) => {
                m.mark_read(p);
                self.unread = m.unread();
                self.mode = Mode::Chat(p);
            }
            Go::Write(p) => keyboard = Some(p),
            Go::Send(p, i) => {
                if let Some(t) = m.quick.get(i).cloned() {
                    if let Err(e) = m.send(p, &t, unix) {
                        m.error = Some(e);
                    }
                    self.mode = if p == BROADCAST { Mode::List } else { Mode::Chat(p) };
                }
            }
            Go::To(mode) => self.mode = mode,
            Go::SosGo => {
                m.sos_start(unix, now);
                self.mode = Mode::Sos;
            }
            Go::SosCancel => {
                m.sos_cancel();
                self.mode = Mode::List;
            }
            Go::RegionYes => {
                if let Err(e) = m.set_region_india() {
                    m.error = Some(e);
                }
                self.mode = Mode::Radio;
            }
            Go::Share => {
                self.share = match self.share { Share::Off => Share::OnRequest, Share::OnRequest => Share::Periodic, Share::Periodic => Share::Off };
                m.share = self.share;
            }
            Go::ShareNow => {
                if let Err(e) = m.share_position(unix, now) {
                    m.error = Some(e);
                }
            }
            Go::Rename => keyboard = Some(NAME_TARGET),
        }
        keyboard
    }

    /// Back: one step towards the list; false when already there (the page's Back then leaves it).
    pub fn back(&mut self) -> bool {
        let to = match self.mode {
            Mode::List => return false,
            Mode::Quick(p) if p != BROADCAST => Mode::Chat(p),
            Mode::RegionAsk => Mode::Radio,
            _ => Mode::List,
        };
        self.mode = to;
        true
    }

    /// The top button: Quick (the quick messages, to the open conversation or the channel).
    pub fn action(&mut self) {
        self.mode = Mode::Quick(if let Mode::Chat(p) = self.mode { p } else { BROADCAST });
    }

    /// The keyboard's Done: send the text, or rename the device.
    pub fn typed(&mut self, text: &str, unix: u64) {
        let (target, text) = (self.compose, text.trim());
        let Some(m) = self.mesh.as_mut() else { return };
        if text.is_empty() {
            return;
        }
        let r = if target == NAME_TARGET { m.set_name(&text.chars().take(39).collect::<String>(), &text.chars().filter(|c| c.is_ascii_alphanumeric()).take(4).collect::<String>().to_uppercase()) } else { m.send(target, text, unix) };
        if let Err(e) = r {
            m.error = Some(e);
        }
    }

    /// The strip for a new message, for the alert tiers (tier 1).
    pub fn notice(&self) -> Option<&Notice> {
        self.strip.as_ref().map(|s| &s.0)
    }

    /// For the map agent (f-maps): the other nodes with a position.
    pub fn map_nodes(&self, unix: u64) -> Vec<oneauto_mesh::app::MapNode> {
        self.mesh.as_ref().map_or_else(Vec::new, |m| m.map_nodes(unix))
    }

    /// What the Devices page says about the radio: found, and the sentence.
    pub fn detected(&self) -> Option<(bool, String)> {
        let m = self.mesh.as_ref()?;
        Some(match &m.me {
            Some(x) => (true, format!("{} ({}), firmware {}, {}", x.long, x.short, x.firmware, region_text(x.region))),
            None => (false, "no Meshtastic board found on a USB serial port".into()),
        })
    }
}

/// g-batch: the `mesh_share` setting's words (settings::MESH_SHARE) and the radio's setting.
/// g-batch 7: the ports to try for the board, in order: those the maintainer set to the mesh radio, then those left to
/// auto; never one set to the OBD-II adapter.
pub fn mesh_ports(ports: Vec<String>, roles: &std::collections::BTreeMap<String, String>) -> Vec<String> {
    let role = |p: &String| roles.get(p).map_or("auto", String::as_str);
    let mut v: Vec<String> = ports.into_iter().filter(|p| role(p) != "obd").collect();
    v.sort_by_key(|p| role(p) != "mesh");
    v
}

/// The first of `mesh_ports` the process opens (root gave only the board's port to it).
fn open_board(m: &mut Mesh, roles: &std::collections::BTreeMap<String, String>) {
    for p in mesh_ports(m.ports(), roles) {
        if m.open(&p).is_ok() {
            break;
        }
    }
}

pub fn share_of(setting: &str) -> Share {
    match setting {
        "request" => Share::OnRequest,
        "periodic" => Share::Periodic,
        _ => Share::Off,
    }
}

pub fn share_setting(s: Share) -> &'static str {
    match s {
        Share::Off => "off",
        Share::OnRequest => "request",
        Share::Periodic => "periodic",
    }
}

impl Default for Page {
    fn default() -> Self {
        Self::new()
    }
}

/// The mesh crate's "12.3 km NE" in the units shown ("7.6 mi NE"); text of any other shape as it came.
fn away(text: &str, u: crate::units::Units) -> String {
    match text.split_once(" km ").and_then(|(n, dir)| Some((n.parse::<f64>().ok()?, dir))) {
        Some((km, dir)) => format!("{} {dir}", u.fmt_dist(km, if u.dist(km) < 10.0 { 1 } else { 0 })),
        None => text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_distances_follow_the_units() {
        let mi = crate::units::Units { dist: crate::units::Dist::Mi, ..Default::default() };
        assert_eq!((away("3.2 km S", crate::units::Units::default()), away("12 km NE", mi), away("3.2 km S", mi), away("somewhere", mi)), ("3.2 km S".into(), "7.5 mi NE".into(), "2.0 mi S".into(), "somewhere".into()));
    }

    fn up(region: u32) -> (Page, Instant) {
        let mut p = Page::simulated(region);
        let t = Instant::now();
        for i in 0..30 {
            p.tick(t + Duration::from_secs(i * 2), 1_000_100, true, Path::new("/none"), Path::new("/none"));
        }
        (p, t + Duration::from_secs(60))
    }

    /// Two presses send "I am safe" to the channel: Quick, then the first message.
    #[test]
    fn quick_message_in_two_presses() {
        let (mut p, t) = up(10);
        p.action();
        let (rows, _, _) = p.page(1_000_100);
        assert_eq!(rows[0].text, "I am safe");
        p.go(rows[0].go.clone(), t, 1_000_100);
        assert_eq!(p.mode, Mode::List);
        p.tick(t + Duration::from_secs(5), 1_000_100, true, Path::new("/none"), Path::new("/none"));
        p.go(Go::Open(BROADCAST), t, 1_000_100);
        let (rows, _, _) = p.page(1_000_100);
        assert!(rows.iter().any(|r| r.text == "You: I am safe" && r.note.starts_with("acknowledged")), "{rows:?}");
    }

    #[test]
    fn list_has_sos_channel_nodes_and_unread() {
        let (p, _) = up(10);
        let (rows, note, action) = p.page(1_000_100);
        assert_eq!(action, "Quick");
        assert!(rows[0].text.starts_with("SOS") && rows[0].bad && rows[1].text.starts_with("Channel"));
        assert!(rows.iter().any(|r| r.text == "Ridge Camp"));
        assert!(note.contains("SIMULATED") && p.unread > 0, "{note}");
        assert!(rows.iter().any(|r| r.note.contains("new")));
    }

    #[test]
    fn sos_asks_first_and_says_what_it_is() {
        let (mut p, t) = up(10);
        p.go(Go::To(Mode::Sos), t, 1_000_100);
        let (rows, note, _) = p.page(1_000_100);
        assert_eq!(rows[0].go, Go::SosGo);
        assert!(note.contains("not the emergency services"));
        assert!(p.mesh.as_ref().unwrap().sos.is_none(), "not before the confirmation");
        p.go(Go::SosGo, t, 1_000_100);
        let (rows, _, _) = p.page(1_000_100);
        assert_eq!(rows[0].go, Go::SosCancel);
        assert!(rows[0].note.starts_with("SOS ACTIVE"));
        p.go(Go::SosCancel, t, 1_000_100);
        assert!(p.mesh.as_ref().unwrap().sos.is_none());
    }

    #[test]
    fn region_warning_and_confirmation() {
        let (mut p, t) = up(3);
        p.go(Go::To(Mode::Radio), t, 1_000_100);
        let (rows, _, _) = p.page(1_000_100);
        assert!(rows.iter().any(|r| r.bad && r.text.contains("WARNING")));
        let ask = rows.iter().find(|r| r.text.starts_with("Set the region")).unwrap();
        assert_eq!(ask.go, Go::To(Mode::RegionAsk));
        p.go(Go::To(Mode::RegionAsk), t, 1_000_100);
        let (rows, _, _) = p.page(1_000_100);
        assert_eq!(rows[0].go, Go::RegionYes);
        assert_eq!(rows[1].go, Go::To(Mode::Radio));
        let (p, _) = up(10);
        assert_eq!(p.detected().map(|d| d.0), Some(true));
    }

    #[test]
    fn back_walks_to_the_list() {
        let (mut p, _) = up(10);
        p.mode = Mode::Quick(5);
        assert!(p.back() && p.mode == Mode::Chat(5));
        assert!(p.back() && p.mode == Mode::List);
        assert!(!p.back());
    }

    /// g-batch: the position setting steps through its three values, each the settings store's word, and a page made
    /// with one keeps it on the radio.
    #[test]
    fn share_steps_and_round_trips() {
        let (mut p, t) = up(10);
        for want in ["request", "periodic", "off"] {
            p.go(Go::Share, t, 1_000_100);
            assert_eq!(share_setting(p.share), want);
            assert_eq!(share_of(want), p.share);
            assert!(crate::settings::MESH_SHARE.contains(&want));
        }
        let mut p = Page::simulated(10);
        p.share = share_of("periodic");
        p.tick(t, 1_000_100, false, Path::new("/none"), Path::new("/none"));
        assert_eq!(p.mesh.as_ref().unwrap().share, Share::Periodic);
    }

    /// g-batch: the Map's page waits for the process and never shows the simulator; Messages opened, it may.
    #[test]
    fn the_maps_link_is_never_the_simulator() {
        let mut p = Page::for_map();
        let t = Instant::now();
        p.tick(t, 1_000_100, false, Path::new("/none"), Path::new("/none"));
        p.tick(t + WAIT_FOR * 3, 1_000_100, false, Path::new("/none"), Path::new("/none"));
        assert!(!p.is_up(), "no simulated nodes on the map");
        p.open(t);
        p.tick(t + WAIT_FOR * 4, 1_000_100, true, Path::new("/none"), Path::new("/none"));
        assert!(p.is_up() && p.simulated);
    }

    #[test]
    fn typed_sends_and_renames() {
        let (mut p, t) = up(10);
        p.compose = BROADCAST;
        p.typed("hello all", 1_000_100);
        p.compose = NAME_TARGET;
        p.typed("Hill House", 1_000_100);
        assert!(p.mesh.as_ref().unwrap().history.iter().any(|m| m.text == "hello all"));
        let _ = t;
    }

    /// g-batch 7: a CH340 board's port set to the mesh radio is the one opened, before a port left to auto; a port set
    /// to the OBD-II adapter is never tried (the process lists every ttyUSB and ttyACM; root gave it the board's).
    #[test]
    fn a_ch340_port_set_to_mesh_goes_to_the_mesh_radio() {
        use std::sync::{Arc, Mutex};
        struct Ports(Arc<Mutex<Vec<String>>>);
        impl Backend for Ports {
            fn call(&mut self, line: &str) -> std::io::Result<Vec<String>> {
                self.0.lock().unwrap().push(line.into());
                Ok(match line {
                    "PORTS" => vec!["PORTS ttyACM0 ttyUSB0 ttyUSB1".into(), "OK".into()],
                    "OPEN ttyUSB1" => vec!["OK".into()],
                    _ => vec!["E permission denied".into()],
                })
            }
        }
        let roles: std::collections::BTreeMap<String, String> = [("ttyUSB0".into(), "obd".into()), ("ttyUSB1".into(), "mesh".into())].into();
        assert_eq!(mesh_ports(vec!["ttyACM0".into(), "ttyUSB0".into(), "ttyUSB1".into()], &roles), ["ttyUSB1", "ttyACM0"]);
        let said = Arc::new(Mutex::new(Vec::new()));
        let mut p = Page { roles, ..Page::new() };
        p.attach(Box::new(Ports(said.clone())), false, None);
        assert_eq!(*said.lock().unwrap(), ["PORTS", "OPEN ttyUSB1"]);
        // With none set, every port is tried in order until one opens: the OBD-II one too (root keeps it from the radio).
        said.lock().unwrap().clear();
        let mut p = Page::new();
        p.attach(Box::new(Ports(said.clone())), false, None);
        assert_eq!(*said.lock().unwrap(), ["PORTS", "OPEN ttyACM0", "OPEN ttyUSB0", "OPEN ttyUSB1"]);
    }
}
