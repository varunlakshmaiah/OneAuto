// SPDX-License-Identifier: GPL-3.0-or-later
//! The radio policy (docs/design/network-design.md §1, N1–N6): which interface the client uses, and whether a network may be
//! joined now. Wireless Android Auto has priority on the built-in radio, which runs the client and the hotspot on one
//! channel only: a network the hotspot can't share is not joined while the hotspot is up, a running session's channel
//! never moves, and the hotspot follows the client to a shareable channel only between sessions.

/// The client interface the helper makes beside the hotspot's `wlan0` on the built-in chip (N2).
pub const BESIDE_AP: &str = "wlcli0";
/// The built-in chip's interface.
pub const BUILTIN: &str = "wlan0";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Band {
    G24,
    G5,
    G6,
    Other,
}

pub fn band(freq: u32) -> Band {
    match freq {
        2400..=2500 => Band::G24,
        5150..=5925 => Band::G5,
        5926..=7125 => Band::G6,
        _ => Band::Other,
    }
}

/// "2.4 GHz", "5 GHz", "6 GHz".
pub fn band_name(b: Band) -> &'static str {
    match b {
        Band::G24 => "2.4 GHz",
        Band::G5 => "5 GHz",
        Band::G6 => "6 GHz",
        Band::Other => "",
    }
}

/// The 5 GHz channels the hotspot may ever use (N3): UNII-1 and UNII-3, never DFS. `allowed` (from iw, for the
/// country set) narrows them further.
pub const HOTSPOT_CHANNELS: [u32; 9] = [5180, 5200, 5220, 5240, 5745, 5765, 5785, 5805, 5825];

/// The channels from `iw phy <phy> info` that the hotspot may use in the country set: a HOTSPOT_CHANNELS line that is
/// not disabled, not no-IR (passive scan) and not radar (DFS). Unparsable lines are skipped; at most 64 are read.
pub fn allowed_from_iw(info: &str) -> Vec<u32> {
    let mut out = Vec::new();
    for l in info.lines().take(4096) {
        let t = l.trim_start();
        let Some(rest) = t.strip_prefix("* ") else { continue };
        let Some((mhz, flags)) = rest.split_once(" MHz") else { continue };
        let Ok(f) = mhz.split('.').next().unwrap_or("").parse::<u32>() else { continue };
        if !HOTSPOT_CHANNELS.contains(&f) || ["disabled", "no IR", "passive scan", "radar"].iter().any(|w| flags.contains(w)) {
            continue;
        }
        if !out.contains(&f) && out.len() < 64 {
            out.push(f);
        }
    }
    out
}

/// The hotspot as the helper sees it (oneauto-modules' radio owner, then oneauto-wireless's ap-ready).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hotspot {
    /// Not this boot (wireless Android Auto off, or it gave up): the built-in radio is the client's.
    None,
    /// Wanted this boot and not up yet: the client waits, so it can't take a channel from under it.
    Starting,
    /// Up on this frequency.
    Up(u32),
}

/// What the policy needs to know.
#[derive(Clone, Debug, PartialEq)]
pub struct Inputs {
    /// A USB adapter has the client link (N6).
    pub usb: bool,
    pub hotspot: Hotspot,
    /// A wireless Android Auto session runs (OneAuto says so; root checks for stations itself before a move).
    pub session: bool,
    /// The hotspot channels allowed in the country (`allowed_from_iw`).
    pub allowed: Vec<u32>,
    /// Root's move request is there (oneauto-wireless listens for it).
    pub can_move: bool,
}

/// Why a network isn't joined now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// A wireless Android Auto session has the radio: it is joined when the session ends.
    Session,
    /// The hotspot is starting: decided once it is up.
    HotspotStarting,
    /// 2.4 GHz while the hotspot is up (N5).
    Band24,
    /// A DFS (radar) channel, or one the hotspot isn't allowed in this country (N3, N5).
    Channel,
    /// 6 GHz: neither the built-in chip nor the hotspot can.
    Band6,
    /// Shareable, but the hotspot can't move now (no move request in this image or the launcher isn't listening).
    NoMove,
}

impl Why {
    pub fn word(self) -> &'static str {
        match self {
            Why::Session => "session",
            Why::HotspotStarting => "hotspot-starting",
            Why::Band24 => "band24",
            Why::Channel => "channel",
            Why::Band6 => "band6",
            Why::NoMove => "no-move",
        }
    }

    pub fn from_word(w: &str) -> Option<Why> {
        [Why::Session, Why::HotspotStarting, Why::Band24, Why::Channel, Why::Band6, Why::NoMove].into_iter().find(|x| x.word() == w)
    }

    /// Whether it clears by itself (a session ends, the hotspot comes up), or only with another setting or adapter.
    pub fn passes(self) -> bool {
        matches!(self, Why::Session | Why::HotspotStarting)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Join,
    /// Ask root to restart the hotspot on this frequency, then join.
    MoveHotspot(u32),
    /// f-install (the maintainer's ruling, "the router wins"): a 5 GHz channel the hotspot can't use (radar, or not allowed
    /// in the country): ask root to stop the hotspot, join in client-only mode, and have the hotspot back once the
    /// network is left. Wireless Android Auto is paused meanwhile, with the reason.
    ClientOnly(u32),
    Not(Why),
}

/// May a network on `freq` be joined now?
pub fn verdict(freq: u32, i: &Inputs) -> Verdict {
    if band(freq) == Band::G6 && !i.usb {
        return Verdict::Not(Why::Band6);
    }
    if i.usb {
        return Verdict::Join;
    }
    let on = match i.hotspot {
        Hotspot::None => return Verdict::Join,
        Hotspot::Starting => return Verdict::Not(Why::HotspotStarting),
        Hotspot::Up(on) => on,
    };
    if freq == on {
        return Verdict::Join;
    }
    match band(freq) {
        Band::G24 => return Verdict::Not(Why::Band24),
        Band::G5 if i.allowed.contains(&freq) => {}
        // f-install: client-only mode, between sessions only (OneAuto pauses the session first, as for a move).
        Band::G5 if i.session => return Verdict::Not(Why::Session),
        Band::G5 if i.can_move => return Verdict::ClientOnly(freq),
        _ => return Verdict::Not(Why::Channel),
    }
    if i.session {
        Verdict::Not(Why::Session)
    } else if i.can_move {
        Verdict::MoveHotspot(freq)
    } else {
        Verdict::Not(Why::NoMove)
    }
}

/// The best of a network's BSSes (a dual-band router has one per band): Join, then a move, then a reason that passes
/// by itself, then the rest, each reason its own rank (a 5 GHz channel before 2.4 GHz: only 5 GHz is used and listed,
/// pre2, so a dual-band network has its 5 GHz radio's reason whatever order the scan lists them in); among equals the first.
pub fn best(verdicts: impl IntoIterator<Item = (u32, Verdict)>) -> Option<(u32, Verdict)> {
    let order = [Why::Session, Why::HotspotStarting, Why::NoMove, Why::Channel, Why::Band24, Why::Band6];
    let rank = |v: &Verdict| match v {
        Verdict::Join => 0,
        Verdict::MoveHotspot(_) => 1,
        Verdict::ClientOnly(_) => 2,
        Verdict::Not(w) => 3 + order.iter().position(|o| o == w).unwrap_or(order.len()),
    };
    verdicts.into_iter().min_by_key(|(_, v)| rank(v))
}

/// The client's interface: a USB adapter's when one is in, else `wlcli0` beside the hotspot when it is wanted this
/// boot, else the built-in `wlan0`. `None` with no Wi-Fi at all.
pub fn client_iface(usb: Option<&str>, builtin: bool, hotspot: Hotspot) -> Option<String> {
    match (usb, builtin, hotspot) {
        (Some(u), _, _) => Some(u.to_string()),
        (None, false, _) => None,
        (None, true, Hotspot::None) => Some(BUILTIN.into()),
        (None, true, _) => Some(BESIDE_AP.into()),
    }
}

/// The frequencies wpa_supplicant may use for a network (its `freq_list`), so it never roams off the hotspot's
/// channel: only that one while the hotspot is up on the built-in radio; any otherwise (`None`).
pub fn freq_list(i: &Inputs) -> Option<u32> {
    match (i.usb, i.hotspot) {
        (false, Hotspot::Up(f)) => Some(f),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [u32; 9] = HOTSPOT_CHANNELS;

    fn on(f: u32, session: bool) -> Inputs {
        Inputs { usb: false, hotspot: Hotspot::Up(f), session, allowed: ALL.to_vec(), can_move: true }
    }

    #[test]
    fn no_hotspot_any_channel_and_band() {
        let i = Inputs { usb: false, hotspot: Hotspot::None, session: false, allowed: vec![], can_move: false };
        for f in [2412, 2462, 5180, 5260, 5500, 5745] {
            assert_eq!(verdict(f, &i), Verdict::Join, "{f}");
        }
        assert_eq!(verdict(5975, &i), Verdict::Not(Why::Band6));
        assert_eq!(client_iface(None, true, Hotspot::None).as_deref(), Some("wlan0"));
    }

    #[test]
    fn hotspot_up_same_channel_joins_with_or_without_a_session() {
        assert_eq!(verdict(5180, &on(5180, false)), Verdict::Join);
        assert_eq!(verdict(5180, &on(5180, true)), Verdict::Join);
        assert_eq!(client_iface(None, true, Hotspot::Up(5180)).as_deref(), Some("wlcli0"));
        assert_eq!(freq_list(&on(5180, false)), Some(5180));
    }

    #[test]
    fn hotspot_follows_to_a_shareable_channel_only_between_sessions() {
        assert_eq!(verdict(5745, &on(5180, false)), Verdict::MoveHotspot(5745));
        assert_eq!(verdict(5240, &on(5180, false)), Verdict::MoveHotspot(5240));
        assert_eq!(verdict(5745, &on(5180, true)), Verdict::Not(Why::Session), "never move a live session");
        let no_move = Inputs { can_move: false, ..on(5180, false) };
        assert_eq!(verdict(5745, &no_move), Verdict::Not(Why::NoMove));
    }

    #[test]
    fn unshareable_networks_wait_for_a_setting_or_an_adapter() {
        assert_eq!(verdict(2437, &on(5180, false)), Verdict::Not(Why::Band24), "never 2.4 GHz beside the hotspot");
        assert_eq!(verdict(2437, &on(5180, true)), Verdict::Not(Why::Band24));
        // f-install: a radar or forbidden channel: client-only mode between sessions, when root can stop the hotspot.
        assert_eq!(verdict(5500, &on(5180, false)), Verdict::ClientOnly(5500), "DFS");
        assert_eq!(verdict(5500, &on(5180, true)), Verdict::Not(Why::Session), "never under a live session");
        assert_eq!(verdict(5500, &Inputs { can_move: false, ..on(5180, false) }), Verdict::Not(Why::Channel), "root can't stop it");
        let not_here = Inputs { allowed: vec![5180, 5200, 5220, 5240], ..on(5180, false) };
        assert_eq!(verdict(5745, &not_here), Verdict::ClientOnly(5745), "UNII-3 not allowed in this country");
        assert!(!Why::Band24.passes() && Why::Session.passes());
    }

    #[test]
    fn a_starting_hotspot_holds_the_client() {
        let i = Inputs { hotspot: Hotspot::Starting, ..on(5180, false) };
        assert_eq!(verdict(5180, &i), Verdict::Not(Why::HotspotStarting));
        assert_eq!(verdict(2412, &i), Verdict::Not(Why::HotspotStarting));
    }

    #[test]
    fn a_usb_adapter_removes_the_conflict() {
        let i = Inputs { usb: true, ..on(5180, true) };
        for f in [2412, 5500, 5745, 5975] {
            assert_eq!(verdict(f, &i), Verdict::Join, "{f}");
        }
        assert_eq!(client_iface(Some("wlx00c0ca000001"), true, Hotspot::Up(5180)).as_deref(), Some("wlx00c0ca000001"));
        assert_eq!(freq_list(&i), None);
        assert_eq!(client_iface(None, false, Hotspot::None), None, "no radio at all");
    }

    #[test]
    fn best_of_a_dual_band_network() {
        let i = on(5180, false);
        let v = best([2412, 5180].map(|f| (f, verdict(f, &i)))).unwrap();
        assert_eq!(v, (5180, Verdict::Join));
        let v = best([2412, 5745].map(|f| (f, verdict(f, &i)))).unwrap();
        assert_eq!(v, (5745, Verdict::MoveHotspot(5745)));
        let v = best([2412, 5500].map(|f| (f, verdict(f, &on(5180, true))))).unwrap();
        assert_eq!(v.1, Verdict::Not(Why::Session));
        let v = best([5500, 2412].map(|f| (f, verdict(f, &on(5180, false))))).unwrap();
        assert_eq!(v, (5500, Verdict::ClientOnly(5500)), "the 5 GHz radio's, in either order");
        let no_stop = Inputs { can_move: false, ..on(5180, false) };
        let v = best([5500, 2412].map(|f| (f, verdict(f, &no_stop)))).unwrap();
        assert_eq!(v.1, Verdict::Not(Why::Channel), "the same reason in either order: the 5 GHz radio's");
    }

    #[test]
    fn iw_channel_flags() {
        let info = "\tBand 2:\n\t\tFrequencies:\n\t\t\t* 5180.0 MHz [36] (20.0 dBm)\n\t\t\t* 5200 MHz [40] (20.0 dBm)\n\
                    \t\t\t* 5260.0 MHz [52] (20.0 dBm) (radar detection)\n\t\t\t* 5745.0 MHz [149] (disabled)\n\
                    \t\t\t* 5765.0 MHz [153] (20.0 dBm) (no IR)\n\t\t\t* 5785.0 MHz [157] (30.0 dBm)\n\t\t\t* 2412.0 MHz [1] (20.0 dBm)\n";
        assert_eq!(allowed_from_iw(info), [5180, 5200, 5785]);
        assert_eq!(allowed_from_iw("garbage\n* \n* x MHz\n"), Vec::<u32>::new());
    }
}
