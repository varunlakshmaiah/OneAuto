// SPDX-License-Identifier: GPL-3.0-or-later
//! C1 (security review 0.12.0): which interface may ever send (the maintainer's own sensor bus) is root's word, never
//! OneAuto's. Root's `oneauto-canup` reads the maintainer's `oneauto-canbus.txt` on the card's boot partition (edited on a
//! computer, deliberately not from the UI) and writes that name, or nothing, to `MARK`, root's file in root's /run. The
//! CAN process opens a socket that can send only for that name; any other interface OneAuto calls the bus is run as the
//! car's (listen-only, no way to send) and said refused. No word, the default: nothing may send.

use std::path::Path;

use crate::proto::Role;

/// Root's word (root's 0644 file in root's /run, which the `can` user can't write).
pub const MARK: &str = "/run/oneauto-canbus";

/// `can0` to `can3`, else none.
pub fn word(s: &str) -> Option<String> {
    let w = s.trim();
    (w.len() == 4 && w.starts_with("can") && matches!(w.as_bytes()[3], b'0'..=b'3')).then(|| w.to_string())
}

/// Root's word from `path`: none when it is missing, a link, not a regular file, over 16 bytes or anything else.
pub fn read(path: &Path) -> Option<String> {
    oneauto_data::read(path, 16).ok().and_then(|b| word(&String::from_utf8_lossy(&b)))
}

/// OneAuto's roles held to root's word: the bus only on the marked interface; any other "bus" runs as the car's.
/// Returns the roles to run and the interfaces refused as the bus.
pub fn enforce(ifaces: Vec<(String, Role, u32)>, marked: Option<&str>) -> (Vec<(String, Role, u32)>, Vec<String>) {
    let mut refused = Vec::new();
    let run = ifaces
        .into_iter()
        .map(|(name, role, rate)| {
            if role == Role::Bus && marked != Some(name.as_str()) {
                refused.push(name.clone());
                (name, Role::Car, rate)
            } else {
                (name, role, rate)
            }
        })
        .collect();
    (run, refused)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_roots_word_may_be_the_bus() {
        let ask = vec![("can0".to_string(), Role::Bus, 500_000), ("can1".to_string(), Role::Bus, 500_000), ("can2".to_string(), Role::Car, 125_000)];
        let (run, refused) = enforce(ask.clone(), None);
        assert!(run.iter().all(|i| i.1 == Role::Car), "no word: nothing sends: {run:?}");
        assert_eq!(refused, ["can0", "can1"]);
        let (run, refused) = enforce(ask, Some("can1"));
        assert_eq!(run.iter().map(|i| i.1).collect::<Vec<_>>(), [Role::Car, Role::Bus, Role::Car]);
        assert_eq!(refused, ["can0"], "OneAuto called the car's interface the bus: it stays listen-only");
    }

    #[test]
    fn roots_word_is_read_bounded_and_checked() {
        let d = std::env::temp_dir().join(format!("oneauto-canbus-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("w");
        assert_eq!(read(&f), None, "no file: none");
        for (text, want) in [("can1\n", Some("can1")), ("can3", Some("can3")), ("\n", None), ("can4\n", None), ("vcan0\n", None), ("can1 can0\n", None), ("can0\n".repeat(9).as_str(), None)] {
            std::fs::write(&f, text).unwrap();
            assert_eq!(read(&f).as_deref(), want, "{text:?}");
        }
        std::os::unix::fs::symlink(&f, d.join("l")).unwrap();
        std::fs::write(&f, "can1\n").unwrap();
        assert_eq!(read(&d.join("l")), None, "never through a link");
        let _ = std::fs::remove_dir_all(&d);
    }
}
