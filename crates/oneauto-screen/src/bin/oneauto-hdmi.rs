// SPDX-License-Identifier: GPL-3.0-or-later
//! `oneauto-hdmi`: the HDMI display helper (docs/user/user-guide.md, Devices › HDMI display control). Root's
//! oneauto-power starts it after the first frame, still as root, only to open what is root's: the connector's DDC bus
//! (`/dev/i2c-N`, found through the DRM connector's `ddc` link) and `/dev/cec0`, and to bind its socket in root's
//! `/run/oneauto-hdmi` (`hdmi:oneauto 0750`). It then drops to uid and gid `hdmi` (1014), no new privileges, limits
//! itself (address space, no file written, few descriptors, no core dump) and installs the system-call filter (Unix
//! sockets only; I2C_SLAVE_FORCE and I2C_RDWR refused, so only the monitor's address is reachable). It serves
//! one request line at a time from OneAuto (`oneauto_screen::hdmi::Driver`): `caps`, `brightness N`, `screen on|off`.
//! No device, no monitor, or any error: it still answers, and says so; OneAuto then uses the software dim.
//! Usage: oneauto-hdmi [SOCKET]

use std::process::ExitCode;

fn main() -> ExitCode {
    #[cfg(target_os = "linux")]
    return linux::main();
    #[cfg(not(target_os = "linux"))]
    {
        eprintln!("oneauto-hdmi runs on Linux only");
        ExitCode::FAILURE
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::fs::{File, OpenOptions};
    use std::io::{BufRead, BufReader, Read, Write};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;
    use std::path::Path;
    use std::process::ExitCode;
    use std::time::{Duration, Instant};

    use oneauto_screen::hdmi::{Bus, Cec, DDC_ADDR, Ddc, Driver, SOCKET};

    macro_rules! log {
        ($($t:tt)*) => {{ let _ = std::io::stderr().write_all(format!("oneauto-hdmi: {}\n", format_args!($($t)*)).as_bytes()); }};
    }

    /// The helper's own uid and gid (users.table).
    const HDMI_ID: u32 = 1014;
    const I2C_SLAVE: libc::c_ulong = 0x0703;
    const LINE: u64 = 64;

    /// The DDC bus of the first connected HDMI connector (else the first HDMI one): /sys/class/drm/*/ddc names its adapter.
    fn ddc_bus() -> Option<String> {
        let mut found: Vec<(bool, String)> = Vec::new();
        for e in std::fs::read_dir("/sys/class/drm").ok()?.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if !name.contains("HDMI-A") {
                continue;
            }
            let connected = std::fs::read_to_string(e.path().join("status")).is_ok_and(|s| s.trim() == "connected");
            let Ok(ddc) = std::fs::canonicalize(e.path().join("ddc")) else { continue };
            let Some(n) = ddc.file_name().and_then(|n| n.to_str()).and_then(|n| n.strip_prefix("i2c-")).filter(|n| n.bytes().all(|b| b.is_ascii_digit())) else { continue };
            found.push((connected, format!("/dev/i2c-{n}")));
        }
        found.sort_by_key(|f| !f.0);
        found.into_iter().next().map(|f| f.1)
    }

    struct I2c(File);

    impl Bus for I2c {
        fn write(&mut self, data: &[u8]) -> std::io::Result<()> {
            self.0.write_all(data)
        }
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.0.read(buf)
        }
        fn pause(&mut self, ms: u64) {
            std::thread::sleep(Duration::from_millis(ms));
        }
    }

    fn open_ddc() -> std::io::Result<Ddc<I2c>> {
        let path = ddc_bus().ok_or_else(|| std::io::Error::other("no HDMI connector with a DDC bus"))?;
        let f = OpenOptions::new().read(true).write(true).open(&path)?;
        // SAFETY: I2C_SLAVE takes the address by value; the descriptor is open for the call.
        if unsafe { libc::ioctl(f.as_raw_fd(), I2C_SLAVE, libc::c_ulong::from(DDC_ADDR)) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        log!("DDC/CI on {path}");
        Ok(Ddc::new(I2c(f)))
    }

    // The kernel's CEC API (linux/cec.h): the structs and the ioctl numbers, sizes checked at compile time.
    #[repr(C)]
    struct CecMsg {
        tx_ts: u64,
        rx_ts: u64,
        len: u32,
        timeout: u32,
        sequence: u32,
        flags: u32,
        msg: [u8; 16],
        reply: u8,
        rx_status: u8,
        tx_status: u8,
        tx_arb_lost_cnt: u8,
        tx_nack_cnt: u8,
        tx_low_drive_cnt: u8,
        tx_error_cnt: u8,
    }
    #[repr(C)]
    struct CecLogAddrs {
        log_addr: [u8; 4],
        log_addr_mask: u16,
        cec_version: u8,
        num_log_addrs: u8,
        vendor_id: u32,
        flags: u32,
        osd_name: [u8; 15],
        primary_device_type: [u8; 4],
        log_addr_type: [u8; 4],
        all_device_types: [u8; 4],
        features: [[u8; 12]; 4],
    }
    const _: () = assert!(std::mem::size_of::<CecMsg>() == 56 && std::mem::size_of::<CecLogAddrs>() == 92);
    const CEC_ADAP_G_PHYS_ADDR: libc::c_ulong = 0x8002_6101;
    const CEC_ADAP_G_LOG_ADDRS: libc::c_ulong = 0x805C_6103;
    const CEC_ADAP_S_LOG_ADDRS: libc::c_ulong = 0xC05C_6104;
    const CEC_TRANSMIT: libc::c_ulong = 0xC038_6105;
    const CEC_S_MODE: libc::c_ulong = 0x4004_6109;
    const CEC_MODE_INITIATOR: u32 = 1;
    const CEC_LOG_ADDR_TYPE_PLAYBACK: u8 = 3;
    const CEC_OP_PRIM_DEVTYPE_PLAYBACK: u8 = 4;
    const CEC_OP_CEC_VERSION_1_4: u8 = 5;

    struct CecDev(File);

    impl CecDev {
        fn ioctl<T>(&self, req: libc::c_ulong, arg: &mut T) -> std::io::Result<()> {
            // SAFETY: `arg` is a live, correctly sized repr(C) struct for this request, the descriptor is open.
            if unsafe { libc::ioctl(self.0.as_raw_fd(), req, arg as *mut T) } != 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) }
        }

        /// Opens /dev/cec0 as an initiator with one playback address, as a source device that asks for the display's input.
        fn open() -> std::io::Result<CecDev> {
            let d = CecDev(OpenOptions::new().read(true).write(true).open("/dev/cec0")?);
            d.ioctl(CEC_S_MODE, &mut { CEC_MODE_INITIATOR })?;
            // SAFETY: an all-zero CecLogAddrs is a valid value (plain integers).
            let mut la: CecLogAddrs = unsafe { std::mem::zeroed() };
            (la.cec_version, la.num_log_addrs, la.vendor_id) = (CEC_OP_CEC_VERSION_1_4, 1, 0xFFFF_FFFF);
            la.osd_name[..7].copy_from_slice(b"OneAuto");
            (la.primary_device_type[0], la.log_addr_type[0]) = (CEC_OP_PRIM_DEVTYPE_PLAYBACK, CEC_LOG_ADDR_TYPE_PLAYBACK);
            d.ioctl(CEC_ADAP_S_LOG_ADDRS, &mut la)?;
            log!("CEC on /dev/cec0");
            Ok(d)
        }
    }

    impl Cec for CecDev {
        fn transmit(&mut self, dest: u8, payload: &[u8]) -> std::io::Result<()> {
            // SAFETY: all-zero is a valid value for these plain-integer structs.
            let mut la: CecLogAddrs = unsafe { std::mem::zeroed() };
            self.ioctl(CEC_ADAP_G_LOG_ADDRS, &mut la)?;
            let from = if la.num_log_addrs > 0 && la.log_addr[0] < 15 { la.log_addr[0] } else { 15 };
            // SAFETY: all-zero is a valid value for this plain-integer struct, too.
            let mut m: CecMsg = unsafe { std::mem::zeroed() };
            m.len = 1 + payload.len() as u32;
            m.msg[0] = from << 4 | (dest & 15);
            m.msg[1..=payload.len()].copy_from_slice(payload);
            self.ioctl(CEC_TRANSMIT, &mut m)?;
            // tx_status bit 0 is "ok"; any other bit is a failure (nack, arbitration lost, low drive, error, timeout).
            if m.tx_status & 1 == 1 { Ok(()) } else { Err(std::io::Error::other(format!("CEC transmit status {:#x}", m.tx_status))) }
        }

        fn phys_addr(&mut self) -> std::io::Result<u16> {
            let mut pa = 0u16;
            self.ioctl(CEC_ADAP_G_PHYS_ADDR, &mut pa)?;
            Ok(pa)
        }
    }

    /// Root's last act: its own uid and gid, no groups, no new privileges.
    fn drop_privileges() -> std::io::Result<()> {
        let check = |r: libc::c_int| if r == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) };
        // SAFETY: plain system calls on this process's own credentials, with valid arguments.
        unsafe {
            if libc::geteuid() != 0 {
                return Ok(());
            }
            check(libc::setgroups(0, std::ptr::null()))?;
            check(libc::setresgid(HDMI_ID, HDMI_ID, HDMI_ID))?;
            check(libc::setresuid(HDMI_ID, HDMI_ID, HDMI_ID))?;
            check(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0))?;
            if libc::getuid() != HDMI_ID || libc::getgid() != HDMI_ID {
                return Err(std::io::Error::other("still not uid hdmi"));
            }
        }
        Ok(())
    }

    fn limits() -> std::io::Result<()> {
        use rustix::process::{Resource, Rlimit, setrlimit};
        for (r, n) in [(Resource::As, 256 << 20), (Resource::Fsize, 0), (Resource::Nofile, 32), (Resource::Core, 0)] {
            setrlimit(r, Rlimit { current: Some(n), maximum: Some(n) })?;
        }
        Ok(())
    }

    pub fn main() -> ExitCode {
        let path = std::env::args().nth(1).unwrap_or_else(|| SOCKET.into());
        // As root: the devices, and the socket. Either may be missing: the helper then says "no display control".
        let ddc = open_ddc().map_err(|e| log!("no DDC/CI: {e}")).ok();
        let cec = CecDev::open().map_err(|e| log!("no CEC: {e}")).ok();
        let _ = std::fs::remove_file(&path);
        let listener = match UnixListener::bind(&path) {
            Ok(l) => l,
            Err(e) => {
                log!("{path}: {e}");
                return ExitCode::FAILURE;
            }
        };
        // Its directory (root's hdmi:oneauto 0750) keeps others out.
        let _ = std::fs::set_permissions(Path::new(&path), std::fs::Permissions::from_mode(0o666));
        let on = drop_privileges()
            .and_then(|()| limits())
            .and_then(|()| oneauto_data::sandbox::install_sockets_no_ioctls(&[libc::AF_UNIX as u32], &[0x0706, 0x0707]));
        if let Err(e) = on {
            log!("no uid, limits or system-call filter ({e}): not serving");
            return ExitCode::FAILURE;
        }
        let mut driver = Driver::new(ddc, cec);
        log!("ready at {path}");
        for conn in listener.incoming() {
            let Ok(mut c) = conn else {
                std::thread::sleep(Duration::from_millis(500));
                continue;
            };
            let _ = c.set_read_timeout(Some(Duration::from_secs(1)));
            let _ = c.set_write_timeout(Some(Duration::from_secs(1)));
            let mut line = String::new();
            if BufReader::new((&c).take(LINE)).read_line(&mut line).is_err() {
                continue;
            }
            let answer = driver.handle(Instant::now(), &line);
            let _ = c.write_all(format!("{answer}\n").as_bytes());
        }
        ExitCode::SUCCESS
    }
}
