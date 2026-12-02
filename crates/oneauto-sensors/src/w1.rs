// SPDX-License-Identifier: GPL-3.0-or-later
//! A DS18B20 temperature probe on 1-Wire (the kernel's w1-gpio and w1_therm, sysfs): ambient or cabin air. The
//! sensor process lists `/sys/bus/w1/devices/28-*` and reads each one's `temperature` (newer kernels) or `w1_slave`.

/// Family 28 is the DS18B20; ids are 28-xxxxxxxxxxxx.
pub fn is_probe(name: &str) -> bool {
    name.strip_prefix("28-").is_some_and(|id| id.len() == 12 && id.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// °C from either file's text. `w1_slave` must say `crc=.. YES`. 85 °C exactly is the chip's power-on value, not a
/// reading, and anything outside its -55 to 125 °C is noise.
pub fn parse(text: &str) -> Option<f64> {
    let milli: i64 = if text.contains("crc=") {
        let mut l = text.lines();
        if !l.next()?.trim_end().ends_with("YES") {
            return None;
        }
        l.next()?.rsplit_once("t=")?.1.trim().parse().ok()?
    } else {
        text.trim().parse().ok()?
    };
    (milli != 85_000 && (-55_000..=125_000).contains(&milli)).then_some(milli as f64 / 1000.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_both_files_and_refuses_bad_ones() {
        assert_eq!(parse("72 01 4b 46 7f ff 0e 10 57 : crc=57 YES\n72 01 4b 46 7f ff 0e 10 57 t=23125\n"), Some(23.125));
        assert_eq!(parse("72 01 4b 46 7f ff 0e 10 57 : crc=57 NO\n72 01 4b 46 7f ff 0e 10 57 t=23125\n"), None);
        assert_eq!(parse("-1250\n"), Some(-1.25));
        assert_eq!(parse("85000\n"), None, "power-on value");
        assert_eq!(parse("999999"), None);
        assert_eq!(parse(""), None);
        assert!(is_probe("28-0316a2794bff") && !is_probe("w1_bus_master1") && !is_probe("28-../../x"));
    }
}
