// SPDX-License-Identifier: GPL-3.0-or-later
//! The wall clock on a Pi with no clock chip (tier 2: nothing here runs before the first frame; docs/design/power-clock.md).
//!
//! Root owns the kernel clock: after ui-up, `oneauto-power` sets it from the data partition's saved time (forward only), then from an
//! I²C RTC once the late modules are in, or from ntpd on the dev image, and names its source in `SOURCE_PATH`.
//! OneAuto (unprivileged) saves the running time to the data partition now and then and at shutdown (`SAVED_PATH`), and shows the
//! time in the setting's zone, marked unverified until a real source (RTC, network or phone) has set it.

use std::ops::RangeInclusive;
use std::path::Path;
use std::time::Duration;

use jiff_core::tz::posix::TimeZone;

/// The data partition's last known time: decimal Unix seconds and a newline. OneAuto writes it; root restores it after ui-up.
pub const SAVED_PATH: &str = "/var/lib/oneauto/clock";
/// Root's word for what set the clock: "rtc", "network", "saved" or "none" (oneauto-power, in root's /run).
pub const SOURCE_PATH: &str = "/run/oneauto-clock";
/// How often the running time is saved: each save is two fsyncs on the card, so not often.
pub const SAVE_EVERY: Duration = Duration::from_secs(600);
/// Times a clock source may give: 2025-01-01 to 2100-01-01 UTC. Anything else is a reset chip or garbage.
pub const PLAUSIBLE: RangeInclusive<i64> = 1_735_689_600..=4_102_444_800;
/// The default `time_zone` setting.
pub const DEFAULT_ZONE: &str = "Asia/Kolkata";

/// The zones the settings page steps through, each with the POSIX TZ rule tzdata ends its file with (the rule in force
/// now; the footers of tzdata 2025's TZif files). No tz database ships: a POSIX rule is a few bytes and needs no file.
// shortcut: a short list, India first; any other zone is its POSIX TZ string in the setting (e.g. "<+0545>-5:45").
pub const ZONES: [(&str, &str); 21] = [
    ("Asia/Kolkata", "IST-5:30"),
    ("Asia/Kathmandu", "<+0545>-5:45"),
    ("Asia/Colombo", "<+0530>-5:30"),
    ("Asia/Dhaka", "<+06>-6"),
    ("Asia/Dubai", "<+04>-4"),
    ("Asia/Riyadh", "<+03>-3"),
    ("Asia/Singapore", "<+08>-8"),
    ("Asia/Shanghai", "CST-8"),
    ("Asia/Tokyo", "JST-9"),
    ("Australia/Sydney", "AEST-10AEDT,M10.1.0,M4.1.0/3"),
    ("Pacific/Auckland", "NZST-12NZDT,M9.5.0,M4.1.0/3"),
    ("Africa/Johannesburg", "SAST-2"),
    ("Europe/London", "GMT0BST,M3.5.0/1,M10.5.0"),
    ("Europe/Berlin", "CET-1CEST,M3.5.0,M10.5.0/3"),
    ("Europe/Paris", "CET-1CEST,M3.5.0,M10.5.0/3"),
    ("America/Sao_Paulo", "<-03>3"),
    ("America/New_York", "EST5EDT,M3.2.0,M11.1.0"),
    ("America/Chicago", "CST6CDT,M3.2.0,M11.1.0"),
    ("America/Denver", "MST7MDT,M3.2.0,M11.1.0"),
    ("America/Los_Angeles", "PST8PDT,M3.2.0,M11.1.0"),
    ("UTC", "UTC0"),
];

/// What set the clock, best last.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Source {
    /// Nothing: the kernel's own start, or the image's build time (oneauto-power's floor).
    #[default]
    None,
    /// The data partition's saved time: the time it was when OneAuto last saved, so later than that by the time the car was off.
    Saved,
    /// The phone (seam(aa-session): no Android Auto or Bluetooth message carries it, docs/design/power-clock.md).
    Phone,
    /// ntpd on the dev image.
    Network,
    /// An I²C real-time clock module.
    Rtc,
    /// f-install (L1, security review 0.10.0): the network helper's SNTP on a joined network: unauthenticated, so a
    /// guess (saved forward only) until a second source agrees (GNSS) or the maintainer confirms it (`ClockState::confirm`).
    Sntp,
    /// The GNSS receiver's first good fix (root's "gnss").
    Gnss,
    /// f-radio: an FM station's RDS time (root's "rds"), the lowest source: unauthenticated, so a guess like SNTP's
    /// until the maintainer confirms it.
    Rds,
}

impl Source {
    /// Root's word in `SOURCE_PATH`; anything else is `None`.
    pub fn parse(s: &str) -> Source {
        [Source::Saved, Source::Network, Source::Rtc, Source::Gnss, Source::Rds].into_iter().find(|w| w.word() == s.trim()).unwrap_or(Source::None)
    }

    /// A real source: not a guess from the saved time.
    pub fn verified(self) -> bool {
        matches!(self, Source::Phone | Source::Network | Source::Rtc | Source::Gnss)
    }

    pub fn word(self) -> &'static str {
        match self {
            Source::None => "none",
            Source::Saved => "saved",
            Source::Phone => "phone",
            Source::Network => "network",
            Source::Rtc => "rtc",
            Source::Sntp => "network, unconfirmed",
            Source::Gnss => "gnss",
            Source::Rds => "rds",
        }
    }
}

/// The saved time's text, "1795941000\n": digits (and surrounding white space) only, within `PLAUSIBLE`.
pub fn parse_saved(bytes: &[u8]) -> Option<i64> {
    let s = std::str::from_utf8(bytes).ok()?.trim();
    // i64's parse takes a sign, and nothing more than 10 digits is plausible.
    if s.is_empty() || s.len() > 10 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok().filter(|t| PLAUSIBLE.contains(t))
}

/// Through `data::read`: a link is never followed, a FIFO never blocks, and only a regular file of at most 32 bytes is
/// read.
pub fn read_saved(path: &Path) -> Option<i64> {
    crate::data::read(path, 32).ok().and_then(|b| parse_saved(&b))
}

/// `data::write_atomic`, so a power cut leaves the old time or the new one, and nothing planted at the file or its
/// temporary path blocks or stops it.
pub fn write_saved(path: &Path, t: i64) -> std::io::Result<()> {
    crate::data::write_atomic(path, format!("{t}\n").as_bytes())
}

/// M4 (security review 0.12.0): the time to save. A verified clock's own; a guess's (RDS, unconfirmed SNTP) never more
/// than root's base (the last trusted time, `/run/oneauto-clock-base`) plus the time since it was seen, so a forward jump
/// never sticks across a restart. No base (a test, an old root): the clock's.
pub fn to_save(now: i64, verified: bool, base: Option<(i64, std::time::Duration)>) -> i64 {
    match base {
        Some((b, since)) if !verified => now.min(b.saturating_add(since.as_secs() as i64)),
        _ => now,
    }
}

/// Time never runs backwards: the saved time is replaced only by a later one, or by a verified source's.
pub fn should_save(saved: Option<i64>, now: i64, verified: bool) -> bool {
    PLAUSIBLE.contains(&now) && saved.is_none_or(|s| now > s || (verified && now != s))
}

/// The clock OneAuto shows: the kernel's, set by root, or the phone's on top of it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClockState {
    pub source: Source,
    /// Seconds the phone's time is ahead of the kernel's; 0 unless the phone is the source.
    pub offset: i64,
    /// f-install (L1): the maintainer confirmed the network's time (Devices › Clock module): it counts as verified.
    pub confirmed: bool,
}

impl ClockState {
    pub fn now(&self, kernel: i64) -> i64 {
        kernel + self.offset
    }

    pub fn verified(&self) -> bool {
        self.source.verified() || (matches!(self.source, Source::Sntp | Source::Rds) && self.confirmed)
    }

    /// Root's source, read again. A verified one is better than the phone's, which then goes. The maintainer's confirmation
    /// stays with the network's time it was given for.
    pub fn root(&mut self, s: Source) {
        if s.verified() || self.source != Source::Phone {
            let confirmed = self.confirmed && s == self.source;
            *self = ClockState { source: s, offset: 0, confirmed };
        }
    }

    /// f-install (L1): the maintainer says the time shown is right: the network's time counts as verified from now.
    pub fn confirm(&mut self) {
        self.confirmed = matches!(self.source, Source::Sntp | Source::Rds);
    }

    /// A time from the phone, Unix seconds: taken unless implausible or root has a verified source. True if taken.
    pub fn phone(&mut self, phone: i64, kernel: i64) -> bool {
        if !PLAUSIBLE.contains(&phone) || matches!(self.source, Source::Network | Source::Rtc | Source::Gnss) {
            return false;
        }
        *self = ClockState { source: Source::Phone, offset: phone - kernel, confirmed: false };
        true
    }
}

/// The `time_zone` setting's rule: a name in `ZONES`, or a POSIX TZ string; `None` if neither.
pub fn zone(setting: &str) -> Option<TimeZone> {
    let rule = ZONES.iter().find(|z| z.0 == setting).map_or(setting, |z| z.1);
    TimeZone::parse(rule).ok()
}

pub fn valid_zone(setting: &str) -> bool {
    setting.len() <= 64 && zone(setting).is_some()
}

/// Seconds east of UTC in `tz` at `t`.
pub fn offset(tz: &TimeZone, t: i64) -> i32 {
    jiff_core::Timestamp::from_second(t).map_or(0, |ts| tz.to_offset(ts).seconds())
}

/// "14:05" in `tz`, or "--:--" for a time no source could have given (the kernel's 1970, before any restore).
pub fn hhmm(tz: &TimeZone, t: i64) -> String {
    if !PLAUSIBLE.contains(&t) {
        return "--:--".into();
    }
    let m = (t + i64::from(offset(tz, t))).rem_euclid(86_400) / 60;
    format!("{:02}:{:02}", m / 60, m % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tz(s: &str) -> TimeZone {
        zone(s).unwrap_or_else(|| panic!("{s} is not a zone"))
    }

    #[test]
    fn source_words_round_trip() {
        for s in [Source::None, Source::Saved, Source::Network, Source::Rtc] {
            assert_eq!(Source::parse(s.word()), s);
        }
        assert_eq!(Source::parse("phone"), Source::None, "root never sets the phone's time");
        assert_eq!(Source::parse("rtc\n"), Source::Rtc);
        assert_eq!(Source::parse("RTC"), Source::None);
        assert_eq!(Source::parse(""), Source::None);
        assert!(Source::Rtc.verified() && Source::Network.verified() && Source::Phone.verified());
        assert!(!Source::Saved.verified() && !Source::None.verified());
    }

    #[test]
    fn saved_time_parses_only_plausible_digits() {
        assert_eq!(parse_saved(b"1795941000\n"), Some(1_795_941_000));
        assert_eq!(parse_saved(b"  1795941000  "), Some(1_795_941_000));
        for bad in [&b""[..], b"\n", b"-1795941000", b"+1795941000", b"17959x41000", b"1795941000\n1", b"0", b"99", b"4102444801", b"99999999999999999999999", "١٧٩٥٩٤١٠٠٠".as_bytes(), b"\xff\xfe"] {
            assert_eq!(parse_saved(bad), None, "{:?}", String::from_utf8_lossy(bad));
        }
    }

    /// Outside data (the data partition is oneauto's, and a power cut can leave anything): never a panic, nothing implausible.
    #[test]
    fn saved_time_random_bytes() {
        let mut x = 0x2545_f491_4f6c_dd1du64;
        for _ in 0..20_000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let len = (x % 24) as usize;
            let bytes: Vec<u8> = (0..len).map(|i| if x >> (i % 8) & 1 == 0 { b'0' + (x >> i) as u8 % 10 } else { (x >> (i * 3 % 56)) as u8 }).collect();
            if let Some(t) = parse_saved(&bytes) {
                assert!(PLAUSIBLE.contains(&t));
            }
        }
    }

    #[test]
    fn saved_file_round_trips_and_ignores_fifos() {
        let dir = std::env::temp_dir().join(format!("oneauto-clock-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("clock");
        assert_eq!(read_saved(&p), None);
        write_saved(&p, 1_795_941_000).unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "1795941000\n");
        assert_eq!(read_saved(&p), Some(1_795_941_000));
        std::fs::write(&p, "1".repeat(100_000)).unwrap();
        assert!(crate::data::read(&p, 32).is_err(), "a larger file is refused");
        assert_eq!(read_saved(&p), None);
        // A FIFO with no writer: opening it for reading would wait for ever without O_NONBLOCK.
        let f = dir.join("fifo");
        let _ = std::fs::remove_file(&f);
        rustix::fs::mknodat(rustix::fs::CWD, &f, rustix::fs::FileType::Fifo, rustix::fs::Mode::from_raw_mode(0o600), 0).unwrap();
        assert!(crate::data::read(&f, 32).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Within 2 s, or the test fails: a planted FIFO must never hang a read or a write (review P-I3).
    fn bounded<T: Send + 'static>(what: &str, f: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(f()));
        rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap_or_else(|_| panic!("{what}: still blocked after 2 s"))
    }

    fn plant(kind: &str, at: &Path, dir: &Path) {
        match kind {
            "fifo" => rustix::fs::mknodat(rustix::fs::CWD, at, rustix::fs::FileType::Fifo, rustix::fs::Mode::from_raw_mode(0o600), 0).unwrap(),
            "symlink" => std::os::unix::fs::symlink(dir.join("victim"), at).unwrap(),
            _ => std::fs::create_dir(at).unwrap(),
        }
    }

    /// The data partition's directory is oneauto's: whatever an earlier, compromised run left at the file or at its temporary path,
    /// a read refuses it at once, and a write replaces it (a directory moved aside first) or leaves a link's target
    /// alone, never blocking.
    #[test]
    fn planted_fifo_link_or_directory_never_blocks() {
        for kind in ["fifo", "symlink", "dir"] {
            for at_tmp in [false, true] {
                let dir = std::env::temp_dir().join(format!("oneauto-plant-{}-{kind}-{at_tmp}", std::process::id()));
                let _ = std::fs::remove_dir_all(&dir);
                std::fs::create_dir_all(&dir).unwrap();
                std::fs::write(dir.join("victim"), "keep").unwrap();
                let p = dir.join("clock");
                plant(kind, &if at_tmp { dir.join("clock.tmp") } else { p.clone() }, &dir);
                let what = format!("{kind} at {}", if at_tmp { "clock.tmp" } else { "clock" });
                let q = p.clone();
                let read = bounded(&what, move || read_saved(&q));
                assert_eq!(read, None, "{what}: read");
                if kind == "symlink" && !at_tmp {
                    assert!(crate::data::read(&p, 32).is_err(), "a link is never followed, even to a regular file");
                }
                let q = p.clone();
                let wrote = bounded(&what, move || write_saved(&q, 1_795_941_000).is_ok());
                assert_eq!(std::fs::read_to_string(dir.join("victim")).unwrap(), "keep", "{what}: wrote through a link");
                assert!(wrote, "{what}: the write failed");
                assert_eq!(read_saved(&p), Some(1_795_941_000), "{what}");
                std::fs::remove_dir_all(&dir).unwrap();
            }
        }
    }

    #[test]
    fn time_never_runs_backwards() {
        assert!(should_save(None, 1_795_941_000, false));
        assert!(should_save(Some(1_795_941_000), 1_795_941_600, false));
        assert!(!should_save(Some(1_795_941_000), 1_795_941_000, false), "the same time: nothing to write");
        assert!(!should_save(Some(1_795_941_000), 1_795_000_000, false), "an unverified clock behind the saved time");
        assert!(should_save(Some(1_795_941_000), 1_795_000_000, true), "a verified source corrects a saved time");
        assert!(!should_save(None, 12, true), "the kernel's 1970 is never saved");
        assert!(!should_save(Some(1_795_941_000), 4_200_000_000, true), "nor a time past 2100");
        // M4: a guess a year ahead is saved only as far as the base and the time run since it allow.
        let ten = std::time::Duration::from_secs(600);
        assert_eq!(to_save(1_827_000_000, false, Some((1_795_941_000, ten))), 1_795_941_600, "a guess's jump never sticks");
        assert_eq!(to_save(1_795_941_300, false, Some((1_795_941_000, ten))), 1_795_941_300, "a guess within it is kept");
        assert_eq!(to_save(1_827_000_000, true, Some((1_795_941_000, ten))), 1_827_000_000, "a verified time is saved");
        assert_eq!(to_save(1_827_000_000, false, None), 1_827_000_000, "no base: as before");
    }

    #[test]
    fn phone_time_until_root_has_better() {
        let mut c = ClockState { source: Source::Saved, offset: 0, confirmed: false };
        assert!(!c.phone(12, 1_795_941_000), "a phone clock in 1970 is not taken");
        assert!(c.phone(1_795_941_090, 1_795_941_000));
        assert_eq!((c.source, c.now(1_795_941_000)), (Source::Phone, 1_795_941_090));
        c.root(Source::Saved);
        assert_eq!(c.source, Source::Phone, "root's guess doesn't replace the phone's time");
        c.root(Source::Rtc);
        assert_eq!(c, ClockState { source: Source::Rtc, offset: 0, confirmed: false });
        assert!(!c.phone(1_795_941_090, 1_795_941_000), "the RTC is better than the phone");
        let mut c = ClockState::default();
        c.root(Source::Network);
        assert_eq!(c.source, Source::Network);
        c.root(Source::None);
        assert_eq!(c.source, Source::None, "root's word, as it is");
    }

    #[test]
    fn zones_parse_and_reject() {
        for (name, rule) in ZONES {
            assert!(zone(name).is_some(), "{name}");
            assert!(zone(rule).is_some(), "{rule}");
        }
        assert!(valid_zone("Asia/Kolkata") && valid_zone("<+0545>-5:45") && valid_zone(DEFAULT_ZONE));
        assert!(!valid_zone("Asia/Nowhere") && !valid_zone("") && !valid_zone("EST5EDT") && !valid_zone(&"A".repeat(65)));
    }

    #[test]
    fn local_time_follows_the_rules() {
        // 2026-11-29 08:30 UTC is 14:00 in Kolkata.
        assert_eq!(hhmm(&tz("Asia/Kolkata"), 1_795_941_000), "14:00");
        assert_eq!(offset(&tz("Asia/Kathmandu"), 1_795_941_000), 5 * 3600 + 45 * 60);
        // New York: EDT from 2026-03-08 07:00 UTC to 2026-11-01 06:00 UTC (checked with macOS date and tzdata).
        let ny = tz("America/New_York");
        assert_eq!([1_772_953_199, 1_772_953_200, 1_793_512_799, 1_793_512_800].map(|t| offset(&ny, t) / 3600), [-5, -4, -4, -5]);
        // Sydney, the southern rule across the new year: AEDT to 2026-04-04 16:00 UTC, again from 2026-10-03 16:00 UTC.
        let syd = tz("Australia/Sydney");
        assert_eq!([1_775_318_399, 1_775_318_400, 1_791_043_199, 1_791_043_200].map(|t| offset(&syd, t) / 3600), [11, 10, 10, 11]);
        assert_eq!(hhmm(&ny, 1_793_512_800), "01:00");
        assert_eq!(hhmm(&tz("UTC"), 12), "--:--", "the kernel's 1970: no time at all");
    }

    /// The setting is outside data too (the file on the data partition): no panic on any string.
    #[test]
    fn zone_random_strings() {
        const CHARS: &[u8] = b"ACEIMSTUZ<>+-:,./0123456789Jj \xc3\xa9";
        let mut x = 0x9e37_79b9_7f4a_7c15u64;
        for _ in 0..20_000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let s: Vec<u8> = (0..(x % 40) as usize).map(|i| CHARS[((x >> (i % 60)) as usize + i) % CHARS.len()]).collect();
            if let Some(z) = zone(&String::from_utf8_lossy(&s)) {
                hhmm(&z, 1_795_941_000);
                hhmm(&z, i64::MAX);
                hhmm(&z, i64::MIN);
            }
        }
    }

    /// f-install (L1): a joined network's SNTP time is a guess: shown unverified and saved forward only, until the maintainer
    /// confirms it or GNSS (root's "gnss") sets the clock; root's own ntpd on the dev image stays verified.
    #[test]
    fn a_networks_time_needs_a_second_source_or_the_owner() {
        let mut c = ClockState::default();
        c.root(Source::Sntp);
        assert!(!c.verified(), "SNTP alone is a guess");
        assert!(should_save(Some(2_000_000_000), 2_000_000_100, c.verified()), "forward: saved");
        assert!(!should_save(Some(2_000_000_000), 1_900_000_000, c.verified()), "back: not saved");
        c.confirm();
        assert!(c.verified(), "the maintainer confirmed it");
        c.root(Source::Sntp);
        assert!(c.verified(), "read again: still confirmed");
        c.root(Source::Saved);
        c.root(Source::Sntp);
        assert!(!c.verified(), "a confirmation is for the time it was given for");
        assert_eq!(Source::parse("gnss"), Source::Gnss);
        assert!(Source::Gnss.verified() && Source::Network.verified());
        // f-radio: root's "rds" is known, and a guess the maintainer may confirm as the network's.
        let mut rds = ClockState::default();
        rds.root(Source::parse("rds"));
        assert!(rds.source == Source::Rds && !rds.verified());
        rds.confirm();
        assert!(rds.verified());
        let mut saved = ClockState::default();
        saved.confirm();
        assert!(!saved.confirmed, "nothing to confirm but the network's time");
    }
}
