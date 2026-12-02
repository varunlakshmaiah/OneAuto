// SPDX-License-Identifier: GPL-3.0-or-later
//! The helper's privilege drop (src/bin, N10): started as root, it ends as uid and gid `net` with no other group, only
//! the four network and time capabilities (three ambient, for wpa_supplicant and udhcpc), none in the bounding set
//! beyond them, and no new privileges. It needs root with CAP_NET_ADMIN and CAP_SYS_TIME in reach: CI's container has
//! neither, so there it says it skipped; run it with `docker run --cap-add NET_ADMIN --cap-add SYS_TIME` to see it.

fn field<'a>(status: &'a str, k: &str) -> &'a str {
    status.lines().find_map(|l| l.strip_prefix(k)).map_or("", str::trim)
}

#[test]
#[cfg(target_os = "linux")]
fn the_helper_keeps_only_the_network_capabilities() {
    let me = std::fs::read_to_string("/proc/self/status").unwrap();
    let bnd = u64::from_str_radix(field(&me, "CapBnd:"), 16).unwrap_or(0);
    let need = (1u64 << 12) | (1 << 25); // NET_ADMIN, SYS_TIME
    if field(&me, "Uid:").split_whitespace().nth(1) != Some("0") || bnd & need != need {
        eprintln!("skipped: needs root with CAP_NET_ADMIN and CAP_SYS_TIME (docker run --cap-add NET_ADMIN --cap-add SYS_TIME)");
        return;
    }
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_oneauto-net")).arg("--check-drop").output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let s = String::from_utf8_lossy(&out.stdout);
    assert_eq!(field(&s, "Uid:").split_whitespace().collect::<Vec<_>>(), ["1003"; 4]);
    assert_eq!(field(&s, "Gid:").split_whitespace().collect::<Vec<_>>(), ["1003"; 4]);
    assert_eq!(field(&s, "Groups:"), "");
    let caps = (1u64 << 10) | (1 << 12) | (1 << 13) | (1 << 25);
    let hex = |k: &str| u64::from_str_radix(field(&s, k), 16).unwrap();
    assert_eq!(hex("CapEff:"), caps);
    assert_eq!(hex("CapPrm:"), caps);
    assert_eq!(hex("CapBnd:"), caps);
    assert_eq!(hex("CapAmb:"), caps & !(1 << 25), "the clock stays the helper's own");
    assert_eq!(field(&s, "NoNewPrivs:"), "1");
}
