// SPDX-License-Identifier: GPL-3.0-or-later
//! The line protocol between OneAuto and `oneauto-mesh` (one Unix socket, one request line, replies of lines ending in
//! `OK` or `E <why>`), and the server that answers it. Text and names travel as hex ("-" for empty), so no free text can
//! break a line.
//!
//! Requests: `PORTS` | `OPEN <ttyUSBn|ttyACMn|sim>` | `CLOSE` | `POLL` | `SEND <all|hex8 node> <hex text>` (reply `ID <n>`)
//! | `POS <lat1e7> <lon1e7> <unix time>` | `NAME <hex long> <hex short>` | `REGION <n>` (admin writes: the only ones that
//! change the board, and only these two settings).
//! Events (in `POLL`'s reply): `ME`, `ND`, `TX`, `PS`, `AK`, `DONE`.

use std::io;
use std::time::{Duration, Instant};

use crate::link::{Link, port_ok};
use crate::proto::{BROADCAST, Delivery, Event, MAX_TEXT, Me, Node, REGION_IN};
use crate::session::{Session, known};
use crate::sim::SimLink;

pub const LINE: usize = 1024;
pub const SOCKET: &str = "/run/oneauto-mesh/sock";

pub fn hx(s: &str) -> String {
    if s.is_empty() { "-".into() } else { s.bytes().map(|b| format!("{b:02x}")).collect() }
}

pub fn unhx(s: &str, max: usize) -> Option<String> {
    if s == "-" {
        return Some(String::new());
    }
    if !s.len().is_multiple_of(2) || s.len() > max * 2 || !s.is_ascii() {
        return None;
    }
    let b: Option<Vec<u8>> = (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect();
    String::from_utf8(b?).ok()
}

fn pos_s(p: Option<(i32, i32)>) -> String {
    p.map_or("- -".into(), |(a, o)| format!("{a} {o}"))
}

/// An event as a line (`ME` is the board's own identity, sent once the configuration is complete).
pub fn event_line(e: &Event, me: &Me) -> Option<String> {
    Some(match e {
        Event::Node(n) => format!("ND {:08x} {} {} {} {} {} {}", n.num, hx(&n.long), hx(&n.short), n.last_heard, n.snr, pos_s(n.pos), n.battery.map_or(-1, i64::from)),
        Event::Text { from, to, id, time, text } => format!("TX {from:08x} {to:08x} {id:08x} {time} {}", hx(text)),
        Event::Position { from, lat, lon, time } => format!("PS {from:08x} {lat} {lon} {time}"),
        Event::Ack { id, state, .. } => format!("AK {id:08x} {}", match state { Delivery::Sent => 's', Delivery::Acked => 'a', Delivery::Failed => 'f' }),
        Event::ConfigDone => format!("ME {:08x} {} {} {} {} {}\nDONE", me.num, hx(&me.long), hx(&me.short), hx(&me.firmware), me.region, me.battery.map_or(-1, i64::from)),
        Event::MyNum(_) | Event::Firmware(_) | Event::Region(_) => return None,
    })
}

/// A line from the process back to an [`Event`] OneAuto folds into its own state; `Me` is returned separately.
pub enum Line {
    Event(Event),
    Me(Me),
    Done,
    Id(u32),
    Ports(Vec<String>),
}

fn hex32(s: &str) -> Option<u32> {
    u32::from_str_radix(s, 16).ok()
}

pub fn parse_line(l: &str) -> Option<Line> {
    let p: Vec<&str> = l.split(' ').collect();
    Some(match (*p.first()?, p.len()) {
        ("DONE", 1) => Line::Done,
        ("ID", 2) => Line::Id(p[1].parse().ok()?),
        ("PORTS", _) => Line::Ports(p[1..].iter().map(|s| s.to_string()).collect()),
        ("ME", 7) => Line::Me(Me { num: hex32(p[1])?, long: unhx(p[2], 80)?, short: unhx(p[3], 8)?, firmware: unhx(p[4], 64)?, region: p[5].parse().ok()?, battery: p[6].parse::<i64>().ok().and_then(|b| u32::try_from(b).ok()) }),
        ("ND", 9) => {
            let pos = match (p[6].parse().ok(), p[7].parse().ok()) {
                (Some(a), Some(o)) => Some((a, o)),
                _ => None,
            };
            Line::Event(Event::Node(Node { num: hex32(p[1])?, long: unhx(p[2], 80)?, short: unhx(p[3], 8)?, last_heard: p[4].parse().ok()?, snr: p[5].parse().ok()?, pos, battery: p[8].parse::<i64>().ok().and_then(|b| u32::try_from(b).ok()) }))
        }
        ("TX", 6) => Line::Event(Event::Text { from: hex32(p[1])?, to: hex32(p[2])?, id: hex32(p[3])?, time: p[4].parse().ok()?, text: unhx(p[5], 600)? }),
        ("PS", 5) => Line::Event(Event::Position { from: hex32(p[1])?, lat: p[2].parse().ok()?, lon: p[3].parse().ok()?, time: p[4].parse().ok()? }),
        ("AK", 3) => Line::Event(Event::Ack {
            id: hex32(p[1])?,
            from: 0,
            state: match p[2] { "a" => Delivery::Acked, "f" => Delivery::Failed, "s" => Delivery::Sent, _ => return None },
        }),
        _ => return None,
    })
}

/// Opens the board: real ports in the binary, the simulator in tests.
pub trait Opener {
    fn ports(&mut self) -> Vec<String>;
    fn open(&mut self, port: &str) -> io::Result<Box<dyn Link>>;
}

/// The simulator only (OneAuto's demo mode and tests): one port, `sim`.
pub struct SimOpener(pub u32);

impl Opener for SimOpener {
    fn ports(&mut self) -> Vec<String> {
        vec!["sim".into()]
    }
    fn open(&mut self, port: &str) -> io::Result<Box<dyn Link>> {
        if port == "sim" { Ok(Box::new(SimLink::new(self.0))) } else { Err(io::ErrorKind::NotFound.into()) }
    }
}

pub struct Server<O> {
    pub open: O,
    s: Option<Session>,
    sent: Vec<Instant>,
    seed: u32,
}

/// Sends and admin writes: at most this many a minute (a LoRa channel is shared and slow; this also bounds what a
/// compromised OneAuto can do with the air).
const SENDS_PER_MIN: usize = 20;

impl<O: Opener> Server<O> {
    pub fn new(open: O, seed: u32) -> Self {
        Server { open, s: None, sent: Vec::new(), seed }
    }

    /// Answers one request line with reply lines, the last `OK` or `E <why>`. Never panics on any input.
    pub fn handle(&mut self, line: &str, now: Instant) -> Vec<String> {
        match self.run(line, now) {
            Ok(mut v) => {
                v.push("OK".into());
                v
            }
            Err(e) => vec![format!("E {e}")],
        }
    }

    fn run(&mut self, line: &str, now: Instant) -> Result<Vec<String>, String> {
        if line.len() > LINE {
            return Err("line too long".into());
        }
        let p: Vec<&str> = line.split(' ').collect();
        let cmd = *p.first().unwrap_or(&"");
        if matches!(cmd, "SEND" | "POS" | "NAME" | "REGION") {
            self.sent.retain(|t| now.saturating_duration_since(*t) < Duration::from_secs(60));
            if self.sent.len() >= SENDS_PER_MIN {
                return Err("slow down".into());
            }
            self.sent.push(now);
        }
        match (cmd, p.len()) {
            ("PORTS", 1) => Ok(vec![format!("PORTS {}", self.open.ports().join(" "))]),
            ("OPEN", 2) => {
                let port = p[1];
                if port != "sim" && !port_ok(port) {
                    return Err("bad port".into());
                }
                let link = self.open.open(port).map_err(|e| format!("{port}: {e}"))?;
                self.seed = self.seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                self.s = Some(Session::start(link, self.seed).map_err(|e| e.to_string())?);
                Ok(vec![])
            }
            ("CLOSE", 1) => {
                self.s = None;
                Ok(vec![])
            }
            ("POLL", 1) => {
                let s = self.s.as_mut().ok_or("not open")?;
                let evs = s.pump(Duration::from_millis(20), now).map_err(|e| {
                    self.s = None;
                    format!("port: {e}")
                })?;
                let s = self.s.as_ref().ok_or("not open")?;
                Ok(evs.iter().filter_map(|e| event_line(e, &s.me)).collect())
            }
            ("SEND", 3) => {
                let s = self.s.as_mut().ok_or("not open")?;
                let to = if p[1] == "all" { BROADCAST } else { hex32(p[1]).ok_or("bad node")? };
                if !known(s, to) {
                    return Err("unknown node".into());
                }
                let t = unhx(p[2], MAX_TEXT).filter(|t| !t.is_empty()).ok_or("bad text")?;
                let id = s.send_text(to, &t, now).map_err(|e| e.to_string())?;
                Ok(vec![format!("ID {id}")])
            }
            ("POS", 4) => {
                let s = self.s.as_mut().ok_or("not open")?;
                let (la, lo): (i32, i32) = (p[1].parse().map_err(|_| "bad lat")?, p[2].parse().map_err(|_| "bad lon")?);
                if la.abs() > 900_000_000 || lo.abs() > 1_800_000_000 {
                    return Err("bad position".into());
                }
                s.send_position(la, lo, p[3].parse().map_err(|_| "bad time")?).map_err(|e| e.to_string())?;
                Ok(vec![])
            }
            ("NAME", 3) => {
                let s = self.s.as_mut().ok_or("not open")?;
                let (l, sh) = (unhx(p[1], 39).filter(|l| !l.is_empty()).ok_or("bad name")?, unhx(p[2], 4).filter(|l| !l.is_empty()).ok_or("bad name")?);
                s.set_owner(&l, &sh).map_err(|e| e.to_string())?;
                Ok(vec![])
            }
            ("REGION", 2) => {
                let s = self.s.as_mut().ok_or("not open")?;
                // Only the region OneAuto's owner is licensed for here; the UI asks for confirmation before this.
                if p[1].parse::<u32>().ok() != Some(REGION_IN) {
                    return Err("only region IN (10) may be set".into());
                }
                s.set_region(REGION_IN).map_err(|e| e.to_string())?;
                Ok(vec![])
            }
            _ => Err("unknown request".into()),
        }
    }
}
