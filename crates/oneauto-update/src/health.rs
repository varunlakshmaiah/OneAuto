// SPDX-License-Identifier: GPL-3.0-or-later
//! The trial's rule (docs/design/ota-design.md D11): a trial slot is confirmed once its first frame is up, OneAuto has
//! reported itself healthy, and 30 s have passed with no OneAuto restart; a restart, no first frame within 90 s, or no
//! report within 90 s of it rolls back. Runs only in a trial boot, in the root helper after ui-up (tier 3), polled
//! once a second, for about a minute.

use std::time::Duration;

/// One look at the system, as the root helper sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealthSample {
    /// When the helper first saw /run/oneauto/ui-up (OneAuto's first frame), since boot.
    pub ui_up: Option<Duration>,
    /// /run/oneauto/healthy is there: OneAuto's own report that its health layer is up and not in safe mode, and the
    /// audio device opened (or the board has none). OneAuto's word only; root counts the restarts itself.
    pub healthy: bool,
    /// OneAuto's exits this boot, from oneauto-run's /run/oneauto-exits (root's file).
    pub exits: u64,
}

pub trait HealthSource {
    fn sample(&mut self) -> HealthSample;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Wait,
    /// Commit: config.txt names the trial slot from now on.
    Confirm,
    /// Restart normally: the bootloader has already dropped the flag, so config.txt's slot boots. The reason, in
    /// plain words for the maintainer.
    RollBack(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rule {
    /// How long after the first frame, with the report in and no restart.
    pub healthy_for: Duration,
    /// A boot with no first frame by then (since boot) has failed.
    pub first_frame_by: Duration,
    /// No healthy report this long after the first frame: failed.
    pub report_by: Duration,
}

impl Default for Rule {
    fn default() -> Self {
        Rule { healthy_for: Duration::from_secs(30), first_frame_by: Duration::from_secs(90), report_by: Duration::from_secs(90) }
    }
}

impl Rule {
    pub fn decide(&self, now: Duration, h: &HealthSample) -> Verdict {
        if h.exits > 0 {
            let times = if h.exits == 1 { "once".to_string() } else { format!("{} times", h.exits) };
            return Verdict::RollBack(format!("OneAuto stopped and was restarted {times}"));
        }
        match h.ui_up {
            None if now >= self.first_frame_by => {
                Verdict::RollBack(format!("no picture on the screen within {} s", self.first_frame_by.as_secs()))
            }
            None => Verdict::Wait,
            Some(t) if h.healthy && now >= t + self.healthy_for => Verdict::Confirm,
            Some(t) if !h.healthy && now >= t + self.report_by => Verdict::RollBack(format!(
                "it didn't report healthy within {} s of its first picture (its sound device or its start-up checks)",
                self.report_by.as_secs()
            )),
            Some(_) => Verdict::Wait,
        }
    }
}

/// Samples once a second until the rule decides. `now` is the time since boot (CLOCK_BOOTTIME on the Pi).
pub fn watch(rule: &Rule, src: &mut impl HealthSource, now: impl Fn() -> Duration, mut sleep: impl FnMut(Duration)) -> Verdict {
    loop {
        match rule.decide(now(), &src.sample()) {
            Verdict::Wait => sleep(Duration::from_secs(1)),
            v => return v,
        }
    }
}
