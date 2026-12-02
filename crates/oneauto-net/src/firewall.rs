// SPDX-License-Identifier: GPL-3.0-or-later
//! The client interface's firewall (N15): the helper's own nftables table, `inet oneauto_net`, loaded before the
//! client interface comes up and again whenever it changes. Inbound on the client interface only replies
//! (`established,related`: DHCP renewals, DNS, NTP, TCP replies); everything else on it dropped; forwarding dropped;
//! no NAT. The unit offers nothing to the network it joins. A table of its own composes with the hotspot's
//! (`inet oneauto`, oneauto-wireless): a packet must be accepted by both, so neither can open what the other closes.
//! L3 (security review 0.10.0): the dev image's SSH is never open here either: it answers on Ethernet and the USB
//! link alone (nft-dev.nft).

/// The whole ruleset as one `nft -f -` transaction: the table declared (so the delete can't fail), deleted, made
/// again. `None` for an interface name the helper would never use.
pub fn ruleset(iface: &str) -> Option<String> {
    if !crate::iface_ok(iface) {
        return None;
    }
    Some(format!(
        "table inet oneauto_net\ndelete table inet oneauto_net\ntable inet oneauto_net {{\n\
         \tchain input {{\n\t\ttype filter hook input priority filter; policy accept;\n\
         \t\tiifname \"{iface}\" ct state established,related accept\n\
         \t\tiifname \"{iface}\" drop\n\t}}\n\
         \tchain forward {{\n\t\ttype filter hook forward priority filter; policy drop;\n\t}}\n}}\n"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The input chain's rules, in order, as (interface, what, verdict).
    fn input_rules(r: &str) -> Vec<String> {
        let input = r.split("chain input {").nth(1).unwrap().split('}').next().unwrap();
        input.lines().map(str::trim).filter(|l| l.starts_with("iifname")).map(String::from).collect()
    }

    #[test]
    fn car_drops_everything_new_on_the_client_interface() {
        let r = ruleset("wlcli0").unwrap();
        assert_eq!(input_rules(&r), ["iifname \"wlcli0\" ct state established,related accept", "iifname \"wlcli0\" drop"]);
        assert!(r.contains("chain forward {\n\t\ttype filter hook forward priority filter; policy drop;\n\t}"), "{r}");
        for no in ["nat", "masquerade", "snat", "dnat", "redirect", "dport 53", "dport 67", "dport 5277"] {
            assert!(!r.contains(no), "{no} in\n{r}");
        }
        assert!(r.starts_with("table inet oneauto_net\ndelete table inet oneauto_net\n"), "replaced whole, atomically");
        // Only the client interface is named: the hotspot's table decides the rest.
        assert!(r.matches("iifname").count() == 2 && !r.contains("wlan0"));
    }

    /// L3: no SSH on the client interface, the dev image's included.
    #[test]
    fn no_ssh_on_the_client_interface() {
        let r = ruleset("wlan0").unwrap();
        assert_eq!(input_rules(&r), ["iifname \"wlan0\" ct state established,related accept", "iifname \"wlan0\" drop"]);
        assert!(!r.contains("dport 22"));
    }

    #[test]
    fn odd_names_refused() {
        for bad in ["", "wlan0\" accept", "eth0 ", "a".repeat(16).as_str(), "WLAN0"] {
            assert_eq!(ruleset(bad), None, "{bad:?}");
        }
    }
}
