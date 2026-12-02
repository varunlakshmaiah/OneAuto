// SPDX-License-Identifier: GPL-3.0-or-later
//! N-1: the model behind Settings › Phone and wireless › Network (docs/design/network-design.md §4): the Wi-Fi internet
//! switch and country, the status line (the network, its address and signal, whether the internet answers, or why
//! internet is paused), the scanned networks as rows, and the panels a row opens. Pure: strings and numbers from the
//! helper's status (oneauto::net::NetView); mod.rs puts them on screen. Tier 2, with the shell: nothing of Wi-Fi runs
//! for it.

use oneauto_net::policy::{Verdict, Why};
use oneauto_net::proto::{Cmd, Fail, Net, Phase, Radio, Status};
use oneauto_net::{Security, display_name};

use super::app::NetRow;
use crate::net::NetView;

/// What covers the page.
#[derive(Clone, Debug, PartialEq)]
pub enum Panel {
    /// A hidden network's name is being typed.
    Name,
    /// A hidden network's name typed: how is it secured?
    Kind(Vec<u8>),
    /// The passphrase of this network is being typed (the keyboard is up).
    Join { ssid: Vec<u8>, sec: Security, hidden: bool },
    /// A saved network: Connect, Forget.
    Saved(Vec<u8>),
}

/// The longest passphrase and name the keyboard takes (WPA: 63 characters, or 64 hex digits; 802.11: 32 bytes).
pub const PASS_MAX: usize = 64;
pub const NAME_MAX: usize = oneauto_net::SSID_MAX;

/// Signal bars, 0 to 4; -1 for none (a saved network not in range).
pub fn bars(signal: Option<i32>) -> i32 {
    match signal {
        None => -1,
        Some(s) if s >= -55 => 4,
        Some(s) if s >= -65 => 3,
        Some(s) if s >= -75 => 2,
        Some(s) if s >= -85 => 1,
        Some(_) => 0,
    }
}

fn bands(b: u8) -> &'static str {
    match b {
        1 => "2.4 GHz",
        2 => "5 GHz",
        3 => "2.4 + 5 GHz",
        4 => "6 GHz",
        _ if b & 4 != 0 => "6 GHz and more",
        _ => "",
    }
}

/// Why a network isn't joined now, as its row says it after its band; `both` when it has 5 GHz too (that radio's
/// channel can't be shared either: policy::best puts 2.4 GHz first).
pub fn why_text(w: Why, both: bool) -> &'static str {
    match w {
        Why::Session => "Paused while wireless Android Auto runs",
        Why::HotspotStarting => "Waiting for the wireless Android Auto hotspot to start",
        Why::Band24 if both => "2.4 GHz can't be used while wireless Android Auto is on, nor its 5 GHz channel: set the router's 5 GHz to channel 36–48",
        Why::Band24 => "Can't be used while wireless Android Auto is on: choose a 5 GHz network",
        Why::Channel => "Its 5 GHz channel can't be shared with wireless Android Auto (radar, or not allowed here): set the router to channel 36–48",
        Why::Band6 => "6 GHz isn't supported: choose a 5 GHz network",
        Why::NoMove => "Restart to use this network: the hotspot starts on its channel",
    }
}

fn joined(st: &Status, ssid: &[u8]) -> bool {
    st.ssid.as_deref() == Some(ssid) && matches!(st.phase, Phase::Address | Phase::Online)
}

/// A network's row.
pub fn row(n: &Net, st: &Status) -> NetRow {
    let ours = st.ssid.as_deref() == Some(n.ssid.as_slice());
    let mut note: Vec<&str> = Vec::new();
    let mut warn = false;
    match n.sec {
        None => {
            note.push("802.1X or WEP: not supported");
            warn = true;
        }
        // The maintainer's decision: WPA3 comes later (a WPA2/WPA3 network joins with WPA2).
        Some(Security::Sae) if !oneauto_net::wpa::WPA3 => {
            if n.saved {
                note.push("Saved");
            }
            note.push("Needs WPA3, not supported yet");
            warn = true;
        }
        _ if ours && st.phase == Phase::WrongKey => {
            note.push("Wrong password: tap to type it again");
            warn = true;
        }
        _ if joined(st, &n.ssid) => note.push(if st.phase == Phase::Online { "Connected" } else { "Connected, getting online" }),
        _ if ours && st.phase == Phase::Joining => note.push("Joining…"),
        _ => {
            if n.saved {
                note.push("Saved");
            }
            if n.freq == 0 {
                note.push("not seen in the last scan");
            } else if let Verdict::Not(w) = n.verdict {
                note.push(why_text(w, n.bands & 2 != 0));
                warn = !w.passes();
            } else if let Verdict::MoveHotspot(_) = n.verdict {
                note.push("the hotspot moves to its channel (wireless Android Auto pauses meanwhile)");
            }
        }
    }
    let band = bands(n.bands);
    let note = if band.is_empty() { note.join(" · ") } else { std::iter::once(band).chain(note).collect::<Vec<_>>().join(" · ") };
    NetRow {
        name: display_name(&n.ssid).into(),
        note: note.into(),
        bars: bars(n.signal),
        lock: n.sec.is_none_or(Security::secured),
        connected: joined(st, &n.ssid),
        warn,
    }
}

/// The rows: the networks (strongest first, saved ones out of range last, as the helper lists them), then the hidden
/// network's entry. None while the helper isn't there.
pub fn rows(v: &NetView) -> Vec<NetRow> {
    let Some(st) = v.status.as_ref().filter(|_| v.on) else { return Vec::new() };
    if matches!(st.radio, Radio::None | Radio::Dev) && st.nets.is_empty() {
        return Vec::new();
    }
    st.nets
        .iter()
        .map(|n| row(n, st))
        .chain(std::iter::once(NetRow { name: "Hidden network…".into(), note: "a 5 GHz network that doesn't show its name · only 5 GHz networks are shown".into(), bars: -1, lock: false, connected: false, warn: false }))
        .collect()
}

/// The page offers Restart: for the switch to take effect (not on at this boot's start), or to finish connecting (pre2:
/// the hotspot then starts on the network's channel, after a move that didn't happen or the radio restarting).
pub fn needs_restart(v: &NetView) -> bool {
    let st = v.status.as_ref().filter(|_| v.on);
    (v.on && v.up && !v.loaded) || st.is_some_and(|s| (s.phase, s.why) == (Phase::Waiting, Some(Why::NoMove)) || matches!(s.fail, Some(Fail::Radio | Fail::Iface | Fail::Mac)))
}

/// The status line, and whether it is a warning.
pub fn line(v: &NetView) -> (String, bool) {
    if !v.on {
        return ("Wi-Fi internet is off: nothing connects anywhere until you switch it on.".into(), false);
    }
    if v.on && v.up && !v.loaded {
        return ("Wi-Fi internet starts at the next start-up. Restart now?".into(), true);
    }
    let Some(st) = &v.status else { return ("Starting Wi-Fi…".into(), false) };
    let name = st.ssid.as_deref().map(display_name).unwrap_or_default();
    let addr = st.ip.map(|(ip, _)| ip.to_string()).unwrap_or_default();
    // The chosen network's row has 5 GHz too.
    let both = st.nets.iter().any(|n| st.ssid.as_deref() == Some(n.ssid.as_slice()) && n.bands & 2 != 0);
    let signal = match bars(st.signal) {
        b if b >= 0 => format!(" · signal {b}/4"),
        _ => String::new(),
    };
    // pre2: OneAuto's own step around a hotspot move first; then "Connecting…" at once after a press, until the helper
    // answers for that network (30 s at most).
    if let Some(step) = &v.step {
        return (step.clone(), false);
    }
    let answered = |s: &oneauto_net::proto::Status, n: &[u8]| s.ssid.as_deref() == Some(n) && !matches!(s.phase, Phase::Starting | Phase::Scanning);
    if let Some((n, at)) = &v.connecting
        && at.elapsed() < std::time::Duration::from_secs(30)
        && !answered(st, n)
    {
        return (format!("Connecting to {}…", display_name(n)), false);
    }
    let not = |why: String| (format!("Not connected: {why}"), true);
    match (st.phase, st.why, st.fail) {
        (_, _, _) if st.radio == Radio::Dev && st.phase == Phase::NoRadio => not("the dev image's wifi.txt has the built-in Wi-Fi".into()),
        (Phase::NoRadio, _, _) => not("no Wi-Fi radio is free for internet".into()),
        (Phase::Starting, _, _) => ("Starting Wi-Fi…".into(), false),
        (Phase::Scanning, _, _) if st.ssid.is_some() => (format!("Looking for {name}…"), false),
        (Phase::Scanning, _, _) => not("choose a network".into()),
        (Phase::Moving, _, _) if st.client_only => (format!("Stopping the hotspot: {name} is on a channel it can't share…"), false),
        (Phase::Moving, _, _) => (format!("Moving the hotspot to {name}'s channel…"), false),
        // f-install (the maintainer's ruling, the router wins): joined with the hotspot stopped; it comes back on leaving.
        (Phase::Address | Phase::Online, _, _) if st.client_only && !addr.is_empty() => (
            format!("Connected to {name} · {addr}{signal} · wireless Android Auto is paused: {name}'s channel (radar, or not allowed here) can't host the hotspot. It comes back when you leave {name}"),
            true,
        ),
        (Phase::Joining, _, _) => (format!("Connecting to {name}…"), false),
        (Phase::Address, _, _) if addr.is_empty() => (format!("Getting an address from {name}…"), false),
        (Phase::Address, _, _) => (format!("Connected to {name} · {addr}{signal} · no internet yet"), false),
        (Phase::Online, _, _) => (format!("Connected to {name} · {addr}{signal} · internet reachable"), false),
        (Phase::WrongKey, _, _) => not(format!("wrong password for {name}")),
        (Phase::NotFound, _, _) => not(format!("{name} wasn't seen in the last scans")),
        // OneAuto pauses wireless Android Auto for the move by itself (display::run, net::pause_step).
        (Phase::Waiting, Some(Why::Session), _) => (format!("Pausing wireless Android Auto to move the hotspot to {name}'s channel…"), false),
        (Phase::Waiting, Some(Why::Band24), _) if !both => not(format!("{name} is a 2.4 GHz network: only 5 GHz networks can be used")),
        (Phase::Waiting, Some(Why::Channel), _) => not(format!(
            "{name} uses a channel the hotspot can't share (radar, or not allowed here). Switch wireless Android Auto off and use the cable, or set the router to channel 36–48 or 149–161"
        )),
        (Phase::Waiting, Some(Why::Band24), _) => not(format!("{name}: its {}", why_text(Why::Band24, true))),
        (Phase::Waiting, Some(w), _) => (format!("{name}: {}", why_text(w, both)), !w.passes()),
        (Phase::Waiting, None, _) => ("Waiting…".into(), false),
        (Phase::Failed, _, Some(Fail::Radio)) => not("the Wi-Fi radio restarted, and the hotspot came first. Restart to finish connecting".into()),
        (Phase::Failed, _, Some(Fail::Iface)) => not("the radio couldn't add the network beside the hotspot. Restart to try again".into()),
        // L2 (security review 0.10.0): never the chip's own address, so nothing scans or joins.
        (Phase::Failed, _, Some(Fail::Mac)) => not("the radio wouldn't take a private (random) address, so Wi-Fi doesn't scan or join with its own. Restart to try again".into()),
        (Phase::Failed, _, Some(Fail::Firewall)) => not("Wi-Fi stays off: its firewall didn't load".into()),
        (Phase::Failed, _, Some(Fail::Address)) => not(format!("{name} gave no usable address")),
        (Phase::Failed, _, Some(Fail::Store)) => ("Networks can't be saved this boot".into(), true),
        (Phase::Failed, _, _) => not("Wi-Fi didn't start; trying again".into()),
    }
}

/// The status bar's internet icon: 0 none (Wi-Fi internet off), 1 on but not online, 2 online.
pub fn icon(v: &NetView) -> i32 {
    match &v.status {
        _ if !v.on => 0,
        // pre2: the globe only when really online (link, address, the internet answered); nothing otherwise.
        Some(st) if st.phase == Phase::Online => 2,
        _ => 0,
    }
}

/// What a tap on row `i` does: a command (an open network joins at once), a panel, or nothing.
#[derive(Clone, Debug, PartialEq)]
pub enum Tap {
    Nothing,
    Send(Cmd),
    Open(Panel),
}

pub fn tap(v: &NetView, i: usize) -> Tap {
    let Some(st) = v.status.as_ref().filter(|_| v.on) else { return Tap::Nothing };
    if i == st.nets.len() {
        return Tap::Open(Panel::Name);
    }
    let Some(n) = st.nets.get(i) else { return Tap::Nothing };
    let ours = st.ssid.as_deref() == Some(n.ssid.as_slice());
    // WPA2/WPA3 networks join with WPA2 (no SAE in this build).
    let wpa2 = |sec: Security| if sec == Security::PskSae && !oneauto_net::wpa::WPA3 { Security::Psk } else { sec };
    match n.sec {
        None => Tap::Nothing,
        Some(_) if n.saved => Tap::Open(Panel::Saved(n.ssid.clone())),
        Some(Security::Sae) if !oneauto_net::wpa::WPA3 => Tap::Nothing,
        Some(sec) if ours && st.phase == Phase::WrongKey => Tap::Open(Panel::Join { ssid: n.ssid.clone(), sec: wpa2(sec), hidden: false }),
        Some(Security::Open) => Tap::Send(Cmd::Join { ssid: n.ssid.clone(), sec: Security::Open, hidden: false, secret: None }),
        Some(sec) => Tap::Open(Panel::Join { ssid: n.ssid.clone(), sec: wpa2(sec), hidden: false }),
    }
}

/// A panel's title and the line under it.
pub fn panel_text(v: &NetView, p: &Panel) -> (String, String) {
    let st = v.status.clone().unwrap_or_default();
    match p {
        Panel::Name => ("Hidden network".into(), "Type its name exactly, then choose how it is secured".into()),
        Panel::Kind(ssid) => (format!("How is {} secured?", display_name(ssid)), "Open, or WPA2 (a WPA2/WPA3 network too). WPA3 only isn't supported yet.".into()),
        Panel::Join { ssid, .. } => (format!("Password for {}", display_name(ssid)), String::new()),
        Panel::Saved(ssid) if joined(&st, ssid) => (display_name(ssid), "Connected. Forget removes its password from this car.".into()),
        Panel::Saved(ssid) if !can_connect(v, ssid) => (display_name(ssid), "Needs WPA3, not supported yet. Forget removes it from this car.".into()),
        Panel::Saved(ssid) => (display_name(ssid), "Saved. Forget removes its password from this car.".into()),
    }
}

/// Whether a saved network's panel offers Connect: not while it is the one joined, nor for WPA3 only (not yet).
pub fn can_connect(v: &NetView, ssid: &[u8]) -> bool {
    let wpa3_only = |st: &Status| st.nets.iter().any(|n| n.ssid == ssid && n.sec == Some(Security::Sae)) && !oneauto_net::wpa::WPA3;
    !v.status.as_ref().is_some_and(|st| joined(st, ssid) || wpa3_only(st))
}

/// A passphrase typed for `p`, as the helper's Join; `None` if it is no WPA passphrase (the keyboard stays up).
pub fn join(p: &Panel, typed: &str) -> Option<Cmd> {
    let Panel::Join { ssid, sec, hidden } = p else { return None };
    let secret = oneauto_net::Secret::new(typed).filter(|s| *sec == Security::Psk || !s.is_raw_key())?;
    if *sec == Security::Sae && !oneauto_net::wpa::WPA3 {
        return None;
    }
    Some(Cmd::Join { ssid: ssid.clone(), sec: *sec, hidden: *hidden, secret: Some(secret) })
}

/// Why a typed passphrase can't be used, for the field's placeholder line.
pub fn pass_hint(p: &Panel, typed: &str) -> &'static str {
    match (p, typed.len()) {
        (_, 0) => "Password (8 to 63 characters)",
        (_, 1..=7) => "At least 8 characters",
        _ if join(p, typed).is_none() => "8 to 63 characters, or 64 hex digits",
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    fn net(name: &str, freq: u32, sec: Option<Security>, saved: bool, verdict: Verdict) -> Net {
        Net { ssid: name.as_bytes().to_vec(), freq, bands: if freq == 0 { 0 } else if freq < 3000 { 1 } else { 2 }, signal: (freq != 0).then_some(-60), sec, saved, verdict }
    }

    fn view(st: Status) -> NetView {
        NetView { on: true, up: true, loaded: true, status: Some(st), ..Default::default() }
    }

    #[test]
    fn rows_say_band_lock_state_and_why() {
        let st = Status {
            radio: Radio::BesideAp,
            phase: Phase::Online,
            ssid: Some(b"Home".to_vec()),
            ip: Some((Ipv4Addr::new(192, 168, 1, 23), 24)),
            signal: Some(-50),
            nets: vec![
                net("Home", 5180, Some(Security::Psk), true, Verdict::Join),
                net("Cafe", 2437, Some(Security::Open), false, Verdict::Not(Why::Band24)),
                net("Work", 5180, None, false, Verdict::Join),
                net("Away", 0, Some(Security::Psk), true, Verdict::Join),
            ],
            ..Default::default()
        };
        let r = rows(&view(st.clone()));
        assert_eq!(r.len(), 5, "and the hidden network's row");
        assert_eq!((r[0].note.as_str(), r[0].connected, r[0].lock, r[0].bars), ("5 GHz · Connected", true, true, 3));
        assert_eq!((r[1].note.as_str(), r[1].lock, r[1].warn), ("2.4 GHz · Can't be used while wireless Android Auto is on: choose a 5 GHz network", false, true));
        assert!(r[2].warn && r[2].note.contains("not supported"));
        assert_eq!((r[3].note.as_str(), r[3].bars), ("Saved · not seen in the last scan", -1));
        assert_eq!(r[4].name, "Hidden network…");
        assert_eq!(line(&view(st)), ("Connected to Home · 192.168.1.23 · signal 4/4 · internet reachable".into(), false));
    }

    #[test]
    fn taps() {
        let st = Status {
            phase: Phase::WrongKey,
            ssid: Some(b"Home".to_vec()),
            nets: vec![
                net("Home", 5180, Some(Security::Psk), true, Verdict::Join),
                net("Cafe", 5180, Some(Security::Open), false, Verdict::Join),
                net("Mine", 5180, Some(Security::Sae), true, Verdict::Join),
                net("New", 5180, Some(Security::PskSae), false, Verdict::Join),
                net("Work", 5180, None, false, Verdict::Join),
                net("Studio", 5180, Some(Security::Sae), false, Verdict::Join),
            ],
            ..Default::default()
        };
        let v = view(st);
        assert_eq!(tap(&v, 0), Tap::Open(Panel::Saved(b"Home".to_vec())), "saved, wrong password: Connect or Forget");
        assert_eq!(tap(&v, 1), Tap::Send(Cmd::Join { ssid: b"Cafe".to_vec(), sec: Security::Open, hidden: false, secret: None }));
        assert_eq!(tap(&v, 2), Tap::Open(Panel::Saved(b"Mine".to_vec())), "WPA3 only, saved: Forget");
        assert!(!can_connect(&v, b"Mine"), "no Connect for WPA3 only");
        assert_eq!(tap(&v, 3), Tap::Open(Panel::Join { ssid: b"New".to_vec(), sec: Security::Psk, hidden: false }), "WPA2/WPA3 joins with WPA2");
        assert_eq!(tap(&v, 4), Tap::Nothing);
        assert_eq!(tap(&v, 5), Tap::Nothing, "WPA3 only: not yet");
        assert_eq!(tap(&v, 6), Tap::Open(Panel::Name));
        assert_eq!(tap(&v, 7), Tap::Nothing);
        assert!(row(&v.status.as_ref().unwrap().nets[5], v.status.as_ref().unwrap()).note.contains("Needs WPA3, not supported yet"));
        assert_eq!(line(&v), ("Not connected: wrong password for Home".into(), true));
    }

    #[test]
    fn lines_for_each_state() {
        let off = NetView { on: false, ..Default::default() };
        assert!(line(&off).0.starts_with("Wi-Fi internet is off"));
        assert!(rows(&off).is_empty());
        assert_eq!(icon(&off), 0);
        let restart = NetView { on: true, up: true, loaded: false, status: None, ..Default::default() };
        assert!(needs_restart(&restart) && line(&restart).0.contains("next start-up"));
        let paused = view(Status { phase: Phase::Waiting, why: Some(Why::Session), ssid: Some(b"Home".to_vec()), ..Default::default() });
        assert_eq!(line(&paused), ("Pausing wireless Android Auto to move the hotspot to Home's channel…".into(), false));
        assert_eq!(icon(&paused), 0, "no globe unless online");
        // The Pi's case: wireless Android Auto on, the hotspot on channel 36, a 2.4 GHz network chosen and saved.
        let home = |bands| Net { bands, ..net("Home", 2437, Some(Security::Psk), true, Verdict::Not(Why::Band24)) };
        let band24 = |bands| view(Status { phase: Phase::Waiting, why: Some(Why::Band24), ssid: Some(b"Home".to_vec()), nets: vec![home(bands)], ..Default::default() });
        let only24 = band24(1);
        assert_eq!(line(&only24), ("Not connected: Home is a 2.4 GHz network: only 5 GHz networks can be used".into(), true));
        let both = band24(3);
        assert_eq!(line(&both).0, "Not connected: Home: its 2.4 GHz can't be used while wireless Android Auto is on, nor its 5 GHz channel: set the router's 5 GHz to channel 36–48");
        assert!(rows(&both)[0].note.starts_with("2.4 + 5 GHz · Saved · 2.4 GHz can't be used"));
        let dfs = view(Status { phase: Phase::Waiting, why: Some(Why::Channel), ssid: Some(b"Home".to_vec()), ..Default::default() });
        assert!(line(&dfs).0.contains("set the router to channel 36–48"), "{}", line(&dfs).0);
        let iface = view(Status { phase: Phase::Failed, fail: Some(Fail::Iface), ..Default::default() });
        assert!(line(&iface).0.contains("Restart to try again"));
        let hostile = view(Status { phase: Phase::Joining, ssid: Some(b"Evil\nName\x00".to_vec()), ..Default::default() });
        assert!(!line(&hostile).0.contains('\n'), "a name can't break the line");
    }

    /// pre2 (the maintainer: "I didn't even get any message"): a message for every state, "Connecting…" at once after a
    /// press, OneAuto's own step first, Restart where it finishes the job, and the globe only when online.
    #[test]
    fn a_message_for_every_step() {
        let st = |phase, why, fail| Status { phase, why, fail, ssid: Some(b"Home".to_vec()), ..Default::default() };
        let say = |s: Status| line(&view(s)).0;
        assert_eq!(say(st(Phase::Moving, None, None)), "Moving the hotspot to Home's channel…");
        assert_eq!(say(st(Phase::Joining, None, None)), "Connecting to Home…");
        assert_eq!(say(st(Phase::Address, None, None)), "Getting an address from Home…");
        assert!(say(st(Phase::Waiting, Some(Why::Session), None)).starts_with("Pausing wireless Android Auto"));
        assert!(say(st(Phase::Waiting, Some(Why::Channel), None)).contains("channel 36–48 or 149–161"));
        for (s, restart) in [(st(Phase::Waiting, Some(Why::NoMove), None), true), (st(Phase::Failed, None, Some(Fail::Radio)), true), (st(Phase::Online, None, None), false)] {
            assert_eq!(needs_restart(&view(s.clone())), restart, "{s:?}");
        }
        assert!(say(st(Phase::Failed, None, Some(Fail::Radio))).starts_with("Not connected: the Wi-Fi radio restarted"));
        let mut v = view(st(Phase::Scanning, None, None));
        v.connecting = Some((b"Home".to_vec(), std::time::Instant::now()));
        assert_eq!(line(&v).0, "Connecting to Home…", "at once after the press");
        v.status = Some(st(Phase::WrongKey, None, None));
        assert_eq!(line(&v).0, "Not connected: wrong password for Home", "then the helper's answer");
        v.step = Some("Pausing wireless Android Auto…".into());
        assert_eq!(line(&v).0, "Pausing wireless Android Auto…");
        assert_eq!((icon(&view(st(Phase::Waiting, Some(Why::Session), None))), icon(&view(st(Phase::Online, None, None)))), (0, 2), "the globe only online");
    }

    #[test]
    fn passphrases_checked_before_joining() {
        let p = Panel::Join { ssid: b"Home".to_vec(), sec: Security::Psk, hidden: false };
        assert_eq!(join(&p, "short"), None);
        assert_eq!(pass_hint(&p, "short"), "At least 8 characters");
        assert!(matches!(join(&p, "correct horse"), Some(Cmd::Join { secret: Some(_), .. })));
        let sae = Panel::Join { ssid: b"Home".to_vec(), sec: Security::Sae, hidden: true };
        assert_eq!(join(&sae, "password1"), None, "no WPA3 yet");
        let hidden = Panel::Join { ssid: b"Home".to_vec(), sec: Security::Psk, hidden: true };
        assert!(matches!(join(&hidden, "password1"), Some(Cmd::Join { hidden: true, .. })));
        assert_eq!(join(&Panel::Name, "password1"), None);
    }
}
