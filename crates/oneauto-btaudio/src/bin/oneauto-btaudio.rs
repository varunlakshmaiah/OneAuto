// SPDX-License-Identifier: GPL-3.0-or-later
//! `oneauto-btaudio`: Bluetooth music's decoder (security review 0.12.0, M5). Root starts it on OneAuto's first stream
//! (oneauto-power's `u`) as uid and gid `btaudio`, no new privileges, in root's `/run/oneauto-btaudio`
//! (`btaudio:oneauto 0750`), with GStreamer's prebuilt registry. It binds its socket, then limits itself before reading
//! anything (as the map reader does): 512 MiB of address space (GStreamer's threads each reserve a malloc arena), no
//! byte written to any file (RLIMIT_FSIZE 0, SIGXFSZ ignored so a write fails instead), 64 descriptors, no core dump;
//! a system-call filter with Unix sockets only (the transport's socket arrives open, from OneAuto) and a second one: no
//! exec, no file made or changed, no socket bound or connected. It serves one stream at a time
//! (oneauto_btaudio::stream), with a watchdog: a stream that stops moving for 10 s ends the process.
//! Usage: oneauto-btaudio [SOCKET]

use std::process::ExitCode;

fn main() -> ExitCode {
    #[cfg(target_os = "linux")]
    return linux::main();
    #[cfg(not(target_os = "linux"))]
    {
        eprintln!("oneauto-btaudio runs on Linux only");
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

    use oneauto_btaudio::{SOCKET, stream};

    macro_rules! log {
        ($($t:tt)*) => {{ let _ = std::io::stderr().write_all(format!("oneauto-btaudio: {}\n", format_args!($($t)*)).as_bytes()); }};
    }

    const MEMORY: u64 = 512 << 20;
    const FILES: u64 = 64;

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
        let path = std::env::args().nth(1).unwrap_or_else(|| SOCKET.into());
        let _ = std::fs::remove_file(&path);
        let listener = match UnixListener::bind(&path) {
            Ok(l) => l,
            Err(e) => {
                log!("{path}: {e}");
                return ExitCode::FAILURE;
            }
        };
        // Its directory (root's btaudio:oneauto 0750) keeps others out.
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666));
        // Nothing untrusted is read before all three are on; without one, it does not run.
        let on = limits()
            .and_then(|()| oneauto_data::sandbox::install_sockets(&[libc::AF_UNIX as u32]))
            .and_then(|()| oneauto_data::sandbox::install_denied(oneauto_data::sandbox::NO_EXEC_NO_FILES));
        if let Err(e) = on {
            log!("no limits or system-call filter ({e}): not decoding");
            return ExitCode::FAILURE;
        }
        log!("ready at {path}");
        for conn in listener.incoming() {
            let Ok(c) = conn else {
                std::thread::sleep(Duration::from_millis(500));
                continue;
            };
            let _ = c.set_write_timeout(Some(Duration::from_secs(2)));
            let _ = c.set_read_timeout(Some(Duration::from_secs(2)));
            let (kind, rate, transport) = match stream::receive(&c) {
                Ok(x) => x,
                Err(e) => {
                    log!("a stream refused: {e}");
                    continue;
                }
            };
            let codec = match stream::codec(kind, rate) {
                Ok(c) => c,
                Err(e) => {
                    log!("no decoder: {e}");
                    continue;
                }
            };
            let _ = c.set_read_timeout(None);
            log!("a stream: {kind:?} at {rate} Hz");
            let (bad, errors) = stream::serve(c, transport, codec, rate);
            log!("the stream is over: {bad} bad packets, {errors} undecodable");
        }
        ExitCode::SUCCESS
    }
}
