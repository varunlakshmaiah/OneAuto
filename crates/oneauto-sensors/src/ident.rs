// SPDX-License-Identifier: GPL-3.0-or-later
//! Telling the I2C parts apart from what they answer to reads alone (the Devices page's Detect: nothing is written to
//! an address until its device is added), the ADS1115's conversions, and root's list of GPIO inputs. Pure; the sensor
//! process does the I/O.
//!
//! Bus 1 (docs/user/pi4-pin-plan.md): the motion sensor at 0x69 (AD0 tied to 3.3 V), a clock module at 0x68, an ADS1115 at
//! 0x48. An MPU-6050 left at 0x68 answers WHO_AM_I (0x75) with 0x68; a DS3231 or DS1307 has no register there, and its
//! first seven registers are a BCD time.

/// The clock module's and the ADC's addresses.
pub const RTC: u16 = 0x68;
pub const ADC: u16 = 0x48;

fn bcd(b: u8, lo: u8, hi: u8) -> bool {
    let (t, u) = (b >> 4, b & 0x0f);
    t <= 9 && u <= 9 && (lo..=hi).contains(&(t * 10 + u))
}

/// Registers 0x00 to 0x12 of a DS3231 (0x00 to 0x06 are a DS1307's time too): "DS3231", "DS1307", or `None` if the
/// first seven are not a BCD time. A DS3231's status register (0x0F) has bits 6 to 4 clear and its temperature
/// (0x11) is -40 to 85 °C; a DS1307 has RAM there. shortcut: a DS1307 whose RAM happens to look so reads as a DS3231;
/// the kernel's driver, given the wrong one, says so in the log (to verify on the bench).
pub fn rtc_kind(r: &[u8]) -> Option<&'static str> {
    if r.len() < 7 {
        return None;
    }
    let hour = if r[2] & 0x40 != 0 { bcd(r[2] & 0x1f, 1, 12) } else { bcd(r[2] & 0x3f, 0, 23) };
    let time = bcd(r[0] & 0x7f, 0, 59) && bcd(r[1], 0, 59) && hour && (1..=7).contains(&r[3]) && bcd(r[4], 1, 31) && bcd(r[5] & 0x1f, 1, 12) && bcd(r[6], 0, 99);
    if !time {
        return None;
    }
    let ds3231 = r.len() >= 0x13 && r[0x0f] & 0x70 == 0 && (-40..=85).contains(&(r[0x11] as i8));
    Some(if ds3231 { "DS3231" } else { "DS1307" })
}

/// An ADS1115 (or ADS1015) from its threshold registers (0x02, 0x03), which keep their power-on values: OneAuto never
/// writes them.
pub fn is_ads1x15(lo: u16, hi: u16) -> bool {
    lo == 0x8000 && hi == 0x7fff
}

/// The config word for one single-shot conversion of input `ch` (0 to 3) against ground, ±4.096 V full scale, 128 a
/// second, comparator off.
pub fn ads_config(ch: u8) -> u16 {
    0x8000 | ((0x4 + u16::from(ch & 3)) << 12) | 0x0200 | 0x0100 | 0x0080 | 0x0003
}

/// The conversion register's count to volts (±4.096 V full scale).
pub fn ads_volts(raw: i16) -> f64 {
    f64::from(raw) * 4.096 / 32768.0
}

/// Root's list of the GPIO inputs it set up (oneauto-power): lines "<role> <BCM pin> <sysfs number>", the roles
/// ignition, reverse, lights and button. Anything else is skipped.
pub fn gpio_inputs(text: &str) -> Vec<(&str, u8, u32)> {
    text.lines()
        .filter_map(|l| {
            let mut p = l.split(' ');
            let role = p.next().filter(|r| ["ignition", "reverse", "lights", "button"].contains(r))?;
            let pin = p.next()?.parse().ok().filter(|&b: &u8| b <= 27)?;
            let n = p.next()?.parse().ok().filter(|&n: &u32| n < 4096)?;
            p.next().is_none().then_some((role, pin, n))
        })
        .take(4)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clocks_by_their_registers() {
        // 23:59:58, Tuesday 31 December 2024; DS3231's status 0x88 (OSF, EN32kHz) and 25 °C.
        let mut r = [0x58, 0x59, 0x23, 0x03, 0x31, 0x12, 0x24, 0, 0, 0, 0, 0, 0, 0, 0x1c, 0x88, 0, 0x19, 0x40];
        assert_eq!(rtc_kind(&r), Some("DS3231"));
        r[0x0f] = 0xff; // a DS1307's RAM
        assert_eq!(rtc_kind(&r), Some("DS1307"));
        r[2] = 0x72; // 12-hour mode, 12 PM
        assert_eq!(rtc_kind(&r), Some("DS1307"));
        r[3] = 0; // no weekday 0
        assert_eq!(rtc_kind(&r), None);
        assert_eq!(rtc_kind(&[0x68; 19]), None, "an MPU-6050's bytes are not a time");
        assert_eq!(rtc_kind(&[0xff; 19]), None, "nothing on the bus");
        assert_eq!(rtc_kind(&[0; 3]), None);
    }

    #[test]
    fn adc_identity_config_and_volts() {
        assert!(is_ads1x15(0x8000, 0x7fff) && !is_ads1x15(0xffff, 0xffff) && !is_ads1x15(0, 0));
        assert_eq!(ads_config(0), 0xc383);
        assert_eq!(ads_config(3), 0xf383);
        assert_eq!(ads_volts(16384), 2.048);
        assert_eq!(ads_volts(-32768), -4.096);
    }

    #[test]
    fn gpio_list_is_strict() {
        let t = "ignition 17 529\nreverse 16 528\nlights 20 532\nbutton 5 517\nlatch 27 539\nignition x 1\nlights 99 1\n";
        assert_eq!(gpio_inputs(t), [("ignition", 17, 529), ("reverse", 16, 528), ("lights", 20, 532), ("button", 5, 517)]);
        assert!(gpio_inputs("ignition 17 529 extra\n").is_empty());
    }
}
