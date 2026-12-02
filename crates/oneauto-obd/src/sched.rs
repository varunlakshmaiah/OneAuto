// SPDX-License-Identifier: GPL-3.0-or-later
//! Which request goes next: earliest deadline first over each channel's period, so the fast channels (engine and
//! road, every 250 ms) get most of a slow adapter's time and the slow ones still come round. A PID the car lists but
//! never answers is dropped after a few NO DATAs.

use std::time::{Duration, Instant};

use crate::pid::{CHANNELS, Support};

/// One request: a mode 01 PID, or the adapter's own voltage reading (ATRV) where the car has no PID 42.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Poll {
    Pid(u8),
    Voltage,
}

/// NO DATAs in a row before a PID is taken off the list.
pub const MISSES: u8 = 3;

struct Item {
    poll: Poll,
    period: Duration,
    last: Option<Instant>,
    misses: u8,
}

pub struct Scheduler(Vec<Item>);

impl Scheduler {
    /// Every channel whose PID the car supports, in the table's order (fast first), and ATRV without PID 42.
    pub fn new(support: &Support) -> Self {
        let item = |poll, ms| Item { poll, period: Duration::from_millis(ms), last: None, misses: 0 };
        let mut items: Vec<Item> = CHANNELS.iter().filter_map(|i| i.pid.filter(|&p| support.has(p)).map(|p| item(Poll::Pid(p), i.period_ms))).collect();
        if !support.has(0x42) {
            items.push(item(Poll::Voltage, 2_000));
        }
        Scheduler(items)
    }

    /// The most overdue request, marked as asked at `now`; or, if none is due, when the next one is.
    pub fn next(&mut self, now: Instant) -> Result<Poll, Instant> {
        let due = |i: &Item| i.last.map_or(now, |l| l + i.period);
        let Some(item) = self.0.iter_mut().min_by_key(|i| due(i)) else {
            return Err(now + Duration::from_secs(1));
        };
        if due(item) > now {
            return Err(due(item));
        }
        item.last = Some(now);
        Ok(item.poll)
    }

    pub fn answered(&mut self, poll: Poll) {
        self.0.iter_mut().filter(|i| i.poll == poll).for_each(|i| i.misses = 0);
    }

    /// A NO DATA for `poll`; true when that was the last chance and it is no longer asked for.
    pub fn missed(&mut self, poll: Poll) -> bool {
        let Some(i) = self.0.iter().position(|i| i.poll == poll) else { return false };
        self.0[i].misses += 1;
        if self.0[i].misses < MISSES {
            return false;
        }
        self.0.remove(i);
        true
    }

    pub fn polls(&self) -> impl Iterator<Item = Poll> + '_ {
        self.0.iter().map(|i| i.poll)
    }
}
