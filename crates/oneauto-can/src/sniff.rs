// SPDX-License-Identifier: GPL-3.0-or-later
//! The live CAN sniffer and decoding aid (the reference design's "Live CAN sniffer"): every identifier seen on one
//! interface with its rate, length and bytes, the bytes that changed in the last two seconds, and "mark an event":
//! pressed while the maintainer presses a car button, it ranks the identifiers whose bytes changed around the mark more
//! than they usually do (so an alive counter or a checksum, which always changes, ranks low). Read-only by
//! construction: it only ever sees frames. Bounded: `MAX_IDS` identifiers, `MAX_CHANGES` change times each.

use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

use crate::frame::Frame;
use crate::proto::Line;

pub const MAX_IDS: usize = 2048;
pub const MAX_CHANGES: usize = 512;
/// A byte shows as changing for this long after it changed.
pub const CHANGED_FOR: Duration = Duration::from_secs(2);
/// The mark's window (a second before, two after) and the baseline before it.
pub const BEFORE: Duration = Duration::from_secs(1);
pub const AFTER: Duration = Duration::from_secs(2);
pub const BASELINE: Duration = Duration::from_secs(10);
/// The ranking's length.
pub const RANKED: usize = 10;

#[derive(Clone, Debug)]
struct Entry {
    len: u8,
    data: [u8; 8],
    changed: [Option<Instant>; 8],
    /// Each byte's change times, oldest first, the last `BASELINE + BEFORE + AFTER` only.
    changes: VecDeque<(Instant, u8)>,
    count: u64,
    /// Frames since the last summary, for the rate.
    since: u64,
    rate: f64,
}

#[derive(Clone, Debug, Default)]
pub struct Sniffer {
    pub iface: Option<String>,
    ids: BTreeMap<(bool, u32), Entry>,
    mark: Option<Instant>,
    last: Option<Instant>,
    /// The last ranking, sent with each summary until the next mark.
    pub ranking: Vec<(u32, bool, f64, u8)>,
}

impl Sniffer {
    /// Sniff `iface` (or nothing); a new interface starts afresh.
    pub fn set(&mut self, iface: Option<String>) {
        if self.iface != iface {
            *self = Sniffer { iface, ..Default::default() };
        }
    }

    pub fn frame(&mut self, iface: &str, f: &Frame, now: Instant) {
        if self.iface.as_deref() != Some(iface) || f.rtr {
            return;
        }
        if !self.ids.contains_key(&(f.ext, f.id)) && self.ids.len() >= MAX_IDS {
            return;
        }
        let e = self.ids.entry((f.ext, f.id)).or_insert(Entry { len: f.len, data: f.data, changed: [None; 8], changes: VecDeque::new(), count: 0, since: 0, rate: 0.0 });
        (e.count, e.since) = (e.count + 1, e.since + 1);
        for b in 0..8 {
            let differs = e.data[b] != f.data[b] || (b >= usize::from(e.len)) != (b >= usize::from(f.len));
            if differs && e.count > 1 {
                e.changed[b] = Some(now);
                e.changes.push_back((now, b as u8));
            }
        }
        while e.changes.len() > MAX_CHANGES || e.changes.front().is_some_and(|c| now.saturating_duration_since(c.0) > BASELINE + BEFORE + AFTER) {
            e.changes.pop_front();
        }
        (e.len, e.data) = (f.len, f.data);
    }

    /// "Now": the operator pressed a car button. The ranking comes `AFTER` this.
    pub fn mark(&mut self, now: Instant) {
        self.mark = Some(now);
    }

    /// The ranking for a mark at `m`: each identifier's best byte by its changes in the window less what its baseline
    /// rate predicts (only bytes with more than twice that), best first.
    pub fn rank(&self, m: Instant) -> Vec<(u32, bool, f64, u8)> {
        let win = (BEFORE + AFTER).as_secs_f64() / BASELINE.as_secs_f64();
        let mut out: Vec<(u32, bool, f64, u8)> = self
            .ids
            .iter()
            .filter_map(|(&(ext, id), e)| {
                let (mut best, mut mask) = (0.0f64, 0u8);
                for b in 0..8u8 {
                    let (mut inside, mut base) = (0.0, 0.0);
                    for (t, _) in e.changes.iter().filter(|c| c.1 == b) {
                        if *t + BEFORE >= m && *t <= m + AFTER {
                            inside += 1.0;
                        } else if *t < m && *t + BEFORE + BASELINE >= m {
                            base += 1.0;
                        }
                    }
                    // Twice what the baseline predicts at least: a counter that always changes never ranks.
                    let expected = base * win;
                    let score = inside - expected;
                    if inside > 2.0 * expected && score >= 1.0 {
                        mask |= 1 << b;
                        best = best.max(score);
                    }
                }
                (mask != 0).then_some((id, ext, best, mask))
            })
            .collect();
        out.sort_by(|a, b| b.2.total_cmp(&a.2).then(a.0.cmp(&b.0)));
        out.truncate(RANKED);
        out
    }

    /// Once a second while sniffing: a summary row an identifier (at most `max`), then the ranking.
    pub fn tick(&mut self, now: Instant, max: usize) -> Vec<Line> {
        let Some(iface) = self.iface.clone() else { return Vec::new() };
        let secs = match self.last {
            Some(t) if now.saturating_duration_since(t) < Duration::from_secs(1) => return Vec::new(),
            Some(t) => now.saturating_duration_since(t).as_secs_f64(),
            None => 1.0,
        };
        self.last = Some(now);
        if let Some(m) = self.mark.filter(|m| now.saturating_duration_since(*m) >= AFTER) {
            self.ranking = self.rank(m);
            self.mark = None;
        }
        let mut out = Vec::new();
        for (&(ext, id), e) in self.ids.iter_mut() {
            e.rate = e.since as f64 / secs;
            e.since = 0;
            if out.len() >= max {
                continue;
            }
            let f = Frame { id, ext, rtr: false, len: e.len, data: e.data };
            let changed = (0..8).filter(|b| e.changed[*b].is_some_and(|t| now.saturating_duration_since(t) < CHANGED_FOR)).fold(0u8, |m, b| m | 1 << b);
            out.push(Line::Sniff { iface: iface.clone(), id: f.id_hex(), len: e.len, rate: (e.rate * 10.0).round() / 10.0, data: f.bytes().iter().map(|b| format!("{b:02X}")).collect(), changed });
        }
        for (pos, (id, ext, score, bytes)) in self.ranking.iter().enumerate() {
            let f = Frame { id: *id, ext: *ext, rtr: false, len: 0, data: [0; 8] };
            out.push(Line::Rank { pos: pos as u8 + 1, iface: iface.clone(), id: f.id_hex(), score: *score, bytes: *bytes });
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_rates_and_changed_bytes() {
        let t0 = Instant::now();
        let mut s = Sniffer::default();
        s.frame("can0", &Frame::std(0x100, &[1]), t0);
        assert!(s.tick(t0, 100).is_empty(), "not sniffing");
        s.set(Some("can0".into()));
        for k in 0..20u8 {
            let t = t0 + Duration::from_millis(50 * u64::from(k));
            s.frame("can0", &Frame::std(0x100, &[1, 2, 3]), t);
            s.frame("can0", &Frame::std(0x200, &[k / 10, 7]), t);
            s.frame("can1", &Frame::std(0x300, &[k]), t);
        }
        let l = s.tick(t0 + Duration::from_secs(1), 100);
        assert_eq!(l.len(), 2, "{l:?}");
        assert_eq!(l[0], Line::Sniff { iface: "can0".into(), id: "100".into(), len: 3, rate: 20.0, data: "010203".into(), changed: 0 });
        assert_eq!(l[1], Line::Sniff { iface: "can0".into(), id: "200".into(), len: 2, rate: 20.0, data: "0107".into(), changed: 1 });
        assert!(s.tick(t0 + Duration::from_millis(1500), 100).is_empty(), "once a second");
        let l = s.tick(t0 + Duration::from_secs(4), 1);
        assert_eq!(l.len(), 1, "at most max rows");
        assert!(matches!(&l[0], Line::Sniff { changed: 0, rate, .. } if *rate == 0.0), "{l:?}");
    }

    #[test]
    fn a_mark_ranks_the_button_not_the_counter() {
        let t0 = Instant::now();
        let mut s = Sniffer::default();
        s.set(Some("can0".into()));
        // 20 s of frames at 10 Hz: 0x0F0's counter always changes; 0x310's byte 0 changes only at 15 s (the door);
        // 0x320 never changes.
        for k in 0..200u32 {
            let t = t0 + Duration::from_millis(100 * u64::from(k));
            s.frame("can0", &Frame::std(0x0F0, &[(k % 16) as u8, 0x55]), t);
            s.frame("can0", &Frame::std(0x310, &[u8::from((150..170).contains(&k)), 0]), t);
            s.frame("can0", &Frame::std(0x320, &[100, 143]), t);
        }
        let r = s.rank(t0 + Duration::from_millis(14_800));
        assert_eq!(r.first().map(|x| (x.0, x.3)), Some((0x310, 1)), "{r:?}");
        assert!(r.iter().all(|x| x.0 != 0x0F0 && x.0 != 0x320), "{r:?}");
        // Through tick: the mark, then two seconds, then the ranking with the rows.
        s.mark(t0 + Duration::from_millis(14_800));
        assert!(!s.tick(t0 + Duration::from_millis(15_000), 100).iter().any(|l| matches!(l, Line::Rank { .. })));
        let l = s.tick(t0 + Duration::from_millis(17_000), 100);
        assert!(l.contains(&Line::Rank { pos: 1, iface: "can0".into(), id: "310".into(), score: 1.0, bytes: 1 }), "{l:?}");
    }

    #[test]
    fn bounded() {
        let t0 = Instant::now();
        let mut s = Sniffer::default();
        s.set(Some("can0".into()));
        for id in 0..3000u32 {
            s.frame("can0", &Frame::new(id, true, &[1]).unwrap(), t0);
        }
        assert_eq!(s.ids.len(), MAX_IDS);
        let mut s = Sniffer::default();
        s.set(Some("can0".into()));
        for k in 0..2000u32 {
            s.frame("can0", &Frame::std(0x7FF, &[k as u8; 8]), t0);
        }
        assert!(s.ids.values().all(|e| e.changes.len() <= MAX_CHANGES));
    }
}
