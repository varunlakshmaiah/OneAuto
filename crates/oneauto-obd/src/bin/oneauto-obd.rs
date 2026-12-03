// SPDX-License-Identifier: GPL-3.0-or-later
//! S-H2: `oneauto-obd`, the OBD broker: the one process that talks to an OBD-II adapter. Root starts it on OneAuto's
//! request (oneauto-power's `o`, after ui-up: tier 3) as uid and gid `obd`, with no new privileges, no capabilities,
//! no other group, and no shell; it alone may open the ttyUSB and ttyACM nodes (mdev.conf), and it connects a
//! Bluetooth adapter's RFCOMM link itself. It installs a system-call filter (oneauto-data's, with only Unix and
//! Bluetooth sockets: no network), then serves OneAuto's connections one at a time on its socket with the broker's
//! closed set of requests (oneauto_obd::broker). Its log lines go to stderr, which root points at the kernel log.
//! Usage: oneauto-obd [SOCKET]

use std::process::ExitCode;

/// A line to the kernel log (stderr is /dev/kmsg, where each write() is a record): made whole, written once. eprintln!
/// wrote "oneauto-obd: " and the message as separate records (pre2, as oneauto-net's).
#[cfg(target_os = "linux")]
macro_rules! log {
    ($($t:tt)*) => {{
        use std::io::Write as _;
        let _ = std::io::stderr().write_all(format!("oneauto-obd: {}\n", format_args!($($t)*)).as_bytes());
    }};
}

fn main() -> ExitCode {
    #[cfg(target_os = "linux")]
    return linux::main();
    #[cfg(not(target_os = "linux"))]
    {
        eprintln!("oneauto-obd runs on Linux only");
        ExitCode::FAILURE
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::io::{self, Read};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;
    use std::process::ExitCode;
    use std::time::Duration;

    use oneauto_obd::{Link, broker::{Opener, SOCKET, Server}, transport};

    struct Real;

    impl Opener for Real {
        fn ports(&mut self) -> Vec<String> {
            oneauto_obd::broker::usb_ports(std::path::Path::new("/dev"))
        }
        fn usb(&mut self, port: &str, baud: u32) -> io::Result<Box<dyn Link>> {
            Ok(Box::new(transport::open(&std::path::Path::new("/dev").join(port), baud)?))
        }
        fn bluetooth(&mut self, address: &str) -> io::Result<Box<dyn Link>> {
            Ok(Box::new(transport::rfcomm(address, Duration::from_secs(10))?))
        }
        fn ble(&mut self, address: &str) -> io::Result<Box<dyn Link>> {
            // GATT over BlueZ's D-Bus (etc/dbus-1/system.d/oneauto.conf lets uid obd call org.bluez and nothing else).
            let bus = oneauto_obd::bluez_gatt::ZbusBus::new(None)?;
            let gatt = oneauto_obd::bluez_gatt::BluezGatt::open(bus, address, Duration::from_secs(15))?;
            Ok(Box::new(oneauto_obd::ble::BleLink::new(gatt)))
        }
    }

    fn token() -> String {
        let mut b = [0u8; 16];
        let _ = std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b));
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    pub fn main() -> ExitCode {
        let path = std::env::args().nth(1).unwrap_or_else(|| SOCKET.into());
        // Before anything is opened: only its own two socket families from now on.
        if let Err(e) = oneauto_data::sandbox::install_sockets(&[libc::AF_UNIX as u32, libc::AF_BLUETOOTH as u32]) {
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
        // Its directory (root's obd:oneauto 0750) is what keeps others out.
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666));
        log!("ready at {path}");
        let mut server = Server::new(Real, Box::new(token));
        for conn in listener.incoming() {
            match conn {
                Ok(mut s) => {
                    let _ = s.set_write_timeout(Some(Duration::from_secs(5)));
                    if let Err(e) = server.serve(&mut s) {
                        log!("a connection ended: {e}");
                    }
                }
                Err(e) => {
                    log!("accept: {e}");
                    std::thread::sleep(Duration::from_millis(500));
                }
            }
        }
        ExitCode::SUCCESS
    }

}
