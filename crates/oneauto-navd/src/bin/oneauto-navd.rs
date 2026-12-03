// SPDX-License-Identifier: GPL-3.0-or-later
//! `oneauto-navd`, the route and place-search helper (tier 3): the one process that opens the road graphs and place
//! indexes of the map packs (files from any USB drive: untrusted) and answers OneAuto's route, search, snap and check
//! requests, so a crafted file never runs in OneAuto. Root starts it on OneAuto's first request (oneauto-power's `q`) as
//! uid navd with group oneauto (the volumes are mounted read-only for owner maps, group oneauto), no new privileges, in
//! root's /run/oneauto-navd made navd:oneauto 0750 (OneAuto may connect, nobody else). It binds its socket, then limits
//! itself before it reads a pack or a request: 512 MiB of address space, no byte written to any file (RLIMIT_FSIZE 0), 64
//! descriptors, no core dump; a system-call filter that forbids creating any socket (no network, no connection to another
//! helper) and a second one: no exec, no new process or thread, no file made, removed, renamed or changed. Each request
//! has 10 s (SIGALRM ends the process; OneAuto asks root to start it again, a bounded number of times); a pack check
//! gets 10 s from each megabyte it reads, and between megabytes answers one waiting request of another kind (a route does not
//! wait for a check). One request is answered at a time; no thread.
//! Usage: oneauto-navd [SOCKET [MEDIA]]

use std::process::ExitCode;

fn main() -> ExitCode {
    #[cfg(target_os = "linux")]
    return linux::main();
    #[cfg(not(target_os = "linux"))]
    {
        eprintln!("oneauto-navd runs on Linux only");
        ExitCode::FAILURE
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;
    use std::path::PathBuf;
    use std::process::ExitCode;
    use std::time::Duration;

    use oneauto_navd::{proto, server::Server};

    const MEDIA: &str = "/run/media";
    /// The address space: the readers' bounded caches and a route search's tables over a state-sized graph.
    // shortcut: 512 MiB is a guess for a 400 km route over a state graph; measure on the Pi and tighten.
    const MEMORY: u64 = 512 << 20;
    const FILES: u64 = 64;
    const REQUEST_S: u32 = 10;

    fn log(s: &str) {
        let _ = std::io::stderr().write_all(format!("oneauto-navd: {s}\n").as_bytes());
    }

    fn limits() -> std::io::Result<()> {
        use rustix::process::{Resource, Rlimit, setrlimit};
        for (r, n) in [(Resource::As, MEMORY), (Resource::Fsize, 0), (Resource::Nofile, FILES), (Resource::Core, 0)] {
            setrlimit(r, Rlimit { current: Some(n), maximum: Some(n) })?;
        }
        // SAFETY: ignoring a signal changes no memory; a file write then fails with EFBIG instead of ending the process.
        unsafe { libc::signal(libc::SIGXFSZ, libc::SIG_IGN) };
        Ok(())
    }

    /// Besides oneauto-data's list (its second filter, EPERM): no new process or thread, no socket pair.
    // shortcut: a deny list, not an allow list: the allow list needs every call glibc makes on aarch64, measured on the
    // Pi (strace of a route and a search); write it then.
    fn filter() -> std::io::Result<()> {
        let mut v = oneauto_data::sandbox::NO_EXEC_NO_FILES.to_vec();
        v.extend([libc::SYS_clone, libc::SYS_clone3, libc::SYS_socketpair]);
        #[cfg(target_arch = "x86_64")]
        v.extend([libc::SYS_fork, libc::SYS_vfork]);
        oneauto_data::sandbox::install_denied(&v)
    }

    fn arm(s: u32) {
        // SAFETY: alarm only sets this process's timer; SIGALRM's default action ends the process.
        unsafe { libc::alarm(s) };
    }

    pub fn main() -> ExitCode {
        let mut args = std::env::args().skip(1);
        let path = args.next().unwrap_or_else(|| proto::SOCKET.into());
        let media = PathBuf::from(args.next().unwrap_or_else(|| MEDIA.into()));
        let _ = std::fs::remove_file(&path);
        let listener = match UnixListener::bind(&path) {
            Ok(l) => l,
            Err(e) => {
                log(&format!("{path}: {e}"));
                return ExitCode::FAILURE;
            }
        };
        // Its directory (root's navd:oneauto 0750) keeps others out.
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666));
        // Nothing untrusted is read before all three are on; without one, it does not run.
        let on = limits().and_then(|()| oneauto_data::sandbox::install_sockets(&[])).and_then(|()| filter());
        if let Err(e) = on {
            log(&format!("no limits or system-call filter ({e}): not reading map packs"));
            return ExitCode::FAILURE;
        }
        log(&format!("ready at {path}"));
        // Between a Check's megabytes the server takes a waiting connection: poll says whether one is there.
        let side = listener.try_clone().ok().map(|l| -> oneauto_navd::server::Side {
            Box::new(move || {
                use std::os::fd::AsRawFd;
                let mut p = libc::pollfd { fd: l.as_raw_fd(), events: libc::POLLIN, revents: 0 };
                // SAFETY: one valid pollfd, zero timeout: poll reads and writes only that struct.
                if unsafe { libc::poll(&mut p, 1, 0) } != 1 {
                    return None;
                }
                let (c, _) = l.accept().ok()?;
                let _ = c.set_read_timeout(Some(Duration::from_secs(2)));
                let _ = c.set_write_timeout(Some(Duration::from_secs(5)));
                Some(Box::new(c))
            })
        });
        let mut server = Server::new(media);
        if let Some(side) = side {
            server = server.with_side(side);
        }
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else {
                std::thread::sleep(Duration::from_millis(200));
                continue;
            };
            let _ = conn.set_read_timeout(Some(Duration::from_secs(2)));
            let _ = conn.set_write_timeout(Some(Duration::from_secs(5)));
            arm(REQUEST_S);
            if let Err(e) = server.serve(&mut conn, &mut || arm(REQUEST_S)) {
                log(&format!("request: {e}"));
            }
            arm(0);
        }
        ExitCode::SUCCESS
    }
}
