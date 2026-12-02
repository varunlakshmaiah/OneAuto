// SPDX-License-Identifier: GPL-3.0-or-later
//! Wi-Fi internet (fix-list N-1, docs/design/network-design.md). Two sides share this crate:
//! - the network helper, `oneauto-net` (src/bin), its own uid `net` with only the network capabilities: it runs
//!   wpa_supplicant and BusyBox udhcpc for the client interface, keeps the saved networks, loads its firewall table
//!   and sets the clock from SNTP. Root's `oneauto-power` starts it when OneAuto asks (tier 3), never at boot;
//! - OneAuto, unprivileged: it sends the helper a closed set of commands (`proto`), reads its status file, and fetches
//!   over HTTPS for every feature that needs the internet (`https`).
//!
//! Nothing here runs, opens or allocates before the first frame: with Wi-Fi internet off (the default) none of it
//! runs at all.

pub mod dhcp;
pub mod firewall;
pub mod https;
pub mod machine;
pub mod policy;
pub mod proto;
pub mod sntp;
pub mod store;
pub mod wpa;

/// The helper's directory: root makes it `net:oneauto 0750` when it starts the helper (oneauto-power's `w`), so
/// OneAuto may connect and read, and nobody else.
pub const DIR: &str = "/run/oneauto-net";
/// OneAuto's commands (`proto::Cmd`), one connection each.
pub const SOCKET: &str = "/run/oneauto-net/sock";
/// The helper's state for OneAuto (`proto::Status`), written whole and renamed: `0644` net's, readable by net and the
/// oneauto user only, through DIR (its `net` lines carry the neighbours' network names).
pub const STATUS: &str = "/run/oneauto-net/status";
/// "network <unix seconds>" once SNTP set the clock.
pub const CLOCK: &str = "/run/oneauto-net/clock";
/// M4 (security review 0.12.0): root's base, the last trusted time (oneauto-power's `bounded`), and root's word for what
/// set the clock; both root's files in root's /run.
pub const CLOCK_BASE: &str = "/run/oneauto-clock-base";
pub const CLOCK_WORD: &str = "/run/oneauto-clock";

/// M4: whether the network's time may set the clock now: not over a clock the RTC, GNSS or root's own ntpd set.
pub fn may_set_clock(root_word: &str) -> bool {
    !matches!(root_word.trim(), "rtc" | "gnss" | "network")
}

#[cfg(test)]
mod clock_tests {
    #[test]
    fn the_network_never_overrides_a_trusted_source() {
        for w in ["rtc\n", "gnss", "network\n"] {
            assert!(!super::may_set_clock(w), "{w:?}");
        }
        for w in ["saved\n", "none", "rds\n", ""] {
            assert!(super::may_set_clock(w), "{w:?}: a guess or nothing, the network may correct");
        }
    }
}
/// The DNS servers of the lease; `/etc/resolv.conf` links here. M3 (security review 0.10.0): root's directory
/// (oneauto-power's `/run/oneauto-dns`, 0755), the file net's, written in place: net changes its text, never where it
/// points, so the dev image's root DHCP script (Buildroot's, which writes `/etc/resolv.conf`) can't be sent elsewhere.
pub const RESOLV: &str = "/run/oneauto-dns/resolv.conf";
/// The saved networks: root's wireless state's `net/` (net's own `0700`), bound here by root.
pub const STATE: &str = "/run/oneauto-net/state";
/// users.table's fixed ids.
pub const NET_UID: u32 = 1003;
pub const ONEAUTO_GID: u32 = 1001;
/// The hotspot's subnet (oneauto-wireless): a lease overlapping it is refused.
pub const HOTSPOT_NET: (std::net::Ipv4Addr, u8) = (std::net::Ipv4Addr::new(10, 77, 0, 0), 24);

/// The longest SSID, in bytes (802.11).
pub const SSID_MAX: usize = 32;

/// How a network is secured, as joined: open, WPA2 personal, WPA3 personal (SAE), or both (WPA2/WPA3 transition).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Security {
    Open,
    Psk,
    Sae,
    PskSae,
}

impl Security {
    pub fn word(self) -> &'static str {
        match self {
            Security::Open => "open",
            Security::Psk => "psk",
            Security::Sae => "sae",
            Security::PskSae => "psk-sae",
        }
    }

    pub fn from_word(w: &str) -> Option<Security> {
        [Security::Open, Security::Psk, Security::Sae, Security::PskSae].into_iter().find(|s| s.word() == w)
    }

    pub fn secured(self) -> bool {
        self != Security::Open
    }
}

/// A Wi-Fi passphrase: 8 to 63 printable ASCII characters, or 64 hex digits (a raw WPA2 key). Its `Debug` never
/// shows it, so it can't reach a log by accident.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(s: &str) -> Option<Secret> {
        let printable = s.bytes().all(|b| (0x20..=0x7e).contains(&b));
        let ok = (printable && (8..=63).contains(&s.len())) || (s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()));
        ok.then(|| Secret(s.to_string()))
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    /// A raw 256-bit key (64 hex digits), not a passphrase: SAE can't use one.
    pub fn is_raw_key(&self) -> bool {
        self.0.len() == 64 && self.0.bytes().all(|b| b.is_ascii_hexdigit())
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[passphrase]")
    }
}

/// N-1 (the maintainer's decision): the MAC address this unit uses on network `ssid`: never the Pi's own, stable for a
/// network (routers' device lists stay sane), unrelated between networks. HMAC-SHA256 of the SSID under the unit's
/// own random key (the helper keeps it beside the saved networks), its first six bytes made a locally administered
/// unicast address.
pub fn net_mac(key: &[u8], ssid: &[u8]) -> [u8; 6] {
    let tag = ring::hmac::sign(&ring::hmac::Key::new(ring::hmac::HMAC_SHA256, key), ssid);
    let mut m = [0u8; 6];
    m.copy_from_slice(&tag.as_ref()[..6]);
    m[0] = (m[0] & 0xfc) | 0x02;
    m
}

/// `aa:bb:cc:dd:ee:ff`.
pub fn mac_text(m: &[u8; 6]) -> String {
    m.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(":")
}

/// Lower-case hex of `b`.
pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// The bytes of an even-length hex string of at most `max` bytes, or `None`.
pub fn unhex(s: &str, max: usize) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) || s.len() / 2 > max {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

/// An SSID as the UI shows it: UTF-8 with control characters and invalid bytes replaced, so a hostile name can't
/// break a line; an empty one is "(no name)".
pub fn display_name(ssid: &[u8]) -> String {
    let s: String = String::from_utf8_lossy(ssid).chars().map(|c| if c.is_control() { '\u{fffd}' } else { c }).collect();
    if s.trim().is_empty() { "(no name)".into() } else { s }
}

/// An SSID that can be joined: 1 to 32 bytes.
pub fn ssid_ok(ssid: &[u8]) -> bool {
    (1..=SSID_MAX).contains(&ssid.len())
}

/// An interface name the helper passes to a program: what the kernel and this helper make (wlan0, wlcli0, wlx…).
pub fn iface_ok(name: &str) -> bool {
    (1..=15).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

/// pre2: the helper's lines in resolv.conf end with this; root's DHCP script (the dev image's Ethernet) keeps its own,
/// tagged with its interface, and neither touches the other's.
pub const DNS_TAG: &str = "# oneauto-net";

/// `old` (resolv.conf) with the helper's lines replaced by `ours` (each tagged); everyone else's kept as they were.
pub fn resolv_merge(old: &str, ours: &str) -> String {
    let kept = old.lines().filter(|l| !l.ends_with(DNS_TAG)).map(|l| format!("{l}\n"));
    kept.chain(ours.lines().map(|l| format!("{l} {DNS_TAG}\n"))).collect()
}

/// pre2: the 5 GHz channels scanned (20 MHz primaries, 36 to 165): only 5 GHz networks are used (the maintainer's ruling).
pub const SCAN_5GHZ: &str = "freq=5180,5200,5220,5240,5260,5280,5300,5320,5500,5520,5540,5560,5580,5600,5620,5640,5660,5680,5700,5720,5745,5765,5785,5805,5825";

/// A file root made, written in place: truncated and written, never created, never through a link (M3).
pub fn write_in_place(path: &str, body: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new().write(true).truncate(true).custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32).open(path)?.write_all(body.as_bytes())
}

/// One line to the kernel log: the helper's stderr is `/dev/kmsg`, where each write() is a record of its own, so the
/// line is made whole first and written at once (eprintln! writes its prefix, its message and the newline apart: the
/// Pi's log had "oneauto-net: " alone, the messages on lines of their own).
pub fn log_to(w: &mut impl std::io::Write, what: std::fmt::Arguments) {
    let _ = w.write_all(format!("oneauto-net: {what}\n").as_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    /// /dev/kmsg: every write() a record of its own.
    struct Kmsg(Vec<String>);
    impl std::io::Write for Kmsg {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.push(String::from_utf8_lossy(b).into());
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// M3: the same file (its inode) with the new text; a link or a missing file is refused, never followed or made.
    #[test]
    fn resolv_conf_written_in_place() {
        use std::os::unix::fs::MetadataExt;
        let d = std::env::temp_dir().join(format!("oneauto-net-inplace-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("resolv.conf");
        std::fs::write(&f, "nameserver 10.0.0.1 # eth0\nmore\n").unwrap();
        let ino = std::fs::metadata(&f).unwrap().ino();
        write_in_place(f.to_str().unwrap(), "nameserver 192.168.1.1\n").unwrap();
        assert_eq!((std::fs::read_to_string(&f).unwrap().as_str(), std::fs::metadata(&f).unwrap().ino()), ("nameserver 192.168.1.1\n", ino));
        let target = d.join("elsewhere");
        std::fs::write(&target, "root's").unwrap();
        std::os::unix::fs::symlink(&target, d.join("link")).unwrap();
        assert!(write_in_place(d.join("link").to_str().unwrap(), "x").is_err(), "a link");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "root's");
        assert!(write_in_place(d.join("none").to_str().unwrap(), "x").is_err() && !d.join("none").exists(), "never made");
    }

    /// pre2: the dev image's Ethernet keeps its DNS servers whatever the helper writes or clears.
    #[test]
    fn resolv_keeps_ethernets_lines() {
        let eth = "nameserver 10.0.2.3 # eth0\n";
        let ours = resolv_merge(eth, "nameserver 192.168.1.1\noptions timeout:2\n");
        assert_eq!(ours, "nameserver 10.0.2.3 # eth0\nnameserver 192.168.1.1 # oneauto-net\noptions timeout:2 # oneauto-net\n");
        assert_eq!(resolv_merge(&ours, ""), eth, "cleared: only the helper's lines go");
        assert_eq!(resolv_merge("", ""), "");
    }

    /// The Pi's dmesg showed "oneauto-net: " alone: eprintln! writes the prefix, the message and the newline apart.
    #[test]
    fn a_log_line_is_one_kernel_record() {
        let mut k = Kmsg(Vec::new());
        log_to(&mut k, format_args!("{}: an address on {}", "bound", "wlcli0"));
        assert_eq!(k.0, ["oneauto-net: bound: an address on wlcli0\n"]);
    }

    #[test]
    fn secrets_are_wpa_passphrases_and_never_printed() {
        assert!(Secret::new("1234567").is_none(), "7 characters");
        assert!(Secret::new(&"a".repeat(63)).is_some());
        assert!(Secret::new(&"a".repeat(65)).is_none());
        assert!(Secret::new(&"g".repeat(64)).is_none(), "64 characters must be hex");
        let raw = Secret::new(&"0f".repeat(32)).unwrap();
        assert!(raw.is_raw_key());
        assert!(Secret::new("pass\nword").is_none(), "control characters");
        assert!(Secret::new("pässwörd").is_none(), "not ASCII");
        let s = Secret::new("hunter22 \"quoted\" \\").unwrap();
        assert_eq!(format!("{s:?}"), "[passphrase]");
        assert_eq!(format!("{:?}", Some(s)), "Some([passphrase])");
    }

    #[test]
    fn a_stable_local_mac_per_network() {
        let (k1, k2) = ([1u8; 32], [2u8; 32]);
        let a = net_mac(&k1, b"Home");
        assert_eq!(a, net_mac(&k1, b"Home"), "stable for a network");
        assert_ne!(a, net_mac(&k1, b"Cafe"), "another network, another address");
        assert_ne!(a, net_mac(&k2, b"Home"), "another unit, another address");
        for m in [a, net_mac(&k1, b"Cafe"), net_mac(&k2, b"x")] {
            assert_eq!(m[0] & 0x03, 0x02, "locally administered, unicast: {}", mac_text(&m));
        }
        assert_eq!(mac_text(&[0x02, 0, 0xab, 1, 2, 0xff]), "02:00:ab:01:02:ff");
    }

    #[test]
    fn hex_round_trips_and_bounds() {
        let b = b"Caf\xc3\xa9 \"Net\"\n\x00";
        assert_eq!(unhex(&hex(b), 32).unwrap(), b);
        assert_eq!(unhex("abc", 32), None);
        assert_eq!(unhex("zz", 32), None);
        assert_eq!(unhex(&"00".repeat(33), 32), None);
        assert_eq!(unhex("", 32), Some(vec![]));
    }

    #[test]
    fn names_shown_safely() {
        assert_eq!(display_name(b"Home\nWiFi"), "Home\u{fffd}WiFi");
        assert_eq!(display_name(b"\xff\xfe"), "\u{fffd}\u{fffd}");
        assert_eq!(display_name(b""), "(no name)");
        assert!(iface_ok("wlcli0") && iface_ok("wlx00c0ca123456") && !iface_ok("wlan0;rm") && !iface_ok(""));
    }
}
