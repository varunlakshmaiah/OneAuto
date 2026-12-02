// SPDX-License-Identifier: GPL-3.0-or-later
//! The crash and restart counts on the data partition (`/var/lib/oneauto/health.toml`), written atomically (data::write_atomic: a
//! power cut leaves the old file or the new one), and the crash-loop guard. Tier 2: read and written only by the
//! health thread, after the first frame.
//!
//! Time here is OneAuto's running time: seconds of uptime, summed over boots. The Pi has no clock that survives a
//! power cut, so "within M minutes" counts minutes the Pi was on, which only ever brings crashes closer together.

use std::path::Path;

use serde::{Deserialize, Serialize};

/// The crash-loop guard: this many crashes (OneAuto restarts and watchdog resets) within this many seconds of running
/// time start OneAuto in safe mode. A crash loop at start comes round in about 2 s, a watchdog reset loop in about a
/// minute: both reach it long before the window ends; three crashes in a long drive don't.
pub const CRASH_LOOP: (usize, u64) = (3, 10 * 60);
/// B-H1: this many unclean stops in a row, each within this many seconds of its boot's start (its running time at the
/// store's last write), start in safe mode too: a hang nothing could mark (the kernel's, or a data partition the feeder
/// can't write) that comes back at every boot. In a car every stop is a power cut, but one ends a boot that ran a
/// drive: the cut while cranking the engine makes one short stop, a few stalls in a row a few, never five.
pub const SHORT_STOPS: (u64, u64) = (5, 60);
/// The last errors kept, and the longest each may be.
pub const ERRORS: usize = 8;
const ERROR_CHARS: usize = 160;
/// A file bigger than this is not ours: start afresh rather than read it.
const MAX_FILE: u64 = 64 * 1024;
/// SIGTERM's exit status: killall (tools/dev-push.sh, init's shutdown) stopping OneAuto is no crash.
const STOPPED: i32 = 128 + 15;
/// No real running time or count gets near this (35,000 years of seconds), and TOML stores it (review R-M1): every sum
/// here stops at it.
pub const MAX_PLAUSIBLE: u64 = 1 << 40;
/// A file with a value above this (17,000 years of seconds) is planted or broken, and read as a fresh start (re-review
/// F-M3): one at the sums' cap would freeze the running time there, and keep every crash recent for good.
pub const MAX_LOADED: u64 = 1 << 39;

/// PM_RSTS (the bootloader's `chosen/bootloader/rsts`): the power-on reset, and the watchdog's full reset. Linux's own
/// reboot goes through the same watchdog reset (bcm2835_wdt's restart handler), so a deliberate reboot is told from a
/// timeout by the shutdown's marker (`clean`). The partition number is spread over the even bits 0 to 10, so only
/// these two odd bits are read. On the maintainer's Pi a watchdog reset reads 0x1000 too, so a power-on is never trusted
/// to clear anything (B-H1): only the watchdog bit is used, as one more sign of a hang. shortcut: the bits are the firmware's undocumented ones (barebox's rpi-common.c);
/// the hardware test plan has the check that confirms them on the Pi.
pub const RSTS_POWER_ON: u32 = 0x1000;
pub const RSTS_WATCHDOG: u32 = 0x20;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Counts {
    /// Boots that reached OneAuto's tier 2.
    pub boots: u64,
    /// OneAuto exits init restarted it after (the launcher's count), deliberate stops included.
    pub process_restarts: u64,
    /// Boots that found no clean-shutdown marker: the stop before was nobody's choice (the watchdog, a kernel panic or a
    /// power cut). Older files call it `watchdog_reboots`.
    #[serde(alias = "watchdog_reboots")]
    pub unclean_stops: u64,
    /// Decoder errors, each followed by a restart or a new decoder.
    pub decoder_restarts: u64,
    /// Sessions that ended with an error.
    pub session_errors: u64,
    /// ALSA underruns on the output (EPIPE), each recovered.
    pub audio_underruns: u64,
}

impl Counts {
    pub fn plus(self, decoder: u64, session: u64, audio: u64) -> Self {
        Counts {
            decoder_restarts: self.decoder_restarts.saturating_add(decoder),
            session_errors: self.session_errors.saturating_add(session),
            audio_underruns: self.audio_underruns.saturating_add(audio),
            ..self
        }
    }
}

/// The file. The plain values come first: TOML wants them before the `[counts]` table.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Store {
    /// The boot these were last written in (`/proc/sys/kernel/random/boot_id`).
    pub boot_id: String,
    /// Running time when that boot started, and at the last write.
    pub boot_start_s: u64,
    pub run_s: u64,
    /// OneAuto exits of that boot already counted, from the launcher's `/run/oneauto-exits`.
    pub exits_seen: u64,
    /// When the last crashes were, in running time, oldest first: the guard's window.
    pub crashes: Vec<u64>,
    /// The watchdog's feeder stopped in that boot: a loop hung, and the reset that followed was the watchdog's (set the
    /// moment it stops feeding, 15 s before the reset; the next start takes it).
    pub stalled: bool,
    /// Unclean stops in a row that each came within `SHORT_STOPS.1` of a boot's start.
    pub short_stops: u64,
    /// The last errors, oldest first.
    pub errors: Vec<String>,
    pub counts: Counts,
}

/// What this start finds on the Pi, read by `Facts::read` (health/mod.rs).
#[derive(Debug, Clone, Default)]
pub struct Facts {
    pub boot_id: String,
    pub uptime_s: u64,
    /// The launcher's count of OneAuto exits this boot, and the last one's status; `None` without the file.
    pub exits: Option<(u64, i32)>,
    pub rsts: Option<u32>,
    /// The last shutdown was a deliberate one (init's shutdown lines left the marker).
    pub clean: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Reset {
    PowerOn,
    Watchdog,
    Other,
}

pub fn reset(rsts: u32) -> Reset {
    if rsts & RSTS_POWER_ON != 0 {
        Reset::PowerOn
    } else if rsts & RSTS_WATCHDOG != 0 {
        Reset::Watchdog
    } else {
        Reset::Other
    }
}

fn status_text(status: i32) -> String {
    if status > 128 { format!("signal {}", status - 128) } else { format!("status {status}") }
}

impl Store {
    /// Reads the file; anything missing, too big or unreadable is a fresh start, said once in the log.
    pub fn load(path: &Path) -> Store {
        let read = || -> Result<Store, String> {
            // data::read: a FIFO, a link or a directory planted here fails at once instead of blocking the start.
            let text = crate::data::read_text(path, MAX_FILE).map_err(|e| e.to_string())?;
            toml::from_str(&text).map_err(|e: toml::de::Error| e.message().to_string())
        };
        let mut s = read().and_then(|s| if s.plausible() { Ok(s) } else { Err(format!("a value over {MAX_LOADED}")) }).unwrap_or_else(|e| {
            log::info!("health: {}: {e}; counting from zero", path.display());
            Store::default()
        });
        let run_s = s.run_s;
        s.crashes.retain(|&t| t <= run_s); // dated after the file's own running time: planted
        s.trim();
        s
    }

    fn plausible(&self) -> bool {
        let c = &self.counts;
        [self.boot_start_s, self.run_s, self.exits_seen, self.short_stops, c.boots, c.process_restarts, c.unclean_stops, c.decoder_restarts, c.session_errors, c.audio_underruns]
            .iter()
            .all(|&v| v <= MAX_LOADED)
    }

    /// Running time now, `uptime_s` into this boot.
    pub fn now(&self, uptime_s: u64) -> u64 {
        self.boot_start_s.saturating_add(uptime_s).min(MAX_PLAUSIBLE)
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        crate::data::write_atomic(path, toml::to_string(self).map_err(std::io::Error::other)?.as_bytes())
    }

    /// The accounting at one OneAuto start; true: start in safe mode.
    pub fn start(&mut self, f: &Facts) -> bool {
        let new_boot = self.boot_id != f.boot_id;
        if new_boot {
            let first = self.counts.boots == 0; // a fresh card: no shutdown before it to leave a marker
            let ran = self.run_s.saturating_sub(self.boot_start_s); // the last boot's running time at its last write
            let stalled = std::mem::take(&mut self.stalled);
            (self.boot_id, self.boot_start_s, self.exits_seen) = (f.boot_id.clone(), self.run_s, 0);
            self.counts.boots = self.counts.boots.saturating_add(1).min(MAX_PLAUSIBLE);
            let rsts = f.rsts.map_or("unknown".into(), |r| format!("{r:#x}"));
            // The marker, not PM_RSTS: on the Pi a watchdog reset read 0x1000, as a clean reboot does.
            if !f.clean && !first {
                self.counts.unclean_stops = self.counts.unclean_stops.saturating_add(1).min(MAX_PLAUSIBLE);
                self.error(format!("unclean stop before this boot (no clean-shutdown marker, rsts {rsts}): the watchdog, a kernel panic or a power cut"));
            }
            // B-H1: what tells a hang from a power cut is the feeder's mark (it stopped feeding, so the reset was the
            // watchdog's), or the firmware's watchdog bit where it sets one. A deliberate stop, or a power cut after a
            // boot that ran a minute or more (the car switched off and on), starts afresh: safe mode lasts until then.
            if stalled || (!f.clean && f.rsts.map(reset) == Some(Reset::Watchdog)) {
                let why = if stalled { "a loop hung and the feeder stopped" } else { "the reset bit" };
                self.crashed(self.boot_start_s, format!("a watchdog reset before this boot ({why}, rsts {rsts})"));
            } else if f.clean || ran >= SHORT_STOPS.1 {
                (self.crashes, self.short_stops) = (Vec::new(), 0);
            } else if !first {
                self.short_stops = self.short_stops.saturating_add(1).min(MAX_PLAUSIBLE);
            }
        }
        let now = self.now(f.uptime_s);
        self.run_s = self.run_s.max(now);
        self.crashes.retain(|&t| t <= now);
        // Without the launcher's file (a pushed binary on an older image), a second start in one boot followed an exit.
        let exits = f.exits.map_or(self.exits_seen + u64::from(!new_boot), |e| e.0);
        if exits > self.exits_seen {
            let n = exits - self.exits_seen;
            self.counts.process_restarts = self.counts.process_restarts.saturating_add(n).min(MAX_PLAUSIBLE);
            let status = f.exits.map(|(_, s)| s);
            let how = status.map_or(String::new(), |s| format!(", the last with {}", status_text(s)));
            let text = format!("OneAuto restarted after {n} exit{}{how}", if n == 1 { "" } else { "s" });
            if status == Some(STOPPED) {
                self.error(format!("{text} (stopped, not a crash)"));
            } else {
                for _ in 0..n.min(CRASH_LOOP.0 as u64) {
                    self.crashes.push(now);
                }
                self.error(text);
            }
            self.exits_seen = exits.min(MAX_PLAUSIBLE);
        }
        self.trim();
        self.crash_loop(now)
    }

    /// True when the last `CRASH_LOOP.0` crashes all fall within the window before `now`, or the last `SHORT_STOPS.0`
    /// boots all stopped uncleanly within `SHORT_STOPS.1`.
    pub fn crash_loop(&self, now: u64) -> bool {
        self.crashes.iter().filter(|&&t| t <= now && now - t < CRASH_LOOP.1).count() >= CRASH_LOOP.0 || self.short_stops >= SHORT_STOPS.0
    }

    fn crashed(&mut self, at: u64, why: String) {
        self.crashes.push(at);
        self.error(why);
    }

    /// Keeps the last `ERRORS`, each cut to `ERROR_CHARS`.
    pub fn error(&mut self, text: String) {
        self.errors.push(text.chars().take(ERROR_CHARS).collect());
        self.trim();
    }

    fn trim(&mut self) {
        let cut = |n: usize, len: usize| len.saturating_sub(n);
        self.crashes.drain(..cut(CRASH_LOOP.0, self.crashes.len()));
        self.errors.drain(..cut(ERRORS, self.errors.len()));
        self.errors.iter_mut().for_each(|e| *e = e.chars().take(ERROR_CHARS).collect());
    }
}

/// `/run/oneauto-exits`, the launcher's "COUNT STATUS".
pub fn parse_exits(s: &str) -> Option<(u64, i32)> {
    let mut f = s.split_whitespace();
    Some((f.next()?.parse().ok()?, f.next()?.parse().ok()?))
}

/// A device tree u32 cell: 4 bytes, big-endian.
pub fn parse_rsts(b: &[u8]) -> Option<u32> {
    Some(u32::from_be_bytes(b.try_into().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    const POR: Option<u32> = Some(RSTS_POWER_ON);
    const WDOG: Option<u32> = Some(RSTS_WATCHDOG);

    fn facts(boot: &str, uptime_s: u64, exits: Option<(u64, i32)>, rsts: Option<u32>, clean: bool) -> Facts {
        Facts { boot_id: boot.into(), uptime_s, exits, rsts, clean }
    }

    #[test]
    fn a_first_boot_counts_a_boot_and_nothing_else() {
        let mut s = Store::default();
        assert!(!s.start(&facts("b1", 3, None, POR, false)));
        assert_eq!(s.counts, Counts { boots: 1, ..Counts::default() });
        assert!(s.errors.is_empty() && s.crashes.is_empty());
    }

    #[test]
    fn restarts_come_from_the_launchers_count() {
        let mut s = Store::default();
        s.start(&facts("b1", 3, None, POR, false));
        // Two exits before this start reached tier 2 (one of them crashed before its first frame).
        assert!(!s.start(&facts("b1", 9, Some((2, 139)), POR, false)));
        assert_eq!((s.counts.boots, s.counts.process_restarts, s.exits_seen), (1, 2, 2));
        assert_eq!(s.errors, ["OneAuto restarted after 2 exits, the last with signal 11"]);
        // The same count again (the file did not move): nothing new.
        s.start(&facts("b1", 12, Some((2, 139)), POR, false));
        assert_eq!(s.counts.process_restarts, 2);
    }

    #[test]
    fn without_the_launchers_file_a_second_start_is_a_restart() {
        let mut s = Store::default();
        s.start(&facts("b1", 3, None, None, false));
        s.start(&facts("b1", 20, None, None, false));
        assert_eq!(s.counts.process_restarts, 1);
    }

    #[test]
    fn three_crashes_in_ten_minutes_is_safe_mode_until_a_power_cycle() {
        let mut s = Store::default();
        assert!(!s.start(&facts("b1", 2, None, POR, false)));
        assert!(!s.start(&facts("b1", 4, Some((1, 101)), POR, false)));
        assert!(!s.start(&facts("b1", 6, Some((2, 101)), POR, false)));
        assert!(s.start(&facts("b1", 8, Some((3, 101)), POR, false)), "the third crash");
        // A watchdog reset keeps it: the crashes are still within the window.
        assert!(s.start(&facts("b2", 15, None, WDOG, false)));
        // Switching the car off and on, after a boot that ran a while, clears it.
        s.run_s += 100;
        assert!(!s.start(&facts("b3", 2, None, POR, false)));
        assert!(s.crashes.is_empty());
    }

    /// B-H1: the Pi says 0x1000 after a watchdog reset too, so the feeder's own mark is what counts: it stops feeding
    /// 40 s into each boot (a loop hung), marks the store and flushes it, and 15 s later the watchdog resets the Pi.
    /// The third such reset in ten minutes starts in safe mode; the car switched off and on after a boot that ran
    /// without a hang, or a deliberate restart, leaves it.
    #[test]
    fn three_watchdog_resets_in_ten_minutes_reach_safe_mode() {
        let mut s = Store::default();
        assert!(!s.start(&facts("b1", 3, None, POR, false)));
        for (n, boot) in ["b2", "b3", "b4"].into_iter().enumerate() {
            (s.stalled, s.run_s) = (true, s.boot_start_s + 40);
            assert_eq!(s.start(&facts(boot, 3, None, POR, false)), n == 2, "{boot}");
            assert!(!s.stalled, "the mark is taken");
        }
        assert_eq!((s.crashes.len(), s.counts.unclean_stops), (3, 3));
        assert!(s.errors.iter().any(|e| e.contains("watchdog reset")), "{:?}", s.errors);
        // The safe-mode boot runs five minutes without a hang; then the car is switched off and on.
        s.run_s = s.boot_start_s + 300;
        assert!(!s.start(&facts("b5", 3, None, POR, false)), "a power cut after a boot that ran is a power cycle");
        for boot in ["b6", "b7", "b8"] {
            (s.stalled, s.run_s) = (true, s.boot_start_s + 40);
            s.start(&facts(boot, 3, None, POR, false));
        }
        assert!(s.crash_loop(s.run_s) && s.start(&facts("b8", 9, None, POR, false)), "in safe mode again");
        s.run_s += 20;
        assert!(!s.start(&facts("b9", 3, None, POR, true)), "a deliberate restart (the clean marker) leaves it");
    }

    /// A hang nothing could mark (the kernel's own, or the data partition the feeder writes to): boots that each end
    /// uncleanly within a minute, five in a row, start in safe mode; one that ran longer, or a deliberate stop, breaks
    /// the run.
    #[test]
    fn short_unclean_stops_in_a_row_reach_safe_mode() {
        let mut s = Store::default();
        s.start(&facts("b1", 3, None, POR, false));
        let boot = |s: &mut Store, n: u32, ran: u64, clean: bool| {
            s.run_s = s.boot_start_s + ran;
            s.start(&facts(&format!("b{n}"), 3, None, POR, clean))
        };
        for n in 2..=5 {
            assert!(!boot(&mut s, n, 20, false), "b{n}");
        }
        assert!(boot(&mut s, 6, 20, false), "the fifth short unclean stop in a row");
        assert!(boot(&mut s, 7, 20, false), "and the sixth");
        assert!(!boot(&mut s, 8, 61, false), "a boot that ran over a minute ends the run");
        for n in 9..=12 {
            assert!(!boot(&mut s, n, 20, false), "b{n}");
        }
        assert!(!boot(&mut s, 13, 20, true), "a deliberate stop ends it too");
        assert_eq!(s.crashes.len(), 0, "none of these is a crash");
    }

    /// B-H1: a car without ignition wiring, where every stop is a power cut. A year of daily use: a cut a few seconds
    /// into a boot at every engine start (the crank dip), three stalls in a row once a week, a short hop some days, a
    /// deliberate shutdown now and then, and a OneAuto crash during a drive every few days. Never safe mode.
    #[test]
    fn power_cuts_every_day_for_a_year_never_reach_safe_mode() {
        let mut s = Store::default();
        let mut x = 0x2545_f491_4f6c_dd1d_u64;
        let mut rnd = |n: u64| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x % n
        };
        let (mut n, mut clean) = (0u32, false);
        let mut boot = |s: &mut Store, ran: u64, crash: bool, end_clean: bool, clean: &mut bool| {
            n += 1;
            let id = format!("b{n}");
            assert!(!s.start(&facts(&id, 3, None, POR, *clean)), "boot {n}: safe mode ({s:?})");
            if crash {
                assert!(!s.start(&facts(&id, 3 + ran / 2, Some((1, 139)), POR, false)), "boot {n}: safe mode after a crash");
            }
            s.run_s = s.boot_start_s + ran; // its last flush, at most a minute before the cut
            *clean = end_clean;
        };
        for day in 0..365 {
            for _trip in 0..1 + rnd(3) {
                for _start in 0..if day % 7 == 3 { 3 } else { 1 } {
                    boot(&mut s, 2 + rnd(30), false, false, &mut clean); // the crank dip
                }
                boot(&mut s, 60 + rnd(90 * 60), rnd(4) == 0, rnd(20) == 0, &mut clean); // the drive
            }
        }
        assert!(s.counts.unclean_stops > 365 * 2 && s.counts.process_restarts > 50, "{:?}", s.counts);
    }

    #[test]
    fn crashes_spread_over_a_drive_are_no_loop() {
        let mut s = Store::default();
        s.start(&facts("b1", 2, None, POR, false));
        for (i, t) in [100, 500, 900, 1300].into_iter().enumerate() {
            assert!(!s.start(&facts("b1", t, Some((i as u64 + 1, 134)), POR, false)), "crash at {t} s");
        }
        assert_eq!(s.counts.process_restarts, 4);
    }

    #[test]
    fn a_stop_by_sigterm_is_counted_but_is_no_crash() {
        let mut s = Store::default();
        s.start(&facts("b1", 2, None, POR, false));
        for n in 1..=5 {
            assert!(!s.start(&facts("b1", 2 + n, Some((n, 143)), POR, false)));
        }
        assert_eq!(s.counts.process_restarts, 5);
        assert!(s.crashes.is_empty() && s.errors[4].ends_with("(stopped, not a crash)"), "{:?}", s.errors);
    }

    /// The Pi: a real watchdog reset left `watchdog_reboots = 0`, PM_RSTS reading 0x1000 as after a clean reboot. A boot
    /// that finds no clean-shutdown marker is an unclean stop (the watchdog, a panic or a power cut), whatever PM_RSTS
    /// says; the first boot a store sees (a fresh card) is not one. A watchdog's own bit, when the firmware sets it,
    /// still counts a crash for the safe-mode guard.
    #[test]
    fn a_boot_without_the_shutdown_marker_is_an_unclean_stop() {
        let mut s = Store::default();
        s.start(&facts("b1", 30, None, POR, false));
        assert_eq!(s.counts.unclean_stops, 0, "a fresh card's first boot");
        s.start(&facts("b2", 5, None, POR, false));
        assert_eq!(s.counts.unclean_stops, 1, "the Pi's case: 0x1000 after a watchdog reset");
        assert!(s.errors.last().unwrap().contains("unclean stop"), "{:?}", s.errors);
        s.start(&facts("b3", 5, None, WDOG, false));
        assert_eq!((s.counts.unclean_stops, s.crashes.len()), (2, 1), "the watchdog's bit: a crash too");
        s.start(&facts("b4", 5, None, WDOG, true));
        s.start(&facts("b5", 5, None, POR, true));
        s.start(&facts("b6", 5, None, None, true));
        assert_eq!(s.counts.unclean_stops, 2, "the marker: a deliberate shutdown, whatever PM_RSTS says");
        s.start(&facts("b6", 50, Some((1, 139)), None, false));
        assert_eq!((s.counts.unclean_stops, s.counts.boots), (2, 6), "a restart within a boot is no stop of the Pi");
        // An older file's name for the count still loads.
        let old: Store = toml::from_str("[counts]\nwatchdog_reboots = 3\n").unwrap();
        assert_eq!(old.counts.unclean_stops, 3);
    }

    #[test]
    fn running_time_adds_up_over_boots() {
        let mut s = Store::default();
        s.start(&facts("b1", 100, None, POR, false));
        s.run_s = 700; // the last flush of that boot, 10 minutes in
        s.start(&facts("b2", 20, None, POR, false));
        assert_eq!((s.boot_start_s, s.run_s), (700, 720));
    }

    #[test]
    fn reset_bits() {
        assert_eq!(reset(0x1000), Reset::PowerOn);
        assert_eq!(reset(0x1020), Reset::PowerOn, "a power-on wins");
        assert_eq!(reset(0x20), Reset::Watchdog);
        assert_eq!(reset(0x20 | 0x555), Reset::Watchdog, "the partition bits are ignored");
        assert_eq!(reset(0x555), Reset::Other);
    }

    #[test]
    fn errors_and_crashes_stay_bounded() {
        let mut s = Store::default();
        for i in 0..100 {
            s.error(format!("{i} {}", "x".repeat(500)));
            s.crashed(i, "c".into());
        }
        assert_eq!((s.errors.len(), s.crashes.len()), (ERRORS, CRASH_LOOP.0));
        assert!(s.errors.iter().all(|e| e.chars().count() <= ERROR_CHARS) && s.errors[ERRORS - 2].starts_with("99 "), "{:?}", s.errors); // each crash adds its own "c" after
    }

    fn temp(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("oneauto-health-store-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d.join("health.toml")
    }

    #[test]
    fn saves_and_loads_atomically() {
        let p = temp("roundtrip");
        let mut s = Store::default();
        s.start(&facts("b1", 5, Some((1, 134)), POR, false));
        s.counts = s.counts.plus(2, 3, 4);
        s.save(&p).unwrap();
        assert_eq!(Store::load(&p), s);
        assert!(!p.with_extension("toml.tmp").exists(), "no temp file left");
    }

    #[test]
    fn a_bad_file_is_a_fresh_start() {
        let p = temp("bad");
        for body in [&b"boots = \"many\"\n[counts"[..], &[0xff; 40], &vec![b'#'; MAX_FILE as usize + 10]] {
            std::fs::write(&p, body).unwrap();
            assert_eq!(Store::load(&p), Store::default());
        }
        assert_eq!(Store::load(&p.with_file_name("missing.toml")), Store::default());
        // A file another version wrote, with a key this one does not know and one it lacks: kept, and the rest default.
        std::fs::write(&p, "boot_id = \"b\"\nfuture = 1\n[counts]\nboots = 7\n").unwrap();
        let s = Store::load(&p);
        assert_eq!((s.boot_id.as_str(), s.counts.boots, s.counts.audio_underruns), ("b", 7, 0));
        // Lists longer than ours are cut on load.
        std::fs::write(&p, format!("run_s = 10\nerrors = [{}]\ncrashes = [1,2,3,4,5,6]\n", "\"e\",".repeat(50))).unwrap();
        let s = Store::load(&p);
        assert_eq!((s.errors.len(), s.crashes, s.counts), (ERRORS, vec![4, 5, 6], Counts::default()));
    }

    /// Review R-M1: a planted file can neither pin safe mode with crashes dated in the future, nor switch the guard
    /// off with a running time TOML can't store again.
    #[test]
    fn planted_times_neither_pin_safe_mode_nor_stop_the_saves() {
        let p = temp("extreme");
        // Crashes after the file's own running time: dropped at load, and never counted as recent.
        std::fs::write(&p, "boot_id = \"b1\"\nrun_s = 100\ncrashes = [5000000, 5000000, 5000000]\n").unwrap();
        let mut s = Store::load(&p);
        assert!(s.crashes.is_empty(), "{:?}", s.crashes);
        s.crashes = vec![u64::MAX; 3];
        assert!(!s.crash_loop(100), "crashes in the future");
        assert!(!s.start(&facts("b1", 30, None, None, false)), "no safe mode from planted times");
        // A running time past any real one is a bad file, so the counts start afresh and keep being saved.
        for key in ["run_s", "boot_start_s", "exits_seen"] {
            std::fs::write(&p, format!("{key} = 4611686018427387904\n[counts]\nboots = 9\n")).unwrap();
            assert_eq!(Store::load(&p), Store::default(), "{key}");
        }
        std::fs::write(&p, "[counts]\nprocess_restarts = 4611686018427387904\n").unwrap();
        assert_eq!(Store::load(&p), Store::default(), "a count past any real one");
        // The kernel's uptime at its extreme: no overflow, and the result still saves (at the sums' cap, which the next
        // start reads as a fresh file).
        let mut s = Store { boot_start_s: 1 << 39, run_s: 1 << 39, ..Store::default() };
        s.start(&facts("b9", u64::MAX, Some((u64::MAX, 139)), Some(u32::MAX), false));
        assert_eq!(s.run_s, MAX_PLAUSIBLE);
        s.save(&p).unwrap();
        assert_eq!(Store::load(&p), Store::default());
    }

    /// Re-review F-M3: a planted running time at or just below the sums' cap would freeze `now` there and keep three
    /// crashes recent for good; anything above 2^39 is a fresh start, 2^39 itself is kept.
    #[test]
    fn a_running_time_near_the_cap_is_a_fresh_start() {
        let p = temp("near-cap");
        for (v, kept) in [(MAX_LOADED, true), (MAX_LOADED + 1, false), (MAX_PLAUSIBLE - 1, false), (MAX_PLAUSIBLE, false)] {
            for key in ["run_s", "boot_start_s"] {
                std::fs::write(&p, format!("boot_id = \"b1\"\n{key} = {v}\n[counts]\nboots = 9\n")).unwrap();
                assert_eq!(Store::load(&p).counts.boots == 9, kept, "{key} = {v}");
            }
        }
        // Three crashes planted at the cap: a fresh file, so no safe mode.
        std::fs::write(&p, format!("boot_id = \"b1\"\nrun_s = {MAX_PLAUSIBLE}\nboot_start_s = {MAX_PLAUSIBLE}\ncrashes = [{MAX_PLAUSIBLE}, {MAX_PLAUSIBLE}, {MAX_PLAUSIBLE}]\n")).unwrap();
        let mut s = Store::load(&p);
        assert!(!s.start(&facts("b1", 30, None, None, false)), "safe mode from a planted cap");
    }

    #[test]
    fn parses_the_launchers_file_and_the_reset_cell() {
        assert_eq!(parse_exits("3 139\n"), Some((3, 139)));
        assert_eq!(parse_exits("3"), None);
        assert_eq!(parse_exits("x 1"), None);
        assert_eq!(parse_rsts(&[0, 0, 0x10, 0x20]), Some(0x1020));
        assert_eq!(parse_rsts(&[0x10, 0x20]), None);
    }
}
