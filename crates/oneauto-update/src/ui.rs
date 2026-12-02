// SPDX-License-Identifier: GPL-3.0-or-later
//! The Software update page's model (docs/design/ota-design.md §4): what OneAuto shows and offers, from its own check or
//! download (`Step`) and the root helper's status, which comes first: it is root's view of the card. Pure; OneAuto's
//! update thread fills it and the UI draws `page()`. The About screen's "Check for update" opens this page.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::download::Want;
use crate::format::Release;
use crate::helper::{Outcome, Phase, State, Status};

/// The notes shown at most, in characters.
pub const MAX_SHOWN_NOTES: usize = 1200;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// From the index: downloaded first.
    Online(Want),
    /// A file on a drive or the media partition, under /run/media.
    Drive(PathBuf),
}

/// A newer release this check found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    pub release: Release,
    pub source: Source,
    pub notes: Vec<String>,
    pub size: u64,
}

/// OneAuto's own part: the check and the download.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Step {
    #[default]
    Idle,
    Checking,
    /// Nothing to offer, and why: up to date, not published yet, no connection.
    Nothing(String),
    Found(Offer),
    Downloading { offer: Offer, done: u64, total: u64 },
    /// Handed to the root helper; its status takes over.
    Handed(Offer),
    Failed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    Check,
    Install,
    Stop,
    Restart,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Model {
    pub step: Step,
    /// The root helper's status file; None when it isn't running.
    pub helper: Option<Status>,
    /// The `update_check = "notify"` setting.
    pub auto: bool,
    /// OBD-II reports a speed above 0 (design D9): no install or restart now.
    pub moving: bool,
    /// The download's progress lately, at most one sample each half second: its speed and the time left.
    pub samples: VecDeque<(Instant, u64)>,
}

/// The page's stage tracker, in order.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Stage {
    #[default]
    Check,
    Download,
    Verify,
    Install,
    Restart,
}

/// What the page draws.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Page {
    pub installed: String,
    pub status: String,
    pub notes: String,
    pub percent: Option<u8>,
    /// The one action, its label, and whether it can be pressed now.
    pub button: Option<(Button, String, bool)>,
    /// The last update's outcome, after its restart.
    pub result: String,
    /// "Check when online": its value.
    pub auto: String,
    /// Where the update is; the stages before it are done.
    pub stage: Stage,
    /// It stopped at `stage`: `title` names the problem, `status` says why and `hint` what to do.
    pub failed: bool,
    pub title: String,
    pub hint: String,
    /// Under the progress bar: "15 of 37 MB · 1.2 MB/s · 18 s left".
    pub detail: String,
}

/// What stopped an update, from the messages the check, the download (`CheckError`, `DlError`) and the root helper
/// give: the stage, a title, and the one thing to do. Needles in lower case; the first match wins; none: the caller's
/// stage, a plain title.
const PROBLEMS: &[(&str, Stage, &str, &str)] = &[
    // A drive's file, refused (source::scan_why): before the internet's, which comes with it.
    ("put the file at the top", Stage::Check, "Update file in a folder", "Move the .oaupd file to the top of the USB stick, out of any folder, and tap Check again."),
    ("image, and this is the", Stage::Check, "Update for another image", "Copy the .oaupd file made for this image (car or dev) to the stick and tap Check again."),
    ("installs only over", Stage::Check, "Needs a newer version first", "Install the versions in between first, or flash the new image to the card."),
    ("not newer than", Stage::Check, "Nothing newer on the drive", "Copy a newer .oaupd file to the stick and tap Check again."),
    ("is incomplete", Stage::Check, "Update file incomplete", "Copy the .oaupd file to the stick again, eject it properly, and tap Check again."),
    ("oaupd is not signed", Stage::Check, "Signature check failed", "Use only an .oaupd file from OneAuto's releases: this one isn't signed by OneAuto."),
    ("were read", Stage::Check, "Too many update files", "Leave only the newest .oaupd file at the top of the stick and tap Check again."),
    ("not enough room", Stage::Download, "Not enough space", "The download folder on the card is small. Put the .oaupd file on the card's music partition (card in a computer) or on a USB stick, and tap Check again: either is found by itself."),
    ("no internet connection", Stage::Check, "No internet", "Join Wi-Fi or a phone's hotspot and tap Check again, or copy the .oaupd file to a USB stick."),
    ("couldn't reach the update server", Stage::Check, "Update server not reachable", "Check the internet connection and tap Check again, or install from a USB drive."),
    ("isn't a signed oneauto index", Stage::Check, "Signature check failed", "Nothing was downloaded. Try again later, or install from a USB drive."),
    ("aren't published yet", Stage::Check, "No update published", "Try again later, or copy the .oaupd file to a USB stick and tap Check again."),
    ("no update address", Stage::Check, "No update address", "Copy the .oaupd file to a USB stick and tap Check again."),
    ("no release file", Stage::Check, "Updates not set up", "Flash a current OneAuto image to the card once; updates work after that."),
    ("no update key", Stage::Check, "Updates not set up", "Flash a current OneAuto image to the card once; updates work after that."),
    ("connection kept dropping", Stage::Download, "Download failed", "Check the internet connection and tap Check again: the download carries on where it stopped."),
    ("server refused", Stage::Download, "Download failed", "Tap Check again later, or install from a USB drive."),
    ("index's sha-256", Stage::Download, "Download damaged", "Tap Check again to download it again."),
    ("not signed by a trusted key", Stage::Verify, "Signature check failed", "Use only an .oaupd file from OneAuto's releases: this one isn't signed by OneAuto."),
    ("isn't taking requests", Stage::Verify, "Update helper not running", "Restart OneAuto, then tap Check again."),
    ("restart first", Stage::Install, "Too many tries", "Restart OneAuto, then tap Check again."),
    ("update file", Stage::Verify, "Update file damaged", "Copy or download the .oaupd file again, then tap Check again."),
    ("match the manifest", Stage::Verify, "Update file damaged", "Copy or download the .oaupd file again, then tap Check again."),
];

fn problem(why: &str, stage: Stage) -> (Stage, String, String) {
    let lower = why.to_lowercase();
    PROBLEMS.iter().find(|p| lower.contains(p.0)).map_or_else(
        || (stage, "Update stopped".into(), "Tap Check again. If it stops again, install from a USB drive.".into()),
        |p| (p.1, p.2.into(), p.3.into()),
    )
}

/// `why` as a sentence: a capital first, a full stop last.
fn sentence(why: &str) -> String {
    let mut c = why.chars();
    let mut s: String = c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default();
    if !s.ends_with(['.', '…', ')']) {
        s.push('.');
    }
    s
}

/// "1.2 MB/s · 18 s left" from the samples, once they span 2 s.
fn rate(samples: &VecDeque<(Instant, u64)>, left: u64) -> Option<String> {
    let (&(t0, d0), &(t1, d1)) = (samples.front()?, samples.back()?);
    let secs = t1.duration_since(t0).as_secs_f64();
    if secs < 2.0 || d1 <= d0 {
        return None;
    }
    let speed = (d1 - d0) as f64 / secs;
    let eta = (left as f64 / speed).ceil() as u64;
    let eta = if eta < 60 { format!("{eta} s left") } else { format!("{} min left", eta.div_ceil(60)) };
    Some(format!("{:.1} MB/s · {eta}", speed / 1e6))
}

fn mb(n: u64) -> u64 {
    n.div_ceil(1_000_000)
}

fn pct(done: u64, total: u64) -> Option<u8> {
    Some((done.min(total) * 100).checked_div(total).unwrap_or(0) as u8)
}

fn shown(notes: &[String]) -> String {
    let all = notes.join("\n");
    if all.chars().count() <= MAX_SHOWN_NOTES {
        return all;
    }
    all.chars().take(MAX_SHOWN_NOTES - 1).chain(['…']).collect()
}

impl Model {
    /// A download's progress at `now` (a monotonic clock): the step, and a sample for its speed (the last 10 s).
    pub fn progress(&mut self, now: Instant, offer: &Offer, done: u64, total: u64) {
        if !matches!(self.step, Step::Downloading { .. }) || self.samples.back().is_some_and(|s| s.1 > done) {
            self.samples.clear();
        }
        self.step = Step::Downloading { offer: offer.clone(), done, total };
        if self.samples.back().is_none_or(|s| now.duration_since(s.0) >= Duration::from_millis(500)) {
            self.samples.push_back((now, done));
        }
        while self.samples.len() > 2 && self.samples.front().is_some_and(|s| now.duration_since(s.0) > Duration::from_secs(10)) {
            self.samples.pop_front();
        }
    }

    pub fn page(&self) -> Page {
        let check = |label: &str| Some((Button::Check, label.to_string(), true));
        let running = self.helper.as_ref().map(|h| h.running.version.to_string()).unwrap_or_else(|| env!("CARGO_PKG_VERSION").into());
        let installed = match &self.helper {
            Some(h) => {
                let r = &h.running;
                let slot = h.slot.map_or(String::new(), |s| format!("\nRunning from slot {}", if s.prefix() == "a/" { "A" } else { "B" }));
                format!("OneAuto {}\n{} image · build {}{slot}", r.version, r.kind.as_str(), r.build)
            }
            None => format!("OneAuto {running}\nthe update helper isn't running, so nothing can be installed"),
        };
        let mut p = Page {
            installed,
            auto: if self.auto { "On: only tells you" } else { "Off" }.into(),
            result: self.helper.as_ref().and_then(|h| h.last.as_ref()).filter(|r| r.phase == Phase::Done).map_or(String::new(), |r| match r.outcome {
                Some(Outcome::Updated) => format!("Updated to {}.", r.version),
                Some(Outcome::RolledBack) => format!(
                    "{} didn't start properly ({}), so OneAuto went back to {} by itself. Nothing was lost.",
                    r.version, r.reason, r.previous
                ),
                None => String::new(),
            }),
            ..Page::default()
        };
        // A stop: the card says what, why (`status`), and what to do; nothing changed.
        let fail = |p: &mut Page, why: &str, stage, tail: &str| {
            (p.stage, p.title, p.hint) = problem(why, stage);
            (p.failed, p.status, p.button) = (true, format!("{}{tail}", sentence(why)), check("Check again"));
        };
        match self.helper.as_ref().map(|h| &h.state) {
            Some(State::Installing { target, done: 0, .. }) => {
                (p.stage, p.status) = (Stage::Verify, format!("Checking {target}'s signature and contents before anything is written…"));
                return p;
            }
            Some(State::Installing { target, done, total }) => {
                (p.stage, p.percent) = (Stage::Install, pct(*done, *total));
                p.status = format!("Installing {target}: writing the other system slot and reading it back…");
                p.detail = format!("{} of {} MB written · then read back", mb(*done), mb(*total));
                return p;
            }
            Some(State::Ready { target }) => {
                p.stage = Stage::Restart;
                p.status = format!(
                    "{target} is installed. Restart to finish: OneAuto starts {target} and keeps it once it runs properly; if it doesn't, it goes back to {running} by itself."
                );
                p.button = Some(if self.moving {
                    (Button::Restart, "Stop the car to restart".into(), false)
                } else {
                    (Button::Restart, "Restart to finish".into(), true)
                });
                return p;
            }
            Some(State::Trial { target }) => {
                p.stage = Stage::Restart;
                p.status = format!("Checking that {target} runs properly. This takes about a minute; nothing to do.");
                return p;
            }
            Some(State::Failed(why)) if !matches!(self.step, Step::Checking | Step::Downloading { .. } | Step::Found(_)) => {
                fail(&mut p, why, Stage::Install, &format!(" Nothing changed: OneAuto {running} keeps running."));
                return p;
            }
            Some(State::Unavailable(why)) => {
                p.status = format!("Updates can't be installed on this card: {why}.");
            }
            _ => {}
        }
        let unavailable = !p.status.is_empty() || self.helper.is_none();
        match &self.step {
            Step::Idle if p.status.is_empty() => {
                (p.status, p.button) = ("Look for a newer version online, on a USB drive or on the card's media partition.".into(), check("Check for update"));
            }
            Step::Idle => p.button = check("Check for update"),
            Step::Checking => p.status = "Looking for an update…".into(),
            Step::Nothing(why) if why.contains("is the newest") => (p.status, p.button) = (sentence(why), check("Check again")),
            Step::Nothing(why) => fail(&mut p, why, Stage::Check, ""),
            Step::Found(o) => {
                let v = &o.release.version;
                p.stage = match o.source {
                    Source::Online(_) => Stage::Download,
                    Source::Drive(_) => Stage::Verify,
                };
                if !unavailable {
                    p.status = match o.source {
                        Source::Online(_) => format!("OneAuto {v} is available online: {} MB to download.", mb(o.size)),
                        Source::Drive(_) => format!("OneAuto {v} is on a drive ({} MB).", mb(o.size)),
                    };
                    // Design decision: no install while driving, when that can be known (D9).
                    p.button = Some(if self.moving {
                        (Button::Install, "Stop the car to install".into(), false)
                    } else {
                        (Button::Install, format!("Install {v}"), true)
                    });
                }
                p.notes = shown(&o.notes);
            }
            Step::Downloading { offer, done, total } => {
                (p.stage, p.percent) = (Stage::Download, pct(*done, *total));
                p.status = format!("Downloading {}…", offer.release.version);
                p.detail = format!("{} of {} MB", mb(*done), mb(*total));
                if let Some(r) = rate(&self.samples, total.saturating_sub(*done)) {
                    p.detail = format!("{} · {r}", p.detail);
                }
                p.notes = shown(&offer.notes);
                p.button = Some((Button::Stop, "Stop".into(), true));
            }
            Step::Handed(o) => {
                p.stage = Stage::Verify;
                p.status = format!("Checking {} before anything is written…", o.release.version);
                p.notes = shown(&o.notes);
            }
            Step::Failed(why) => fail(&mut p, why, Stage::Download, " Nothing changed."),
        }
        p
    }

    /// Home's line this boot (short: it shares the Phone card): the last update's outcome once, or what "check when
    /// online" found. The page says the rest.
    pub fn home_line(&self) -> Option<String> {
        let h = self.helper.as_ref();
        if let Some(r) = h.filter(|h| h.notice).and_then(|h| h.last.as_ref()) {
            return match r.outcome? {
                Outcome::Updated => Some(format!("Updated to {}", r.version)),
                Outcome::RolledBack => Some(format!("{} failed to start: {} runs", r.version, r.previous)),
            };
        }
        match &self.step {
            Step::Found(o) if self.auto => Some(format!("Update {} available", o.release.version)),
            _ => None,
        }
    }
}
