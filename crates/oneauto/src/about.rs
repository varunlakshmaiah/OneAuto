// SPDX-License-Identifier: GPL-3.0-or-later
//! O-18: Settings › System › About: this software and the hardware it runs on. Tier 3: read when the page opens, never
//! at boot: a few small files under /proc and /etc, and statvfs on three mount points (`read`, from the display
//! thread). The version is Cargo's; the commit and the build date are stamped by tools/build-br-app.sh, as for
//! `oneauto --version`.

use std::io::Read;
use std::path::Path;

/// What About shows, as text.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct About {
    pub version: String,
    /// `git describe` and the build's date, or "not stamped" for a build outside tools/build-br-app.sh.
    pub commit: String,
    pub built: String,
    /// "Car" or "Development" (the dev image's /etc/oneauto-dev).
    pub image: String,
    pub kernel: String,
    /// The device tree's model ("Raspberry Pi 4 Model B Rev 1.4"), the board's revision code, and the memory.
    pub board: String,
    pub revision: String,
    pub memory: String,
    /// The system slot's root, the data partition and the card's media partition (R142): size, and free space.
    pub storage: Vec<(&'static str, String)>,
    pub uptime: String,
    /// The system slot this boot runs from (R116), from root= in /proc/cmdline.
    pub slot: Option<char>,
}

/// The mount points `storage` names, under the root.
const MOUNTS: [(&str, &str); 3] = [("System", ""), ("Data", "var/lib/oneauto"), ("Media", "run/media/internal")];

/// A small file under `root`, at most 64 KiB, trimmed of white space and NULs (the device tree's strings end in one).
fn small(root: &Path, rel: &str) -> String {
    let mut text = String::new();
    if let Ok(f) = std::fs::File::open(root.join(rel)) {
        let _ = f.take(64 << 10).read_to_string(&mut text);
    }
    text.trim_matches(|c: char| c.is_whitespace() || c == '\0').to_string()
}

/// About, read from the system under `root` ("/" on the Pi; a test's directory).
pub fn read(root: &Path) -> About {
    let cpuinfo = small(root, "proc/cpuinfo");
    let field = |text: &str, name: &str| text.lines().find_map(|l| l.split_once(':').filter(|(k, _)| k.trim() == name).map(|(_, v)| v.trim().to_string()));
    let mem_kb = field(&small(root, "proc/meminfo"), "MemTotal").and_then(|v| v.split_whitespace().next()?.parse::<u64>().ok());
    let up = small(root, "proc/uptime").split_whitespace().next().and_then(|s| s.parse::<f64>().ok());
    let unknown = |s: String| if s.is_empty() { "unknown".to_string() } else { s };
    About {
        version: env!("CARGO_PKG_VERSION").into(),
        commit: option_env!("ONEAUTO_DESCRIBE").unwrap_or("not stamped").into(),
        built: option_env!("ONEAUTO_BUILD_DATE").unwrap_or("not stamped").into(),
        image: if root.join("etc/oneauto-dev").exists() { "Development" } else { "Car" }.into(),
        kernel: unknown(small(root, "proc/sys/kernel/osrelease")),
        board: unknown(small(root, "proc/device-tree/model")),
        revision: field(&cpuinfo, "Revision").unwrap_or_else(|| "unknown".into()),
        memory: mem_kb.map_or("unknown".into(), |kb| gb(kb * 1024)),
        storage: MOUNTS.iter().filter_map(|&(name, rel)| Some((name, space(root, rel)?))).collect(),
        uptime: up.map_or("unknown".into(), |s| uptime(s as u64)),
        slot: oneauto_update::slots::booted(&small(root, "proc/cmdline")).map(|s| if s == oneauto_update::slots::Slot::A { 'A' } else { 'B' }),
    }
}

/// Bytes as the Mac's Finder gives them, to a tenth of a GB.
fn gb(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / 1e9)
}

/// "2.1 GB, 0.4 GB free" for the file system mounted at `rel` under `root`; nothing where nothing is mounted there
/// (statvfs would give the file system it is on).
fn space(root: &Path, rel: &str) -> Option<String> {
    let at = root.join(rel);
    if !rel.is_empty() {
        let dev = |p: &Path| rustix::fs::stat(p).ok().map(|s| s.st_dev);
        if dev(&at)? == dev(at.parent()?)? {
            return None;
        }
    }
    let s = rustix::fs::statvfs(&at).ok()?;
    let (size, free) = (s.f_blocks * s.f_frsize, s.f_bavail * s.f_frsize);
    Some(format!("{}, {} free", gb(size), gb(free)))
}

/// "3 min", "2 h 05 min", "4 d 2 h".
fn uptime(s: u64) -> String {
    match (s / 86_400, s / 3600 % 24, s / 60 % 60) {
        (0, 0, m) => format!("{m} min"),
        (0, h, m) => format!("{h} h {m:02} min"),
        (d, h, _) => format!("{d} d {h} h"),
    }
}

/// The page's rows, label and value, top to bottom.
pub fn rows(a: &About) -> Vec<(String, String)> {
    let slot = a.slot.map_or(String::new(), |s| format!(" · slot {s}"));
    let mut rows = vec![
        ("Version".to_string(), a.version.clone()),
        ("Build".into(), format!("{} · {}", a.commit, a.built)),
        ("Image".into(), format!("{}{slot}", a.image)),
        ("Kernel".into(), a.kernel.clone()),
        ("Board".into(), a.board.clone()),
        ("Memory".into(), format!("{} · revision {}", a.memory, a.revision)),
    ];
    rows.extend(a.storage.iter().map(|(name, v)| (name.to_string(), v.clone())));
    rows.push(("Uptime".into(), a.uptime.clone()));
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Pi's files under a test directory: every field read, a dev image, slot B, and no media partition mounted.
    #[test]
    fn reads_the_pi_and_formats_it() {
        let root = std::env::temp_dir().join(format!("oneauto-about-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (rel, text) in [
            ("proc/cpuinfo", "processor\t: 0\nBogoMIPS\t: 108.00\n\nRevision\t: c03114\nSerial\t\t: 10000000abcdef\nModel\t\t: Raspberry Pi 4\n"),
            ("proc/meminfo", "MemTotal:        3884428 kB\nMemFree:          100 kB\n"),
            ("proc/uptime", "7505.31 28000.10\n"),
            ("proc/sys/kernel/osrelease", "6.12.25-v8\n"),
            ("proc/device-tree/model", "Raspberry Pi 4 Model B Rev 1.4\0"),
            ("proc/cmdline", "console=tty3 root=PARTUUID=0ea0be4b-03 rootfstype=ext4 ro\n"),
            ("etc/oneauto-dev", ""),
        ] {
            std::fs::create_dir_all(root.join(rel).parent().unwrap()).unwrap();
            std::fs::write(root.join(rel), text).unwrap();
        }
        std::fs::create_dir_all(root.join("run/media/internal")).unwrap();
        let a = read(&root);
        assert_eq!((a.board.as_str(), a.revision.as_str(), a.memory.as_str()), ("Raspberry Pi 4 Model B Rev 1.4", "c03114", "4.0 GB"));
        assert_eq!((a.kernel.as_str(), a.image.as_str(), a.uptime.as_str(), a.slot), ("6.12.25-v8", "Development", "2 h 05 min", Some('B')));
        assert_eq!(a.version, env!("CARGO_PKG_VERSION"));
        assert_eq!(a.storage.iter().map(|s| s.0).collect::<Vec<_>>(), ["System"], "nothing mounted at data or media: not shown");
        let rows = rows(&a);
        assert_eq!(rows[2], ("Image".to_string(), "Development · slot B".to_string()));
        assert_eq!(rows.last().unwrap().0, "Uptime");
        let _ = std::fs::remove_dir_all(&root);
        // Nothing there at all: no panic, "unknown" where it can't say.
        let none = read(Path::new("/nonexistent-oneauto-root"));
        assert_eq!((none.board.as_str(), none.slot, none.image.as_str()), ("unknown", None, "Car"));
        assert_eq!((uptime(59), uptime(3600 * 26)), ("0 min".to_string(), "1 d 2 h".to_string()));
    }
}
