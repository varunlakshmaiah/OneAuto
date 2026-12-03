// SPDX-License-Identifier: GPL-3.0-or-later
//! `oneauto-speechd`, the speech helper (tier 3): the one process that runs the espeak-ng engine on the text OneAuto
//! sends, so a flaw in the engine is never in OneAuto. Root starts it on OneAuto's first spoken prompt (oneauto-power's
//! `v`) as uid and gid `speech`, no new privileges, in root's /run/oneauto-speech made speech:oneauto 0750 (OneAuto may
//! connect, nobody else). It binds its socket, loads the engine (dlopen) and its data, then limits itself before it
//! reads a request: 256 MiB of address space, no byte written to any file (RLIMIT_FSIZE 0), 64 descriptors, no core
//! dump; a system-call filter with Unix sockets only (no network) and a second one: no exec, no new process or thread,
//! no file made, removed, renamed or changed, no socket bound or connected. Each request has 5 s (SIGALRM ends the
//! process; OneAuto asks root to start it again, a bounded number of times). One connection and one request at a time.
//! Usage: oneauto-speechd [SOCKET [LIBRARY [DATA_DIR]]]

use std::process::ExitCode;

fn main() -> ExitCode {
    #[cfg(target_os = "linux")]
    return linux::main();
    #[cfg(not(target_os = "linux"))]
    {
        eprintln!("oneauto-speechd runs on Linux only");
        ExitCode::FAILURE
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;
    use std::process::ExitCode;
    use std::time::Duration;

    use oneauto_speech::engine::Espeak;
    use oneauto_speech::{proto, server};

    const LIBRARY: &str = "/usr/lib/libespeak-ng.so.1";
    /// The address space: the library, its data and a sentence's PCM need well under this.
    const MEMORY: u64 = 256 << 20;
    const FILES: u64 = 64;
    /// Seconds a request may take: a sentence is a fraction of one on a Pi.
    const REQUEST_S: u32 = 5;

    fn log(s: &str) {
        let _ = std::io::stderr().write_all(format!("oneauto-speechd: {s}\n").as_bytes());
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

    /// Besides oneauto-data's list (its second filter, EPERM): no new process or thread, no socket pair. The engine is
    /// used in its synchronous mode, which starts no thread.
    // shortcut: a deny list, not an allow list: the allow list needs every call glibc and the engine make on aarch64,
    // measured on the Pi (strace of a phrase); write it then.
    fn filter() -> std::io::Result<()> {
        let mut v = oneauto_data::sandbox::NO_EXEC_NO_FILES.to_vec();
        v.extend([libc::SYS_clone, libc::SYS_clone3, libc::SYS_socketpair]);
        #[cfg(target_arch = "x86_64")]
        v.extend([libc::SYS_fork, libc::SYS_vfork]);
        oneauto_data::sandbox::install_denied(&v)
    }

    pub fn main() -> ExitCode {
        let mut args = std::env::args().skip(1);
        let path = args.next().unwrap_or_else(|| proto::SOCKET.into());
        let lib = args.next().unwrap_or_else(|| LIBRARY.into());
        let data = args.next();
        let _ = std::fs::remove_file(&path);
        let listener = match UnixListener::bind(&path) {
            Ok(l) => l,
            Err(e) => {
                log(&format!("{path}: {e}"));
                return ExitCode::FAILURE;
            }
        };
        // Its directory (root's speech:oneauto 0750) keeps others out.
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666));
        if let Err(e) = limits() {
            log(&format!("no limits ({e}): not speaking"));
            return ExitCode::FAILURE;
        }
        let mut engine = match Espeak::open(&lib, data.as_deref()) {
            Ok(e) => e,
            Err(e) => {
                log(&format!("no engine: {e}"));
                return ExitCode::FAILURE;
            }
        };
        // Nothing OneAuto sends is read before both filters are on; without them, it does not run.
        if let Err(e) = oneauto_data::sandbox::install_sockets(&[libc::AF_UNIX as u32]).and_then(|()| filter()) {
            log(&format!("no system-call filter ({e}): not speaking"));
            return ExitCode::FAILURE;
        }
        log(&format!("ready at {path} ({} Hz)", engine.rate()));
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else {
                std::thread::sleep(Duration::from_millis(200));
                continue;
            };
            let _ = conn.set_read_timeout(Some(Duration::from_secs(2)));
            let _ = conn.set_write_timeout(Some(Duration::from_secs(2)));
            // SAFETY: alarm only sets this process's timer; SIGALRM's default action ends the process.
            unsafe { libc::alarm(REQUEST_S) };
            if let Err(e) = server::serve(&mut conn, &mut engine) {
                log(&format!("request: {e}"));
            }
            // SAFETY: as above.
            unsafe { libc::alarm(0) };
        }
        ExitCode::SUCCESS
    }
}
