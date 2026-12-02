// SPDX-License-Identifier: GPL-3.0-or-later
//! wpa_supplicant's control interface, as the helper uses it: the commands that set up one network (built here, so
//! every value is checked once), and the parsers for what comes back: scan results, STATUS, SIGNAL_POLL and the
//! events. Everything from wpa_supplicant carries what the air sent (SSIDs above all), so the parsers are bounded and
//! never panic (tests/fuzz.rs feeds them random bytes). The control socket is the helper's alone (`0700`).

use crate::{SSID_MAX, Secret, Security, hex, ssid_ok};

/// One BSS from SCAN_RESULTS.
#[derive(Clone, Debug, PartialEq)]
pub struct Bss {
    pub ssid: Vec<u8>,
    pub freq: u32,
    pub signal: i32,
    /// `None`: a kind this helper doesn't join (802.1X, WEP, OWE).
    pub sec: Option<Security>,
}

/// At most this many BSSes are kept from one scan.
pub const MAX_BSS: usize = 128;

/// SCAN_RESULTS: a header, then `bssid \t freq \t signal \t flags \t ssid` per line, the SSID printf-encoded. Hidden
/// BSSes (no SSID) and malformed lines are skipped.
pub fn scan_results(text: &str) -> Vec<Bss> {
    let mut out = Vec::new();
    for l in text.lines().skip(1).take(4 * MAX_BSS) {
        let mut f = l.splitn(5, '\t');
        let (Some(_bssid), Some(freq), Some(signal), Some(flags), Some(ssid)) = (f.next(), f.next(), f.next(), f.next(), f.next()) else {
            continue;
        };
        let (Ok(freq), Ok(signal)) = (freq.parse::<u32>(), signal.parse::<i32>()) else { continue };
        let Some(ssid) = unescape(ssid) else { continue };
        if !ssid_ok(&ssid) || ssid.iter().all(|&b| b == 0) || !(1..=100_000).contains(&freq) {
            continue;
        }
        out.push(Bss { ssid, freq, signal: signal.clamp(-120, 0), sec: security(flags) });
        if out.len() == MAX_BSS {
            break;
        }
    }
    out
}

/// The security a BSS's flags (`[WPA2-PSK-CCMP][ESS]`, `[WPA2-PSK+SAE-CCMP]`, `[RSN-SAE-CCMP]`, `[ESS]`) offer.
pub fn security(flags: &str) -> Option<Security> {
    let (psk, sae) = (flags.contains("PSK"), flags.contains("SAE"));
    if flags.contains("EAP") || flags.contains("WEP") || flags.contains("OWE") {
        None
    } else if psk && sae {
        Some(Security::PskSae)
    } else if sae {
        Some(Security::Sae)
    } else if psk {
        Some(Security::Psk)
    } else if flags.contains("WPA") || flags.contains("RSN") {
        None
    } else {
        Some(Security::Open)
    }
}

/// wpa_supplicant's printf_encode undone: `\\`, `\"`, `\e`, `\n`, `\r`, `\t` and `\xHH`; anything else after a
/// backslash, or more than 32 bytes, is `None`.
pub fn unescape(s: &str) -> Option<Vec<u8>> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len().min(SSID_MAX));
    let mut i = 0;
    while i < b.len() {
        let c = if b[i] == b'\\' {
            let e = *b.get(i + 1)?;
            i += 2;
            match e {
                b'\\' => b'\\',
                b'"' => b'"',
                b'e' => 0x1b,
                b'n' => b'\n',
                b'r' => b'\r',
                b't' => b'\t',
                b'x' => {
                    let h = s.get(i..i + 2)?;
                    i += 2;
                    u8::from_str_radix(h, 16).ok()?
                }
                _ => return None,
            }
        } else {
            i += 1;
            b[i - 1]
        };
        out.push(c);
        if out.len() > SSID_MAX {
            return None;
        }
    }
    Some(out)
}

/// One network for wpa_supplicant: the SSID (any bytes), how it is secured, whether it hides (probed for by name),
/// the passphrase, the frequency it must stay on (policy::freq_list), if any, and its own MAC address (net_mac; the
/// helper fills it in).
#[derive(Clone, Debug, PartialEq)]
pub struct Network {
    pub ssid: Vec<u8>,
    pub sec: Security,
    pub hidden: bool,
    pub secret: Option<Secret>,
    pub freq: Option<u32>,
    pub mac: Option<[u8; 6]>,
}

/// N-1 (the maintainer's decision): WPA3 (SAE) comes later, with OpenSSL; this wpa_supplicant has no SAE. A WPA3-only
/// network can't be joined; a WPA2/WPA3 one joins with WPA2.
pub const WPA3: bool = false;

/// The SET_NETWORK lines for network `id` (after ADD_NETWORK), then the SELECT_NETWORK that joins it. `None` if the
/// network can't be joined as given: no passphrase for a secured one, or WPA3 only (no SAE in this build). The SSID
/// goes hex-encoded (wpa_supplicant's unquoted string form), WPA2's passphrase quoted (wpa_supplicant takes it up to
/// the last quote, and Secret allows no control characters), or as the raw key. With a MAC address, wpa_supplicant
/// sets it on the interface before it associates (mac_addr 3), so the Pi's own never reaches the network.
pub fn join_commands(id: u32, n: &Network) -> Option<Vec<String>> {
    if !ssid_ok(&n.ssid) {
        return None;
    }
    let set = |k: &str, v: String| format!("SET_NETWORK {id} {k} {v}");
    let mut c = vec![set("ssid", hex(&n.ssid))];
    let secret = || n.secret.as_ref();
    let psk = |s: &Secret| if s.is_raw_key() { s.expose().to_ascii_lowercase() } else { format!("\"{}\"", s.expose()) };
    match n.sec {
        Security::Open => c.push(set("key_mgmt", "NONE".into())),
        // shortcut: WPA2 only (WPA3 = false); with SAE built in, PskSae adds "SAE" to key_mgmt and sae_password (hex),
        // and Sae is key_mgmt SAE with ieee80211w 2.
        Security::Psk | Security::PskSae => {
            c.push(set("key_mgmt", "WPA-PSK".into()));
            c.push(set("psk", psk(secret()?)));
            c.push(set("ieee80211w", "1".into()));
        }
        Security::Sae => return None,
    }
    if let Some(m) = n.mac {
        c.push(set("mac_addr", "3".into()));
        c.push(set("mac_value", crate::mac_text(&m)));
    }
    if n.hidden {
        c.push(set("scan_ssid", "1".into()));
    }
    if let Some(f) = n.freq {
        c.push(set("freq_list", f.to_string()));
        // pre2: and its scans on that one frequency: no full-band scan beside the hotspot.
        c.push(set("scan_freq", f.to_string()));
    }
    c.push(format!("SELECT_NETWORK {id}"));
    Some(c)
}

/// The command as it may be logged: a passphrase's value replaced.
pub fn loggable(cmd: &str) -> String {
    for k in [" psk ", " sae_password "] {
        if let Some(i) = cmd.find(k) {
            return format!("{}{k}[passphrase]", &cmd[..i]);
        }
    }
    cmd.to_string()
}

/// An event from the event socket (`<N>CTRL-EVENT-…`), as far as the state machine cares.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Connected,
    /// The link went; `local`: wpa_supplicant (or we) ended it.
    Disconnected { reason: u16, local: bool },
    /// The passphrase was refused (SSID-TEMP-DISABLED with reason=WRONG_KEY), or the 4-way handshake failed.
    WrongKey,
    /// Paused for another reason (auth failures, CONN_FAILED…).
    TempDisabled,
    AssocReject { status: u16 },
    NotFound,
    ScanResults,
    ScanFailed,
    Terminating,
}

/// The value of `name=` in an event line (the last one: a quoted SSID earlier on the line can't fake it), if it is
/// a plain word.
fn field<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    line.split(' ').filter_map(|w| w.strip_prefix(name)?.strip_prefix('=')).next_back().filter(|v| v.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
}

/// One event line, its `<N>` priority prefix optional. Unknown events are `None`.
pub fn event(line: &str) -> Option<Event> {
    let l = line.strip_prefix('<').and_then(|r| r.split_once('>')).map_or(line, |(_, r)| r);
    let num = |n: &str| field(l, n).and_then(|v| v.parse::<u16>().ok());
    Some(if l.starts_with("CTRL-EVENT-CONNECTED") {
        Event::Connected
    } else if l.starts_with("CTRL-EVENT-DISCONNECTED") {
        Event::Disconnected { reason: num("reason").unwrap_or(0), local: field(l, "locally_generated") == Some("1") }
    } else if l.starts_with("CTRL-EVENT-SSID-TEMP-DISABLED") {
        if field(l, "reason") == Some("WRONG_KEY") { Event::WrongKey } else { Event::TempDisabled }
    } else if l.starts_with("CTRL-EVENT-ASSOC-REJECT") {
        Event::AssocReject { status: num("status_code").unwrap_or(0) }
    } else if l.starts_with("CTRL-EVENT-NETWORK-NOT-FOUND") {
        Event::NotFound
    } else if l.starts_with("CTRL-EVENT-SCAN-RESULTS") {
        Event::ScanResults
    } else if l.starts_with("CTRL-EVENT-SCAN-FAILED") {
        Event::ScanFailed
    } else if l.starts_with("CTRL-EVENT-TERMINATING") {
        Event::Terminating
    } else if l.contains("4-Way Handshake failed") || l.starts_with("WPA: 4-Way Handshake failed") {
        Event::WrongKey
    } else {
        return None;
    })
}

/// `freq` and the signal from SIGNAL_POLL (`RSSI=-55`, `FREQUENCY=5180`).
pub fn signal_poll(text: &str) -> (Option<i32>, Option<u32>) {
    let get = |k: &str| text.lines().find_map(|l| l.strip_prefix(k)).map(str::trim);
    (get("RSSI=").and_then(|v| v.parse().ok()).map(|v: i32| v.clamp(-120, 0)), get("FREQUENCY=").and_then(|v| v.parse().ok()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_results_decode_names_and_kinds() {
        let text = "bssid / frequency / signal level / flags / ssid\n\
                    02:00:00:00:00:01\t5180\t-48\t[WPA2-PSK-CCMP][ESS]\tTest Net\n\
                    02:00:00:00:00:02\t2437\t-70\t[WPA2-PSK+SAE-CCMP][ESS]\tCaf\\xc3\\xa9 \\\"Q\\\"\n\
                    02:00:00:00:00:03\t5745\t-60\t[RSN-SAE-CCMP][ESS]\tWPA3 only\n\
                    02:00:00:00:00:04\t2412\t-80\t[ESS]\tOpen one\n\
                    02:00:00:00:00:05\t2412\t-80\t[WPA2-EAP-CCMP][ESS]\tWork\n\
                    02:00:00:00:00:06\t2412\t-80\t[WPA2-PSK-CCMP][ESS]\t\n\
                    02:00:00:00:00:07\t2412\t-80\t[ESS]\t\\x00\\x00\n\
                    garbage line\n\
                    02:00:00:00:00:08\tx\t-80\t[ESS]\tbad freq\n";
        let r = scan_results(text);
        let names: Vec<&[u8]> = r.iter().map(|b| b.ssid.as_slice()).collect();
        assert_eq!(names, [&b"Test Net"[..], "Café \"Q\"".as_bytes(), b"WPA3 only", b"Open one", b"Work"]);
        assert_eq!(r.iter().map(|b| b.sec).collect::<Vec<_>>(), [Some(Security::Psk), Some(Security::PskSae), Some(Security::Sae), Some(Security::Open), None]);
        assert_eq!((r[0].freq, r[0].signal), (5180, -48));
    }

    #[test]
    fn unescape_is_strict() {
        assert_eq!(unescape(r"a\\b\tc\x41").unwrap(), b"a\\b\tcA");
        assert_eq!(unescape(r"bad\q"), None);
        assert_eq!(unescape(r"cut\x4"), None);
        assert_eq!(unescape(r"end\"), None);
        assert_eq!(unescape(&"a".repeat(33)), None);
    }

    fn net(sec: Security, secret: Option<&str>) -> Network {
        Network { ssid: b"Test \"Net\"".to_vec(), sec, hidden: false, secret: secret.and_then(Secret::new), freq: None, mac: None }
    }

    #[test]
    fn join_commands_for_each_kind() {
        let open = join_commands(0, &net(Security::Open, None)).unwrap();
        assert_eq!(open, ["SET_NETWORK 0 ssid 5465737420224e657422", "SET_NETWORK 0 key_mgmt NONE", "SELECT_NETWORK 0"]);
        let psk = join_commands(1, &net(Security::Psk, Some("p@ss \"word\""))).unwrap();
        assert!(psk.contains(&"SET_NETWORK 1 psk \"p@ss \"word\"\"".to_string()), "{psk:?}");
        let raw = join_commands(1, &net(Security::Psk, Some(&"AB".repeat(32)))).unwrap();
        assert!(raw.contains(&format!("SET_NETWORK 1 psk {}", "ab".repeat(32))));
        assert_eq!(join_commands(2, &net(Security::Sae, Some("password1"))), None, "WPA3 only: not in this build");
        let mac = [0x02, 0x11, 0x22, 0x33, 0x44, 0x55];
        let mixed = join_commands(3, &Network { hidden: true, freq: Some(5180), mac: Some(mac), ..net(Security::PskSae, Some("password1")) }).unwrap();
        for want in ["SET_NETWORK 3 key_mgmt WPA-PSK", "SET_NETWORK 3 scan_ssid 1", "SET_NETWORK 3 freq_list 5180", "SET_NETWORK 3 ieee80211w 1", "SET_NETWORK 3 mac_addr 3", "SET_NETWORK 3 mac_value 02:11:22:33:44:55"] {
            assert!(mixed.contains(&want.to_string()), "{want} in {mixed:?}");
        }
        assert!(!mixed.iter().any(|c| c.contains("SAE") || c.contains("sae_password")), "WPA2/WPA3 joins with WPA2: {mixed:?}");
        assert_eq!(mixed.last().unwrap(), "SELECT_NETWORK 3");
        assert_eq!(join_commands(0, &net(Security::Psk, None)), None, "no passphrase");
        assert_eq!(join_commands(0, &Network { ssid: vec![], ..net(Security::Open, None) }), None);
    }

    #[test]
    fn no_passphrase_in_what_is_logged() {
        for c in join_commands(1, &net(Security::PskSae, Some("hunter2hunter2"))).unwrap() {
            let l = loggable(&c);
            assert!(!l.contains("hunter2") && !l.contains(&hex(b"hunter2hunter2")), "{l}");
        }
    }

    #[test]
    fn events() {
        assert_eq!(event("<3>CTRL-EVENT-CONNECTED - Connection to 02:00:00:00:00:01 completed [id=0 id_str=]"), Some(Event::Connected));
        assert_eq!(event("<3>CTRL-EVENT-DISCONNECTED bssid=02:00:00:00:00:01 reason=4 locally_generated=1"), Some(Event::Disconnected { reason: 4, local: true }));
        assert_eq!(event("CTRL-EVENT-DISCONNECTED bssid=02:00:00:00:00:01 reason=7"), Some(Event::Disconnected { reason: 7, local: false }));
        // A name can't fake the reason: the last field wins, and the SSID's quotes hold no plain word after it.
        assert_eq!(event("<3>CTRL-EVENT-SSID-TEMP-DISABLED id=0 ssid=\"x reason=WRONG_KEY\" auth_failures=1 duration=10 reason=CONN_FAILED"), Some(Event::TempDisabled));
        assert_eq!(event("<3>CTRL-EVENT-SSID-TEMP-DISABLED id=0 ssid=\"x\" auth_failures=2 duration=20 reason=WRONG_KEY"), Some(Event::WrongKey));
        assert_eq!(event("<3>CTRL-EVENT-ASSOC-REJECT bssid=02:00:00:00:00:01 status_code=17"), Some(Event::AssocReject { status: 17 }));
        assert_eq!(event("<4>CTRL-EVENT-NETWORK-NOT-FOUND"), Some(Event::NotFound));
        assert_eq!(event("<3>WPA: 4-Way Handshake failed - pre-shared key may be incorrect"), Some(Event::WrongKey));
        assert_eq!(event("<3>Trying to associate with SSID 'x'"), None);
        assert_eq!(signal_poll("RSSI=-61\nLINKSPEED=433\nNOISE=9999\nFREQUENCY=5180\n"), (Some(-61), Some(5180)));
    }
}
