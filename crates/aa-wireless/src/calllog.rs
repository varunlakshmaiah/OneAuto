// SPDX-License-Identifier: GPL-3.0-or-later
//! The car's own record of calls (the maintainer's O-6): each call a phone's hands-free link carried, as that link showed
//! it, so the Phone page's recents are never empty while the phone keeps its history to itself; merged with the
//! phone's own lists when it shares them. On the data partition through its helper (a planted file never blocks it), a
//! line a call: `ADDRESS KIND NUMBER[ NAME]`, KIND `m`, `r` or `d`. Bounded: MAX_RECENTS calls of each kind for each
//! of MAX_DEVICES devices; the file is read as untrusted, its lines checked and capped as the phone's are. Tier 2: read
//! at the first hands-free link, written at a call's end and at Forget. No phone number is logged.

use std::path::Path;

use crate::hfp::{DIALLED, MAX_NAME, MAX_NUMBER, MAX_RECENTS, MISSED, RECEIVED, Recent};

/// Devices whose calls are kept: the oldest's go first.
pub const MAX_DEVICES: usize = 8;
/// A bigger file reads as no log (it can't be one this writes).
const FILE_MAX: u64 = 64 * 1024;
const KINDS: [char; 3] = ['m', 'r', 'd'];

#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    address: String,
    kind: usize,
    call: Recent,
    /// When this boot recorded it (`CallLog::seq`); 0 for one read from the file.
    seq: u64,
}

/// The calls, oldest first.
#[derive(Debug, Default)]
pub struct CallLog {
    entries: Vec<Entry>,
    seq: u64,
}

fn address_ok(a: &str) -> bool {
    a.len() == 17 && a.chars().enumerate().all(|(i, c)| if i % 3 == 2 { c == ':' } else { c.is_ascii_hexdigit() })
}

fn number_ok(n: &str) -> bool {
    let digits = n.strip_prefix('+').unwrap_or(n);
    !digits.is_empty() && n.len() <= MAX_NUMBER && digits.chars().all(|c| c.is_ascii_digit() || c == '*' || c == '#')
}

/// A name as the log keeps it: no control characters, at most MAX_NAME characters, trimmed.
fn clean_name(n: &str) -> Option<String> {
    let n: String = n.chars().filter(|c| !c.is_control()).take(MAX_NAME).collect();
    let n = n.trim();
    (!n.is_empty()).then(|| n.to_string())
}

impl CallLog {
    /// The log from `path`; a missing, unreadable, planted or oversized file is an empty log, a malformed line is
    /// skipped.
    pub fn load(path: &Path) -> CallLog {
        let text = oneauto_data::read_text(path, FILE_MAX).unwrap_or_default();
        let mut log = CallLog::default();
        for line in text.lines() {
            let mut f = line.splitn(4, ' ');
            let (Some(address), Some(kind), Some(number)) = (f.next(), f.next(), f.next()) else { continue };
            let Some(kind) = KINDS.iter().position(|k| kind.len() == 1 && kind.starts_with(*k)) else { continue };
            if !address_ok(address) || !number_ok(number) {
                continue;
            }
            log.push(Entry { address: address.to_ascii_uppercase(), kind, call: Recent { number: number.into(), name: f.next().and_then(clean_name) }, seq: 0 });
        }
        log
    }

    /// Writes it through the data partition's atomic write; a failure is logged, the log in memory stays.
    pub fn save(&self, path: &Path) {
        let text: String = self
            .entries
            .iter()
            .map(|e| format!("{} {} {}{}\n", e.address, KINDS[e.kind], e.call.number, e.call.name.as_ref().map_or(String::new(), |n| format!(" {n}"))))
            .collect();
        if let Err(e) = oneauto_data::write_atomic(path, text.as_bytes()) {
            log::warn!("call log: {}: {e}", path.display());
        }
    }

    /// Records a call of `kind` (MISSED, RECEIVED, DIALLED) with `address`'s phone; one with no dialable number (a
    /// withheld caller) isn't kept: it couldn't be called back.
    // shortcut: a withheld caller's missed call isn't listed; keep it, shown as "Withheld", if owners miss it.
    pub fn add(&mut self, address: &str, kind: usize, call: &Recent) {
        if kind > DIALLED || !address_ok(address) || !number_ok(&call.number) {
            return;
        }
        self.seq += 1;
        let call = Recent { number: call.number.clone(), name: call.name.as_deref().and_then(clean_name) };
        self.push(Entry { address: address.to_ascii_uppercase(), kind, call, seq: self.seq });
    }

    /// Appends `e`, keeping MAX_RECENTS of its kind for its device and MAX_DEVICES devices (the one heard from least
    /// recently goes).
    fn push(&mut self, e: Entry) {
        let (address, kind) = (e.address.clone(), e.kind);
        self.entries.push(e);
        let same = self.entries.iter().filter(|x| x.address == address && x.kind == kind).count();
        if same > MAX_RECENTS
            && let Some(i) = self.entries.iter().position(|x| x.address == address && x.kind == kind)
        {
            self.entries.remove(i);
        }
        let mut devices: Vec<&str> = Vec::new();
        for x in self.entries.iter().rev() {
            if !devices.contains(&x.address.as_str()) {
                devices.push(&x.address);
            }
        }
        if let Some(old) = devices.get(MAX_DEVICES).map(|a| a.to_string()) {
            self.entries.retain(|x| x.address != old);
        }
    }

    /// Forgets `address`'s calls (Forget).
    pub fn forget(&mut self, address: &str) {
        self.entries.retain(|e| !e.address.eq_ignore_ascii_case(address));
    }

    /// How many calls this boot has recorded: a mark to merge against (`merge`).
    pub fn seq(&self) -> u64 {
        self.seq
    }

    /// `address`'s recents for the Phone page: where the phone shared a list, the calls the car recorded since that
    /// list was read (after `since`, a `seq`) and then the phone's list (its own record has the car's earlier calls);
    /// where it shared none, the car's own. Newest first, MAX_RECENTS of each.
    pub fn merge(&self, address: &str, phone: &[Vec<Recent>; 3], since: u64) -> [Vec<Recent>; 3] {
        let mut out: [Vec<Recent>; 3] = Default::default();
        for kind in [MISSED, RECEIVED, DIALLED] {
            let ours = self.entries.iter().rev().filter(|e| e.kind == kind && e.address.eq_ignore_ascii_case(address));
            out[kind] = if phone[kind].is_empty() {
                ours.map(|e| e.call.clone()).take(MAX_RECENTS).collect()
            } else {
                ours.filter(|e| e.seq > since).map(|e| e.call.clone()).chain(phone[kind].iter().cloned()).take(MAX_RECENTS).collect()
            };
        }
        out
    }
}

/// One link's calls as its HF shows them (`PhoneState::call`), into the kinds the log keeps: a call that rang and was
/// answered is received, one that rang and ended unanswered is missed, one the phone dialled is dialled. Fed each state
/// the link publishes; `step` returns a call once it has ended.
#[derive(Debug, Default)]
pub struct CallWatch {
    /// The call under way: its kind so far, and its number and name as last seen.
    open: Option<(usize, Recent)>,
}

impl CallWatch {
    pub fn step(&mut self, call: &crate::hfp::Call) -> Option<(usize, Recent)> {
        use crate::hfp::Setup;
        if call.idle() {
            return self.open.take().filter(|(kind, _)| *kind <= DIALLED);
        }
        let (kind, seen) = self.open.get_or_insert_with(|| {
            // Already running when first seen (the link came up mid-call): which way it went isn't known, so it isn't kept.
            let kind = match call.setup {
                Setup::Incoming => MISSED,
                Setup::Dialling | Setup::Alerting => DIALLED,
                Setup::None => usize::MAX,
            };
            (kind, Recent { number: String::new(), name: None })
        });
        if *kind == MISSED && call.active {
            *kind = RECEIVED;
        }
        if let Some(n) = &call.number {
            seen.number.clone_from(n);
        }
        if call.name.is_some() {
            seen.name.clone_from(&call.name);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hfp::{Call, Setup};

    const A: &str = "AA:AA:AA:AA:AA:01";
    const B: &str = "BB:BB:BB:BB:BB:02";

    fn r(n: &str, name: Option<&str>) -> Recent {
        Recent { number: n.into(), name: name.map(str::to_string) }
    }

    fn dir(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("aa-wireless-calllog-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// O-6: the car's calls survive a restart, each device's its own; Forget takes a device's calls with it.
    #[test]
    fn calls_are_kept_per_device_and_forgotten_with_it() {
        let d = dir("keep");
        let p = d.join("call-log");
        let mut log = CallLog::load(&p);
        log.add(A, RECEIVED, &r("5550001", Some("Alice")));
        log.add(A, DIALLED, &r("+15550002", None));
        log.add(B, MISSED, &r("5550003", Some("Bob, Jr.")));
        log.add(A, MISSED, &r("", Some("Withheld"))); // no number: not kept
        log.save(&p);
        let log = CallLog::load(&p);
        let none: [Vec<Recent>; 3] = Default::default();
        assert_eq!(log.merge(A, &none, 0), [vec![], vec![r("5550001", Some("Alice"))], vec![r("+15550002", None)]]);
        assert_eq!(log.merge(&B.to_ascii_lowercase(), &none, 0)[MISSED], [r("5550003", Some("Bob, Jr."))]);
        let mut log = log;
        log.forget(A);
        log.save(&p);
        assert!(CallLog::load(&p).merge(A, &none, 0).iter().all(Vec::is_empty));
        assert_eq!(CallLog::load(&p).merge(B, &none, 0)[MISSED].len(), 1);
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// O-6: the phone's lists, where it shares them, after the calls the car recorded since they were read.
    #[test]
    fn merged_with_the_phones_lists() {
        let mut log = CallLog::default();
        log.add(A, DIALLED, &r("5550010", None));
        let mark = log.seq();
        log.add(A, DIALLED, &r("5550011", None));
        let phone: [Vec<Recent>; 3] = [vec![], vec![], vec![r("5550010", None), r("5550099", None)]];
        let got = log.merge(A, &phone, mark);
        assert_eq!(got[DIALLED], [r("5550011", None), r("5550010", None), r("5550099", None)], "since the read, then the phone's");
        assert!(got[MISSED].is_empty());
    }

    /// Bounded, whatever the calls or the file: MAX_RECENTS of a kind a device, MAX_DEVICES devices; a file of random
    /// bytes, planted lines, or one too big reads as at most a bounded log and never panics.
    #[test]
    fn bounded_and_never_panics_on_the_file() {
        let mut log = CallLog::default();
        for i in 0..100 {
            log.add(A, MISSED, &r(&format!("{i}"), None));
        }
        assert_eq!(log.merge(A, &Default::default(), 0)[MISSED].len(), MAX_RECENTS);
        assert_eq!(log.merge(A, &Default::default(), 0)[MISSED][0].number, "99", "newest first");
        for i in 0..20 {
            log.add(&format!("CC:CC:CC:CC:CC:{i:02X}"), RECEIVED, &r("1", None));
        }
        assert!(log.merge(A, &Default::default(), 0)[MISSED].is_empty(), "the oldest device's calls went");
        let devices: std::collections::HashSet<_> = log.entries.iter().map(|e| e.address.clone()).collect();
        assert_eq!(devices.len(), MAX_DEVICES);
        let d = dir("random");
        let p = d.join("call-log");
        let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
        for _ in 0..200 {
            let bytes: Vec<u8> = (0..(x % 3000) as usize)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    [b' ', b'\n', b'm', b':', b'A', b'1', b'+', (x >> 8) as u8][(x % 8) as usize]
                })
                .collect();
            std::fs::write(&p, &bytes).unwrap();
            let log = CallLog::load(&p);
            for e in &log.entries {
                assert!(address_ok(&e.address) && number_ok(&e.call.number));
                assert!(e.call.name.as_ref().is_none_or(|n| n.chars().count() <= MAX_NAME && !n.chars().any(char::is_control)));
            }
        }
        std::fs::write(&p, format!("{A} m 1 {}\n{A} x 2\n{A} m 12-34\nAA:AA m 1\n", "N\u{7}".repeat(200))).unwrap();
        let log = CallLog::load(&p);
        assert_eq!(log.entries.len(), 1, "only the well-formed line");
        assert_eq!(log.entries[0].call.name.as_ref().map(|n| n.chars().count()), Some(MAX_NAME));
        std::fs::File::create(&p).unwrap().set_len(FILE_MAX + 1).unwrap();
        assert!(CallLog::load(&p).entries.is_empty(), "too big: no log");
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// The kinds, from the call states a link publishes: rang and answered, rang and not, dialled; the number and name
    /// as last seen.
    #[test]
    fn calls_from_the_states_a_link_shows() {
        let mut w = CallWatch::default();
        let ring = Call { setup: Setup::Incoming, number: Some("5550001".into()), ..Call::default() };
        assert_eq!(w.step(&ring), None);
        assert_eq!(w.step(&Call { active: true, name: Some("Alice".into()), ..ring.clone() }), None);
        assert_eq!(w.step(&Call::default()), Some((RECEIVED, r("5550001", Some("Alice")))));
        assert_eq!(w.step(&ring), None);
        assert_eq!(w.step(&Call::default()), Some((MISSED, r("5550001", None))));
        assert_eq!(w.step(&Call { setup: Setup::Dialling, number: Some("5550002".into()), ..Call::default() }), None);
        assert_eq!(w.step(&Call { active: true, number: Some("5550002".into()), ..Call::default() }), None);
        assert_eq!(w.step(&Call::default()), Some((DIALLED, r("5550002", None))));
        assert_eq!(w.step(&Call::default()), None, "nothing under way");
        assert_eq!(w.step(&Call { active: true, number: Some("5550003".into()), ..Call::default() }), None);
        assert_eq!(w.step(&Call::default()), None, "a call already running when the link came: not kept");
    }
}
