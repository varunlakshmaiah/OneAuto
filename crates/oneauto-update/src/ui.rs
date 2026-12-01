//! The Software update page's model (docs/design/ota-design.md §4): what OneAuto shows and offers, from its own check or
//! download (`Step`) and the root helper's status, which comes first: it is root's view of the card. Pure; OneAuto's
//! update thread fills it and the UI draws `page()`. The About screen's "Check for update" opens this page.

use std::path::PathBuf;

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
    pub fn page(&self) -> Page {
        let check = |label: &str| Some((Button::Check, label.to_string(), true));
        let running = self.helper.as_ref().map(|h| h.running.version.to_string()).unwrap_or_else(|| env!("CARGO_PKG_VERSION").into());
        let installed = match &self.helper {
            Some(h) => {
                let r = &h.running;
                let slot = h.slot.map_or(String::new(), |s| format!("\nRunning from slot {}", if s.prefix() == "a/" { "A" } else { "B" }));
                format!("OneAuto {} · {} image · build {}{slot}", r.version, r.kind.as_str(), r.build)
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
        match self.helper.as_ref().map(|h| &h.state) {
            Some(State::Installing { target, done, total }) => {
                (p.status, p.percent) = (format!("Installing {target}: writing the other system slot and reading it back…"), pct(*done, *total));
                return p;
            }
            Some(State::Ready { target }) => {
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
                p.status = format!("Checking that {target} runs properly. This takes about a minute; nothing to do.");
                return p;
            }
            Some(State::Failed(why)) if !matches!(self.step, Step::Checking | Step::Downloading { .. } | Step::Found(_)) => {
                (p.status, p.button) = (format!("The update stopped: {why}. Nothing changed: OneAuto {running} keeps running."), check("Check again"));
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
            Step::Nothing(why) => (p.status, p.button) = (why.clone(), check("Check again")),
            Step::Found(o) => {
                let v = &o.release.version;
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
                (p.status, p.percent) = (format!("Downloading {} ({} of {} MB)…", offer.release.version, mb(*done), mb(*total)), pct(*done, *total));
                p.notes = shown(&offer.notes);
                p.button = Some((Button::Stop, "Stop".into(), true));
            }
            Step::Handed(o) => {
                p.status = format!("Checking {} before anything is written…", o.release.version);
                p.notes = shown(&o.notes);
            }
            Step::Failed(why) => (p.status, p.button) = (format!("The update stopped: {why}. Nothing changed."), check("Check again")),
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
