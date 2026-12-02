// SPDX-License-Identifier: GPL-3.0-or-later
use oneauto::boot::parse_uptime;
use std::time::Duration;

#[test]
fn parses_proc_uptime() {
    assert_eq!(parse_uptime("12.34 45.67\n"), Some(Duration::from_millis(12_340)));
    assert_eq!(parse_uptime("garbage"), None);
}

/// R112: the launcher's go signal, `wireless=on|off country=XX`, mode 0644, never seen half-written.
#[test]
fn ui_up_written_whole_with_mode_0644() {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!("oneauto-ui-up-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let p = dir.join("ui-up");
    oneauto::boot::write_ui_up(&p, true, "IN", false, false).unwrap();
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "wireless=on country=IN\n");
    assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o644);
    oneauto::boot::write_ui_up(&p, false, "DE", false, false).unwrap();
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "wireless=off country=DE\n");
    // Security audit M1, the stricter setting: the launcher makes a new hotspot passphrase at this start.
    oneauto::boot::write_ui_up(&p, true, "IN", true, false).unwrap();
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "wireless=on country=IN hotspot=new\n");
    // N-1: Wi-Fi internet on: the loader's Wi-Fi client modules. The longest line stays within its 64-byte read.
    oneauto::boot::write_ui_up(&p, true, "IN", true, true).unwrap();
    let longest = std::fs::read_to_string(&p).unwrap();
    assert_eq!(longest, "wireless=on country=IN hotspot=new internet=on\n");
    assert!(longest.len() <= 64, "{} bytes: oneauto-modules and oneauto-wireless read 64", longest.len());
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "no temporary file left");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// R127, T7 M6: the launcher's reason for leaving wireless off, for Home and Pair phone: its first line, trimmed and
/// clipped so Home's line fits; root's directory, never oneauto's /run/oneauto.
#[test]
fn wireless_off_reason_first_line_clipped() {
    use oneauto::boot::{WIRELESS_OFF, wireless_off};
    assert!(WIRELESS_OFF.starts_with("/run/oneauto-wireless/"), "{WIRELESS_OFF}");
    let dir = std::env::temp_dir().join(format!("oneauto-wireless-off-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let p = dir.join("wireless-off");
    assert_eq!(wireless_off(&p), None, "no file");
    std::fs::write(&p, "dev Wi-Fi client\n").unwrap();
    assert_eq!(wireless_off(&p).as_deref(), Some("dev Wi-Fi client"));
    std::fs::write(&p, " \n").unwrap();
    assert_eq!(wireless_off(&p), None, "an empty reason");
    std::fs::write(&p, format!("{}\nsecond\n", "x".repeat(100))).unwrap();
    assert_eq!(wireless_off(&p).unwrap().chars().count(), 48);
    std::fs::remove_dir_all(&dir).unwrap();
}
