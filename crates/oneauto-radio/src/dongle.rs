// SPDX-License-Identifier: GPL-3.0-or-later
//! The real dongle: an RTL2832U stick (0bda:2838, the RTL-SDR Blog V4 and V4L among them) found on USB through sysfs,
//! and the worker programs started as children with their stdout piped to us. The children inherit this process's
//! uid, its no-new-privileges and its system-call filter (no network socket).

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::engine::{Dongle, Worker};

pub struct RtlDongle {
    /// Where sysfs's USB devices are (/sys/bus/usb/devices; a directory of the tests').
    pub usb: PathBuf,
}

impl Default for RtlDongle {
    fn default() -> Self {
        RtlDongle { usb: PathBuf::from("/sys/bus/usb/devices") }
    }
}

/// An RTL2832U stick on the bus.
pub fn on_usb(usb: &Path) -> bool {
    let id = |d: &Path, f: &str| std::fs::read_to_string(d.join(f)).map(|s| s.trim().to_string()).unwrap_or_default();
    std::fs::read_dir(usb).into_iter().flatten().flatten().any(|e| id(&e.path(), "idVendor") == "0bda" && id(&e.path(), "idProduct") == "2838")
}

impl Dongle for RtlDongle {
    fn present(&mut self) -> Result<String, String> {
        if on_usb(&self.usb) { Ok("RTL-SDR (0bda:2838) on USB".into()) } else { Err("no RTL-SDR (0bda:2838) on USB".into()) }
    }

    fn has(&self, bin: &str) -> bool {
        Path::new(bin).exists()
    }

    fn start(&mut self, bin: &'static str, args: &[String]) -> io::Result<Worker> {
        let mut c = Command::new(bin).args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
        let out = c.stdout.take().ok_or_else(|| io::Error::other("no stdout"))?;
        Ok(Worker { child: Some(c), out: Box::new(out) })
    }

    fn aircraft_json(&mut self) -> Option<Vec<u8>> {
        use std::io::Read;
        let f = std::fs::File::open(Path::new(crate::arbiter::ADSB_DIR).join("aircraft.json")).ok()?;
        let mut b = Vec::new();
        f.take(1 << 20).read_to_end(&mut b).ok()?;
        Some(b)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stick_is_found_by_its_ids() {
        let d = std::env::temp_dir().join(format!("oneauto-radio-usb-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("1-1")).unwrap();
        std::fs::write(d.join("1-1/idVendor"), "046d\n").unwrap();
        std::fs::write(d.join("1-1/idProduct"), "c52b\n").unwrap();
        let mut r = RtlDongle { usb: d.clone() };
        assert_eq!(r.present(), Err("no RTL-SDR (0bda:2838) on USB".into()));
        std::fs::create_dir_all(d.join("1-2")).unwrap();
        std::fs::write(d.join("1-2/idVendor"), "0bda\n").unwrap();
        std::fs::write(d.join("1-2/idProduct"), "2838\n").unwrap();
        assert!(r.present().is_ok());
        let _ = std::fs::remove_dir_all(&d);
    }
}
