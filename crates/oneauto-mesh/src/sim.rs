// SPDX-License-Identifier: GPL-3.0-or-later
//! A small mesh in software: a board with three other nodes, one of which walks along a track, messages arriving,
//! acks for the nodes that answer (and none from the one out of reach), and region changes. It speaks the same framed
//! protobuf as a real board, through [`Link`], so everything above it is the production path. Time is the number of
//! `recv` calls, so tests are deterministic.

use std::collections::VecDeque;
use std::io;
use std::time::Duration;

use crate::link::Link;
use crate::proto::{self, BROADCAST, Node, ToRadio, build, frame};

pub const ME: u32 = 0x0a1b_2c3d;
pub const RIDGE: u32 = 0x1111_0001;
pub const VALLEY: u32 = 0x1111_0002;
/// Never acks: out of range.
pub const CABIN: u32 = 0x1111_0003;
/// The home position, degrees times 1e7.
pub const HOME: (i32, i32) = (129_716_000, 775_946_000);

pub struct SimLink {
    out: VecDeque<u8>,
    ticks: u64,
    region: u32,
    next_id: u32,
    ridge_step: i32,
    started: bool,
    pub sent_texts: Vec<(u32, String)>,
}

impl SimLink {
    /// `region`: what the board reports (0 unset, 10 India).
    pub fn new(region: u32) -> Self {
        SimLink { out: VecDeque::new(), ticks: 0, region, next_id: 1000, ridge_step: 0, started: false, sent_texts: Vec::new() }
    }

    fn id(&mut self) -> u32 {
        self.next_id += 1;
        self.next_id
    }

    fn emit(&mut self, body: &[u8]) {
        self.out.extend(frame(body));
    }

    fn nodes() -> Vec<Node> {
        // Heard a little while ago by the real clock, so the page's "ago" reads sensibly.
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1_000_000, |d| d.as_secs() as u32);
        let n = |num, long: &str, short: &str, d: (i32, i32), snr, heard, bat| Node {
            num,
            long: long.into(),
            short: short.into(),
            last_heard: heard,
            snr,
            pos: Some((HOME.0 + d.0, HOME.1 + d.1)),
            battery: bat,
        };
        vec![
            Node { num: ME, long: "OneAuto".into(), short: "OAUT".into(), battery: Some(87), pos: None, ..Default::default() },
            n(RIDGE, "Ridge Camp", "RDGE", (20_000, 30_000), 6.5, now - 120, Some(55)),
            n(VALLEY, "Valley Base", "VLLY", (-80_000, 10_000), -2.0, now - 3_000, None),
            n(CABIN, "Far Cabin", "CABN", (150_000, -200_000), -12.0, now - 90_000, Some(20)),
        ]
    }

    fn handle(&mut self, body: &[u8]) {
        match proto::parse_to_radio(body) {
            ToRadio::WantConfig(id) => {
                self.out.extend(b"INFO  | 12:00:00 0 [Router] debug text before the frames\r\n");
                self.emit(&build::my_info(ME));
                self.emit(&build::firmware("2.5.11.sim"));
                self.emit(&build::region(self.region));
                for n in Self::nodes() {
                    self.emit(&build::node(&n));
                }
                self.emit(&build::config_done(id));
                self.started = true;
            }
            ToRadio::Packet { to, id, want_ack, port, payload } => {
                if port == proto::PORT_TEXT_NUM {
                    self.sent_texts.push((to, String::from_utf8_lossy(&payload).into_owned()));
                    if want_ack && to != CABIN {
                        let from = if to == BROADCAST { RIDGE } else { to };
                        let aid = self.id();
                        self.emit(&build::routing(from, ME, aid, id, 0));
                    } else if want_ack {
                        let aid = self.id();
                        self.emit(&build::routing(ME, ME, aid, id, 3)); // TIMEOUT: the board gave up
                    }
                } else if port == proto::PORT_ADMIN_NUM
                    && let Some(r) = proto::admin_region(&payload)
                {
                    self.region = r;
                    self.emit(&build::region(r));
                }
            }
            ToRadio::Other => {}
        }
    }
}

impl Link for SimLink {
    fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
        // The wake-up bytes and the frames: cut them as the board would.
        let mut f = proto::Framer::default();
        for body in f.push(bytes) {
            self.handle(&body);
        }
        Ok(())
    }

    fn recv(&mut self, buf: &mut [u8], _timeout: Duration) -> io::Result<usize> {
        if self.started {
            self.ticks += 1;
            if self.ticks.is_multiple_of(10) {
                self.ridge_step += 1;
                let id = self.id();
                let (la, lo) = (HOME.0 + 20_000 + self.ridge_step * 1_000, HOME.1 + 30_000 + self.ridge_step * 500);
                self.emit(&build::position_in(RIDGE, id, la, lo));
            }
            if self.ticks.is_multiple_of(25) {
                let id = self.id();
                self.emit(&build::text_in(VALLEY, BROADCAST, id, "Road to the village is clear"));
            }
            if self.ticks == 7 {
                let id = self.id();
                self.emit(&build::text_in(RIDGE, ME, id, "Radio check, do you copy?"));
            }
        }
        let n = self.out.len().min(buf.len());
        for (i, b) in self.out.drain(..n).enumerate() {
            buf[i] = b;
        }
        Ok(n)
    }
}
