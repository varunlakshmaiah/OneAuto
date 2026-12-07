// SPDX-License-Identifier: GPL-3.0-or-later
//! The root helper's decisions, apart from its I/O (bin/oneauto-update.rs does that): what a request from OneAuto may
//! say, the record kept in root's directory on the data partition across the restart, what each start concludes, and
//! the status file OneAuto reads (docs/design/ota-design.md §4, §7).

use crate::format::{Release, Version};
use crate::health::Verdict;
use crate::slots::{Facts, Slot};

/// A request line at most.
pub const MAX_REQUEST: usize = 4096;
/// The status file and the record at most.
pub const MAX_STATUS: u64 = 4096;

/// Where a requested file may be: OneAuto's download on the data partition, or root's read-only drive mounts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Base {
    Data,
    Media,
}

impl Base {
    pub fn dir(self) -> &'static str {
        if self == Base::Data { "/var/lib/oneauto" } else { "/run/media" }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    /// Install the file at `rel` beneath `base`. `allow_older`: the dev image's owner confirmed an older version.
    Install { base: Base, rel: String, allow_older: bool },
    /// Restart into the slot this run armed.
    Restart,
    /// Write the hardware options in `boot-options` on the data partition into the boot sectors (bootopts.rs).
    BootOptions,
    /// The user kept the new display setting on trial, or didn't (bootopts.rs).
    Keep,
    Revert,
}

/// One request: `install PATH`, `install-older PATH` or `restart`. The path is absolute, under one of the two bases,
/// with no `.`, `..` or empty component and no control character. The helper opens it beneath the base itself.
pub fn parse_request(line: &[u8]) -> Option<Request> {
    if line.len() > MAX_REQUEST {
        return None;
    }
    let s = std::str::from_utf8(line).ok()?;
    let s = s.strip_suffix('\n').unwrap_or(s);
    if s.chars().any(char::is_control) {
        return None;
    }
    if s == "restart" {
        return Some(Request::Restart);
    }
    match s {
        "bootopts" => return Some(Request::BootOptions),
        "keep" => return Some(Request::Keep),
        "revert" => return Some(Request::Revert),
        _ => {}
    }
    let (allow_older, path) = match s.split_once(' ')? {
        ("install", p) => (false, p),
        ("install-older", p) => (true, p),
        _ => return None,
    };
    for base in [Base::Data, Base::Media] {
        let Some(rel) = path.strip_prefix(base.dir()).and_then(|r| r.strip_prefix('/')) else { continue };
        let ok = !rel.is_empty() && rel.split('/').all(|c| !c.is_empty() && c != "." && c != "..");
        // Not the dashcam's drive either: oneauto can write to it, so what the helper verified there could change under it.
        let ok = ok && !(base == Base::Media && rel.split('/').next() == Some("dashcam"));
        return ok.then(|| Request::Install { base, rel: rel.into(), allow_older });
    }
    None
}

/// L4 (security review 0.10.0): the root shell's `install PATH --older` writes PATH here first, where only root can
/// write (root's 0755 run directory); `install-older` is taken only for that file, and the confirmation is used up.
pub const OLDER: &str = "/run/oneauto-update/older";

/// The confirmation `marker` (OLDER's text) names the file `rel` beneath `base`.
pub fn older_confirmed(marker: &str, base: Base, rel: &str) -> bool {
    marker.trim_end() == format!("{}/{rel}", base.dir())
}

/// L6: installs a boot, at most: each one mounts p1 read-write and writes tryboot.txt's sector twice.
pub const MAX_INSTALLS: u32 = 3;

/// Whether another install may run after `done` this boot.
pub fn may_install(done: u32) -> bool {
    done < MAX_INSTALLS
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Restarting into the trial of `slot`; no verdict yet.
    Trying,
    Done,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Updated,
    RolledBack,
}

/// The helper's record, `update-state/state` on the data partition: the last update tried and how it ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub phase: Phase,
    pub slot: Slot,
    /// The version tried, and the one that installed it.
    pub version: Version,
    pub previous: Version,
    pub outcome: Option<Outcome>,
    /// Why it rolled back, in plain words.
    pub reason: String,
    /// Home has shown the outcome once.
    pub shown: bool,
}

fn plain(s: &str) -> String {
    s.chars().map(|c| if c.is_control() { ' ' } else { c }).take(400).collect()
}

fn slot_name(s: Slot) -> &'static str {
    if s == Slot::A { "A" } else { "B" }
}

fn slot_of(s: &str) -> Option<Slot> {
    match s {
        "A" => Some(Slot::A),
        "B" => Some(Slot::B),
        _ => None,
    }
}

fn outcome_name(o: Outcome) -> &'static str {
    if o == Outcome::Updated { "updated" } else { "rolled-back" }
}

fn outcome_of(s: &str) -> Option<Outcome> {
    match s {
        "updated" => Some(Outcome::Updated),
        "rolled-back" => Some(Outcome::RolledBack),
        _ => None,
    }
}

impl Record {
    /// Key-value lines; an older helper reading a newer one's record skips what it doesn't know (design §11).
    pub fn render(&self) -> String {
        let mut s = format!(
            "phase {}\nslot {}\nversion {}\nprevious {}\nshown {}\n",
            if self.phase == Phase::Trying { "trying" } else { "done" },
            slot_name(self.slot),
            self.version,
            self.previous,
            u8::from(self.shown)
        );
        if let Some(o) = self.outcome {
            s += &format!("outcome {}\n", outcome_name(o));
        }
        if !self.reason.is_empty() {
            s += &format!("reason {}\n", plain(&self.reason));
        }
        s
    }

    pub fn parse(text: &str) -> Option<Record> {
        let (mut phase, mut slot, mut version, mut previous, mut outcome, mut reason, mut shown) = (None, None, None, None, None, String::new(), false);
        for l in text.lines() {
            let (k, v) = l.split_once(' ').unwrap_or((l, ""));
            match k {
                "phase" => phase = Some(match v { "trying" => Phase::Trying, "done" => Phase::Done, _ => return None }),
                "slot" => slot = Some(slot_of(v)?),
                "version" => version = Some(Version::parse(v)?),
                "previous" => previous = Some(Version::parse(v)?),
                "outcome" => outcome = Some(outcome_of(v)?),
                "reason" => reason = plain(v),
                "shown" => shown = v == "1",
                _ => {}
            }
        }
        Some(Record { phase: phase?, slot: slot?, version: version?, previous: previous?, outcome, reason, shown })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Start {
    /// This boot is the trial of a slot: watch its health.
    Trial(Slot),
    Normal,
}

/// What a start finds: a trial to watch, or the end of one the last boot began. The record to write, if it changes.
pub fn on_start(f: &Facts, rec: Option<Record>) -> (Option<Record>, Start) {
    if let Some(s) = f.trial() {
        return (None, Start::Trial(s));
    }
    match rec {
        Some(r) if r.phase == Phase::Trying => {
            // The flag is gone. config.txt naming the tried slot means its confirm landed before its record did.
            let updated = f.committed == r.slot && f.booted == r.slot;
            let reason = match r.reason.as_str() {
                "" if !updated => "it stopped before it had run properly for 30 s (a power cut, a hang or a crash)".into(),
                why => why.into(),
            };
            let outcome = Some(if updated { Outcome::Updated } else { Outcome::RolledBack });
            (Some(Record { phase: Phase::Done, outcome, reason, shown: false, ..r }), Start::Normal)
        }
        _ => (None, Start::Normal),
    }
}

/// The trial's end: what the trial writes before its commit's result is shown, or before it restarts.
pub fn after_trial(r: &Record, v: &Verdict) -> Record {
    let (outcome, reason) = match v {
        Verdict::RollBack(why) => (Outcome::RolledBack, why.clone()),
        _ => (Outcome::Updated, String::new()),
    };
    Record { phase: Phase::Done, outcome: Some(outcome), reason, shown: false, ..r.clone() }
}

/// What the helper is doing, for the Software update page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    Idle,
    Installing { target: Version, done: u64, total: u64 },
    /// Written, read back and armed: "Restart to finish".
    Ready { target: Version },
    /// This boot is the trial of `target`.
    Trial { target: Version },
    Failed(String),
    /// No update can be installed on this card (an old layout or bootloader): why.
    Unavailable(String),
}

/// `/run/oneauto-update/status`: root's file, which OneAuto reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    /// From the helper's own read-only root.
    pub running: Release,
    pub slot: Option<Slot>,
    pub state: State,
    /// The last update's outcome.
    pub last: Option<Record>,
    /// Show `last` on Home this boot (the first start after it).
    pub notice: bool,
}

impl Status {
    pub fn render(&self) -> String {
        let mut s = self.running.lines();
        if let Some(sl) = self.slot {
            s += &format!("slot {}\n", slot_name(sl));
        }
        s += &match &self.state {
            State::Idle => "state idle\n".into(),
            State::Installing { target, done, total } => format!("state installing {target} {done} {total}\n"),
            State::Ready { target } => format!("state ready {target}\n"),
            State::Trial { target } => format!("state trial {target}\n"),
            State::Failed(w) => format!("state failed {}\n", plain(w)),
            State::Unavailable(w) => format!("state unavailable {}\n", plain(w)),
        };
        if let Some(r) = self.last.as_ref().filter(|r| r.phase == Phase::Done) {
            let o = r.outcome.map_or("none", outcome_name);
            s += &format!("last {o} {} {} {} {} {}\n", slot_name(r.slot), r.version, r.previous, u8::from(r.shown), plain(&r.reason));
        }
        s + &format!("notice {}\n", u8::from(self.notice))
    }

    pub fn parse(text: &str) -> Option<Status> {
        let lines: Vec<&str> = text.lines().collect();
        let running = Release::parse(lines.get(..4)?, 1).ok()?;
        let (mut slot, mut state, mut last, mut notice) = (None, None, None, false);
        for l in &lines[4..] {
            let (k, v) = l.split_once(' ').unwrap_or((l, ""));
            match k {
                "slot" => slot = Some(slot_of(v)?),
                "notice" => notice = v == "1",
                "state" => {
                    let (what, rest) = v.split_once(' ').unwrap_or((v, ""));
                    let ver = || Version::parse(rest);
                    state = Some(match what {
                        "idle" => State::Idle,
                        "ready" => State::Ready { target: ver()? },
                        "trial" => State::Trial { target: ver()? },
                        "failed" => State::Failed(plain(rest)),
                        "unavailable" => State::Unavailable(plain(rest)),
                        "installing" => {
                            let f: Vec<&str> = rest.split(' ').collect();
                            let [t, d, n] = f.as_slice() else { return None };
                            State::Installing { target: Version::parse(t)?, done: d.parse().ok()?, total: n.parse().ok()? }
                        }
                        _ => return None,
                    })
                }
                "last" => {
                    let f: Vec<&str> = v.splitn(6, ' ').collect();
                    let [o, sl, ver, prev, shown, reason @ ..] = f.as_slice() else { return None };
                    last = Some(Record {
                        phase: Phase::Done,
                        slot: slot_of(sl)?,
                        version: Version::parse(ver)?,
                        previous: Version::parse(prev)?,
                        outcome: if *o == "none" { None } else { Some(outcome_of(o)?) },
                        reason: reason.first().map_or(String::new(), |r| plain(r)),
                        shown: *shown == "1",
                    });
                }
                _ => {}
            }
        }
        Some(Status { running, slot, state: state?, last, notice })
    }
}
