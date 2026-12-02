// SPDX-License-Identifier: GPL-3.0-or-later
//! `oneauto-mesh`: the one process that talks to a Meshtastic board. Root starts it on OneAuto's request (oneauto-power,
//! after ui-up: tier 3) as uid and gid `mesh`, no new privileges, no shell. It may open ttyUSB/ttyACM nodes (mdev.conf
//! gives the board's to the mesh group), installs a system-call filter with Unix sockets only, and serves OneAuto's
//! connections one at a time with the request set of oneauto_mesh::wire. Usage: oneauto-mesh [SOCKET]

use std::process::ExitCode;

fn main() -> ExitCode {
    #[cfg(target_os = "linux")]
    return linux::main();
    #[cfg(not(target_os = "linux"))]
    {
        eprintln!("oneauto-mesh runs on Linux only");
        ExitCode::FAILURE
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::io::{self, BufRead, BufReader, Read, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;
    use std::process::ExitCode;
    use std::time::{Duration, Instant};

    use oneauto_mesh::link::{Link, port_ok, serial};
    use oneauto_mesh::wire::{LINE, Opener, SOCKET, Server};

    macro_rules! log {
        ($($t:tt)*) => {{ let _ = io::stderr().write_all(format!("oneauto-mesh: {}\n", format_args!($($t)*)).as_bytes()); }};
    }

    struct Real;

    impl Opener for Real {
        fn ports(&mut self) -> Vec<String> {
            let mut v: Vec<String> = std::fs::read_dir("/dev").into_iter().flatten().flatten().filter_map(|e| e.file_name().into_string().ok()).filter(|n| port_ok(n)).collect();
            v.sort();
            v
        }
        fn open(&mut self, port: &str) -> io::Result<Box<dyn Link>> {
            if !port_ok(port) {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            Ok(Box::new(serial::open(&std::path::Path::new("/dev").join(port))?))
        }
    }

    pub fn main() -> ExitCode {
        let path = std::env::args().nth(1).unwrap_or_else(|| SOCKET.into());
        if let Err(e) = oneauto_data::sandbox::install_sockets(&[libc::AF_UNIX as u32]) {
            log!("no system-call filter: {e}");
        }
        let _ = std::fs::remove_file(&path);
        let listener = match UnixListener::bind(&path) {
            Ok(l) => l,
            Err(e) => {
                log!("{path}: {e}");
                return ExitCode::FAILURE;
            }
        };
        // Its directory (root's mesh:oneauto 0750) keeps others out.
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666));
        let mut seed = [0u8; 4];
        let _ = std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut seed));
        let mut server = Server::new(Real, u32::from_le_bytes(seed));
        log!("ready at {path}");
        for conn in listener.incoming() {
            let Ok(mut s) = conn else {
                std::thread::sleep(Duration::from_millis(500));
                continue;
            };
            let _ = s.set_write_timeout(Some(Duration::from_secs(5)));
            let Ok(r) = s.try_clone() else { continue };
            let mut r = BufReader::new(r.take(1 << 40));
            loop {
                let mut line = String::new();
                // A line longer than LINE is refused by the server; read at most a bit more than that.
                match (&mut r).take(LINE as u64 + 2).read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                let reply = server.handle(line.trim_end(), Instant::now()).join("\n") + "\n";
                if s.write_all(reply.as_bytes()).is_err() {
                    break;
                }
            }
            server.handle("CLOSE", Instant::now());
        }
        ExitCode::SUCCESS
    }
}
