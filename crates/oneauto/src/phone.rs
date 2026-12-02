// SPDX-License-Identifier: GPL-3.0-or-later
//! The Phone screen's model (docs/design/bluetooth-calls-and-music.md section 8, RB13): what it shows from the wireless side's
//! `PhoneState`, the keypad, and what each tap asks the phone. Pure, no Slint: `ui` draws it (w1-calls: the Phone
//! page's call card, keypad and recents, and the incoming-call panel on the overlay layer) and the display thread
//! carries its `Command`s to `Wireless::call`. Tier 3: nothing here runs until the page or a call needs it.

use std::time::Instant;

use aa_wireless::hfp::{Call, MAX_NUMBER, Recent, Setup, valid_number};
use aa_wireless::{Command, PhoneState};

/// What the page shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum View {
    /// No phone's HFP link: "Connect a phone over Bluetooth".
    NoPhone,
    /// The keypad and the recents.
    Idle,
    /// Answer and Decline.
    Incoming { who: String },
    /// Dialling, then ringing at the other end.
    Outgoing { who: String, ringing: bool },
    /// A running time, Mute, Keypad (DTMF) and End. `on_phone`: the call's audio stays on the handset (no SCO).
    InCall { who: String, time: String, muted: bool, on_phone: bool },
}

/// The keypad's number and the call's clock.
#[derive(Default)]
pub struct PhoneScreen {
    digits: String,
    since: Option<Instant>,
}

impl PhoneScreen {
    /// The number typed so far.
    pub fn digits(&self) -> &str {
        &self.digits
    }

    /// A keypad key: a DTMF tone during a call, else one more digit. `+` only first (the long press on 0).
    pub fn key(&mut self, c: char, s: &PhoneState) -> Option<Command> {
        if s.call.active {
            return Some(Command::Dtmf(c));
        }
        let ok = c.is_ascii_digit() || c == '*' || c == '#' || (c == '+' && self.digits.is_empty());
        if ok && self.digits.len() < MAX_NUMBER {
            self.digits.push(c);
        }
        None
    }

    pub fn backspace(&mut self) {
        self.digits.pop();
    }

    /// Call: the typed number, if it is one; the keypad is cleared once it goes.
    pub fn dial(&mut self) -> Option<Command> {
        valid_number(&self.digits).then(|| Command::Dial(std::mem::take(&mut self.digits)))
    }

    pub fn view(&mut self, s: &PhoneState, now: Instant) -> View {
        if !s.call.active {
            self.since = None;
        } else {
            self.since.get_or_insert(now);
        }
        self.view_at(s, now)
    }

    /// The view as of the last `view`'s clock, at `Instant::now()`: for readers that don't own the clock (Home's card).
    pub fn peek(&self, s: &PhoneState) -> View {
        self.view_at(s, Instant::now())
    }

    fn view_at(&self, s: &PhoneState, now: Instant) -> View {
        let c = &s.call;
        if !s.connected {
            return View::NoPhone;
        }
        let who = who(c, s);
        if c.active {
            let since = self.since.unwrap_or(now);
            return View::InCall { who, time: clock(now.saturating_duration_since(since).as_secs()), muted: s.muted, on_phone: !s.audio };
        }
        match c.setup {
            Setup::Incoming => View::Incoming { who },
            Setup::Dialling => View::Outgoing { who, ringing: false },
            Setup::Alerting => View::Outgoing { who, ringing: true },
            Setup::None => View::Idle,
        }
    }
}

/// A recents entry tapped: dial it.
pub fn redial(r: &Recent) -> Option<Command> {
    valid_number(&r.number).then(|| Command::Dial(r.number.clone()))
}

/// The incoming-call panel: over every screen, the projection too (w1-calls: the maintainer's brief; RB13 kept it off the
/// projection, where Android Auto shows its own, but a phone with Android Auto's calls off, or a call over another
/// app, would then ring unseen).
pub fn incoming_panel(s: &PhoneState) -> bool {
    s.connected && s.call.setup == Setup::Incoming && !s.call.active
}

/// The Phone page's call card: a call dialled, ringing at the other end, or running.
pub fn call_card(s: &PhoneState) -> bool {
    s.connected && (s.call.active || matches!(s.call.setup, Setup::Dialling | Setup::Alerting))
}

/// The number to show under the caller's name: only when a name shows.
pub fn number_under(s: &PhoneState, who: &str) -> String {
    s.call.number.as_ref().filter(|n| n.as_str() != who).cloned().unwrap_or_default()
}

/// The phone's name for the caller, else a recents entry's name for the number, else the number.
fn who(c: &Call, s: &PhoneState) -> String {
    let named = |n: &str| s.recents.iter().flatten().find(|r| r.number == n).and_then(|r| r.name.clone());
    match (&c.name, &c.number) {
        (Some(name), _) => name.clone(),
        (None, Some(n)) => named(n).unwrap_or_else(|| n.clone()),
        (None, None) => "Unknown number".into(),
    }
}

/// 0:07, 12:34, 1:02:03.
fn clock(secs: u64) -> String {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aa_wireless::hfp::MISSED;
    use std::time::Duration;

    fn state(active: bool, setup: Setup, number: Option<&str>) -> PhoneState {
        PhoneState { connected: true, call: Call { active, setup, number: number.map(str::to_string), ..Call::default() }, audio: true, ..PhoneState::default() }
    }

    #[test]
    fn keypad_builds_a_valid_number() {
        let (mut p, idle) = (PhoneScreen::default(), state(false, Setup::None, None));
        for c in "+49x+30*1#".chars() {
            assert_eq!(p.key(c, &idle), None);
        }
        assert_eq!(p.digits(), "+4930*1#", "a plus only first; no letters");
        p.backspace();
        assert_eq!(p.dial(), Some(Command::Dial("+4930*1".into())));
        assert_eq!(p.digits(), "", "cleared once it goes");
        assert_eq!(p.dial(), None, "nothing to dial");
        for _ in 0..40 {
            p.key('9', &idle);
        }
        assert_eq!(p.digits().len(), MAX_NUMBER);
    }

    #[test]
    fn keys_in_a_call_are_dtmf() {
        let mut p = PhoneScreen::default();
        assert_eq!(p.key('5', &state(true, Setup::None, None)), Some(Command::Dtmf('5')));
        assert_eq!(p.digits(), "");
    }

    #[test]
    fn views_follow_the_call() {
        let (mut p, t) = (PhoneScreen::default(), Instant::now());
        assert_eq!(p.view(&PhoneState::default(), t), View::NoPhone);
        assert_eq!(p.view(&state(false, Setup::None, None), t), View::Idle);
        assert_eq!(p.view(&state(false, Setup::Incoming, Some("555")), t), View::Incoming { who: "555".into() });
        assert_eq!(p.view(&state(false, Setup::Incoming, None), t), View::Incoming { who: "Unknown number".into() });
        assert_eq!(p.view(&state(false, Setup::Dialling, Some("555")), t), View::Outgoing { who: "555".into(), ringing: false });
        assert_eq!(p.view(&state(false, Setup::Alerting, Some("555")), t), View::Outgoing { who: "555".into(), ringing: true });
        let call = state(true, Setup::None, Some("555"));
        assert_eq!(p.view(&call, t), View::InCall { who: "555".into(), time: "0:00".into(), muted: false, on_phone: false });
        let later = p.view(&PhoneState { muted: true, audio: false, ..call.clone() }, t + Duration::from_secs(3723));
        assert_eq!(later, View::InCall { who: "555".into(), time: "1:02:03".into(), muted: true, on_phone: true });
        p.view(&state(false, Setup::None, None), t);
        assert!(matches!(p.view(&call, t + Duration::from_secs(9000)), View::InCall { time, .. } if time == "0:00"), "a new call's clock");
    }

    #[test]
    fn names_from_the_phone_or_its_recents() {
        let mut p = PhoneScreen::default();
        let mut s = state(false, Setup::Incoming, Some("555"));
        s.recents[MISSED] = vec![Recent { number: "555".into(), name: Some("Alice".into()) }];
        assert_eq!(p.view(&s, Instant::now()), View::Incoming { who: "Alice".into() });
        s.call.name = Some("Bob".into());
        assert_eq!(p.view(&s, Instant::now()), View::Incoming { who: "Bob".into() }, "the phone's name first");
        assert_eq!(redial(&s.recents[MISSED][0]), Some(Command::Dial("555".into())));
        assert_eq!(redial(&Recent { number: "+".into(), name: None }), None);
    }

    #[test]
    fn which_panel_shows() {
        let ringing = state(false, Setup::Incoming, Some("555"));
        assert!(incoming_panel(&ringing) && !call_card(&ringing));
        let idle = state(false, Setup::None, None);
        assert!(!incoming_panel(&idle) && !call_card(&idle));
        assert!(!incoming_panel(&state(true, Setup::Incoming, None)), "a waiting call isn't answerable without three-way calling");
        assert!(call_card(&state(false, Setup::Dialling, None)) && call_card(&state(false, Setup::Alerting, None)) && call_card(&state(true, Setup::None, None)));
        assert!(!incoming_panel(&PhoneState { connected: false, ..ringing.clone() }), "no phone, no panel");
        let named = PhoneState { call: Call { name: Some("Alice".into()), ..ringing.call.clone() }, ..ringing.clone() };
        assert_eq!((number_under(&named, "Alice"), number_under(&ringing, "555")), ("555".to_string(), String::new()));
    }
}
