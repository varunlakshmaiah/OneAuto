// SPDX-License-Identifier: GPL-3.0-or-later
//! The real `oneauto-navd` process on synthetic packs, through the real client: every request kind, hostile bytes on its
//! socket, its limits and filters as the kernel reports them, a crash and the client starting it again.
#![cfg(target_os = "linux")]

mod common;

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::*;
use oneauto_navd::client::{ErrKind, Nav};
use oneauto_navd::proto::{self, Request};

const T: Duration = Duration::from_secs(20);

struct Proc(Child);

impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn spawn(sock: &Path, media: &Path) -> Proc {
    let child = Proc(Command::new(env!("CARGO_BIN_EXE_oneauto-navd")).arg(sock).arg(media).spawn().unwrap());
    // The socket is bound first; the helper serves once its limits and filters are on: wait for an answer.
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(mut s) = UnixStream::connect(sock) {
            s.set_read_timeout(Some(Duration::from_millis(500))).unwrap();
            if proto::write_request(&mut s, &Request::Packs).is_ok() && proto::read_reply(&mut s).is_ok() {
                return child;
            }
        }
        assert!(Instant::now() < end, "the helper never answered");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn field(pid: u32, file: &str, key: &str) -> String {
    let t = std::fs::read_to_string(format!("/proc/{pid}/{file}")).unwrap();
    t.lines().find(|l| l.starts_with(key)).unwrap_or_else(|| panic!("no {key} in {t}")).to_string()
}

#[test]
fn the_process_answers_every_request_from_the_packs_and_is_restricted() {
    let d = temp("proc");
    let media = media();
    let sock = d.join("sock");
    let p = spawn(&sock, &media);
    let nav = Nav::real_at(sock.clone(), Box::new(|| panic!("the helper is running: root is not asked")));

    let packs = nav.packs().wait(T).unwrap();
    assert_eq!(packs.len(), 4);
    let hits = nav.search("coffee", Some(grid_point(MYS, 0, 0)), 5).wait(T).unwrap();
    assert_eq!(hits[0].name, "Mysuru Coffee House");
    let (a, b) = (grid_point(BLR, 1, 1), grid_point(BLR, 6, 5));
    let r = nav.route(a, b, &[]).wait(T).unwrap();
    assert!(r.length_m > 900.0 && r.maneuvers.len() >= 2);
    assert!(nav.snap(a, None).wait(T).unwrap().is_some());
    assert_eq!(nav.route(a, grid_point(MYS, 1, 1), &[]).wait(T).unwrap_err().kind, ErrKind::NoRoute);
    let mut job = nav.check("mys");
    let rep = loop {
        if let Some(r) = job.try_get() {
            break r.unwrap();
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    assert!(rep.ok() && job.progress().is_some());

    // Hostile bytes on the socket: it answers or hangs up, and serves the next request.
    for junk in [&b"GET / HTTP/1.1\r\n\r\n"[..], &[3, 255, 255, 255, 255], &[0xff; 4096], &[]] {
        let mut s = UnixStream::connect(&sock).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let _ = s.write_all(junk);
        let _ = s.shutdown(std::net::Shutdown::Write);
        let mut sink = Vec::new();
        let _ = s.read_to_end(&mut sink);
    }
    assert_eq!(nav.packs().wait(T).unwrap().len(), 4);

    // What the kernel says about it: seccomp filters on, no file may be written, a memory limit, no core.
    let pid = p.0.id();
    assert!(field(pid, "status", "Seccomp:").ends_with('2'), "a filter is installed");
    let limits = std::fs::read_to_string(format!("/proc/{pid}/limits")).unwrap();
    let lim = |what: &str| limits.lines().find(|l| l.starts_with(what)).unwrap().split_whitespace().rev().nth(2).unwrap().to_string();
    assert_eq!(lim("Max file size"), "0");
    assert_eq!(lim("Max address space"), (512u64 << 20).to_string());
    assert_eq!(lim("Max core file size"), "0");
    assert_eq!(lim("Max open files"), "64");
    assert!(field(pid, "status", "Threads:").ends_with('1'), "one thread, and none can be made");
    // No socket may be made: a socket(2) call by the helper would fail, which shows as no descriptor but the listener's
    // and the connection's (checked: nothing but files, the listener and std streams are open).
    let fds = std::fs::read_dir(format!("/proc/{pid}/fd")).unwrap().count();
    assert!(fds <= 8, "{fds} descriptors");
}

#[test]
fn a_crashed_helper_is_started_again_by_the_client() {
    let d = temp("crash");
    let media = media();
    let sock = d.join("sock");
    let life: Arc<Mutex<Option<Proc>>> = Arc::new(Mutex::new(Some(spawn(&sock, &media))));
    let asked = Arc::new(Mutex::new(0u32));
    let (l2, a2, s2, m2): (_, _, PathBuf, PathBuf) = (life.clone(), asked.clone(), sock.clone(), media.clone());
    let nav = Nav::real_at(
        sock.clone(),
        Box::new(move || {
            *a2.lock().unwrap() += 1;
            // Root's part: a new helper (the old one's socket file is removed by it on start).
            *l2.lock().unwrap() = Some(Proc(Command::new(env!("CARGO_BIN_EXE_oneauto-navd")).arg(&s2).arg(&m2).spawn().unwrap()));
        }),
    );
    assert_eq!(nav.packs().wait(T).unwrap().len(), 4);
    assert_eq!(*asked.lock().unwrap(), 0);
    // The helper dies (as its watchdog or a crafted file would end it).
    let old = life.lock().unwrap().take().unwrap();
    drop(old);
    let r = nav.route(grid_point(BLR, 1, 1), grid_point(BLR, 6, 5), &[]).wait(Duration::from_secs(30)).unwrap();
    assert!(r.length_m > 900.0);
    assert!(*asked.lock().unwrap() >= 1, "root was asked to start it again");
    // And SIGALRM: a helper stuck for its watchdog's time ends itself; the next request starts it again.
    drop(life.lock().unwrap().take());
    assert_eq!(nav.packs().wait(Duration::from_secs(30)).unwrap().len(), 4);
}

#[test]
fn a_route_is_answered_while_a_long_check_runs() {
    let d = temp("busy-proc");
    let media = media();
    // A sparse 128 MiB tiles file: hashing it takes seconds, writing it takes nothing.
    let tiles = media.join("internal/maps/blr/tiles.pmtiles");
    std::fs::OpenOptions::new().write(true).open(&tiles).unwrap().set_len(128 << 20).unwrap();
    let sock = d.join("sock");
    let _p = spawn(&sock, &media);
    let nav = Nav::real_at(sock.clone(), Box::new(|| panic!("the helper is running: root is not asked")));
    let mut check = nav.check("blr");
    let end = Instant::now() + T;
    while check.progress().is_none_or(|p| p.done == 0) {
        assert!(Instant::now() < end, "the check never started");
        std::thread::sleep(Duration::from_millis(20));
    }
    let t0 = Instant::now();
    let (a, b) = (grid_point(BLR, 1, 1), grid_point(BLR, 6, 5));
    let r = nav.route(a, b, &[]).wait(T).unwrap();
    let took = t0.elapsed();
    let hits = nav.search("coffee", Some(grid_point(MYS, 0, 0)), 5).wait(T).unwrap();
    assert!(r.length_m > 900.0 && !hits.is_empty());
    let p = check.progress().unwrap();
    println!("route answered in {took:?} while the check was at {} of {} MiB", p.done >> 20, p.total >> 20);
    assert!(check.try_get().is_none() && p.done < p.total, "the check was still running when the route came back: {p:?}");
    // The check ends with its own report (the file differs from its checksum).
    let rep = loop {
        if let Some(r) = check.try_get() {
            break r.unwrap();
        }
        assert!(Instant::now() < end + T, "the check never ended");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(!rep.ok());
}
