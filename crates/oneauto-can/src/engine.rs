// SPDX-License-Identifier: GPL-3.0-or-later
//! The process's core, pure so the tests drive it: frames and error frames in, protocol lines out. The process
//! (src/bin) only moves frames between the sockets, the simulator and this.

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

use oneauto_sensors::chan::Chan;

use crate::bus::Registry;
use crate::canbox::{BoxFrame, Event, Parser, Profile};
use crate::dbc::Decoder;
use crate::frame::Frame;
use crate::iface::Counters;
use crate::proto::{Line, Role, Src};
use crate::sniff::Sniffer;

/// How often the counters go to OneAuto.
pub const EVERY: Duration = Duration::from_secs(1);
/// A decoded channel goes to OneAuto at most this often (a 50 Hz steering frame would flood the socket).
pub const VALUE_EVERY: Duration = Duration::from_millis(100);

pub struct Engine {
    pub ifaces: Vec<Counters>,
    last: Option<Instant>,
    /// The car's signals bound to channels, and when each channel was last sent.
    pub decoder: Decoder,
    sent: HashMap<Chan, Instant>,
    /// The last decoded value of each channel and when (not rate-limited): what a Climate command fills the rest of its message from.
    seen: HashMap<Chan, (f64, Instant)>,
    /// vehnet 3: the sniffer, on one interface while OneAuto's sniffer view is open.
    pub sniffer: Sniffer,
    /// vehnet 4: the sensor bus on each interface that is one; and what was last said about it.
    pub buses: BTreeMap<String, Registry>,
    said: String,
    /// vehnet 5: the canbox's parser, its frames counted, and its last value of each channel (said again once a
    /// second: a box sends a door or reverse when it changes, and the channel must stay fresh).
    pub canbox: Option<Parser>,
    pub box_frames: u64,
    box_state: BTreeMap<Chan, f64>,
}

/// A climate value older than this is not the unit's state any more (a command is refused rather than written from it).
pub const SEEN_FOR: Duration = Duration::from_secs(30);

/// The sniffer's rows a second at most.
pub const SNIFF_ROWS: usize = 300;

impl Default for Engine {
    fn default() -> Self {
        Engine::new()
    }
}

impl Engine {
    pub fn new() -> Engine {
        Engine { ifaces: Vec::new(), last: None, decoder: Decoder::default(), sent: HashMap::new(), seen: HashMap::new(), sniffer: Sniffer::default(), buses: BTreeMap::new(), said: String::new(), canbox: None, box_frames: 0, box_state: BTreeMap::new() }
    }

    /// The interfaces to run now (the simulator's two among them when it is on); one that stays keeps its counters.
    pub fn configure(&mut self, want: &[(String, Role, u32)]) {
        let mut old = std::mem::take(&mut self.ifaces);
        for (name, role, br) in want {
            match old.iter().position(|c| c.name == *name && c.role == *role && c.bitrate == *br) {
                Some(i) => self.ifaces.push(old.swap_remove(i)),
                None => self.ifaces.push(Counters::new(name, *role, *br)),
            }
        }
        // A sensor bus that stays keeps its nodes; one that goes is forgotten.
        let buses: Vec<String> = want.iter().filter(|w| w.1 == Role::Bus).map(|w| w.0.clone()).collect();
        self.buses.retain(|n, _| buses.contains(n));
        for b in buses {
            self.buses.entry(b).or_default();
        }
    }

    pub fn role(&self, iface: &str) -> Option<Role> {
        self.ifaces.iter().find(|c| c.name == iface).map(|c| c.role)
    }

    /// A frame from an interface: its counters, and the lines it gives: a car's mapped signals as channels.
    pub fn frame(&mut self, iface: &str, f: &Frame, now: Instant) -> Vec<Line> {
        let Some(c) = self.ifaces.iter_mut().find(|c| c.name == iface) else { return Vec::new() };
        c.frame(f);
        self.sniffer.frame(iface, f, now);
        let mut out = Vec::new();
        if c.role == Role::Car {
            for (chan, v) in self.decoder.decode(iface, f) {
                self.value(Src::Can, chan, v, now, &mut out);
            }
        } else if let Some(r) = self.buses.get_mut(iface) {
            out.extend(r.frame(f, now));
        }
        out
    }

    /// vehnet 5: the canbox read with this profile, or none.
    pub fn set_canbox(&mut self, profile: Option<Profile>) {
        if self.canbox.as_ref().map(|p| p.profile) != profile {
            (self.canbox, self.box_frames, self.box_state) = (profile.map(Parser::new), 0, BTreeMap::new());
        }
    }

    /// vehnet 5: bytes from the canbox: its channels (each change at once) and its keys as lines, and the whole frames
    /// (for the logging mode).
    pub fn canbox_bytes(&mut self, bytes: &[u8]) -> (Vec<Line>, Vec<BoxFrame>) {
        let Some(p) = self.canbox.as_mut() else { return (Vec::new(), Vec::new()) };
        let frames = p.feed(bytes);
        let mut out = Vec::new();
        for f in &frames {
            self.box_frames += 1;
            for e in p.events(f) {
                match e {
                    Event::Value(chan, v) => {
                        if self.box_state.insert(chan, v) != Some(v) {
                            out.push(Line::Value { src: Src::Canbox, chan, v });
                        }
                    }
                    Event::Key(name, down) => out.push(Line::Key { name: name.into(), down }),
                }
            }
        }
        (out, frames)
    }

    /// vehnet 4: the frames OneAuto may send now: announce requests, only on a sensor bus where a node was heard and
    /// nothing else ever was (`Registry::may_send`); on any other they are dropped, never sent.
    pub fn outbox(&mut self) -> Vec<(String, Frame)> {
        let mut out = Vec::new();
        for (name, r) in self.buses.iter_mut() {
            let frames = std::mem::take(&mut r.outbox);
            if r.may_send() {
                out.extend(frames.into_iter().map(|f| (name.clone(), f)));
            }
        }
        out
    }

    /// vehnet 4: every node asked to announce again (the Devices page's button).
    pub fn announce(&mut self) {
        for r in self.buses.values_mut() {
            r.outbox.push(Frame::std(crate::bus::id(crate::bus::HOST, crate::bus::ALL), &[crate::bus::ANNOUNCE_REQ]));
        }
    }

    /// Every node's lines, for a new connection.
    pub fn snapshot(&self) -> Vec<Line> {
        self.buses.values().flat_map(Registry::snapshot).collect()
    }

    /// Detect's answer for the sensor bus.
    pub fn bus_found(&self) -> Line {
        let heard: Vec<String> = self.buses.iter().filter_map(|(n, r)| r.summary().map(|s| format!("{n}: {s}"))).collect();
        let (state, text) = match (self.buses.is_empty(), heard.is_empty()) {
            (true, _) => ("none", "no interface is the sensor bus yet (Devices › CAN interfaces)".to_string()),
            (false, true) => ("none", format!("no node heard on {}", self.buses.keys().cloned().collect::<Vec<_>>().join(", "))),
            (false, false) => ("found", heard.join("; ")),
        };
        Line::Status { what: "bus".into(), state: state.into(), text }
    }

    /// The channel's last decoded value if it is at most `SEEN_FOR` old.
    pub fn seen(&self, chan: Chan, now: Instant) -> Option<f64> {
        self.seen.get(&chan).filter(|(_, t)| now.saturating_duration_since(*t) <= SEEN_FOR).map(|x| x.0)
    }

    /// A decoded value, rate-limited by channel.
    fn value(&mut self, src: Src, chan: Chan, v: f64, now: Instant, out: &mut Vec<Line>) {
        self.seen.insert(chan, (v, now));
        if self.sent.get(&chan).is_none_or(|t| now.saturating_duration_since(*t) >= VALUE_EVERY) {
            self.sent.insert(chan, now);
            out.push(Line::Value { src, chan, v });
        }
    }

    pub fn error(&mut self, iface: &str, class: u32, ctrl: u8) {
        if let Some(c) = self.ifaces.iter_mut().find(|c| c.name == iface) {
            c.error(class, ctrl);
        }
    }

    /// The kernel's view of a real interface (sysfs).
    pub fn kernel(&mut self, iface: &str, up: bool, rx_err: u64, tx_err: u64) {
        if let Some(c) = self.ifaces.iter_mut().find(|c| c.name == iface) {
            c.kernel(up, rx_err, tx_err);
        }
    }

    /// The sniffer on an interface that runs, or off: its state line.
    pub fn sniff(&mut self, iface: Option<String>) -> Line {
        let iface = iface.filter(|i| self.role(i).is_some());
        self.sniffer.set(iface.clone());
        let (state, text) = match &iface {
            Some(i) => ("on", i.clone()),
            None => ("off", String::new()),
        };
        Line::Status { what: "sniff".into(), state: state.into(), text }
    }

    /// Called often: once `EVERY`, each interface's counters; the sniffer's rows once a second while it runs.
    pub fn tick(&mut self, now: Instant) -> Vec<Line> {
        let mut out = self.sniffer.tick(now, SNIFF_ROWS);
        let due = self.last.is_none_or(|t| now.saturating_duration_since(t) >= EVERY);
        let counters = self.counters(now);
        if due {
            // Once a second: nodes gone quiet, and the sensor bus's state when it changes.
            for r in self.buses.values_mut() {
                out.extend(r.tick(now));
            }
            let conflicts: Vec<String> = self.buses.values().flat_map(Registry::conflicts).collect();
            let foreign: Vec<&String> = self.buses.iter().filter(|b| b.1.foreign > 0).map(|b| b.0).collect();
            let (state, text) = if !foreign.is_empty() {
                ("error", format!("{}: frames that aren't the sensor bus's were heard (is it the car's bus?): OneAuto sends nothing on it", foreign.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")))
            } else if !conflicts.is_empty() {
                ("conflict", conflicts.join("; "))
            } else {
                ("data", self.buses.values().filter_map(Registry::summary).collect::<Vec<_>>().join("; "))
            };
            if !self.buses.is_empty() && text != self.said {
                self.said = text.clone();
                out.push(Line::Status { what: "bus".into(), state: state.into(), text });
            }
            out.extend(self.box_state.iter().map(|(chan, v)| Line::Value { src: Src::Canbox, chan: *chan, v: *v }));
        }
        out.extend(counters);
        out
    }

    fn counters(&mut self, now: Instant) -> Vec<Line> {
        let secs = match self.last {
            Some(t) if now.saturating_duration_since(t) < EVERY => return Vec::new(),
            Some(t) => now.saturating_duration_since(t).as_secs_f64(),
            None => 1.0,
        };
        self.last = Some(now);
        self.ifaces.iter_mut().map(|c| Line::Iface(c.line(secs))).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::Player;
    use crate::sim;

    #[test]
    fn the_simulator_drives_the_counters() {
        let t0 = Instant::now();
        let mut e = Engine::new();
        e.configure(&[(sim::CAR.into(), Role::Car, 500_000)]);
        let mut p = Player::new(&sim::car_log(10));
        for (i, f) in p.due(2.0, 10_000) {
            e.frame(&i, &f, t0);
        }
        e.frame("can7", &Frame::std(1, &[]), t0); // not running: ignored
        let lines = e.tick(t0);
        let Some(Line::Iface(l)) = lines.first() else { panic!("{lines:?}") };
        assert_eq!((l.name.as_str(), l.state.as_str()), ("sim0", "up"));
        assert!(l.rx > 100 && l.load > 1.0, "{l:?}");
        assert!(e.tick(t0 + Duration::from_millis(500)).is_empty());
        // Reconfigured with the same interface: its counters stay.
        e.configure(&[(sim::CAR.into(), Role::Car, 500_000), ("can1".into(), Role::Bus, 125_000)]);
        assert_eq!(e.ifaces[0].rx, l.rx);
        assert_eq!(e.role("can1"), Some(Role::Bus));
    }

    #[test]
    fn the_sniffer_runs_on_a_running_interface_only() {
        let t0 = Instant::now();
        let mut e = Engine::new();
        e.configure(&[(sim::CAR.into(), Role::Car, 500_000)]);
        assert_eq!(e.sniff(Some("can9".into())), Line::Status { what: "sniff".into(), state: "off".into(), text: String::new() });
        assert_eq!(e.sniff(Some(sim::CAR.into())), Line::Status { what: "sniff".into(), state: "on".into(), text: "sim0".into() });
        e.frame(sim::CAR, &Frame::std(0x123, &[1]), t0);
        let l = e.tick(t0);
        assert!(l.iter().any(|l| matches!(l, Line::Sniff { id, .. } if id == "123")), "{l:?}");
        e.sniff(None);
        assert!(!e.tick(t0 + Duration::from_secs(2)).iter().any(|l| matches!(l, Line::Sniff { .. })));
    }

    #[test]
    fn the_simulated_sensor_bus_through_the_engine() {
        let t0 = Instant::now();
        let mut e = Engine::new();
        e.configure(&[(sim::BUS.into(), Role::Bus, 500_000)]);
        assert!(matches!(e.bus_found(), Line::Status { state, .. } if state == "none"));
        let mut s = sim::SimBus::default();
        let mut lines = Vec::new();
        // A heartbeat before the announce: OneAuto asks, and the request reaches the simulated nodes once the bus has
        // settled (C1: three heartbeats over two seconds, nothing else heard).
        lines.extend(e.frame(sim::BUS, &crate::bus::heartbeat(40, 7, 0, 1), t0));
        assert!(e.outbox().is_empty(), "C1: not on the first frame");
        for k in 1..=3u64 {
            lines.extend(e.frame(sim::BUS, &crate::bus::heartbeat(40, 7, 0, 1), t0 + Duration::from_secs(k)));
        }
        e.announce();
        let out = e.outbox();
        assert_eq!(out.len(), 1);
        s.heard(&out[0].1);
        for k in 0..20u64 {
            for f in s.due(k as f64 * 0.1) {
                lines.extend(e.frame(sim::BUS, &f, t0 + Duration::from_millis(100 * k)));
            }
        }
        lines.extend(e.tick(t0 + Duration::from_secs(2)));
        assert!(lines.iter().any(|l| matches!(l, Line::Node { id: 12, name, .. } if name == "Oil sender")), "{lines:?}");
        assert!(lines.iter().any(|l| matches!(l, Line::Nv { id: 12, .. })));
        assert!(lines.iter().any(|l| matches!(l, Line::Status { what, state, .. } if what == "bus" && state == "data")));
        assert!(matches!(e.bus_found(), Line::Status { state, .. } if state == "found"));
        e.announce();
        assert_eq!(e.outbox().len(), 1);
        assert!(e.snapshot().len() >= 4);
        // A car's frame on it: nothing is ever sent there again.
        e.frame(sim::BUS, &Frame::std(0x3B3, &[1]), t0);
        e.announce();
        assert!(e.outbox().is_empty());
        assert!(e.tick(t0 + Duration::from_secs(4)).iter().any(|l| matches!(l, Line::Status { what, state, .. } if what == "bus" && state == "error")));
    }

    #[test]
    fn the_canbox_gives_channels_at_once_keys_and_freshness() {
        let t0 = Instant::now();
        let mut e = Engine::new();
        assert_eq!(e.canbox_bytes(&[0x2E]).0, []);
        e.set_canbox(Some(Profile::Raise));
        let mut b = crate::canbox::encode(Profile::Raise, 0x24, &[0b011]);
        b.extend(crate::canbox::encode(Profile::Raise, 0x20, &[1, 1]));
        b.extend(crate::canbox::encode(Profile::Raise, 0x24, &[0b001]));
        let (lines, frames) = e.canbox_bytes(&b);
        assert_eq!(frames.len(), 3);
        assert!(lines.contains(&Line::Value { src: Src::Canbox, chan: Chan::Reverse, v: 1.0 }));
        assert!(lines.contains(&Line::Key { name: "vol_up".into(), down: true }));
        assert_eq!(lines.last(), Some(&Line::Value { src: Src::Canbox, chan: Chan::Reverse, v: 0.0 }), "a change at once, not rate-limited");
        let again = e.tick(t0);
        assert!(again.contains(&Line::Value { src: Src::Canbox, chan: Chan::Lights, v: 0.0 }), "said again each second");
        e.set_canbox(None);
        assert!(e.canbox.is_none());
    }

    #[test]
    fn car_frames_become_channels_at_most_ten_a_second_and_a_bus_frame_never_does() {
        let t0 = Instant::now();
        let mut e = Engine::new();
        e.configure(&[(sim::CAR.into(), Role::Car, 500_000), (sim::BUS.into(), Role::Bus, 500_000)]);
        e.decoder = Decoder::new(&[(None, crate::dbc::SIM_DBC)], &[crate::dbc::SIM_MAP]);
        let steer = Frame::std(0x080, &[0x10, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(e.frame(sim::CAR, &steer, t0), [Line::Value { src: Src::Can, chan: Chan::SteeringDeg, v: 1.6 }]);
        assert!(e.frame(sim::CAR, &steer, t0 + Duration::from_millis(20)).is_empty(), "too soon");
        assert_eq!(e.frame(sim::CAR, &steer, t0 + Duration::from_millis(100)).len(), 1);
        assert!(e.frame(sim::BUS, &steer, t0 + Duration::from_secs(1)).is_empty(), "the sensor bus is not decoded with the car's DBC");
        // The whole invented drive: every mapped channel comes.
        let mut p = Player::new(&sim::car_log(30));
        let mut seen = std::collections::BTreeSet::new();
        for (k, (i, f)) in p.due(29.0, 100_000).into_iter().enumerate() {
            for l in e.frame(&i, &f, t0 + Duration::from_millis(2000 + k as u64)) {
                if let Line::Value { chan, .. } = l {
                    seen.insert(chan.name());
                }
            }
        }
        assert_eq!(seen.len(), 15, "{seen:?}");
    }
}
