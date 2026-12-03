// SPDX-License-Identifier: GPL-3.0-or-later
//! The speech queue's rules, with no thread or clock of its own (the caller passes `now`): what is dropped as said
//! already, what waits, what cuts in. A prompt is dropped when its key is the one playing, one waiting, or one said
//! in the last `REPEAT` (the guidance asks for "In 300 metres, turn left" on every position fix; it is said once). A
//! prompt of a higher priority than the one playing cuts it off, and the lower ones waiting are stale then. A prompt
//! of the same priority replaces the ones waiting at that priority (the newer says where the car is now).

use std::time::{Duration, Instant};

use crate::phrases::{Spoken, Stage};

/// How long a said key is not said again.
pub const REPEAT: Duration = Duration::from_secs(30);
/// How many prompts may wait behind the one playing.
pub const WAITING: usize = 2;
/// How many said keys are remembered.
const RECENT: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Priority {
    /// Said when nothing else is: never cuts in.
    Info,
    /// A manoeuvre ahead ("In 500 metres, turn left").
    Guidance,
    /// Now ("Turn left"), a new route, arrival: cuts in on guidance.
    Urgent,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prompt {
    pub key: String,
    pub lang: String,
    pub text: String,
    pub priority: Priority,
}

impl Prompt {
    /// A guidance phrase as a prompt: the stage sets its priority.
    pub fn of(s: Spoken, lang: &str) -> Prompt {
        Prompt { priority: if s.stage == Stage::Now { Priority::Urgent } else { Priority::Guidance }, key: s.key, lang: lang.into(), text: s.text }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pushed {
    /// Said or waiting already: dropped.
    Duplicate,
    /// Waits for its turn (or plays now when nothing does).
    Queued,
    /// Cuts the playing prompt off: the caller stops its audio.
    Interrupts,
}

#[derive(Default)]
pub struct Queue {
    current: Option<Prompt>,
    waiting: Vec<Prompt>,
    recent: Vec<(String, Instant)>,
}

impl Queue {
    pub fn push(&mut self, p: Prompt, now: Instant) -> Pushed {
        self.recent.retain(|(_, t)| now.duration_since(*t) < REPEAT);
        let known = self.current.iter().chain(&self.waiting).any(|q| q.key == p.key) || self.recent.iter().any(|(k, _)| *k == p.key);
        if known {
            return Pushed::Duplicate;
        }
        let cuts = self.current.as_ref().is_some_and(|c| p.priority > c.priority);
        if cuts {
            self.current = None;
            self.waiting.retain(|w| w.priority >= p.priority);
        }
        self.waiting.retain(|w| w.priority != p.priority);
        // Highest priority first, the earlier first among equals.
        let at = self.waiting.iter().position(|w| w.priority < p.priority).unwrap_or(self.waiting.len());
        self.waiting.insert(at, p);
        self.waiting.truncate(WAITING);
        if cuts { Pushed::Interrupts } else { Pushed::Queued }
    }

    /// The next prompt to say, if none is playing: it becomes the playing one and its key is remembered as said.
    pub fn take(&mut self, now: Instant) -> Option<Prompt> {
        if self.current.is_some() || self.waiting.is_empty() {
            return None;
        }
        let p = self.waiting.remove(0);
        if self.recent.len() >= RECENT {
            self.recent.remove(0);
        }
        self.recent.push((p.key.clone(), now));
        self.current = Some(p.clone());
        Some(p)
    }

    /// The playing prompt is over (played out, or cut off by the player itself).
    pub fn done(&mut self) {
        self.current = None;
    }

    /// Everything stops (the route ended): what waits is dropped; what was said stays remembered.
    pub fn clear(&mut self) {
        self.current = None;
        self.waiting.clear();
    }

    pub fn playing(&self) -> Option<&Prompt> {
        self.current.as_ref()
    }

    pub fn is_idle(&self) -> bool {
        self.current.is_none() && self.waiting.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(key: &str, priority: Priority) -> Prompt {
        Prompt { key: key.into(), lang: "en".into(), text: key.into(), priority }
    }

    #[test]
    fn a_prompt_is_said_once_however_often_it_is_asked() {
        let (mut q, t0) = (Queue::default(), Instant::now());
        assert_eq!(q.push(p("m1:p", Priority::Guidance), t0), Pushed::Queued);
        assert_eq!(q.push(p("m1:p", Priority::Guidance), t0), Pushed::Duplicate, "waiting");
        assert_eq!(q.take(t0).unwrap().key, "m1:p");
        assert_eq!(q.push(p("m1:p", Priority::Guidance), t0), Pushed::Duplicate, "playing");
        q.done();
        let later = t0 + Duration::from_secs(10);
        assert_eq!(q.push(p("m1:p", Priority::Guidance), later), Pushed::Duplicate, "said ten seconds ago");
        let much_later = t0 + REPEAT + Duration::from_secs(1);
        assert_eq!(q.push(p("m1:p", Priority::Guidance), much_later), Pushed::Queued, "said again after a while (a missed turn)");
    }

    #[test]
    fn urgent_cuts_guidance_off_and_guidance_never_cuts_in() {
        let (mut q, t) = (Queue::default(), Instant::now());
        q.push(p("m1:p", Priority::Guidance), t);
        q.take(t);
        assert_eq!(q.push(p("m2:p", Priority::Guidance), t), Pushed::Queued, "same priority waits its turn");
        assert_eq!(q.push(p("i", Priority::Info), t), Pushed::Queued);
        assert_eq!(q.push(p("m1:n", Priority::Urgent), t), Pushed::Interrupts);
        assert_eq!(q.playing(), None, "the cut one is gone until the player takes the next");
        assert_eq!(q.take(t).unwrap().key, "m1:n");
        assert_eq!(q.take(t), None, "one at a time");
        q.done();
        assert_eq!(q.take(t), None, "what waited below the urgent one is stale: the guidance asks again");
    }

    #[test]
    fn the_newer_prompt_replaces_one_waiting_at_its_priority_and_the_line_is_bounded() {
        let (mut q, t) = (Queue::default(), Instant::now());
        q.push(p("g0", Priority::Guidance), t);
        q.take(t);
        q.push(p("m1:p", Priority::Guidance), t);
        q.push(p("m2:p", Priority::Guidance), t);
        assert_eq!(q.take(t), None);
        q.done();
        assert_eq!(q.take(t).unwrap().key, "m2:p", "m1's is stale: the newer is said");
        q.done();
        for i in 0..10 {
            q.push(p(&format!("i{i}"), Priority::Info), t);
        }
        let mut n = 0;
        while q.take(t).is_some() {
            q.done();
            n += 1;
        }
        assert_eq!(n, 1, "same-priority prompts replace each other: one waits");
        q.push(p("g", Priority::Guidance), t);
        q.push(p("u", Priority::Urgent), t);
        q.push(p("i", Priority::Info), t);
        assert_eq!(q.waiting.len(), WAITING, "never more than WAITING wait");
        assert_eq!(q.take(t).unwrap().key, "u");
    }

    #[test]
    fn clear_drops_what_waits() {
        let (mut q, t) = (Queue::default(), Instant::now());
        q.push(p("x", Priority::Guidance), t);
        q.take(t);
        q.push(p("y", Priority::Info), t);
        q.clear();
        assert!(q.is_idle());
        assert_eq!(q.push(p("x", Priority::Guidance), t), Pushed::Duplicate, "what was said stays said");
    }
}
