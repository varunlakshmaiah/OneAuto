// SPDX-License-Identifier: GPL-3.0-or-later
//! The helper's state machine: what it has (the radios, the hotspot, wpa_supplicant's events, the lease, the time
//! check, OneAuto's commands) in, the steps to take out (`Action`), and the status OneAuto shows. Pure: the helper
//! (src/bin) carries the actions out and feeds the results back, and tests/machine.rs drives it with a fake
//! wpa_supplicant. Every retry backs off (`BACKOFF`, at most `BACKOFF_MAX` apart); a wrong passphrase is a definite
//! refusal and ends the retries for that network until the maintainer types it again.

use std::time::{Duration, Instant};

use crate::dhcp::Lease;
use crate::policy::{self, Hotspot, Inputs, Verdict, Why};
use crate::proto::{Cmd, Fail, Net, Phase, Radio, Status};
use crate::store::{self, Saved};
use crate::wpa::{self, Bss, Event, Network};

pub const BACKOFF: Duration = Duration::from_secs(2);
pub const BACKOFF_MAX: Duration = Duration::from_secs(60);
/// A scan's results are this many scans old before a network counts as gone.
pub const MISSES: u32 = 3;
/// How long a hotspot move may take (oneauto-wireless's ladder: up to 10 s a width, three widths).
pub const MOVE_FOR: Duration = Duration::from_secs(40);
/// pre2: attempts at the interface beside the hotspot (brcmfmac answers EBUSY while the AP settles), then it stops.
pub const IFACE_TRIES: u32 = 3;
/// The time check again after this long, or this long after one failed.
pub const SNTP_EVERY: Duration = Duration::from_secs(12 * 3600);
pub const SNTP_RETRY: Duration = Duration::from_secs(300);
/// The signal, polled this often while joined.
pub const POLL_EVERY: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// `iw dev wlan0 interface add <name> type managed` (the interface beside the hotspot), or its removal.
    MakeIface(String),
    DropIface(String),
    /// The firewall table for this interface (before anything comes up on it).
    Firewall(String),
    StartSupplicant(String),
    StopSupplicant,
    Country(String),
    Scan,
    Join(Network),
    Disconnect,
    /// udhcpc on this interface, or stopped (and the address flushed).
    Dhcp(Option<String>),
    /// brcmfmac turns power save on, and its links then drop in and out (dev's oneauto-wifi): off at each join.
    PowerSaveOff(String),
    /// Root restarts the hotspot on this frequency; sent only with the client side stopped and its interface removed.
    MoveHotspot(u32),
    /// f-install: root stops the hotspot (client-only mode for a network on a channel it can't use), and starts it
    /// again once that network is left. Sent with the client side stopped and its interface removed.
    StopHotspot,
    StartHotspot,
    /// pre2: the chosen network's frequency, for root to start the hotspot on at the next start-up (no name in it).
    Hint(u32),
    Sntp,
    /// SIGNAL_POLL.
    Poll,
    Save(Vec<Saved>),
    Exit,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Input {
    Cmd(Cmd),
    /// The Wi-Fi interfaces: the built-in chip free for the client (not the dev image's wifi.txt client), a USB
    /// adapter's name, and whether wifi.txt has the built-in one.
    Radios { builtin: bool, usb: Option<String>, dev: bool },
    Hotspot(Hotspot),
    Allowed(Vec<u32>),
    CanMove(bool),
    /// The interface, firewall and wpa_supplicant came up for the client, or which failed.
    Started(Result<(), Fail>),
    SupplicantGone,
    Scan(Vec<Bss>),
    Wpa(Event),
    Signal(Option<i32>, Option<u32>),
    Lease(Option<Lease>),
    /// udhcpc's script refused the server's answer.
    LeaseRefused,
    /// The SNTP check answered (and set the clock), or didn't.
    Time(bool),
    /// Root's hotspot launcher took no move request (none listening).
    MoveFailed,
    /// pre2: the client interface vanished under wpa_supplicant (the radio's firmware restarted): stop for this boot.
    RadioLost,
}

#[derive(Clone, Debug, PartialEq)]
struct Target {
    saved: Saved,
    /// The frequency it was joined on (or is being joined on).
    freq: Option<u32>,
}

pub struct Machine {
    saved: Vec<Saved>,
    inputs: Inputs,
    builtin: bool,
    usb: Option<String>,
    dev: bool,
    country: Option<String>,
    iface: Option<String>,
    up: bool,
    fail: Option<Fail>,
    fails: u32,
    restart_at: Option<Instant>,
    target: Option<Target>,
    /// A Join was sent and its outcome (connected, refused, not found) hasn't come.
    joining: bool,
    phase: Phase,
    why: Option<Why>,
    scan: Vec<Bss>,
    misses: u32,
    scan_at: Option<Instant>,
    scan_gap: Duration,
    rejoin_at: Option<Instant>,
    backoff: Duration,
    moving: Option<(u32, Instant)>,
    /// pre2: a live move was tried for the maintainer's latest choice (one a press); stopped for this boot (the radio
    /// restarted, or the interface beside the hotspot never came); the last hint written.
    moved: bool,
    halted: bool,
    hint: Option<u32>,
    /// f-install: the hotspot was stopped for the target's channel (client-only mode), since when the stop was asked.
    client_only: Option<Instant>,
    lease: Option<Lease>,
    signal: Option<i32>,
    time: bool,
    sntp_at: Option<Instant>,
    poll_at: Option<Instant>,
}

impl Machine {
    pub fn new(saved: Vec<Saved>) -> Machine {
        Machine {
            saved,
            // pre2: the hotspot unknown until told: never a client on wlan0 before that (on the Pi, the helper's first
            // look said "no hotspot" and wpa_supplicant started on the AP's own wlan0, before the firmware crashed).
            inputs: Inputs { usb: false, hotspot: Hotspot::Starting, session: false, allowed: Vec::new(), can_move: false },
            builtin: false,
            usb: None,
            dev: false,
            country: None,
            iface: None,
            up: false,
            fail: None,
            fails: 0,
            restart_at: None,
            target: None,
            joining: false,
            phase: Phase::Starting,
            why: None,
            scan: Vec::new(),
            misses: 0,
            scan_at: None,
            scan_gap: Duration::from_secs(10),
            rejoin_at: None,
            backoff: BACKOFF,
            moving: None,
            moved: false,
            halted: false,
            hint: None,
            client_only: None,
            lease: None,
            signal: None,
            time: false,
            sntp_at: None,
            poll_at: None,
        }
    }

    pub fn iface(&self) -> Option<&str> {
        self.iface.as_deref()
    }

    pub fn on(&mut self, input: Input, now: Instant) -> Vec<Action> {
        let mut a = Vec::new();
        match input {
            Input::Cmd(c) => self.cmd(c, now, &mut a),
            Input::Radios { builtin, usb, dev } => {
                (self.builtin, self.usb, self.dev) = (builtin, usb, dev);
                self.ensure_iface(now, &mut a);
            }
            Input::Hotspot(h) => {
                let was = self.inputs.hotspot;
                self.inputs.hotspot = h;
                if self.client_only.is_some() && self.moving.is_some() && h == Hotspot::None {
                    // f-install: the hotspot stopped for client-only mode: the client side on the built-in radio.
                    self.moving = None;
                    self.ensure_iface(now, &mut a);
                } else if let (Some((f, _)), Hotspot::Up(on)) = (self.moving, h)
                    && f == on
                {
                    // pre2: the hotspot is up on its new channel (and settled: the helper waits for ap-ready to age):
                    // only now the client side again, beside it.
                    self.moving = None;
                    self.ensure_iface(now, &mut a);
                } else if matches!((was, h), (Hotspot::Up(_), Hotspot::Up(_))) {
                    self.decide(now, &mut a);
                } else {
                    self.ensure_iface(now, &mut a);
                }
            }
            Input::Allowed(v) => self.inputs.allowed = v,
            Input::CanMove(m) => self.inputs.can_move = m,
            Input::Started(Ok(())) => {
                (self.up, self.fail, self.fails) = (true, None, 0);
                self.phase = Phase::Scanning;
                a.extend(self.country.clone().map(Action::Country));
                self.scan_now(now, &mut a);
                self.decide(now, &mut a);
            }
            Input::Started(Err(f)) => self.failed(f, now, &mut a),
            Input::SupplicantGone | Input::Wpa(Event::Terminating) => self.failed(Fail::Supplicant, now, &mut a),
            Input::Scan(bss) => {
                self.scan = bss;
                if let Some(t) = &self.target
                    && !t.saved.hidden
                {
                    let seen = self.scan.iter().any(|b| b.ssid == t.saved.ssid);
                    self.misses = if seen { 0 } else { self.misses + 1 };
                }
                self.decide(now, &mut a);
            }
            Input::Wpa(e) => self.event(e, now, &mut a),
            Input::Signal(s, f) => {
                self.signal = s;
                if let (Some(t), Some(f)) = (self.target.as_mut(), f) {
                    t.freq = Some(f);
                }
                self.decide(now, &mut a);
            }
            Input::Lease(Some(l)) => {
                self.lease = Some(l);
                (self.backoff, self.fail) = (BACKOFF, None);
                if self.joined() {
                    self.phase = Phase::Address;
                    self.sntp_at = Some(now);
                    self.tick_into(now, &mut a);
                }
            }
            Input::Lease(None) => {
                self.lease = None;
                if self.phase == Phase::Online {
                    self.phase = Phase::Address;
                }
            }
            Input::LeaseRefused => {
                self.lease = None;
                if self.joined() {
                    (self.phase, self.fail) = (Phase::Failed, Some(Fail::Address));
                }
            }
            Input::MoveFailed => {
                self.inputs.can_move = false;
                self.client_only = None;
                if self.moving.take().is_some() {
                    (self.phase, self.why) = (Phase::Waiting, Some(Why::NoMove));
                    self.ensure_iface(now, &mut a);
                }
            }
            Input::RadioLost => {
                self.stop(&mut a);
                (self.halted, self.restart_at, self.moving) = (true, None, None);
                (self.phase, self.fail) = (Phase::Failed, Some(Fail::Radio));
            }
            Input::Time(ok) => {
                self.time |= ok;
                self.sntp_at = Some(now + if ok { SNTP_EVERY } else { SNTP_RETRY });
                if self.lease.is_some() && matches!(self.phase, Phase::Address | Phase::Online) {
                    self.phase = if ok { Phase::Online } else { Phase::Address };
                }
            }
        }
        a
    }

    /// The timers: a restart after a failure, a rejoin after a drop, the next scan, a move that never came, the time
    /// check, the signal. Called about once a second.
    pub fn tick(&mut self, now: Instant) -> Vec<Action> {
        let mut a = Vec::new();
        self.tick_into(now, &mut a);
        a
    }

    fn tick_into(&mut self, now: Instant, a: &mut Vec<Action>) {
        let due = |t: Option<Instant>| t.is_some_and(|t| now >= t);
        if due(self.restart_at) {
            self.restart_at = None;
            self.stop(a);
            self.ensure_iface(now, a);
        }
        if due(self.rejoin_at) {
            self.rejoin_at = None;
            self.decide(now, a);
        }
        if let Some((_, since)) = self.moving
            && now.duration_since(since) >= MOVE_FOR
        {
            self.moving = None;
            if self.client_only.take().is_some() {
                a.push(Action::StartHotspot); // the stop never came: the hotspot as it was
            }
            (self.phase, self.why) = (Phase::Waiting, Some(Why::NoMove));
            self.ensure_iface(now, a); // the client again beside the hotspot, wherever it is
        }
        if self.up && !self.inputs.session && !self.joined() && !self.joining && due(self.scan_at) {
            self.scan_now(now, a);
            self.scan_gap = (self.scan_gap * 2).min(BACKOFF_MAX);
        }
        if self.lease.is_some() && self.joined() && due(self.sntp_at) {
            self.sntp_at = Some(now + SNTP_RETRY); // until Time says how it went
            a.push(Action::Sntp);
        }
        if self.joined() && (self.poll_at.is_none() || due(self.poll_at)) {
            self.poll_at = Some(now + POLL_EVERY);
            a.push(Action::Poll);
        }
    }

    fn cmd(&mut self, c: Cmd, now: Instant, a: &mut Vec<Action>) {
        match c {
            Cmd::Scan => {
                self.scan_gap = Duration::from_secs(10);
                if self.up && !self.inputs.session {
                    self.scan_now(now, a);
                }
            }
            Cmd::Join { ssid, sec, hidden, secret } => {
                let s = Saved { ssid, sec, hidden, secret };
                store::add(&mut self.saved, s.clone());
                a.push(Action::Save(self.saved.clone()));
                self.choose(s, now, a);
            }
            Cmd::Connect(ssid) => {
                if let Some(s) = self.saved.iter().find(|s| s.ssid == ssid).cloned() {
                    self.choose(s, now, a);
                }
            }
            Cmd::Forget(ssid) => {
                self.saved.retain(|s| s.ssid != ssid);
                a.push(Action::Save(self.saved.clone()));
                if self.target.as_ref().is_some_and(|t| t.saved.ssid == ssid) {
                    self.leave(a);
                    self.end_client_only(a);
                    self.target = None;
                    self.phase = if self.up { Phase::Scanning } else { self.phase };
                    self.decide(now, a);
                }
            }
            Cmd::Session(on) => {
                self.inputs.session = on;
                self.decide(now, a);
            }
            Cmd::Country(c) => {
                if self.up {
                    a.push(Action::Country(c.clone()));
                }
                self.country = Some(c);
            }
            Cmd::Off => {
                self.leave(a);
                self.stop(a);
                self.end_client_only(a);
                self.halted = true; // the helper exits: nothing starts again meanwhile
                a.push(Action::Exit);
            }
        }
    }

    /// The maintainer picked `s`: it is the target, a wrong-passphrase mark and the backoff cleared.
    fn choose(&mut self, s: Saved, now: Instant, a: &mut Vec<Action>) {
        self.moved = false; // one live move a press
        if self.joined() && self.target.as_ref().is_some_and(|t| t.saved.ssid != s.ssid) {
            self.leave(a);
        }
        let same = self.target.as_ref().is_some_and(|t| t.saved == s) && self.joined();
        if !same {
            self.leave(a);
            if self.target.as_ref().is_some_and(|t| t.saved.ssid != s.ssid) {
                self.end_client_only(a);
            }
            self.target = Some(Target { saved: s, freq: None });
            (self.backoff, self.rejoin_at, self.misses) = (BACKOFF, None, 0);
            if self.up {
                self.phase = Phase::Scanning;
                if !self.inputs.session {
                    self.scan_now(now, a);
                }
            }
        }
        self.decide(now, a);
    }

    /// Where the client interface should be, and if it isn't there: the old one stopped, the new one made, its
    /// firewall loaded, wpa_supplicant started (the helper answers with Started).
    fn ensure_iface(&mut self, now: Instant, a: &mut Vec<Action>) {
        if self.halted {
            return;
        }
        let hotspot = self.inputs.hotspot;
        let want = match (self.usb.as_deref(), hotspot) {
            (None, Hotspot::Starting) => None,
            // pre2: while the hotspot moves, nothing of the client exists beside it.
            (None, _) if self.moving.is_some() => None,
            (usb, h) => policy::client_iface(usb, self.builtin && !self.dev, h),
        };
        self.inputs.usb = self.usb.is_some();
        if want == self.iface {
            if want.is_none() {
                self.idle_phase();
            }
            self.decide(now, a);
            return;
        }
        self.leave(a);
        self.stop(a);
        if self.restart_at.is_some() {
            return; // backing off: the timer starts it
        }
        match want {
            Some(i) => {
                if i == policy::BESIDE_AP {
                    a.push(Action::MakeIface(i.clone()));
                }
                a.push(Action::Firewall(i.clone()));
                a.push(Action::StartSupplicant(i.clone()));
                self.iface = Some(i);
                self.phase = Phase::Starting;
            }
            None => self.idle_phase(),
        }
    }

    fn idle_phase(&mut self) {
        if self.usb.is_none() && self.inputs.hotspot == Hotspot::Starting && self.builtin && !self.dev {
            (self.phase, self.why) = (Phase::Waiting, Some(Why::HotspotStarting));
        } else if self.iface.is_none() {
            self.phase = Phase::NoRadio;
        }
    }

    /// wpa_supplicant and the interface gone (a Started or SupplicantGone comes before any reuse).
    fn stop(&mut self, a: &mut Vec<Action>) {
        if let Some(i) = self.iface.take() {
            a.push(Action::Dhcp(None));
            a.push(Action::StopSupplicant);
            if i == policy::BESIDE_AP {
                a.push(Action::DropIface(i));
            }
        }
        (self.up, self.lease, self.signal, self.poll_at) = (false, None, None, None);
    }

    fn failed(&mut self, f: Fail, now: Instant, a: &mut Vec<Action>) {
        self.fails += 1;
        let wait = (BACKOFF * 2u32.saturating_pow(self.fails.min(6) - 1)).min(BACKOFF_MAX);
        self.restart_at = Some(now + wait);
        self.stop(a);
        (self.phase, self.fail) = (Phase::Failed, Some(f));
        // pre2: the interface beside the hotspot a few times (EBUSY while the AP settles), then never again this boot.
        // L2: a random address the chip refuses is as definite: a few tries, then never the chip's own address.
        if matches!(f, Fail::Iface | Fail::Mac) && self.fails >= IFACE_TRIES {
            (self.halted, self.restart_at) = (true, None);
        }
    }

    fn joined(&self) -> bool {
        matches!(self.phase, Phase::Address | Phase::Online) || (self.phase == Phase::Failed && self.fail == Some(Fail::Address))
    }

    /// Leave the network joined or being joined (wpa_supplicant stops trying; the address goes).
    fn leave(&mut self, a: &mut Vec<Action>) {
        if self.up && (self.joined() || self.joining) {
            a.push(Action::Disconnect);
            a.push(Action::Dhcp(None));
        }
        self.joining = false;
        (self.lease, self.signal, self.poll_at, self.moving) = (None, None, None, None);
        if self.fail == Some(Fail::Address) {
            self.fail = None;
        }
    }

    /// f-install: the client-only network is left (another chosen, forgotten, gone, Wi-Fi internet off): the hotspot
    /// back. The client side leaves the built-in radio first (ensure_iface follows the hotspot as it comes up).
    fn end_client_only(&mut self, a: &mut Vec<Action>) {
        if self.client_only.take().is_some() {
            self.moving = None;
            self.stop(a);
            a.push(Action::StartHotspot);
        }
    }

    fn scan_now(&mut self, now: Instant, a: &mut Vec<Action>) {
        a.push(Action::Scan);
        self.scan_at = Some(now + self.scan_gap);
    }

    /// The network to be on, and whether it may be joined now (policy::verdict); joins, moves the hotspot, leaves or
    /// waits accordingly.
    fn decide(&mut self, now: Instant, a: &mut Vec<Action>) {
        if !self.up || self.moving.is_some() || self.rejoin_at.is_some() {
            return;
        }
        if self.target.is_none() {
            // Nothing chosen: the best saved network in range that may be joined now, a move allowed.
            let best = self
                .saved
                .iter()
                .filter(|s| s.sec != crate::Security::Sae || crate::wpa::WPA3)
                .filter_map(|s| {
                    let (f, v) = policy::best(self.scan.iter().filter(|b| b.ssid == s.ssid).map(|b| (b.freq, policy::verdict(b.freq, &self.inputs))))?;
                    let sig = self.scan.iter().filter(|b| b.ssid == s.ssid && b.freq == f).map(|b| b.signal).max()?;
                    matches!(v, Verdict::Join | Verdict::MoveHotspot(_)).then_some((s.clone(), sig))
                })
                .max_by_key(|(_, sig)| *sig);
            match best {
                Some((s, _)) => self.target = Some(Target { saved: s, freq: None }),
                None => {
                    if matches!(self.phase, Phase::Starting | Phase::Waiting | Phase::NotFound) {
                        (self.phase, self.why) = (Phase::Scanning, None);
                    }
                    return;
                }
            }
        }
        let Some(t) = self.target.clone() else { return };
        if self.phase == Phase::WrongKey {
            return; // a definite refusal: only the maintainer's Join or Connect tries again
        }
        let seen: Vec<(u32, Verdict)> = self.scan.iter().filter(|b| b.ssid == t.saved.ssid).map(|b| (b.freq, policy::verdict(b.freq, &self.inputs))).collect();
        // On the network, or joining it: stay while its channel may be kept.
        if self.joined() || self.joining {
            let Some(f) = t.freq else { return }; // the channel comes with the association
            match policy::verdict(f, &self.inputs) {
                Verdict::Join => return,
                Verdict::Not(w) => {
                    self.leave(a);
                    (self.phase, self.why) = (Phase::Waiting, Some(w));
                    return;
                }
                // Only when the network changed channel under us: leave, and the hotspot follows between sessions.
                Verdict::MoveHotspot(_) | Verdict::ClientOnly(_) => self.leave(a),
            }
        }
        let verdict = match policy::best(seen.iter().copied()) {
            Some((f, v)) => {
                // pre2: the hotspot's channel at the next start-up, when it is one the hotspot may use.
                if policy::HOTSPOT_CHANNELS.contains(&f) && self.hint != Some(f) {
                    self.hint = Some(f);
                    a.push(Action::Hint(f));
                }
                v
            }
            None if t.saved.hidden => policy::freq_list(&self.inputs).map_or(Verdict::Join, |f| policy::verdict(f, &self.inputs)),
            None => {
                if self.misses >= MISSES {
                    (self.phase, self.why) = (Phase::NotFound, None);
                    self.end_client_only(a); // f-install: the network is gone: the hotspot back
                } else if self.phase != Phase::NotFound {
                    (self.phase, self.why) = (Phase::Scanning, None);
                }
                return;
            }
        };
        match verdict {
            Verdict::Join => {
                let n = Network { ssid: t.saved.ssid.clone(), sec: t.saved.sec, hidden: t.saved.hidden, secret: t.saved.secret.clone(), freq: policy::freq_list(&self.inputs), mac: None };
                if wpa::join_commands(0, &n).is_none() {
                    (self.phase, self.why) = (Phase::WrongKey, None);
                    return;
                }
                a.push(Action::Join(n));
                (self.phase, self.why, self.joining) = (Phase::Joining, None, true);
                if let Some(t) = self.target.as_mut() {
                    t.freq = None;
                }
            }
            // pre2: one live move a press, and only with the client side gone first: wpa_supplicant stopped and the
            // interface beside the hotspot removed (the Pi's firmware crashed with them kept around a restarting AP).
            Verdict::MoveHotspot(_) if self.moved => (self.phase, self.why) = (Phase::Waiting, Some(Why::NoMove)),
            Verdict::MoveHotspot(f) => {
                self.leave(a);
                self.stop(a);
                a.push(Action::MoveHotspot(f));
                (self.moving, self.moved) = (Some((f, now)), true);
                (self.phase, self.why) = (Phase::Moving, None);
            }
            // f-install: as a move, the client side gone first; then the hotspot stops, and the built-in radio joins.
            Verdict::ClientOnly(_) => {
                self.leave(a);
                self.stop(a);
                a.push(Action::StopHotspot);
                (self.moving, self.client_only) = (Some((0, now)), Some(now));
                (self.phase, self.why) = (Phase::Moving, None);
            }
            Verdict::Not(w) => (self.phase, self.why) = (Phase::Waiting, Some(w)),
        }
    }

    fn event(&mut self, e: Event, now: Instant, a: &mut Vec<Action>) {
        match e {
            Event::Connected => {
                self.joining = false;
                if self.target.is_some() {
                    (self.phase, self.why, self.fail) = (Phase::Address, None, None);
                    a.extend(self.iface.clone().map(|i| Action::Dhcp(Some(i))));
                    a.extend(self.iface.clone().map(Action::PowerSaveOff));
                    self.poll_at = None;
                    self.tick_into(now, a);
                }
            }
            // 15: the 4-way handshake timed out, as a wrong passphrase does when the chip runs it (dev's oneauto-wifi).
            Event::WrongKey | Event::Disconnected { reason: 15, local: false } if self.joining || e == Event::WrongKey => {
                a.push(Action::Disconnect);
                (self.phase, self.why, self.joining) = (Phase::WrongKey, None, false);
            }
            Event::Disconnected { local: false, .. } | Event::AssocReject { .. } | Event::TempDisabled if self.joined() || self.joining =>
            {
                // Dropped or refused for now: wpa_supplicant stops, and this machine rejoins after the backoff.
                self.leave(a);
                self.phase = Phase::Joining;
                self.rejoin_at = Some(now + self.backoff);
                self.backoff = (self.backoff * 2).min(BACKOFF_MAX);
                if let Some(t) = self.target.as_mut() {
                    t.freq = None;
                }
            }
            Event::NotFound if self.joining => {
                self.misses += 1;
                if self.misses >= MISSES {
                    a.push(Action::Disconnect);
                    (self.phase, self.why, self.joining) = (Phase::NotFound, None, false);
                    self.end_client_only(a);
                }
            }
            Event::ScanFailed => self.scan_at = Some(now + self.scan_gap),
            _ => {}
        }
    }

    pub fn status(&self) -> Status {
        let radio = match (&self.usb, self.iface.as_deref(), self.dev) {
            (Some(_), _, _) => Radio::Usb,
            (None, Some(policy::BESIDE_AP), _) => Radio::BesideAp,
            (None, Some(_), _) => Radio::Builtin,
            (None, None, true) => Radio::Dev,
            (None, None, false) if self.builtin => Radio::BesideAp,
            _ => Radio::None,
        };
        let mut nets: Vec<Net> = Vec::new();
        // pre2 (the maintainer's ruling): only 5 GHz networks are shown.
        for b in self.scan.iter().filter(|b| policy::band(b.freq) == policy::Band::G5) {
            let v = policy::verdict(b.freq, &self.inputs);
            let bit = match policy::band(b.freq) {
                policy::Band::G24 => 1,
                policy::Band::G5 => 2,
                policy::Band::G6 => 4,
                policy::Band::Other => 0,
            };
            let saved = self.saved.iter().any(|s| s.ssid == b.ssid);
            match nets.iter_mut().find(|n| n.ssid == b.ssid) {
                Some(n) => {
                    n.bands |= bit;
                    let better = policy::best([(b.freq, v), (n.freq, n.verdict)]) == Some((b.freq, v)) && (v != n.verdict || Some(b.signal) > n.signal);
                    if better {
                        (n.freq, n.verdict, n.signal) = (b.freq, v, Some(b.signal));
                    }
                }
                None => nets.push(Net { ssid: b.ssid.clone(), freq: b.freq, bands: bit, signal: Some(b.signal), sec: b.sec, saved, verdict: v }),
            }
        }
        nets.sort_by_key(|n| std::cmp::Reverse(n.signal));
        for s in &self.saved {
            if !nets.iter().any(|n| n.ssid == s.ssid) {
                nets.push(Net { ssid: s.ssid.clone(), freq: 0, bands: 0, signal: None, sec: Some(s.sec), saved: true, verdict: Verdict::Join });
            }
        }
        nets.truncate(crate::proto::NETS_MAX);
        Status {
            radio,
            phase: self.phase,
            why: if self.phase == Phase::Waiting { self.why } else { None },
            fail: if self.phase == Phase::Failed { self.fail } else { None },
            ssid: self.target.as_ref().map(|t| t.saved.ssid.clone()),
            ip: self.lease.as_ref().filter(|_| self.joined()).map(|l| (l.ip, l.prefix)),
            signal: self.signal.filter(|_| self.joined()),
            freq: self.target.as_ref().and_then(|t| t.freq).filter(|_| self.joined()),
            time: self.time,
            client_only: self.client_only.is_some(),
            nets,
        }
    }
}
