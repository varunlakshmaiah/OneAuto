// SPDX-License-Identifier: GPL-3.0-or-later
//! The DHCP lease (N13). BusyBox udhcpc runs the helper itself as its script (`oneauto-net dhcp <event>`) with the
//! server's answer in its environment: a hostile server controls every value, so each is checked here before it
//! reaches `ip` or resolv.conf. Only the address, its prefix, the first router and up to three DNS servers are read;
//! everything else a server sends (domain, hostname, static routes, NTP, WPAD…) is ignored.

use std::net::Ipv4Addr;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lease {
    pub ip: Ipv4Addr,
    pub prefix: u8,
    pub router: Ipv4Addr,
    pub dns: Vec<Ipv4Addr>,
    /// Seconds, clamped to a minute .. a year.
    pub lease_s: u32,
}

/// A dotted quad, strictly: four decimal parts of 1–3 digits, no leading zeros, each at most 255.
pub fn ipv4(s: &str) -> Option<Ipv4Addr> {
    let p: Vec<&str> = s.split('.').collect();
    if p.len() != 4 {
        return None;
    }
    let mut o = [0u8; 4];
    for (i, part) in p.iter().enumerate() {
        if part.is_empty() || part.len() > 3 || !part.bytes().all(|b| b.is_ascii_digit()) || (part.len() > 1 && part.starts_with('0')) {
            return None;
        }
        o[i] = part.parse().ok()?;
    }
    Some(Ipv4Addr::from(o))
}

/// A host address a server may hand out or name: not unspecified, broadcast, loopback, link-local, multicast or
/// reserved (240/4).
pub fn unicast(a: Ipv4Addr) -> bool {
    !(a.is_unspecified() || a.is_broadcast() || a.is_loopback() || a.is_link_local() || a.is_multicast() || a.octets()[0] >= 240)
}

fn mask(prefix: u8) -> u32 {
    if prefix == 0 { 0 } else { u32::MAX << (32 - prefix) }
}

/// Whether `a` is in `net`/`prefix`.
pub fn within(a: Ipv4Addr, net: Ipv4Addr, prefix: u8) -> bool {
    u32::from(a) & mask(prefix) == u32::from(net) & mask(prefix)
}

/// The prefix of a contiguous dotted mask.
fn prefix_of(m: Ipv4Addr) -> Option<u8> {
    let m = u32::from(m);
    let p = m.leading_ones() as u8;
    (mask(p) == m).then_some(p)
}

/// The lease in udhcpc's variables (`get`), or why it is refused. `iface` is the interface the helper started udhcpc
/// on; the script's `interface` must be it.
pub fn lease(get: impl Fn(&str) -> Option<String>, iface: &str) -> Result<Lease, &'static str> {
    if get("interface").as_deref() != Some(iface) {
        return Err("not the client interface");
    }
    let ip = get("ip").as_deref().and_then(ipv4).filter(|&a| unicast(a)).ok_or("no usable address")?;
    let from_mask = get("mask").map(|m| m.parse::<u8>().ok().filter(|p| (8..=30).contains(p)));
    let from_subnet = get("subnet").map(|s| ipv4(&s).and_then(prefix_of).filter(|p| (8..=30).contains(p)));
    let prefix = match (from_mask, from_subnet) {
        (Some(Some(a)), Some(Some(b))) if a == b => a,
        (Some(Some(a)), None) | (None, Some(Some(a))) => a,
        _ => return Err("no usable subnet"),
    };
    let host = u32::from(ip) & !mask(prefix);
    if host == 0 || host == !mask(prefix) {
        return Err("the address is its subnet's network or broadcast address");
    }
    let (hotspot, hp) = crate::HOTSPOT_NET;
    if within(ip, hotspot, hp.min(prefix)) {
        return Err("the network's addresses overlap the hotspot's");
    }
    let router = get("router")
        .and_then(|r| r.split_whitespace().next().and_then(ipv4))
        .filter(|&r| unicast(r) && r != ip && within(r, ip, prefix))
        .ok_or("no usable router")?;
    let mut dns = Vec::new();
    for d in get("dns").unwrap_or_default().split_whitespace().take(8) {
        // L3: never one inside the hotspot's subnet (the unit's lookups would go to the phone on it).
        if let Some(a) = ipv4(d).filter(|&a| unicast(a) && !within(a, hotspot, hp) && !dns.contains(&a) && dns.len() < 3) {
            dns.push(a);
        }
    }
    if dns.is_empty() {
        return Err("no DNS server");
    }
    let lease_s = get("lease").and_then(|l| l.parse::<u64>().ok()).map_or(3600, |l| l.clamp(60, 31_536_000) as u32);
    Ok(Lease { ip, prefix, router, dns, lease_s })
}

/// resolv.conf for the lease.
pub fn resolv(l: &Lease) -> String {
    l.dns.iter().map(|d| format!("nameserver {d}\n")).collect::<String>() + "options timeout:2 attempts:2\n"
}

/// The lease file the helper reads back: `ip/prefix router dns...`.
pub fn line(l: &Lease) -> String {
    let dns: Vec<String> = l.dns.iter().map(|d| d.to_string()).collect();
    format!("{}/{} {} {}\n", l.ip, l.prefix, l.router, dns.join(" "))
}

/// `line` read back (the helper's own file; still checked).
pub fn parse_line(s: &str) -> Option<Lease> {
    let mut f = s.split_whitespace();
    let (ip, prefix) = f.next()?.split_once('/')?;
    let (ip, prefix) = (ipv4(ip).filter(|&a| unicast(a))?, prefix.parse::<u8>().ok().filter(|p| (8..=30).contains(p))?);
    let router = ipv4(f.next()?).filter(|&r| unicast(r))?;
    let dns: Vec<Ipv4Addr> = f.take(3).filter_map(ipv4).filter(|&a| unicast(a)).collect();
    Some(Lease { ip, prefix, router, dns, lease_s: 0 })
}

/// The default route's metric: above a wired interface's (0, or udhcpc's), so the dev image's Ethernet keeps the
/// default route while it has one (L3).
pub const METRIC: &str = "600";

/// The `ip` calls for a new or renewed lease on `iface`: the address (replacing any other), then the default route at
/// `METRIC`. The helper runs them itself (M1): udhcpc and its script hold no CAP_NET_ADMIN.
pub fn apply(l: &Lease, iface: &str) -> Vec<Vec<String>> {
    let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    vec![
        v(&["addr", "flush", "dev", iface]),
        v(&["addr", "add", &format!("{}/{}", l.ip, l.prefix), "dev", iface]),
        v(&["route", "replace", "default", "via", &l.router.to_string(), "dev", iface, "metric", METRIC]),
    ]
}

/// L3: the lease's subnet overlaps an address another interface already has (the dev image's Ethernet): refused, so
/// the Ethernet keeps its own subnet's route.
pub fn overlaps(l: &Lease, others: &[(Ipv4Addr, u8)]) -> bool {
    others.iter().any(|&(a, p)| within(a, l.ip, p.min(l.prefix)))
}

/// The IPv4 addresses `ip -o -4 addr show` lists, but `except`'s and loopback's: (address, prefix). Bounded: at most
/// 32 lines are read, and a line that isn't one is skipped.
pub fn addrs(text: &str, except: &str) -> Vec<(Ipv4Addr, u8)> {
    text.lines()
        .take(32)
        .filter_map(|l| {
            let mut f = l.split_whitespace();
            let iface = f.nth(1)?;
            if iface == except || iface == "lo" || f.next()? != "inet" {
                return None;
            }
            let (a, p) = f.next()?.split_once('/')?;
            Some((ipv4(a)?, p.parse::<u8>().ok().filter(|p| (1..=32).contains(p))?))
        })
        .collect()
}

/// The `ip` call when the lease goes: the address, and with it its routes.
pub fn clear(iface: &str) -> Vec<String> {
    ["addr", "flush", "dev", iface].iter().map(|s| s.to_string()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let m: HashMap<String, String> = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        move |k| m.get(k).cloned()
    }

    const GOOD: [(&str, &str); 7] =
        [("interface", "wlcli0"), ("ip", "192.168.1.23"), ("subnet", "255.255.255.0"), ("mask", "24"), ("router", "192.168.1.1 192.168.1.2"), ("dns", "192.168.1.1 1.1.1.1"), ("lease", "86400")];

    fn with(over: &[(&'static str, &'static str)]) -> Vec<(&'static str, &'static str)> {
        let mut e: Vec<(&str, &str)> = GOOD.iter().filter(|(k, _)| !over.iter().any(|(o, _)| o == k)).copied().collect();
        e.extend(over.iter().filter(|(_, v)| !v.is_empty()).copied());
        e
    }

    #[test]
    fn a_good_lease() {
        let l = lease(env(&GOOD), "wlcli0").unwrap();
        assert_eq!(l, Lease { ip: Ipv4Addr::new(192, 168, 1, 23), prefix: 24, router: Ipv4Addr::new(192, 168, 1, 1), dns: vec![Ipv4Addr::new(192, 168, 1, 1), Ipv4Addr::new(1, 1, 1, 1)], lease_s: 86400 });
        assert_eq!(resolv(&l), "nameserver 192.168.1.1\nnameserver 1.1.1.1\noptions timeout:2 attempts:2\n");
        assert_eq!(parse_line(&line(&l)).map(|p| (p.ip, p.prefix, p.router, p.dns)), Some((l.ip, l.prefix, l.router, l.dns.clone())));
        assert_eq!(apply(&l, "wlcli0")[1], ["addr", "add", "192.168.1.23/24", "dev", "wlcli0"]);
    }

    #[test]
    fn hostile_values_are_refused() {
        let cases: &[(&[(&str, &str)], &str)] = &[
            (&[("interface", "eth0")], "another interface"),
            (&[("ip", "192.168.1.23; reboot")], "shell"),
            (&[("ip", "192.168.001.23")], "leading zero"),
            (&[("ip", "192.168.1.256")], "out of range"),
            (&[("ip", "0.0.0.0")], "unspecified"),
            (&[("ip", "255.255.255.255")], "broadcast"),
            (&[("ip", "127.0.0.5")], "loopback"),
            (&[("ip", "224.0.0.1")], "multicast"),
            (&[("ip", "169.254.3.4"), ("router", "169.254.3.1")], "link-local"),
            (&[("ip", "192.168.1.0")], "network address"),
            (&[("ip", "192.168.1.255")], "broadcast address"),
            (&[("mask", "31"), ("subnet", "")], "too narrow"),
            (&[("mask", "4"), ("subnet", "")], "too wide"),
            (&[("subnet", "255.0.255.0"), ("mask", "")], "not contiguous"),
            (&[("subnet", "255.255.0.0")], "mask and subnet disagree"),
            (&[("mask", ""), ("subnet", "")], "no subnet"),
            (&[("router", "10.0.0.1")], "router outside the subnet"),
            (&[("router", "192.168.1.23")], "router is us"),
            (&[("router", "")], "no router"),
            (&[("dns", "")], "no DNS"),
            (&[("dns", "127.0.0.1 0.0.0.0 x")], "only bad DNS"),
            (&[("ip", "10.77.0.50"), ("router", "10.77.0.1"), ("dns", "10.77.0.1")], "the hotspot's subnet"),
            (&[("ip", "10.1.2.3"), ("mask", "8"), ("subnet", "255.0.0.0"), ("router", "10.0.0.1"), ("dns", "10.0.0.1")], "a /8 over the hotspot"),
        ];
        for (over, why) in cases {
            assert!(lease(env(&with(over)), "wlcli0").is_err(), "{why}: {:?}", lease(env(&with(over)), "wlcli0"));
        }
    }

    #[test]
    fn l3_dns_in_the_hotspot_overlaps_and_the_metric() {
        let l = lease(env(&with(&[("dns", "10.77.0.2 1.1.1.1")])), "wlcli0").unwrap();
        assert_eq!(l.dns, [Ipv4Addr::new(1, 1, 1, 1)], "a DNS server on the hotspot's subnet dropped");
        assert!(lease(env(&with(&[("dns", "10.77.0.2")])), "wlcli0").is_err(), "only the hotspot's: no DNS");
        assert_eq!(apply(&l, "wlcli0")[2], ["route", "replace", "default", "via", "192.168.1.1", "dev", "wlcli0", "metric", "600"]);
        let ip = "1: lo    inet 127.0.0.1/8 scope host lo\\       valid_lft forever preferred_lft forever\n\
                  2: eth0    inet 192.168.1.40/24 brd 192.168.1.255 scope global eth0\\       valid_lft forever\n\
                  3: wlcli0    inet 192.168.1.23/24 scope global wlcli0\n\
                  4: usb0    inet 10.55.0.1/29 scope global usb0\n\
                  junk\n";
        let others = addrs(ip, "wlcli0");
        assert_eq!(others, [(Ipv4Addr::new(192, 168, 1, 40), 24), (Ipv4Addr::new(10, 55, 0, 1), 29)]);
        assert!(overlaps(&l, &others), "the Ethernet's subnet: refused");
        assert!(!overlaps(&lease(env(&with(&[("ip", "192.168.5.23"), ("router", "192.168.5.1")])), "wlcli0").unwrap(), &others));
        // A wide lease over the Ethernet's narrower subnet overlaps too.
        let wide = lease(env(&with(&[("ip", "192.168.9.9"), ("mask", "16"), ("subnet", "255.255.0.0"), ("router", "192.168.9.1")])), "wlcli0").unwrap();
        assert!(overlaps(&wide, &others));
    }

    #[test]
    fn odd_but_usable_values() {
        let l = lease(env(&with(&[("dns", "8.8.8.8 8.8.8.8 9.9.9.9 1.1.1.1 1.0.0.1"), ("lease", "5"), ("mask", "")])), "wlcli0").unwrap();
        assert_eq!(l.dns.len(), 3, "deduplicated, at most three");
        assert_eq!(l.lease_s, 60, "clamped");
        let l = lease(env(&with(&[("lease", "99999999999999999999")])), "wlcli0").unwrap();
        assert_eq!(l.lease_s, 3600, "unparsable: an hour");
    }

    #[test]
    fn random_environments_never_panic() {
        let mut x: u64 = 0x2545_f491_4f6c_dd1d;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let alphabet = b"0123456789. ;/\\x\n\x00\xff-255";
        for _ in 0..20_000 {
            let mut vals: Vec<(&str, String)> = Vec::new();
            for k in ["interface", "ip", "subnet", "mask", "router", "dns", "lease"] {
                let n = (next() % 40) as usize;
                let s: Vec<u8> = (0..n).map(|_| alphabet[(next() % alphabet.len() as u64) as usize]).collect();
                vals.push((k, String::from_utf8_lossy(&s).into_owned()));
            }
            if next() % 2 == 0 {
                vals[0].1 = "wlcli0".into();
            }
            let get = |k: &str| vals.iter().find(|(n, _)| *n == k).map(|(_, v)| v.clone());
            if let Ok(l) = lease(get, "wlcli0") {
                assert!(unicast(l.ip) && unicast(l.router) && (8..=30).contains(&l.prefix) && !l.dns.is_empty());
            }
            let _ = parse_line(&vals[1].1);
        }
    }
}
