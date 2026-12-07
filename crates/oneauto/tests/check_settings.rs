// SPDX-License-Identifier: GPL-3.0-or-later
//! `oneauto --check-settings [PATH]` (G6 check): exit 0 only for a file that loads with no fallback or clamp.
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Runs `cmd`, kills it after `deadline`; `Err` if it had to be killed (a hung binary must not hang CI).
fn spawn_with_deadline(mut cmd: Command, deadline: Duration) -> Result<(i32, String), String> {
    let mut child = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| e.to_string())?;
    let start = Instant::now();
    loop {
        if child.try_wait().map_err(|e| e.to_string())?.is_some() {
            let o = child.wait_with_output().map_err(|e| e.to_string())?;
            return Ok((o.status.code().unwrap_or(-1), String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr)));
        }
        if start.elapsed() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err("check-settings did not exit".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn deadline_kills_a_hung_child() {
    let mut c = Command::new("sleep");
    c.arg("30");
    let t = Instant::now();
    assert_eq!(spawn_with_deadline(c, Duration::from_secs(1)).unwrap_err(), "check-settings did not exit");
    assert!(t.elapsed() < Duration::from_secs(10));
}

fn check(name: &str, body: Option<&str>) -> (i32, String) {
    let p = std::env::temp_dir().join(format!("oneauto-chk-{}-{name}.toml", std::process::id()));
    let _ = std::fs::remove_file(&p);
    if let Some(b) = body {
        std::fs::write(&p, b).unwrap();
    }
    let mut c = Command::new(env!("CARGO_BIN_EXE_oneauto"));
    c.arg("--check-settings").arg(&p);
    spawn_with_deadline(c, Duration::from_secs(10)).unwrap_or_else(|e| panic!("{e}"))
}

#[test]
fn valid_file_exits_0() {
    assert_eq!(check("ok", Some("dpi = 200\nvolume = 10\nnight = true\nvideo_tier = \"720p\"\n")).0, 0);
}

#[test]
fn clamped_value_exits_1() {
    let (rc, msg) = check("clamp", Some("dpi = 9999\n"));
    assert_eq!(rc, 1);
    assert!(msg.contains("dpi"), "{msg}");
}

#[test]
fn garbage_and_missing_exit_1() {
    assert_eq!(check("garbage", Some("this is = = not toml")).0, 1);
    assert_eq!(check("badtier", Some("video_tier = \"8k\"\n")).0, 1);
    assert_eq!(check("missing", None).0, 1);
}

/// M2: the guards come before the read. A FIFO is refused at once (opening it would wait for a writer for
/// ever), and an oversized file is refused by its size, not read whole.
#[test]
fn fifo_and_oversized_exit_1_at_once() {
    use rustix::fs::{CWD, FileType, Mode, mknodat};
    let p = std::env::temp_dir().join(format!("oneauto-chk-{}-fifo.toml", std::process::id()));
    let _ = std::fs::remove_file(&p);
    mknodat(CWD, &p, FileType::Fifo, Mode::from_raw_mode(0o600), 0).unwrap();
    let mut c = Command::new(env!("CARGO_BIN_EXE_oneauto"));
    c.arg("--check-settings").arg(&p);
    let (rc, msg) = spawn_with_deadline(c, Duration::from_secs(5)).unwrap_or_else(|e| panic!("FIFO: {e}"));
    let _ = std::fs::remove_file(&p);
    assert_eq!(rc, 1, "{msg}");
    assert!(msg.contains("not a regular file"), "{msg}");
    let (rc, msg) = check("big", Some(&format!("mic = \"{}\"\n", "a".repeat(100 << 10))));
    assert_eq!(rc, 1);
    assert!(msg.contains("cap") && msg.len() < 1000, "{}", &msg[..msg.len().min(200)]);
}

/// A typo or unknown key inside a table is rejected; a table that merely lacks keys (a field added since) passes.
#[test]
fn unknown_nested_key_exits_1_missing_key_passes() {
    let (rc, msg) = check("nested-typo", Some("[speech]\nvolum = 5\n"));
    assert_eq!(rc, 1, "{msg}");
    assert!(msg.contains("speech"), "{msg}");
    assert_eq!(check("nested-fewer", Some("[speech]\nvolume = 70\n")).0, 0);
}
