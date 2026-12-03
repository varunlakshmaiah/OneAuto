// SPDX-License-Identifier: GPL-3.0-or-later
//! `oneauto-mediad`: local music's decoder (decoder isolation, 0.17.0). Root starts it on OneAuto's first local audio
//! file (oneauto-power's `e`) as uid and gid `mediad`, no new privileges, in root's `/run/oneauto-mediad`
//! (`mediad:oneauto 0750`), with GStreamer's prebuilt registry. It binds its socket, then limits itself before reading
//! anything (as the Bluetooth decoder does): 1 GiB of address space (GStreamer's threads each reserve a malloc arena),
//! no byte written to any file (RLIMIT_FSIZE 0, SIGXFSZ ignored), 128 descriptors, no core dump; a system-call filter
//! with Unix sockets only, and a second one: no exec, no file made or changed, no socket bound or connected. Each
//! track is one connection (`oneauto_mediad::serve`), four at a time (the playing one, the next of a gapless join, ones ending), a watchdog ends
//! the process when one stops moving for 20 s. The file arrives as an open read-only descriptor, never a path.
//! shortcut: both filters are deny lists (as btaudio's), not an allow list; deriving one needs strace on the image
//! (docs/security/decoder-isolation.md).
//! Usage: oneauto-mediad [SOCKET]

use std::process::ExitCode;

fn main() -> ExitCode {
    #[cfg(target_os = "linux")]
    return linux::main();
    #[cfg(not(target_os = "linux"))]
    {
        eprintln!("oneauto-mediad runs on Linux only");
        ExitCode::FAILURE
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;
    use std::process::ExitCode;
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
    use std::sync::{Arc, Mutex, PoisonError};
    use std::time::Duration;

    use oneauto_mediad::SOCKET;
    use oneauto_mediad::serve::{Beat, WATCHDOG, serve};

    macro_rules! log {
        ($($t:tt)*) => {{ let _ = std::io::stderr().write_all(format!("oneauto-mediad: {}\n", format_args!($($t)*)).as_bytes()); }};
    }

    const MEMORY: u64 = 1 << 30;
    const FILES: u64 = 128;
    /// The playing track, the next one of a gapless join, and tracks still ending (a skip opens the next at once).
    const CONNECTIONS: usize = 4;

    fn limits() -> std::io::Result<()> {
        use rustix::process::{Resource, Rlimit, setrlimit};
        for (r, n) in [(Resource::As, MEMORY), (Resource::Fsize, 0), (Resource::Nofile, FILES), (Resource::Core, 0)] {
            setrlimit(r, Rlimit { current: Some(n), maximum: Some(n) })?;
        }
        // SAFETY: ignoring a signal changes no memory; a file write then fails with EFBIG instead of ending the process.
        unsafe { libc::signal(libc::SIGXFSZ, libc::SIG_IGN) };
        Ok(())
    }

    pub fn main() -> ExitCode {
        // Each GStreamer thread would reserve its own 64 MiB malloc arena of the address-space limit: two arenas in all.
        #[cfg(target_env = "gnu")]
        // SAFETY: mallopt only sets an allocator parameter, before any thread starts.
        unsafe {
            libc::mallopt(libc::M_ARENA_MAX, 2);
        }
        let path = std::env::args().nth(1).unwrap_or_else(|| SOCKET.into());
        let _ = std::fs::remove_file(&path);
        let listener = match UnixListener::bind(&path) {
            Ok(l) => l,
            Err(e) => {
                log!("{path}: {e}");
                return ExitCode::FAILURE;
            }
        };
        // Its directory (root's mediad:oneauto 0750) keeps others out.
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666));
        // Nothing untrusted is read before all three are on; without one, it does not run.
        let on = limits()
            .and_then(|()| oneauto_data::sandbox::install_sockets(&[libc::AF_UNIX as u32]))
            .and_then(|()| oneauto_data::sandbox::install_denied(oneauto_data::sandbox::NO_EXEC_NO_FILES));
        if let Err(e) = on {
            log!("no limits or system-call filter ({e}): not decoding");
            return ExitCode::FAILURE;
        }
        let beats: Arc<Mutex<Vec<Arc<Beat>>>> = Arc::default();
        let watched = beats.clone();
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(Duration::from_secs(1));
                if watched.lock().unwrap_or_else(PoisonError::into_inner).iter().any(|b| b.stuck(WATCHDOG)) {
                    log!("a track made no progress for {WATCHDOG:?}: ending");
                    // SAFETY: _exit ends the process at once; the connection drops and OneAuto skips the track.
                    unsafe { libc::_exit(3) };
                }
            }
        });
        log!("ready at {path}");
        let active = Arc::new(AtomicUsize::new(0));
        for conn in listener.incoming() {
            let Ok(c) = conn else {
                std::thread::sleep(Duration::from_millis(500));
                continue;
            };
            if active.fetch_add(1, Relaxed) >= CONNECTIONS {
                active.fetch_sub(1, Relaxed);
                log!("refused a connection: {CONNECTIONS} tracks already");
                continue; // dropped: OneAuto's open fails and the track is skipped
            }
            let _ = c.set_write_timeout(None);
            let (beat, active, beats) = (Arc::new(Beat::default()), active.clone(), beats.clone());
            beats.lock().unwrap_or_else(PoisonError::into_inner).push(beat.clone());
            std::thread::spawn(move || {
                serve(c, beat.clone(), || {
                    active.fetch_sub(1, Relaxed);
                });
                beats.lock().unwrap_or_else(PoisonError::into_inner).retain(|b| !Arc::ptr_eq(b, &beat));
            });
        }
        ExitCode::SUCCESS
    }
}
