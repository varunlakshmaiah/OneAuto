// SPDX-License-Identifier: GPL-3.0-or-later
//! /usr/sbin/oneauto-storage (R145), as root:
//! - `internal`: the card's p4, once per boot, from oneauto-modules after ui-up (R142, R146);
//! - `hotplug`: mdev's `sd*` add, change and remove events (R147).
//! - `pair`, `forget`: the dashcam drive's pairing, asked by oneauto-power for the Dashcam page.
use std::process::ExitCode;

fn main() -> ExitCode {
    #[cfg(target_os = "linux")]
    return linux::main();
    #[cfg(not(target_os = "linux"))]
    {
        eprintln!("oneauto-storage runs on Linux only");
        ExitCode::FAILURE
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::fs::OpenOptions;
    use std::os::unix::fs::OpenOptionsExt;
    use std::path::Path;
    use std::process::ExitCode;
    use std::time::Duration;

    use oneauto_storage::run::{Sys, card_of, forget, hotplug, internal, pair};
    use oneauto_storage::sys::{BlockDisk, LATE, RealSys, make_dir};
    use rustix::fs::{FlockOperation, OFlags, flock};

    pub fn main() -> ExitCode {
        let sys = RealSys;
        let cmd = std::env::args().nth(1).unwrap_or_default();
        // internal and hotplug touch different devices and files: separate locks, so a first boot's
        // format never holds up mdev (and the phone's node) behind it.
        let r = match cmd.as_str() {
            "internal" => locked("storage-internal.lock", || {
                let mounts = std::fs::read_to_string("/proc/mounts").map_err(|e| e.to_string())?;
                let card = card_of(&mounts).ok_or("the data partition (p5) isn't mounted from the card: not touching it")?;
                let node = sys.wait_node(&card, Duration::from_secs(2)).map_err(|e| format!("{card}: {e}"))?;
                internal(&BlockDisk::open(&node).map_err(|e| format!("{card}: {e}"))?, &sys, &card)
            }),
            "hotplug" => locked("storage.lock", || hotplug(&std::env::vars().collect(), &sys)),
            // From oneauto-power for the Dashcam page: the same lock as hotplug, so the two never mount at once.
            "pair" => locked("storage.lock", || pair(&sys)),
            "forget" => locked("storage.lock", || forget(&sys)),
            _ => {
                eprintln!("usage: oneauto-storage internal|hotplug|pair|forget");
                return ExitCode::from(2);
            }
        };
        match r {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                sys.log(&format!("{cmd}: {e}"));
                ExitCode::FAILURE
            }
        }
    }

    /// Runs `f` holding an flock on /run/oneauto-late/<name>.
    fn locked(name: &str, f: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
        make_dir(Path::new(LATE)).map_err(|e| format!("{LATE}: {e}"))?;
        let lock = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(OFlags::NOFOLLOW.bits() as i32)
            .open(Path::new(LATE).join(name))
            .map_err(|e| format!("{name}: {e}"))?;
        flock(&lock, FlockOperation::LockExclusive).map_err(|e| format!("{name}: {e}"))?;
        f()
    }
}
