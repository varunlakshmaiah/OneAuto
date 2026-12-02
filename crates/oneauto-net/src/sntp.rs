// SPDX-License-Identifier: GPL-3.0-or-later
//! SNTP (RFC 4330), once the client link has an address (N16): one 48-byte request to a server, one reply. The reply
//! is believed only if it answers this request (its origin timestamp is the random one sent), comes from a
//! synchronised server (stratum 1–15, leap indicator not "unsynchronised", mode "server"), and gives a time between
//! the image's build and ten years after it (oneauto-power's bounds). Unauthenticated, like all SNTP: the network can
//! still lie within those bounds, which HTTPS's certificate dates then meet.

/// Seconds from 1900 (NTP's era 0) to 1970.
const UNIX_FROM_NTP: u64 = 2_208_988_800;
/// Ten years: the most a unit runs an image before a newer one, as oneauto-power caps the saved time.
pub const SPAN: u64 = 315_576_000;
/// The servers asked, in turn (docs/design/network-design.md §3.7: the only host the helper contacts itself).
pub const SERVER: &str = "pool.ntp.org:123";

/// The request: version 4, mode 3 (client), and `nonce` as the transmit timestamp, which the server copies into its
/// reply's origin timestamp.
pub fn request(nonce: [u8; 8]) -> [u8; 48] {
    let mut r = [0u8; 48];
    r[0] = 0x23; // LI 0, VN 4, mode 3
    r[40..48].copy_from_slice(&nonce);
    r
}

/// The Unix time in `reply`, or why it is refused.
pub fn parse(reply: &[u8], nonce: [u8; 8], floor: u64) -> Result<u64, &'static str> {
    if reply.len() < 48 {
        return Err("short reply");
    }
    let (li, vn, mode) = (reply[0] >> 6, (reply[0] >> 3) & 7, reply[0] & 7);
    if mode != 4 || !(3..=4).contains(&vn) {
        return Err("not a server's reply");
    }
    if li == 3 || !(1..=15).contains(&reply[1]) {
        return Err("the server isn't synchronised");
    }
    if reply[24..32] != nonce {
        return Err("not an answer to this request");
    }
    let secs = u64::from(u32::from_be_bytes([reply[40], reply[41], reply[42], reply[43]]));
    if secs == 0 {
        return Err("no transmit time");
    }
    // Era 0 ends in 2036; past it the seconds wrap: the era is the one nearer the build.
    let t = [secs, secs + (1 << 32)].into_iter().filter_map(|s| s.checked_sub(UNIX_FROM_NTP)).min_by_key(|t| t.abs_diff(floor)).ok_or("before 1970")?;
    if t < floor {
        return Err("before the image was built");
    }
    if t > floor.saturating_add(SPAN) {
        return Err("more than ten years after the image was built");
    }
    Ok(t)
}

/// A year: how far past the last trusted time a network's answer may move the clock.
pub const YEAR: u64 = 31_557_600;
/// How far back a network's answer may move the clock (a clock left a little fast).
pub const BACK: u64 = 2 * 86_400;

/// L1 (security review 0.10.0): a network's time, sanity-bounded against the build (`floor`) and `now`: M4 (security
/// review 0.12.0) root's base, the last trusted time (never a guess's clock), else the kernel's clock. The network may
/// move it forward at most a year (a car unused for longer shows an unverified clock once), and back at most two days
/// (a hostile network setting it back to the build would make every newer certificate look not yet valid).
pub fn sane(t: u64, floor: u64, now: u64) -> Result<(), &'static str> {
    let base = now.max(floor);
    if t < floor {
        Err("before the image was built")
    } else if t > base.saturating_add(YEAR) {
        Err("more than a year past the last trusted time")
    } else if t.saturating_add(BACK) < base {
        Err("more than two days before the last trusted time")
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_networks_time_is_bounded_by_the_last_trusted_one() {
        let (floor, now) = (FLOOR, FLOOR + 400 * 86_400);
        assert!(sane(now + 30, floor, now).is_ok());
        assert!(sane(now + YEAR, floor, now).is_ok(), "a car unused for a year");
        assert!(sane(now + YEAR + 1, floor, now).is_err(), "years ahead: refused");
        assert!(sane(now - BACK, floor, now).is_ok());
        assert!(sane(now - BACK - 1, floor, now).is_err(), "back to the build: refused");
        assert!(sane(floor - 1, floor, floor - 1).is_err(), "before the build");
        // A kernel still at the epoch (no saved time): the build is the base.
        assert!(sane(floor + 10, floor, 5).is_ok());
        assert!(sane(floor + YEAR + 1, floor, 5).is_err());
    }

    const NONCE: [u8; 8] = [1, 2, 3, 4, 5, 6, 7, 8];
    const FLOOR: u64 = 1_780_000_000; // 2026

    fn reply(ntp_secs: u32) -> [u8; 48] {
        let mut r = [0u8; 48];
        r[0] = 0x24; // LI 0, VN 4, mode 4
        r[1] = 2;
        r[24..32].copy_from_slice(&NONCE);
        r[40..44].copy_from_slice(&ntp_secs.to_be_bytes());
        r
    }

    #[test]
    fn request_layout() {
        let r = request(NONCE);
        assert_eq!((r[0], &r[40..48]), (0x23, &NONCE[..]));
    }

    #[test]
    fn a_good_reply() {
        let t = 1_796_000_000u64; // late 2026
        assert_eq!(parse(&reply((t + UNIX_FROM_NTP) as u32), NONCE, FLOOR), Ok(t));
    }

    #[test]
    fn era_1_after_2036() {
        let t = 2_100_000_000u64; // 2036-07, past era 0's end (2_085_978_496)
        let wrapped = ((t + UNIX_FROM_NTP) - (1 << 32)) as u32;
        assert_eq!(parse(&reply(wrapped), NONCE, 2_090_000_000), Ok(t));
    }

    #[test]
    fn bad_replies() {
        let good = reply((1_796_000_000 + UNIX_FROM_NTP) as u32);
        let mut r = good;
        r[24] ^= 1;
        assert_eq!(parse(&r, NONCE, FLOOR), Err("not an answer to this request"));
        let mut r = good;
        r[1] = 0; // kiss-o'-death
        assert!(parse(&r, NONCE, FLOOR).is_err());
        let mut r = good;
        r[1] = 16;
        assert!(parse(&r, NONCE, FLOOR).is_err());
        let mut r = good;
        r[0] = 0xe4; // LI 3
        assert!(parse(&r, NONCE, FLOOR).is_err());
        let mut r = good;
        r[0] = 0x23; // mode 3: our own request echoed
        assert!(parse(&r, NONCE, FLOOR).is_err());
        assert!(parse(&good[..47], NONCE, FLOOR).is_err());
        assert_eq!(parse(&reply((FLOOR - 10 + UNIX_FROM_NTP) as u32), NONCE, FLOOR), Err("before the image was built"));
        assert!(parse(&reply((FLOOR + SPAN + 10 + UNIX_FROM_NTP) as u32), NONCE, FLOOR).is_err());
        assert!(parse(&reply(0), NONCE, FLOOR).is_err());
    }

    #[test]
    fn random_bytes_never_panic_and_never_pass_unbounded() {
        let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
        for n in 0..50_000 {
            let mut b = vec![0u8; (n % 80) as usize];
            for v in b.iter_mut() {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                *v = x as u8;
            }
            if b.len() >= 32 && n % 3 == 0 {
                b[24..32].copy_from_slice(&NONCE); // some get past the nonce
            }
            if let Ok(t) = parse(&b, NONCE, FLOOR) {
                assert!((FLOOR..=FLOOR + SPAN).contains(&t));
            }
        }
    }
}
