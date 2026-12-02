// SPDX-License-Identifier: GPL-3.0-or-later
//! One connection to a board: the node list, who we are, and what is waiting for an ack.

use std::collections::BTreeMap;
use std::io;
use std::time::{Duration, Instant};

use crate::link::Link;
use crate::proto::{self, BROADCAST, Delivery, Event, Framer, Me, Node};

pub const MAX_NODES: usize = 256;
/// An ack that has not come in this long is a failure.
pub const ACK_TIMEOUT: Duration = Duration::from_secs(90);
const MAX_PENDING: usize = 32;

pub struct Session {
    link: Box<dyn Link>,
    framer: Framer,
    pub me: Me,
    pub nodes: BTreeMap<u32, Node>,
    pub config_done: bool,
    pending: Vec<(u32, Instant)>,
    seed: u32,
}

impl Session {
    /// Connects: wakes the port, then asks for the whole state (`want_config_id`).
    pub fn start(mut link: Box<dyn Link>, seed: u32) -> io::Result<Self> {
        // The docs have a client send START2 bytes first to wake a sleeping serial API.
        link.send(&[proto::START2; 32])?;
        let mut s = Session { link, framer: Framer::default(), me: Me::default(), nodes: BTreeMap::new(), config_done: false, pending: Vec::new(), seed: seed | 1 };
        let id = s.next_id();
        s.write(&proto::want_config(id))?;
        Ok(s)
    }

    fn write(&mut self, body: &[u8]) -> io::Result<()> {
        self.link.send(&proto::frame(body))
    }

    fn next_id(&mut self) -> u32 {
        // xorshift32: packet ids only need to differ.
        let mut x = self.seed;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.seed = x;
        x
    }

    /// Reads for up to `wait`, folds what came into the state and returns the events. A closed port is an error.
    pub fn pump(&mut self, wait: Duration, now: Instant) -> io::Result<Vec<Event>> {
        let mut buf = [0u8; 1024];
        let n = self.link.recv(&mut buf, wait)?;
        let mut out = Vec::new();
        for body in self.framer.push(&buf[..n]) {
            for ev in proto::decode(&body) {
                self.apply(&ev, &mut out);
                out.push(ev);
            }
        }
        self.pending.retain(|&(id, at)| {
            let late = now.saturating_duration_since(at) > ACK_TIMEOUT;
            if late {
                out.push(Event::Ack { id, from: 0, state: Delivery::Failed });
            }
            !late
        });
        Ok(out)
    }

    fn apply(&mut self, ev: &Event, out: &mut Vec<Event>) {
        match ev {
            Event::MyNum(n) => self.me.num = *n,
            Event::Firmware(f) => self.me.firmware = f.clone(),
            Event::Region(r) => self.me.region = *r,
            Event::ConfigDone => self.config_done = true,
            Event::Node(n) => {
                if n.num == self.me.num {
                    self.me.long = n.long.clone();
                    self.me.short = n.short.clone();
                    self.me.battery = n.battery;
                }
                if self.nodes.len() < MAX_NODES || self.nodes.contains_key(&n.num) {
                    self.nodes.insert(n.num, n.clone());
                }
            }
            Event::Position { from, lat, lon, time } => {
                if let Some(n) = self.nodes.get_mut(from) {
                    n.pos = Some((*lat, *lon));
                    n.last_heard = n.last_heard.max(*time);
                    out.push(Event::Node(n.clone()));
                }
            }
            Event::Text { from, time, .. } => {
                if let Some(n) = self.nodes.get_mut(from) {
                    n.last_heard = n.last_heard.max(*time);
                }
            }
            Event::Ack { id, .. } => self.pending.retain(|(p, _)| p != id),
        }
    }

    /// Sends text to `to` ([`BROADCAST`] for the channel); returns the packet id the acks will name.
    pub fn send_text(&mut self, to: u32, text: &str, now: Instant) -> io::Result<u32> {
        let id = self.next_id();
        self.write(&proto::send_text(to, 0, id, text))?;
        if self.pending.len() >= MAX_PENDING {
            self.pending.remove(0);
        }
        self.pending.push((id, now));
        Ok(id)
    }

    pub fn send_position(&mut self, lat: i32, lon: i32, time: u32) -> io::Result<()> {
        let id = self.next_id();
        self.write(&proto::send_position(id, lat, lon, time))
    }

    pub fn set_owner(&mut self, long: &str, short: &str) -> io::Result<()> {
        let id = self.next_id();
        let me = self.me.num;
        self.write(&proto::set_owner(me, id, long, short))
    }

    pub fn set_region(&mut self, region: u32) -> io::Result<()> {
        let id = self.next_id();
        let me = self.me.num;
        self.write(&proto::set_region(me, id, region))
    }
}

/// Is `to` a node we know (or the broadcast)?
pub fn known(s: &Session, to: u32) -> bool {
    to == BROADCAST || s.nodes.contains_key(&to)
}
