// SPDX-License-Identifier: GPL-3.0-or-later
//! What OneAuto and the helper say to each other (N10). OneAuto → helper: one command line per connection on
//! `/run/oneauto-net/sock`, answered `ok` or `no <why>`; names travel as hex, a passphrase as hex too (so no byte of it
//! can end or split a line). Helper → OneAuto: the status file, `/run/oneauto-net/status`, of fixed words, numbers and
//! hex, never text from the network. Both parsers are bounded and never panic (random-bytes tests below and in
//! tests/fuzz.rs).

use std::net::Ipv4Addr;

use crate::policy::{Verdict, Why};
use crate::{SSID_MAX, Secret, Security, hex, ssid_ok, unhex};

/// The longest command line (a 32-byte name and a 64-character passphrase, both hex, and the words).
pub const LINE: usize = 320;
/// The status file's cap, and the networks listed in it.
pub const STATUS_MAX: usize = 16 * 1024;
pub const NETS_MAX: usize = 64;

#[derive(Clone, Debug, PartialEq)]
pub enum Cmd {
    /// Look for networks now.
    Scan,
    /// Save this network (replacing one of the same name) and join it.
    Join { ssid: Vec<u8>, sec: Security, hidden: bool, secret: Option<Secret> },
    /// Join a saved network.
    Connect(Vec<u8>),
    /// Forget a saved network (and leave it if joined).
    Forget(Vec<u8>),
    /// A wireless Android Auto session started or ended (N1).
    Session(bool),
    /// The Wi-Fi country (Settings), two capitals.
    Country(String),
    /// Wi-Fi internet switched off: leave, stop everything, exit.
    Off,
}

impl Cmd {
    pub fn line(&self) -> String {
        match self {
            Cmd::Scan => "scan".into(),
            Cmd::Join { ssid, sec, hidden, secret } => {
                let s = secret.as_ref().map_or("-".into(), |s| hex(s.expose().as_bytes()));
                format!("join {} {} {} {s}", hex(ssid), sec.word(), u8::from(*hidden))
            }
            Cmd::Connect(s) => format!("connect {}", hex(s)),
            Cmd::Forget(s) => format!("forget {}", hex(s)),
            Cmd::Session(on) => format!("session {}", u8::from(*on)),
            Cmd::Country(c) => format!("country {c}"),
            Cmd::Off => "off".into(),
        }
    }

    /// A command line, strictly: anything else is `None` (and answered `no bad`).
    pub fn parse(line: &str) -> Option<Cmd> {
        if line.len() > LINE {
            return None;
        }
        let w: Vec<&str> = line.trim_end_matches(['\r', '\n']).split(' ').collect();
        let ssid = |s: &str| unhex(s, SSID_MAX).filter(|b| ssid_ok(b));
        Some(match w[..] {
            ["scan"] => Cmd::Scan,
            ["off"] => Cmd::Off,
            ["session", "0"] => Cmd::Session(false),
            ["session", "1"] => Cmd::Session(true),
            ["country", c] if c.len() == 2 && c.bytes().all(|b| b.is_ascii_uppercase()) => Cmd::Country(c.into()),
            ["connect", s] => Cmd::Connect(ssid(s)?),
            ["forget", s] => Cmd::Forget(ssid(s)?),
            ["join", s, sec, hidden, secret] => {
                let sec = Security::from_word(sec)?;
                let hidden = match hidden {
                    "0" => false,
                    "1" => true,
                    _ => return None,
                };
                let secret = match secret {
                    "-" => None,
                    h => Some(Secret::new(&String::from_utf8(unhex(h, 64)?).ok()?)?),
                };
                // WPA3 only can't be joined in this build (wpa::WPA3); a raw key is WPA2's alone.
                if sec.secured() != secret.is_some() || (sec == Security::Sae && !crate::wpa::WPA3) || (sec != Security::Psk && secret.as_ref().is_some_and(Secret::is_raw_key)) {
                    return None;
                }
                Cmd::Join { ssid: ssid(s)?, sec, hidden, secret }
            }
            _ => return None,
        })
    }
}

/// Which radio has the client link.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Radio {
    /// No Wi-Fi interface for the client (no module loaded this boot, or no chip).
    #[default]
    None,
    /// The built-in chip's `wlan0` (no hotspot this boot).
    Builtin,
    /// The built-in chip, beside the hotspot (`wlcli0`).
    BesideAp,
    /// A USB adapter.
    Usb,
    /// The dev image's wifi.txt client has the built-in radio (oneauto-wifi); no USB adapter.
    Dev,
}

/// Where the client link is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Starting,
    /// No network chosen, or the chosen one not seen yet.
    Scanning,
    Joining,
    /// Joined; waiting for an address.
    Address,
    /// An address, and the internet check (SNTP) answered.
    Online,
    WrongKey,
    NotFound,
    /// Not joined now, for `why` (policy::Why).
    Waiting,
    Failed,
    NoRadio,
    /// pre2: the client side stopped, the hotspot moving to the chosen network's channel.
    Moving,
}

/// What went wrong for `Phase::Failed`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fail {
    /// wpa_supplicant keeps stopping.
    Supplicant,
    /// The firewall didn't load: nothing joins without it.
    Firewall,
    /// The interface beside the hotspot couldn't be made (hardware check H3).
    Iface,
    /// The network gave no usable address (dhcp::lease refused it, or none came).
    Address,
    /// The saved networks can't be kept (the state directory is missing or not the helper's).
    Store,
    /// pre2: the radio's firmware restarted under the client: stopped for this boot, the hotspot first.
    Radio,
    /// L2: a random address couldn't be set: nothing scans or joins with the chip's own.
    Mac,
}

const PHASES: [(Phase, &str); 11] = [
    (Phase::Starting, "starting"),
    (Phase::Scanning, "scanning"),
    (Phase::Joining, "joining"),
    (Phase::Address, "address"),
    (Phase::Online, "online"),
    (Phase::WrongKey, "wrong-key"),
    (Phase::NotFound, "not-found"),
    (Phase::Waiting, "waiting"),
    (Phase::Failed, "failed"),
    (Phase::NoRadio, "no-radio"),
    (Phase::Moving, "moving"),
];
const RADIOS: [(Radio, &str); 5] = [(Radio::None, "none"), (Radio::Builtin, "builtin"), (Radio::BesideAp, "beside-ap"), (Radio::Usb, "usb"), (Radio::Dev, "dev")];
const FAILS: [(Fail, &str); 7] = [(Fail::Supplicant, "supplicant"), (Fail::Firewall, "firewall"), (Fail::Iface, "iface"), (Fail::Address, "address"), (Fail::Store, "store"), (Fail::Radio, "radio"), (Fail::Mac, "mac")];

fn word<T: PartialEq + Copy>(table: &[(T, &'static str)], v: T) -> &'static str {
    table.iter().find(|(t, _)| *t == v).map_or("?", |(_, w)| w)
}

fn from<T: Copy>(table: &[(T, &'static str)], w: &str) -> Option<T> {
    table.iter().find(|(_, n)| *n == w).map(|(t, _)| *t)
}

/// A network as the page lists it: one row per name, its best BSS.
#[derive(Clone, Debug, PartialEq)]
pub struct Net {
    pub ssid: Vec<u8>,
    /// The best BSS's frequency; 0 for a saved network not in range.
    pub freq: u32,
    /// Bands seen: 1 2.4 GHz, 2 5 GHz, 4 6 GHz.
    pub bands: u8,
    pub signal: Option<i32>,
    /// `None`: a kind the helper doesn't join (802.1X, WEP, OWE).
    pub sec: Option<Security>,
    pub saved: bool,
    pub verdict: Verdict,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    pub radio: Radio,
    pub phase: Phase,
    pub why: Option<Why>,
    pub fail: Option<Fail>,
    /// The network joined, or being joined.
    pub ssid: Option<Vec<u8>>,
    pub ip: Option<(Ipv4Addr, u8)>,
    pub signal: Option<i32>,
    pub freq: Option<u32>,
    /// The clock was set from the network this boot.
    pub time: bool,
    /// f-install: the hotspot is stopped for the joined network's channel (client-only mode): wireless Android Auto
    /// is paused until the network is left.
    pub client_only: bool,
    pub nets: Vec<Net>,
}

fn verdict_word(v: Verdict) -> String {
    match v {
        Verdict::Join => "join".into(),
        Verdict::MoveHotspot(f) => format!("move:{f}"),
        Verdict::ClientOnly(f) => format!("client:{f}"),
        Verdict::Not(w) => w.word().into(),
    }
}

fn verdict_from(w: &str) -> Option<Verdict> {
    match w {
        "join" => Some(Verdict::Join),
        _ => match (w.strip_prefix("move:"), w.strip_prefix("client:")) {
            (Some(f), _) => f.parse().ok().map(Verdict::MoveHotspot),
            (_, Some(f)) => f.parse().ok().map(Verdict::ClientOnly),
            _ => Why::from_word(w).map(Verdict::Not),
        },
    }
}

impl Status {
    pub fn render(&self) -> String {
        let mut s = format!("v1\nradio {}\nphase {}\n", word(&RADIOS, self.radio), word(&PHASES, self.phase));
        if let Some(w) = self.why {
            s += &format!("why {}\n", w.word());
        }
        if let Some(f) = self.fail {
            s += &format!("fail {}\n", word(&FAILS, f));
        }
        if let Some(n) = &self.ssid {
            s += &format!("ssid {}\n", hex(n));
        }
        if let Some((ip, p)) = self.ip {
            s += &format!("ip {ip}/{p}\n");
        }
        if let Some(v) = self.signal {
            s += &format!("signal {v}\n");
        }
        if let Some(f) = self.freq {
            s += &format!("freq {f}\n");
        }
        if self.time {
            s += "time network\n";
        }
        if self.client_only {
            s += "client-only 1\n";
        }
        for n in self.nets.iter().take(NETS_MAX) {
            let sig = n.signal.map_or("-".into(), |v| v.to_string());
            let sec = n.sec.map_or("-", Security::word);
            s += &format!("net {} {} {} {sig} {sec} {} {}\n", hex(&n.ssid), n.freq, n.bands, u8::from(n.saved), verdict_word(n.verdict));
        }
        s
    }

    /// The status file, read back: unknown or malformed lines are skipped, a file without `v1` first is `None`.
    pub fn parse(text: &str) -> Option<Status> {
        if text.len() > STATUS_MAX {
            return None;
        }
        let mut lines = text.lines();
        if lines.next()? != "v1" {
            return None;
        }
        let mut s = Status::default();
        for l in lines {
            let (k, v) = l.split_once(' ').unwrap_or((l, ""));
            match k {
                "radio" => s.radio = from(&RADIOS, v).unwrap_or_default(),
                "phase" => s.phase = from(&PHASES, v).unwrap_or_default(),
                "why" => s.why = Why::from_word(v),
                "fail" => s.fail = from(&FAILS, v),
                "ssid" => s.ssid = unhex(v, SSID_MAX),
                "ip" => {
                    s.ip = v.split_once('/').and_then(|(a, p)| Some((crate::dhcp::ipv4(a)?, p.parse::<u8>().ok().filter(|p| *p <= 32)?)));
                }
                "signal" => s.signal = v.parse::<i32>().ok().map(|v| v.clamp(-120, 0)),
                "freq" => s.freq = v.parse().ok(),
                "time" => s.time = v == "network",
                "client-only" => s.client_only = v == "1",
                "net" if s.nets.len() < NETS_MAX => {
                    let f: Vec<&str> = v.split(' ').collect();
                    let [ssid, freq, bands, sig, sec, saved, verdict] = f[..] else { continue };
                    let (Some(ssid), Ok(freq), Ok(bands), Some(verdict)) = (unhex(ssid, SSID_MAX), freq.parse(), bands.parse::<u8>(), verdict_from(verdict)) else { continue };
                    let signal = sig.parse::<i32>().ok().map(|v| v.clamp(-120, 0));
                    s.nets.push(Net { ssid, freq, bands: bands & 7, signal, sec: Security::from_word(sec), saved: saved == "1", verdict });
                }
                _ => {}
            }
        }
        Some(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_round_trip() {
        let cmds = [
            Cmd::Scan,
            Cmd::Off,
            Cmd::Session(true),
            Cmd::Session(false),
            Cmd::Country("IN".into()),
            Cmd::Connect(b"Test Net".to_vec()),
            Cmd::Forget(b"\x00\xff\n".to_vec()),
            Cmd::Join { ssid: b"Caf\xc3\xa9".to_vec(), sec: Security::PskSae, hidden: true, secret: Secret::new("p@ss word \"x\"") },
            Cmd::Join { ssid: b"Open".to_vec(), sec: Security::Open, hidden: false, secret: None },
            Cmd::Join { ssid: b"Raw".to_vec(), sec: Security::Psk, hidden: false, secret: Secret::new(&"ab".repeat(32)) },
        ];
        for c in cmds {
            let l = c.line();
            assert!(l.len() <= LINE && !l.contains('\n'), "{l}");
            assert_eq!(Cmd::parse(&l), Some(c), "{l}");
        }
    }

    #[test]
    fn commands_are_strict() {
        for bad in [
            "",
            "scan now",
            "session 2",
            "country in",
            "country IND",
            "connect ",
            "connect zz",
            &format!("connect {}", "41".repeat(33)),
            "join 41 psk 0 -",
            "join 41 open 0 7061737377307264",
            "join 41 wep 0 -",
            "join 41 psk 2 7061737377307264",
            "join 41 psk 0 70617373", // 4 characters
            &format!("join 41 sae 0 {}", hex("ab".repeat(32).as_bytes())), // SAE has no raw key
            &format!("join 41 sae 0 {}", hex(b"password1")), // no WPA3 in this build
            "join 41 psk 0 0a0a0a0a0a0a0a0a0a0a", // control characters
            "off off",
            "reboot",
        ] {
            assert_eq!(Cmd::parse(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn status_round_trips() {
        let s = Status {
            radio: Radio::BesideAp,
            phase: Phase::Online,
            why: None,
            fail: None,
            ssid: Some(b"Test Net".to_vec()),
            ip: Some((Ipv4Addr::new(192, 168, 1, 23), 24)),
            signal: Some(-55),
            freq: Some(5180),
            time: true,
            client_only: true,
            nets: vec![
                Net { ssid: b"Test Net".to_vec(), freq: 5180, bands: 3, signal: Some(-55), sec: Some(Security::Psk), saved: true, verdict: Verdict::Join },
                Net { ssid: b"Cafe".to_vec(), freq: 2437, bands: 1, signal: Some(-70), sec: Some(Security::Open), saved: false, verdict: Verdict::Not(Why::Band24) },
                Net { ssid: b"Far".to_vec(), freq: 5745, bands: 2, signal: Some(-80), sec: None, saved: false, verdict: Verdict::MoveHotspot(5745) },
                Net { ssid: b"Away".to_vec(), freq: 0, bands: 0, signal: None, sec: Some(Security::Sae), saved: true, verdict: Verdict::Not(Why::Session) },
                Net { ssid: b"Radar".to_vec(), freq: 5500, bands: 2, signal: Some(-60), sec: Some(Security::Psk), saved: true, verdict: Verdict::ClientOnly(5500) },
            ],
        };
        assert_eq!(Status::parse(&s.render()), Some(s.clone()));
        let w = Status { phase: Phase::Waiting, why: Some(Why::Session), ..Default::default() };
        assert_eq!(Status::parse(&w.render()), Some(w));
        let f = Status { phase: Phase::Failed, fail: Some(Fail::Iface), ..Default::default() };
        assert_eq!(Status::parse(&f.render()), Some(f));
        let m = Status { phase: Phase::Failed, fail: Some(Fail::Mac), ..Default::default() };
        assert_eq!(Status::parse(&m.render()), Some(m));
        assert_eq!(Status::parse("v2\n"), None);
    }

    #[test]
    fn random_bytes_never_panic() {
        let mut x: u64 = 0xdead_beef_cafe_f00d;
        let words = ["v1\n", "net ", "41 ", "5180 ", "3 ", "-55 ", "psk ", "1 ", "join\n", "move:", "ip ", "1.2.3.4/24\n", "phase online\n", "\n", " ", "\u{fffd}", "ssid ", "zz"];
        for _ in 0..20_000 {
            let mut s = String::new();
            let mut raw = Vec::new();
            for _ in 0..(x % 40) {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                s += words[(x % words.len() as u64) as usize];
                raw.push(x as u8);
            }
            if let Some(st) = Status::parse(&s) {
                assert!(st.nets.len() <= NETS_MAX);
            }
            let _ = Cmd::parse(&s);
            let _ = Cmd::parse(&String::from_utf8_lossy(&raw));
            let _ = Status::parse(&String::from_utf8_lossy(&raw));
        }
    }
}
