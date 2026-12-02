// SPDX-License-Identifier: GPL-3.0-or-later
//! `oneauto-maps`, the map reader (tier 3): the one process that opens, parses and decodes the offline map's files, so
//! a crafted file on a USB drive never runs in OneAuto. Root starts it on OneAuto's request (oneauto-power's `y`, when
//! the Map page first finds a map file) as uid and gid `maps`, with no new privileges, in root's /run/oneauto-maps made
//! maps:oneauto 0750 (OneAuto may connect, nobody else). It binds its socket, then limits itself before reading
//! anything: 256 MiB of address space, no byte written to any file (RLIMIT_FSIZE 0), 64 descriptors, no core dump; the
//! system-call filter with no socket at all (no network: oneauto-data's), and a second filter of its own: no exec, no
//! new process or thread, no file made, removed, renamed or changed. Each request has 3 s (SIGALRM ends the process;
//! OneAuto starts it again, a bounded number of times). One OneAuto connection at a time. Its log lines go to stderr,
//! which root points at the kernel log.
//! Usage: oneauto-maps [SOCKET [MEDIA]]

use std::process::ExitCode;

fn main() -> ExitCode {
    #[cfg(target_os = "linux")]
    return linux::main();
    #[cfg(not(target_os = "linux"))]
    {
        eprintln!("oneauto-maps runs on Linux only");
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

    const SOCKET: &str = "/run/oneauto-maps/sock";
    const MEDIA: &str = "/run/media";
    /// The address space: the bounded directories and a tile's decode need under 100 MiB (crate::pmtiles, server).
    const MEMORY: u64 = 256 << 20;
    const FILES: u64 = 64;
    /// Seconds a request may take: a tile is milliseconds, a file's opening well under a second on a Pi.
    const REQUEST_S: u32 = 3;

    fn log(s: &str) {
        let _ = std::io::stderr().write_all(format!("oneauto-maps: {s}\n").as_bytes());
    }

    fn limits() -> std::io::Result<()> {
        use rustix::process::{Resource, Rlimit, setrlimit};
        for (r, n) in [(Resource::As, MEMORY), (Resource::Fsize, 0), (Resource::Nofile, FILES), (Resource::Core, 0)] {
            setrlimit(r, Rlimit { current: Some(n), maximum: Some(n) })?;
        }
        Ok(())
    }

    /// The calls a reader never makes, besides oneauto-data's list (its second filter, EPERM): those of
    /// `NO_EXEC_NO_FILES`, and no new process or thread, no socket pair.
    // shortcut: a deny list, not an allow list: an allow list needs every call glibc makes on aarch64, measured on the
    // Pi (strace of a pan); write it then, with EPERM for the rest.
    fn filter() -> std::io::Result<()> {
        let mut v = oneauto_data::sandbox::NO_EXEC_NO_FILES.to_vec();
        v.extend([libc::SYS_clone, libc::SYS_clone3, libc::SYS_socketpair]);
        #[cfg(target_arch = "x86_64")]
        v.extend([libc::SYS_fork, libc::SYS_vfork]);
        oneauto_data::sandbox::install_denied(&v)
    }

    pub fn main() -> ExitCode {
        let mut args = std::env::args().skip(1);
        let path = PathBuf::from(args.next().unwrap_or_else(|| SOCKET.into()));
        let media = PathBuf::from(args.next().unwrap_or_else(|| MEDIA.into()));
        let _ = std::fs::remove_file(&path);
        let listener = match UnixListener::bind(&path) {
            Ok(l) => l,
            Err(e) => {
                log(&format!("{}: {e}", path.display()));
                return ExitCode::FAILURE;
            }
        };
        // Its directory (root's maps:oneauto 0750) keeps others out.
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666));
        // Nothing untrusted is read before all three are on; without one, it does not run.
        let on = limits().and_then(|()| oneauto_data::sandbox::install_sockets(&[])).and_then(|()| filter());
        if let Err(e) = on {
            log(&format!("no limits or system-call filter ({e}): not reading map files"));
            return ExitCode::FAILURE;
        }
        log(&format!("ready at {}", path.display()));
        for conn in listener.incoming() {
            let Ok(conn) = conn else { continue };
            // SAFETY: alarm only sets this process's timer; SIGALRM's default action ends the process.
            let watch = |busy: bool| unsafe {
                libc::alarm(if busy { REQUEST_S } else { 0 });
            };
            if let Err(e) = oneauto_mapread::server::serve(conn, &media, watch) {
                log(&format!("link closed: {e}"));
            }
        }
        ExitCode::SUCCESS
    }
}
