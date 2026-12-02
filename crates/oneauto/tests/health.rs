// SPDX-License-Identifier: GPL-3.0-or-later
//! The crash-loop guard end to end, in a test binary of its own, since it puts the whole process in safe mode.

use std::path::Path;

use oneauto::health::{self, Config};
use oneauto::screen::FirstCommit;

#[test]
fn a_crash_loop_starts_in_safe_mode_with_a_message() {
    let dir = std::env::temp_dir().join(format!("oneauto-health-safe-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = Config {
        store: dir.join("health.toml"),
        clean: dir.join("clean-shutdown"),
        exits: dir.join("exits"),
        rsts: vec![dir.join("rsts")],
        boot_id: dir.join("boot_id"),
        uptime: dir.join("uptime"),
        device: dir.join("watchdog"),
        watchdog: false,
    };
    // This boot's first OneAuto reached tier 2 at 5 s; three have exited since, the last on SIGABRT.
    std::fs::write(&cfg.store, "boot_id = \"b1\"\nboot_start_s = 0\nrun_s = 5\nexits_seen = 0\n").unwrap();
    std::fs::write(&cfg.boot_id, "b1\n").unwrap();
    std::fs::write(&cfg.uptime, "11.20 3.00\n").unwrap();
    std::fs::write(&cfg.exits, "3 134\n").unwrap();
    assert!(!health::safe_mode() && health::safe_mode_line().is_none());
    let gate = FirstCommit::new();
    gate.signal();
    assert!(health::start_after(&gate, cfg.clone()), "three crashes in 6 s");
    assert!(health::safe_mode());
    assert!(health::safe_mode_line().is_some_and(|l| l.starts_with("Safe mode")), "Home's message");
    let h = health::snapshot(Path::new("/nonexistent"));
    assert!(h.safe_mode && h.counts.process_restarts == 3, "{h:?}");
    assert!(h.lines().contains("\nsafe mode after repeated crashes or watchdog resets; wireless and resume off\n"), "{}", h.lines());
    assert_eq!(h.errors.last().map(String::as_str), Some("OneAuto restarted after 3 exits, the last with signal 6"));
}
