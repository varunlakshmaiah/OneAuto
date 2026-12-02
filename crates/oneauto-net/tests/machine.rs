// SPDX-License-Identifier: GPL-3.0-or-later
//! The helper's state machine against a fake wpa_supplicant and a fake world of networks: scan, join, a wrong
//! passphrase, a drop and the rejoin's backoff, the hotspot-priority policy in each band and channel case, a USB
//! adapter coming and going, wpa_supplicant dying, Forget and Off. The fake carries the machine's actions out as the
//! helper would and answers with the events wpa_supplicant, udhcpc, root's move and SNTP would send.

use std::collections::VecDeque;
use std::net::Ipv4Addr;
use std::time::{Duration, Instant};

use oneauto_net::Secret;
use oneauto_net::Security;
use oneauto_net::dhcp::Lease;
use oneauto_net::machine::{Action, BACKOFF, BACKOFF_MAX, Input, Machine};
use oneauto_net::policy::{Hotspot, HOTSPOT_CHANNELS, Verdict, Why};
use oneauto_net::proto::{Cmd, Fail, Phase, Radio};
use oneauto_net::store::Saved;
use oneauto_net::wpa::{Bss, Event, Network};

struct Air {
    ssid: &'static str,
    freq: u32,
    pass: Option<&'static str>,
}

struct World {
    m: Machine,
    now: Instant,
    air: Vec<Air>,
    /// Every action, in order.
    done: Vec<Action>,
    queue: VecDeque<Input>,
    /// Root's move answers (false: nobody listens).
    move_ok: bool,
    session: bool,
    /// The hotspot's frequency as root has it.
    hotspot: Option<u32>,
    /// What the fake supplicant is joined to.
    on: Option<Network>,
    saved: Vec<Saved>,
    supplicant_dies: bool,
    /// Joins sent go unanswered (a network that never takes us back).
    mute: bool,
    /// pre2: the interface beside the hotspot can't be added (brcmfmac's EBUSY).
    iface_busy: bool,
}

impl World {
    fn new(air: Vec<Air>) -> World {
        World { m: Machine::new(Vec::new()), now: Instant::now(), air, done: Vec::new(), queue: VecDeque::new(), move_ok: true, session: false, hotspot: None, on: None, saved: Vec::new(), supplicant_dies: false, mute: false, iface_busy: false }
    }

    fn feed(&mut self, i: Input) {
        self.queue.push_back(i);
        let mut n = 0;
        while let Some(i) = self.queue.pop_front() {
            let acts = self.m.on(i, self.now);
            self.carry_out(acts);
            n += 1;
            assert!(n < 500, "inputs and actions loop");
        }
    }

    fn tick(&mut self, secs: u64) {
        for _ in 0..secs {
            self.now += Duration::from_secs(1);
            let acts = self.m.tick(self.now);
            self.carry_out(acts);
            let q: Vec<Input> = self.queue.drain(..).collect();
            for i in q {
                self.feed(i);
            }
        }
    }

    fn bss(&self) -> Vec<Bss> {
        self.air.iter().map(|a| Bss { ssid: a.ssid.as_bytes().to_vec(), freq: a.freq, signal: -50, sec: Some(if a.pass.is_some() { Security::Psk } else { Security::Open }) }).collect()
    }

    fn carry_out(&mut self, acts: Vec<Action>) {
        let mut failed = false; // as the helper: a start that failed skips the rest of its sequence
        for a in acts {
            self.done.push(a.clone());
            match a {
                Action::Firewall(_) | Action::StartSupplicant(_) if failed => {}
                Action::MakeIface(_) if self.iface_busy => {
                    failed = true;
                    self.queue.push_back(Input::Started(Err(Fail::Iface)));
                }
                Action::StartSupplicant(_) => self.queue.push_back(if self.supplicant_dies { Input::Started(Err(Fail::Supplicant)) } else { Input::Started(Ok(())) }),
                Action::Scan => self.queue.push_back(Input::Scan(self.bss())),
                Action::Join(_) if self.mute => {}
                Action::Join(n) => {
                    let air = self.air.iter().find(|a| a.ssid.as_bytes() == n.ssid.as_slice());
                    let allowed = |f: u32| n.freq.is_none_or(|l| l == f);
                    match air {
                        Some(a) if allowed(a.freq) => {
                            let right = match (a.pass, &n.secret) {
                                (None, None) => true,
                                (Some(p), Some(s)) => s.expose() == p,
                                _ => false,
                            };
                            if right {
                                self.on = Some(n.clone());
                                self.queue.push_back(Input::Wpa(Event::Connected));
                                self.queue.push_back(Input::Signal(Some(-50), Some(a.freq)));
                            } else {
                                self.queue.push_back(Input::Wpa(Event::WrongKey));
                            }
                        }
                        _ => self.queue.push_back(Input::Wpa(Event::NotFound)),
                    }
                }
                Action::Disconnect => self.on = None,
                Action::Dhcp(Some(_)) => {
                    self.queue.push_back(Input::Lease(Some(Lease { ip: Ipv4Addr::new(192, 168, 1, 23), prefix: 24, router: Ipv4Addr::new(192, 168, 1, 1), dns: vec![Ipv4Addr::new(192, 168, 1, 1)], lease_s: 3600 })))
                }
                Action::Sntp => self.queue.push_back(Input::Time(true)),
                Action::MoveHotspot(f) => {
                    if self.move_ok && !self.session {
                        self.hotspot = Some(f);
                        self.queue.push_back(Input::Hotspot(Hotspot::Up(f)));
                    } else {
                        self.queue.push_back(Input::MoveFailed);
                    }
                }
                Action::StopHotspot => {
                    if self.move_ok && !self.session {
                        self.hotspot = None;
                        self.queue.push_back(Input::Hotspot(Hotspot::None));
                    } else {
                        self.queue.push_back(Input::MoveFailed);
                    }
                }
                Action::StartHotspot => {
                    self.hotspot = Some(5180);
                    self.queue.push_back(Input::Hotspot(Hotspot::Up(5180)));
                }
                Action::Save(v) => self.saved = v,
                _ => {}
            }
        }
    }

    fn joins(&self) -> Vec<Network> {
        self.done.iter().filter_map(|a| if let Action::Join(n) = a { Some(n.clone()) } else { None }).collect()
    }

    fn phase(&self) -> Phase {
        self.m.status().phase
    }

    /// The built-in radio, the hotspot up on `hotspot` (or none), every hotspot channel allowed, root listening.
    fn start(&mut self, hotspot: Option<u32>) {
        self.hotspot = hotspot;
        self.feed(Input::Allowed(HOTSPOT_CHANNELS.to_vec()));
        self.feed(Input::CanMove(true));
        self.feed(Input::Hotspot(hotspot.map_or(Hotspot::None, Hotspot::Up)));
        self.feed(Input::Radios { builtin: true, usb: None, dev: false });
    }

    fn join(&mut self, ssid: &str, pass: Option<&str>) {
        let sec = if pass.is_some() { Security::Psk } else { Security::Open };
        self.feed(Input::Cmd(Cmd::Join { ssid: ssid.as_bytes().to_vec(), sec, hidden: false, secret: pass.and_then(Secret::new) }));
    }
}

fn air(ssid: &'static str, freq: u32, pass: Option<&'static str>) -> Air {
    Air { ssid, freq, pass }
}

#[test]
fn scan_and_join_a_wpa2_network() {
    let mut w = World::new(vec![air("Home", 5200, Some("correct horse")), air("Cafe", 5180, None)]);
    w.start(None);
    assert!(w.done.contains(&Action::Firewall("wlan0".into())), "firewall before the supplicant: {:?}", w.done);
    let fw = w.done.iter().position(|a| *a == Action::Firewall("wlan0".into())).unwrap();
    let sup = w.done.iter().position(|a| *a == Action::StartSupplicant("wlan0".into())).unwrap();
    assert!(fw < sup);
    assert_eq!(w.m.status().radio, Radio::Builtin);
    assert_eq!(w.m.status().nets.len(), 2, "both listed");
    w.join("Home", Some("correct horse"));
    assert_eq!(w.phase(), Phase::Online);
    let s = w.m.status();
    assert_eq!((s.ip, s.ssid.as_deref(), s.freq, s.time), (Some((Ipv4Addr::new(192, 168, 1, 23), 24)), Some(&b"Home"[..]), Some(5200), true));
    assert_eq!(w.joins().last().unwrap().freq, None, "no hotspot: any channel");
    assert_eq!(w.saved.len(), 1);
    assert!(s.nets.iter().any(|n| n.ssid == b"Home" && n.saved));
    assert!(w.done.contains(&Action::PowerSaveOff("wlan0".into())));
}

#[test]
fn a_wrong_passphrase_is_said_and_not_retried() {
    let mut w = World::new(vec![air("Home", 2437, Some("correct horse"))]);
    w.start(None);
    w.join("Home", Some("wrong horse!"));
    assert_eq!(w.phase(), Phase::WrongKey);
    let tries = w.joins().len();
    w.tick(300);
    assert_eq!(w.joins().len(), tries, "a definite refusal ends the retries");
    assert_eq!(w.phase(), Phase::WrongKey);
    w.join("Home", Some("correct horse"));
    assert_eq!(w.phase(), Phase::Online, "typed again: joins");
}

#[test]
fn a_drop_rejoins_with_a_growing_backoff() {
    let mut w = World::new(vec![air("Home", 2437, None)]);
    w.start(None);
    w.join("Home", None);
    assert_eq!(w.phase(), Phase::Online);
    // The network drops us, again and again: each rejoin waits twice as long, up to BACKOFF_MAX.
    let mut gaps = Vec::new();
    w.mute = true; // each rejoin goes unanswered, then drops: the backoff keeps growing
    for _ in 0..8 {
        let before = w.joins().len();
        w.feed(Input::Wpa(Event::Disconnected { reason: 4, local: false }));
        assert_eq!(w.phase(), Phase::Joining);
        assert!(w.m.status().ip.is_none(), "the address goes with the link");
        let mut waited = 0;
        while w.joins().len() == before {
            w.tick(1);
            waited += 1;
            assert!(waited <= BACKOFF_MAX.as_secs() + 1, "never rejoined");
        }
        gaps.push(waited);
    }
    w.mute = false;
    assert_eq!(gaps[..6], [2, 4, 8, 16, 32, 60], "{gaps:?}");
    assert!(gaps.iter().all(|&g| g <= BACKOFF_MAX.as_secs()));
    // A good lease resets it.
    w.feed(Input::Wpa(Event::Connected));
    w.feed(Input::Lease(Some(Lease { ip: Ipv4Addr::new(10, 0, 0, 2), prefix: 24, router: Ipv4Addr::new(10, 0, 0, 1), dns: vec![Ipv4Addr::new(10, 0, 0, 1)], lease_s: 60 })));
    let before = w.joins().len();
    w.feed(Input::Wpa(Event::Disconnected { reason: 4, local: false }));
    w.tick(BACKOFF.as_secs());
    assert_eq!(w.joins().len(), before + 1, "back to the first step");
}

#[test]
fn hotspot_up_same_channel_joins_beside_it() {
    let mut w = World::new(vec![air("Home", 5180, Some("password1"))]);
    w.start(Some(5180));
    assert!(w.done.contains(&Action::MakeIface("wlcli0".into())), "{:?}", w.done);
    assert_eq!(w.m.status().radio, Radio::BesideAp);
    w.join("Home", Some("password1"));
    assert_eq!(w.phase(), Phase::Online);
    assert_eq!(w.joins().last().unwrap().freq, Some(5180), "pinned to the hotspot's channel");
    // A session starts: the shared channel stays.
    w.feed(Input::Cmd(Cmd::Session(true)));
    assert_eq!(w.phase(), Phase::Online);
    assert!(!w.done.iter().any(|a| matches!(a, Action::MoveHotspot(_))));
}

#[test]
fn hotspot_follows_to_a_shareable_channel_between_sessions() {
    let mut w = World::new(vec![air("Home", 5745, Some("password1"))]);
    w.start(Some(5180));
    w.join("Home", Some("password1"));
    assert!(w.done.contains(&Action::MoveHotspot(5745)));
    assert_eq!(w.phase(), Phase::Online);
    assert_eq!(w.joins().last().unwrap().freq, Some(5745), "joined after the move, on the new channel");
}

#[test]
fn a_session_pauses_a_join_that_needs_a_move_and_it_resumes_after() {
    let mut w = World::new(vec![air("Home", 5745, Some("password1"))]);
    w.start(Some(5180));
    w.feed(Input::Cmd(Cmd::Session(true)));
    w.session = true;
    w.join("Home", Some("password1"));
    let s = w.m.status();
    assert_eq!((s.phase, s.why), (Phase::Waiting, Some(Why::Session)));
    assert!(!w.done.iter().any(|a| matches!(a, Action::MoveHotspot(_))), "never move a live session");
    assert!(w.joins().is_empty());
    assert!(s.nets.iter().any(|n| n.verdict == Verdict::Not(Why::Session)));
    w.tick(120);
    w.session = false;
    w.feed(Input::Cmd(Cmd::Session(false)));
    assert_eq!(w.phase(), Phase::Online, "resumes when the session ends");
    assert!(w.done.contains(&Action::MoveHotspot(5745)));
}

#[test]
fn no_scans_during_a_session() {
    let mut w = World::new(vec![air("Home", 5745, Some("password1"))]);
    w.start(Some(5180));
    w.feed(Input::Cmd(Cmd::Session(true)));
    let scans = w.done.iter().filter(|a| **a == Action::Scan).count();
    w.tick(300);
    w.feed(Input::Cmd(Cmd::Scan));
    assert_eq!(w.done.iter().filter(|a| **a == Action::Scan).count(), scans, "a scan leaves the hotspot's channel");
}

#[test]
fn unshareable_networks_wait_with_the_reason() {
    for (freq, why) in [(2437, Why::Band24), (5500, Why::Channel), (5975, Why::Band6)] {
        let mut w = World::new(vec![air("Far", freq, None)]);
        w.start(Some(5180));
        w.feed(Input::CanMove(false)); // f-install: no root to stop the hotspot for 5500 either
        w.join("Far", None);
        let s = w.m.status();
        assert_eq!((s.phase, s.why), (Phase::Waiting, Some(why)), "{freq}");
        assert!(w.joins().is_empty(), "{freq}");
        w.tick(200);
        assert!(w.joins().is_empty(), "{freq}: still not");
    }
}

/// A dual-band network whose 5 GHz is on a radar channel, beside the hotspot on channel 36: one reason, its 5 GHz
/// radio's (pre2: only 5 GHz is used and listed), the same in the status and in its row whatever order the scan lists
/// its two radios in (on the Pi the status said "channel" and the row "band24").
#[test]
fn a_dual_band_network_has_one_reason() {
    for order in [[5500, 2437], [2437, 5500]] {
        let mut w = World::new(order.iter().map(|&f| air("Home", f, None)).collect());
        w.start(Some(5180));
        w.feed(Input::CanMove(false)); // f-install: no client-only mode without root's stop
        w.join("Home", None);
        let s = w.m.status();
        assert_eq!((s.phase, s.why), (Phase::Waiting, Some(Why::Channel)), "{order:?}");
        assert_eq!((s.nets[0].verdict, s.nets[0].bands), (Verdict::Not(Why::Channel), 2), "{order:?}");
    }
}

#[test]
fn a_move_nobody_takes_waits() {
    let mut w = World::new(vec![air("Home", 5745, None)]);
    w.start(Some(5180));
    w.move_ok = false;
    w.join("Home", None);
    let s = w.m.status();
    assert_eq!((s.phase, s.why), (Phase::Waiting, Some(Why::NoMove)));
    assert!(w.joins().is_empty());
}

#[test]
fn a_usb_adapter_takes_the_client_and_gives_it_back() {
    let mut w = World::new(vec![air("Home", 2437, None)]);
    w.start(Some(5180));
    w.join("Home", None);
    assert_eq!(w.m.status().why, Some(Why::Band24));
    w.feed(Input::Radios { builtin: true, usb: Some("wlx00c0ca000001".into()), dev: false });
    assert!(w.done.contains(&Action::DropIface("wlcli0".into())));
    assert!(w.done.contains(&Action::Firewall("wlx00c0ca000001".into())));
    assert_eq!(w.m.status().radio, Radio::Usb);
    assert_eq!(w.phase(), Phase::Online, "any band on the adapter");
    assert_eq!(w.joins().last().unwrap().freq, None);
    // Unplugged: back beside the hotspot, where 2.4 GHz waits.
    w.feed(Input::Radios { builtin: true, usb: None, dev: false });
    assert_eq!(w.done.iter().filter(|a| **a == Action::MakeIface("wlcli0".into())).count(), 2);
    let s = w.m.status();
    assert_eq!((s.radio, s.phase, s.why), (Radio::BesideAp, Phase::Waiting, Some(Why::Band24)));
}

#[test]
fn a_starting_hotspot_holds_the_built_in_radio() {
    let mut w = World::new(vec![air("Home", 5180, None)]);
    w.feed(Input::Hotspot(Hotspot::Starting));
    w.feed(Input::Radios { builtin: true, usb: None, dev: false });
    assert!(!w.done.iter().any(|a| matches!(a, Action::StartSupplicant(_))), "{:?}", w.done);
    assert_eq!(w.m.status().why, Some(Why::HotspotStarting));
    w.feed(Input::Allowed(HOTSPOT_CHANNELS.to_vec()));
    w.feed(Input::Hotspot(Hotspot::Up(5180)));
    assert!(w.done.contains(&Action::StartSupplicant("wlcli0".into())));
}

#[test]
fn wpa_supplicant_dying_restarts_with_a_backoff() {
    let mut w = World::new(vec![]);
    w.supplicant_dies = true;
    w.start(None);
    assert_eq!(w.m.status().fail, Some(Fail::Supplicant));
    let starts = |w: &World| w.done.iter().filter(|a| matches!(a, Action::StartSupplicant(_))).count();
    let mut at = Vec::new();
    let mut last = starts(&w);
    for s in 1..=400u64 {
        w.tick(1);
        if starts(&w) > last {
            at.push(s);
            last = starts(&w);
        }
    }
    let gaps: Vec<u64> = std::iter::once(at[0]).chain(at.windows(2).map(|p| p[1] - p[0])).collect();
    assert_eq!(gaps[..6], [2, 4, 8, 16, 32, 64.min(BACKOFF_MAX.as_secs())], "{gaps:?}");
    assert!(gaps.iter().all(|&g| g <= BACKOFF_MAX.as_secs()));
    w.supplicant_dies = false;
    w.tick(61);
    assert_eq!(w.phase(), Phase::Scanning, "up again");
}

#[test]
fn the_interface_beside_the_hotspot_failing_is_said() {
    let mut w = World::new(vec![]);
    w.start(Some(5180));
    w.feed(Input::Started(Err(Fail::Iface)));
    assert_eq!(w.m.status().fail, Some(Fail::Iface));
}

#[test]
fn forget_leaves_and_off_stops_everything() {
    let mut w = World::new(vec![air("Home", 5180, None), air("Other", 5180, None)]);
    w.start(Some(5180));
    w.join("Home", None);
    w.join("Other", None);
    assert_eq!(w.m.status().ssid.as_deref(), Some(&b"Other"[..]));
    assert_eq!(w.saved.len(), 2);
    w.feed(Input::Cmd(Cmd::Forget(b"Other".to_vec())));
    assert_eq!(w.saved.len(), 1);
    // Forgotten: Home, still saved, is joined in its place.
    assert_eq!(w.m.status().ssid.as_deref(), Some(&b"Home"[..]));
    w.feed(Input::Cmd(Cmd::Off));
    let tail: Vec<&Action> = w.done.iter().rev().take(5).collect();
    assert_eq!(*tail[0], Action::Exit);
    assert!(tail.contains(&&Action::StopSupplicant) && tail.contains(&&Action::DropIface("wlcli0".into())), "{tail:?}");
}

#[test]
fn a_saved_network_in_range_is_joined_by_itself() {
    let mut w = World::new(vec![air("Home", 2437, None)]);
    w.m = Machine::new(vec![Saved { ssid: b"Home".to_vec(), sec: Security::Open, hidden: false, secret: None }]);
    w.start(None);
    assert_eq!(w.phase(), Phase::Online);
}

#[test]
fn a_refused_lease_is_said() {
    let mut w = World::new(vec![air("Home", 2437, None)]);
    w.start(None);
    w.join("Home", None);
    w.feed(Input::LeaseRefused);
    let s = w.m.status();
    assert_eq!((s.phase, s.fail, s.ip), (Phase::Failed, Some(Fail::Address), None));
}

/// The position of the first action matching `f` at or after `from`.
fn at(w: &World, from: usize, f: impl Fn(&Action) -> bool) -> Option<usize> {
    w.done.iter().skip(from).position(f).map(|i| i + from)
}

/// pre2 (the Pi: wpa_supplicant started on the AP's own wlan0, then the firmware crashed): told of the radios before the
/// hotspot, the machine waits; the client goes beside the hotspot, never on wlan0.
#[test]
fn never_a_client_on_the_hotspots_interface() {
    let mut m = Machine::new(Vec::new());
    let now = Instant::now();
    let mut acts = m.on(Input::Radios { builtin: true, usb: None, dev: false }, now);
    assert!(acts.is_empty(), "nothing before the hotspot is known: {acts:?}");
    acts.extend(m.on(Input::Hotspot(Hotspot::Up(5180)), now));
    assert!(!acts.contains(&Action::StartSupplicant("wlan0".into())), "{acts:?}");
    assert!(acts.contains(&Action::MakeIface("wlcli0".into())) && acts.contains(&Action::StartSupplicant("wlcli0".into())));
}

/// pre2: the router's channel wins, in one strict order: the client side gone (wpa_supplicant stopped, wlcli0 removed),
/// then the move; the client again only once the hotspot is up on the new channel; then the join on that channel only.
/// The chosen network's channel is kept for the next start-up (the hint).
#[test]
fn a_move_stops_the_client_first_and_adds_it_back_after() {
    let mut w = World::new(vec![air("Home", 5745, None)]);
    w.start(Some(5180));
    w.join("Home", None);
    let mv = at(&w, 0, |a| *a == Action::MoveHotspot(5745)).expect("a move");
    let stop = at(&w, 0, |a| *a == Action::StopSupplicant).unwrap();
    let drop = at(&w, 0, |a| *a == Action::DropIface("wlcli0".into())).unwrap();
    assert!(stop < mv && drop < mv, "the client side goes first: {:?}", w.done);
    let make = at(&w, mv, |a| *a == Action::MakeIface("wlcli0".into())).expect("the client again after");
    assert!(at(&w, mv, |a| matches!(a, Action::Join(n) if n.freq == Some(5745))).is_some_and(|j| j > make));
    assert!(w.done.contains(&Action::Hint(5745)));
    assert_eq!(w.phase(), Phase::Online);
    assert_eq!(w.done.iter().filter(|a| matches!(a, Action::MoveHotspot(_))).count(), 1);
}

/// pre2: one live move a press: a move nobody takes ends with the client back where the hotspot is and the network
/// waiting for a restart (the hint starts the hotspot on its channel then); never a second try until the maintainer asks.
#[test]
fn one_live_move_a_press() {
    let mut w = World::new(vec![air("Home", 5745, None)]);
    w.start(Some(5180));
    w.move_ok = false;
    w.join("Home", None);
    w.tick(300);
    assert_eq!(w.done.iter().filter(|a| matches!(a, Action::MoveHotspot(_))).count(), 1, "{:?}", w.done);
    let s = w.m.status();
    assert_eq!((s.phase, s.why), (Phase::Waiting, Some(Why::NoMove)));
    assert!(w.done.last().is_some() && w.m.iface() == Some("wlcli0"), "the client is back beside the hotspot");
    (w.move_ok, w.saved) = (true, w.saved.clone());
    w.feed(Input::CanMove(true)); // root's move request back (the helper looks every second)
    w.feed(Input::Cmd(Cmd::Connect(b"Home".to_vec())));
    w.tick(5);
    assert_eq!(w.done.iter().filter(|a| matches!(a, Action::MoveHotspot(_))).count(), 2, "the maintainer's Connect tries once more");
}

/// pre2: the interface beside the hotspot (EBUSY while the AP settles) is tried three times with a backoff, then never
/// again this boot: no loop.
#[test]
fn a_busy_interface_is_tried_three_times() {
    let mut w = World::new(vec![air("Home", 5180, None)]);
    w.iface_busy = true;
    w.start(Some(5180));
    w.tick(600);
    assert_eq!(w.done.iter().filter(|a| matches!(a, Action::MakeIface(_))).count(), 3);
    assert_eq!((w.phase(), w.m.status().fail), (Phase::Failed, Some(Fail::Iface)));
}

/// pre2: the client's interface vanished (the radio's firmware restarted): stopped for this boot, whatever comes next.
#[test]
fn a_lost_radio_stops_for_the_boot() {
    let mut w = World::new(vec![air("Home", 5180, None)]);
    w.start(Some(5180));
    w.join("Home", None);
    assert_eq!(w.phase(), Phase::Online);
    w.feed(Input::RadioLost);
    let n = w.done.len();
    w.feed(Input::Hotspot(Hotspot::Up(5180)));
    w.feed(Input::Radios { builtin: true, usb: None, dev: false });
    w.tick(600);
    assert!(!w.done[n..].iter().any(|a| matches!(a, Action::MakeIface(_) | Action::StartSupplicant(_))), "{:?}", &w.done[n..]);
    assert_eq!((w.phase(), w.m.status().fail), (Phase::Failed, Some(Fail::Radio)));
}

/// pre2 (the maintainer's ruling): only 5 GHz networks are listed; a dual-band one once, as its 5 GHz radio.
#[test]
fn only_5_ghz_networks_are_listed() {
    let mut w = World::new(vec![air("Cafe", 2437, None), air("Home", 2412, None), air("Home", 5180, None)]);
    w.start(Some(5180));
    w.feed(Input::Cmd(Cmd::Scan));
    let nets = w.m.status().nets;
    assert_eq!(nets.iter().map(|n| (n.ssid.clone(), n.freq)).collect::<Vec<_>>(), [(b"Home".to_vec(), 5180)]);
}

/// f-install (the maintainer's ruling, "the router wins"): a network on a radar or forbidden channel is joined in
/// client-only mode: the client side leaves the hotspot's radio, root stops the hotspot, the built-in radio joins; the
/// status says so (wireless Android Auto is paused). Leaving it (another network, Forget, Off) brings the hotspot back.
#[test]
fn a_radar_channel_network_is_joined_client_only_and_the_hotspot_comes_back_after() {
    let mut w = World::new(vec![air("Home", 5500, None), air("Cafe", 5180, None)]);
    w.start(Some(5180));
    w.join("Home", None);
    let stop = w.done.iter().position(|a| *a == Action::StopHotspot).expect("the hotspot stopped");
    let drop = w.done.iter().position(|a| *a == Action::DropIface("wlcli0".into())).expect("the client side beside it removed");
    assert!(drop < stop, "the client side gone first");
    assert_eq!(w.phase(), Phase::Online);
    let s = w.m.status();
    assert!(s.client_only && s.radio == Radio::Builtin && s.freq == Some(5500), "{s:?}");
    assert_eq!(w.joins().last().unwrap().freq, None, "no hotspot: any channel");
    assert!(oneauto_net::proto::Status::parse(&s.render()).unwrap().client_only, "said to OneAuto");
    // Another network: the client-only one left, the hotspot back, the client beside it again.
    w.join("Cafe", None);
    assert!(w.done.contains(&Action::StartHotspot));
    assert_eq!(w.phase(), Phase::Online);
    let s = w.m.status();
    assert!(!s.client_only && s.radio == Radio::BesideAp && s.freq == Some(5180), "{s:?}");
    // Forget and Off bring it back too.
    for leave in [Cmd::Forget(b"Home".to_vec()), Cmd::Off] {
        let mut w = World::new(vec![air("Home", 5500, None)]);
        w.start(Some(5180));
        w.join("Home", None);
        assert!(w.m.status().client_only);
        w.feed(Input::Cmd(leave.clone()));
        assert!(w.done.contains(&Action::StartHotspot), "{leave:?}");
        assert!(!w.m.status().client_only);
    }
    // Root not answering: the client stays beside the hotspot, waiting, and the hotspot is asked back.
    let mut w = World::new(vec![air("Home", 5500, None)]);
    w.start(Some(5180));
    w.move_ok = false;
    w.join("Home", None);
    assert!(!w.m.status().client_only);
}
