// SPDX-License-Identifier: GPL-3.0-or-later
//! R111: the data partition's root is oneauto's, so an earlier boot's OneAuto could have left a FIFO, a link to one, a directory or
//! a huge file where OneAuto or a library opens a file at start. None may hang that start. GStreamer and fontconfig
//! initialise once per process, so each case runs this binary again, alone, in a child process.

use std::ffi::OsStr;
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use oneauto::ui::Ui;
use oneauto::video::decode::Decoder;
use rustix::fs::{CWD, FileType, Mode, mknodat};

/// Set in a child: the file it writes once its start has returned.
const DONE: &str = "ONEAUTO_PLANTED_DONE";

/// A fresh directory for case `name`.
fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("oneauto-planted-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn fifo(p: &Path) {
    mknodat(CWD, p, FileType::Fifo, Mode::from_raw_mode(0o600), 0).unwrap();
}

/// Plants `kind` at `p`: "fifo", "link" (to a FIFO beside it, returned), "dir" (not empty) or "huge" (8 GiB, sparse).
fn plant(kind: &str, p: &Path) -> Option<PathBuf> {
    match kind {
        "fifo" => fifo(p),
        "link" => {
            let target = p.with_extension("target");
            fifo(&target);
            std::os::unix::fs::symlink(&target, p).unwrap();
            return Some(target);
        }
        "dir" => {
            std::fs::create_dir(p).unwrap();
            std::fs::write(p.join("x"), "x").unwrap();
        }
        "huge" => std::fs::File::create(p).unwrap().set_len(8 << 30).unwrap(),
        _ => unreachable!(),
    }
    None
}

/// Runs this binary's ignored test `child` alone with `env`. True once it has written `done` within `bound`; false
/// if it was still running then (it is killed: a blocked open(2) of a FIFO dies with SIGKILL).
fn in_child(child: &str, env: &[(&str, &OsStr)], done: &Path, bound: Duration) -> bool {
    let mut c = Command::new(std::env::current_exe().unwrap())
        .args([child, "--exact", "--ignored", "--test-threads=1"])
        .envs(env.iter().copied())
        .env(DONE, done)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let start = Instant::now();
    while start.elapsed() < bound {
        if c.try_wait().unwrap().is_some() {
            return done.exists();
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = c.kill();
    let _ = c.wait();
    false
}

fn child_done() {
    if let Some(done) = std::env::var_os(DONE) {
        std::fs::write(done, "").unwrap();
    }
}

/// The decoder's start, as the display thread makes it: gst::init reads `GST_REGISTRY`.
#[test]
#[ignore = "a child of the registry tests below"]
fn decoder_child() {
    if std::env::var_os(DONE).is_some() {
        let _ = Decoder::new(); // Missing off a Pi, Ok on one: either way gst::init returned
        child_done();
    }
}

/// The first frame's start: the UI and its first render, which set up fontconfig.
#[test]
#[ignore = "a child of the fontconfig tests below"]
fn first_frame_child() {
    if std::env::var_os(DONE).is_some() {
        let mut ui = Ui::new(1920, 1080);
        assert!(ui.render_into(&mut vec![0u8; 1920 * 1080 * 4]));
        child_done();
    }
}

/// A full registry build of the Trixie image's plugins takes about a second; many cases run at once.
const BOUND: Duration = Duration::from_secs(60);

/// `kind` planted at `GST_REGISTRY`: the decoder starts within BOUND, and leaves a registry file for the next start.
fn registry(kind: &str) {
    let d = dir(&format!("registry-{kind}"));
    let reg = d.join("gst-registry.bin");
    let target = plant(kind, &reg);
    let started = in_child("decoder_child", &[("GST_REGISTRY", reg.as_os_str())], &d.join("done"), BOUND);
    assert!(started, "{kind}: gst::init did not return");
    let m = std::fs::symlink_metadata(&reg).unwrap();
    assert!(m.is_file() && m.len() < 64 << 20, "{kind}: no new registry file: {m:?}");
    if let Some(t) = target {
        assert!(std::fs::symlink_metadata(t).unwrap().file_type().is_fifo(), "{kind}: the link's target was touched");
    }
    if kind == "dir" {
        let aside: Vec<_> = std::fs::read_dir(&d).unwrap().flatten().map(|e| e.path()).filter(|p| p.to_string_lossy().contains("gst-registry.bin.junk.")).collect();
        assert!(matches!(&aside[..], [a] if a.join("x").is_file()), "the directory was not renamed aside whole: {aside:?}");
    }
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn registry_fifo() {
    registry("fifo");
}

#[test]
fn registry_link_to_a_fifo() {
    registry("link");
}

#[test]
fn registry_directory() {
    registry("dir");
}

#[test]
fn registry_huge_file() {
    registry("huge");
}

/// The evidence for R111's fontconfig half: `kind` planted under each name /var/cache/fontconfig holds, in
/// `$XDG_CACHE_HOME/fontconfig` (on the data partition until R111). fontconfig opens the same name in every cachedir, the valid
/// system cache's included, with a plain open(2). True if the first frame came within 5 s.
fn first_frame_with_xdg(kind: &str) -> bool {
    let d = dir(&format!("xdg-{kind}"));
    std::fs::create_dir(d.join("fontconfig")).unwrap();
    let names: Vec<_> = std::fs::read_dir("/var/cache/fontconfig").unwrap().flatten().map(|e| e.file_name()).collect();
    for n in names.iter().filter(|n| n.to_string_lossy().contains(".cache-")) {
        plant(kind, &d.join("fontconfig").join(n));
    }
    let ok = in_child("first_frame_child", &[("XDG_CACHE_HOME", d.as_os_str())], &d.join("done"), Duration::from_secs(5));
    std::fs::remove_dir_all(&d).unwrap();
    ok
}

/// Run by hand: `bash tools/ci.sh -p oneauto --test planted -- --ignored xdg_`.
#[test]
#[ignore = "evidence: the hangs take 5 s each"]
fn xdg_cache_fifo_or_link_hangs_the_first_frame() {
    assert!(first_frame_with_xdg("dir") && first_frame_with_xdg("huge"), "a directory or a huge file there is harmless");
    assert!(!first_frame_with_xdg("fifo"), "a FIFO did not hang the first frame");
    assert!(!first_frame_with_xdg("link"), "a link to a FIFO did not hang the first frame");
}
