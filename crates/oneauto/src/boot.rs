// SPDX-License-Identifier: GPL-3.0-or-later
//! Time since the kernel booted, for the G1 boot-time measurements, and the clocks the phone's
//! mic and input timestamps count on.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The first field of `/proc/uptime` ("12.34 45.67"), parsed without floating point.
pub fn parse_uptime(s: &str) -> Option<Duration> {
    let field = s.split_whitespace().next()?;
    let (secs, frac) = field.split_once('.').unwrap_or((field, ""));
    let secs: u64 = secs.parse().ok()?;
    let digits: String = frac.chars().take(9).collect();
    if !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let nanos: u32 = if digits.is_empty() { 0 } else { format!("{digits:0<9}").parse().ok()? };
    Some(Duration::new(secs, nanos))
}

/// Time since boot, or `None` where `/proc/uptime` does not exist (e.g. macOS).
pub fn since_boot() -> Option<Duration> {
    std::fs::read_to_string("/proc/uptime").ok().as_deref().and_then(parse_uptime)
}

/// CLOCK_MONOTONIC in µs: the timestamp of mic data and input reports (M2 notes 4.4, 5.2).
pub fn monotonic_us() -> u64 {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    t.tv_sec as u64 * 1_000_000 + t.tv_nsec as u64 / 1000
}

/// Wall-clock µs since 1970, LIVI's mic timestamp (`ONEAUTO_MIC_CLOCK=wall`, M2 notes 4.4).
pub fn wall_us() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_micros() as u64)
}

/// R112: `/run/oneauto/ui-up`, the root launcher's go signal; nothing radio-related runs before it.
pub const UI_UP: &str = "/run/oneauto/ui-up";
/// R127, T7 M6: the launcher's reason for leaving wireless AA off this boot (the dev Wi-Fi client, no 5 GHz AP, the
/// Bluetooth service stopped…), in its root-only directory: oneauto can write /run/oneauto, so root writes nothing there.
pub const WIRELESS_OFF: &str = "/run/oneauto-wireless/wireless-off";

/// The launcher's reason, if any: the file's first line, trimmed, at most 48 characters so Home's line fits.
pub fn wireless_off(path: &std::path::Path) -> Option<String> {
    let s = std::fs::read_to_string(path).ok()?;
    let why: String = s.lines().next()?.trim().chars().take(48).collect();
    (!why.is_empty()).then_some(why)
}

/// Writes `wireless=on|off country=XX` (mode 0644) through a temporary file and a rename, so the
/// launcher, which polls for the file, never reads it half-written. It is on tmpfs: no sync. `new_psk` adds
/// `hotspot=new`: the launcher makes a new hotspot passphrase at this start (security audit M1). N-1: `internet`
/// adds `internet=on`: oneauto-modules loads the Wi-Fi client's modules (the whole line stays within its 64 bytes).
pub fn write_ui_up(path: &std::path::Path, wireless: bool, country: &str, new_psk: bool, internet: bool) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let tmp = path.with_extension("tmp");
    let psk = if new_psk { " hotspot=new" } else { "" };
    let net = if internet { " internet=on" } else { "" };
    std::fs::write(&tmp, format!("wireless={} country={country}{psk}{net}\n", if wireless { "on" } else { "off" }))?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o644))?;
    std::fs::rename(&tmp, path)
}
