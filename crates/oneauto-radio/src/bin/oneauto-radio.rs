// SPDX-License-Identifier: GPL-3.0-or-later
//! `oneauto-radio`, the radio process (tier 3): the one process that touches the RTL-SDR, so OneAuto never opens it.
//! Root starts it on OneAuto's request (oneauto-power's `f`: the tyres added, or the Radio page first opened, after
//! ui-up) as uid and gid `radio`, with no new privileges, no capabilities and only Unix and netlink sockets
//! (oneauto-data's filter; libusb's hotplug needs netlink). mdev gives the stick's USB node, and only it, to group
//! radio. Its workers (rtl_433, rtl_sdr, the aircraft and ship decoders) are its children, under the same uid and
//! filter: none can open a network socket.
//!
//! It serves one OneAuto connection at a time on its socket (`sock`: crate::proto's lines), and the decoded audio on a
//! second (`audio`: raw S16LE stereo 48 kHz, written while a receiver plays; dropped if OneAuto is not reading).
//! When OneAuto goes, everything it wanted stops. Its log lines go to stderr, which root points at the kernel log.
//! Usage: oneauto-radio [SOCKET] [--sim]   (--sim: the simulated dongle, for a bench with no stick)

use std::process::ExitCode;

fn main() -> ExitCode {
    #[cfg(target_os = "linux")]
    return linux::main();
    #[cfg(not(target_os = "linux"))]
    {
        eprintln!("oneauto-radio runs on Linux only");
        ExitCode::FAILURE
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::io::{self, BufRead, BufReader, Read, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::{Path, PathBuf};
    use std::process::ExitCode;
    use std::sync::mpsc::{RecvTimeoutError, SyncSender, sync_channel};
    use std::time::Duration;

    use oneauto_radio::engine::{In, Out};
    use oneauto_radio::proto::{CMD_MAX, Cmd};

    const SOCKET: &str = "/run/oneauto-radio/sock";

    fn log(s: &str) {
        let _ = io::stderr().write_all(format!("oneauto-radio: {s}\n").as_bytes());
    }

    fn listen(path: &Path) -> Option<(UnixListener, std::sync::mpsc::Receiver<UnixStream>)> {
        let _ = std::fs::remove_file(path);
        let l = UnixListener::bind(path).map_err(|e| log(&format!("{}: {e}", path.display()))).ok()?;
        // Its directory (root's radio:oneauto 0750) keeps others out.
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o666));
        let (tx, rx): (SyncSender<UnixStream>, _) = sync_channel(1);
        let accept = l.try_clone().ok()?;
        std::thread::spawn(move || {
            for c in accept.incoming().flatten() {
                if tx.send(c).is_err() {
                    return;
                }
            }
        });
        Some((l, rx))
    }

    /// `<unix time> <uptime>`, written whole (a temporary file renamed over it).
    fn clock_file(dir: &Path, ct: &str) {
        let Some(t) = ct.split(' ').next().and_then(|t| t.parse::<i64>().ok()) else { return };
        let up = std::fs::read_to_string("/proc/uptime").ok().and_then(|u| u.split('.').next()?.parse::<u64>().ok());
        let Some(up) = up else { return };
        let tmp = dir.join("clock.new");
        if std::fs::write(&tmp, format!("{t} {up}\n")).is_ok() {
            let _ = std::fs::rename(&tmp, dir.join("clock"));
        }
    }

    pub fn main() -> ExitCode {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let sim = args.iter().any(|a| a == "--sim");
        if !oneauto_radio::drm::protect_process() {
            log("could not make the process undumpable");
        }
        let path = PathBuf::from(args.iter().find(|a| !a.starts_with("--")).cloned().unwrap_or_else(|| SOCKET.into()));
        if let Err(e) = oneauto_data::sandbox::install_sockets(&[libc::AF_UNIX as u32, libc::AF_NETLINK as u32]) {
            log(&format!("no system-call filter: {e}"));
        }
        let dir = path.parent().unwrap_or(Path::new("/")).to_path_buf();
        let Some((_l, conns)) = listen(&path) else { return ExitCode::FAILURE };
        let Some((_a, audio_conns)) = listen(&dir.join("audio")) else { return ExitCode::FAILURE };
        let _ = std::fs::create_dir_all(oneauto_radio::arbiter::ADSB_DIR);
        let (tx, out) = if sim {
            oneauto_radio::engine::spawn(oneauto_radio::sim::SimDongle::new(true), None)
        } else {
            oneauto_radio::engine::spawn(oneauto_radio::dongle::RtlDongle::default(), None)
        };
        log(&format!("ready at {}{}", path.display(), if sim { " (simulated dongle)" } else { "" }));
        // The last line of each kind (each status, the mode), sent first to each new connection.
        let mut last: Vec<String> = Vec::new();
        let (mut conn, mut audio): (Option<UnixStream>, Option<UnixStream>) = (None, None);
        loop {
            let o = match out.recv_timeout(Duration::from_millis(200)) {
                Ok(o) => Some(o),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return ExitCode::FAILURE,
            };
            if let Ok(a) = audio_conns.try_recv() {
                // A slow reader loses audio, never stalls the receiver.
                let _ = a.set_write_timeout(Some(Duration::from_millis(50)));
                audio = Some(a);
            }
            if let Ok(c) = conns.try_recv() {
                let _ = c.set_write_timeout(Some(Duration::from_secs(1)));
                // Its commands, lines of at most CMD_MAX bytes; anything else is ignored. Gone: everything stops.
                if let Ok(r) = c.try_clone() {
                    let t = tx.clone();
                    std::thread::spawn(move || {
                        for l in BufReader::new(r.take(1 << 20)).split(b'\n').map_while(Result::ok).filter(|l| l.len() <= CMD_MAX) {
                            if let Some(cmd) = std::str::from_utf8(&l).ok().and_then(Cmd::decode)
                                && t.send(In::Cmd(cmd)).is_err()
                            {
                                return;
                            }
                        }
                        let _ = t.send(In::Gone);
                    });
                }
                conn = Some(c);
                for l in &last {
                    if conn.as_mut().is_some_and(|o| o.write_all(format!("{l}\n").as_bytes()).is_err()) {
                        conn = None;
                    }
                }
            }
            match o {
                None => {}
                Some(Out::Pcm(p)) => {
                    let bytes: Vec<u8> = p.iter().flat_map(|s| s.to_le_bytes()).collect();
                    if audio.as_mut().is_some_and(|a| a.write_all(&bytes).is_err()) {
                        audio = None;
                    }
                }
                Some(Out::Line(l)) => {
                    // RDS's clock time: the radio's clock file, which root reads when OneAuto asks (oneauto-power's t).
                    if let Some(ct) = l.strip_prefix("rds ct ") {
                        clock_file(&dir, ct);
                    }
                    // A state, not Detect's answers or a stream (signal, RDS, spectrum), goes to each new connection.
                    let key: String = l.split(' ').take(if l.starts_with('@') { 1 } else { 0 }).collect();
                    if l.starts_with("mode ") || (l.starts_with('@') && !l.contains(" found ") && !l.contains(" none ")) {
                        let k = if key.is_empty() { "mode".to_string() } else { key };
                        last.retain(|x| !x.starts_with(&format!("{k} ")));
                        last.push(l.clone());
                    }
                    if conn.as_mut().is_some_and(|c| c.write_all(format!("{l}\n").as_bytes()).is_err()) {
                        conn = None;
                    }
                }
            }
        }
    }
}
