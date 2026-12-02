// SPDX-License-Identifier: GPL-3.0-or-later
//! The saved networks (N12): one file, `networks`, in the helper's state directory (root's wireless state's `net/`,
//! the `net` user's own `0700`, bound at `/run/oneauto-net/state` by root). The file is the helper's `0600`; OneAuto
//! can't read it, and no command returns a passphrase. One network a line: `<ssid hex> <security> <hidden 0|1>
//! <passphrase hex | ->`, newest first, at most `MAX`. A file that isn't a regular file of the helper's own, private
//! and small is not read (and the next save replaces it).

use std::io::{Error, ErrorKind, Read, Result, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

use crate::{Secret, Security, hex, ssid_ok, unhex};

pub const FILE: &str = "networks";
pub const MAX: usize = 32;
const MAX_BYTES: u64 = 16 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub struct Saved {
    pub ssid: Vec<u8>,
    pub sec: Security,
    pub hidden: bool,
    pub secret: Option<Secret>,
}

/// The lines, newest first; bad lines are skipped.
pub fn parse(text: &str) -> Vec<Saved> {
    let mut out: Vec<Saved> = Vec::new();
    for l in text.lines() {
        let f: Vec<&str> = l.split(' ').collect();
        let [ssid, sec, hidden, secret] = f[..] else { continue };
        let (Some(ssid), Some(sec)) = (unhex(ssid, crate::SSID_MAX), Security::from_word(sec)) else { continue };
        let secret = match secret {
            "-" => None,
            s => match unhex(s, 64).and_then(|b| String::from_utf8(b).ok()).and_then(|s| Secret::new(&s)) {
                Some(s) => Some(s),
                None => continue,
            },
        };
        if !ssid_ok(&ssid) || !matches!(hidden, "0" | "1") || sec.secured() != secret.is_some() || out.iter().any(|s| s.ssid == ssid) {
            continue;
        }
        out.push(Saved { ssid, sec, hidden: hidden == "1", secret });
        if out.len() == MAX {
            break;
        }
    }
    out
}

pub fn render(nets: &[Saved]) -> String {
    nets.iter()
        .take(MAX)
        .map(|n| {
            let secret = n.secret.as_ref().map_or("-".into(), |s| hex(s.expose().as_bytes()));
            format!("{} {} {} {secret}\n", hex(&n.ssid), n.sec.word(), u8::from(n.hidden))
        })
        .collect()
}

/// `n` saved as the newest, replacing one of the same name; the oldest goes past `MAX`.
pub fn add(nets: &mut Vec<Saved>, n: Saved) {
    nets.retain(|s| s.ssid != n.ssid);
    nets.insert(0, n);
    nets.truncate(MAX);
}

/// The networks in `dir`'s file: none if there is no file, or it isn't the helper's own private regular file.
pub fn load(dir: &Path) -> Result<Vec<Saved>> {
    let path = dir.join(FILE);
    let f = match oneauto_data::open(&path, std::fs::OpenOptions::new().read(true)) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        r => r?,
    };
    let m = f.metadata()?;
    if m.uid() != euid() || m.mode() & 0o077 != 0 || m.len() > MAX_BYTES {
        return Err(Error::new(ErrorKind::PermissionDenied, "not the helper's private file"));
    }
    let mut text = String::new();
    f.take(MAX_BYTES).read_to_string(&mut text)?;
    Ok(parse(&text))
}

/// Writes `nets` to `dir`'s file: a new `0600` temporary file (O_EXCL, whatever was at its name unlinked first),
/// synced, renamed over, the directory synced (G6).
pub fn save(dir: &Path, nets: &[Saved]) -> Result<()> {
    let (path, tmp) = (dir.join(FILE), dir.join(format!("{FILE}.tmp")));
    match std::fs::remove_file(&tmp) {
        Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
    f.write_all(render(nets).as_bytes())?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, &path)?;
    std::fs::File::open(dir)?.sync_all()
}

/// The directory is the helper's own and private (0700), not a link: the store goes nowhere else.
pub fn dir_ok(dir: &Path) -> bool {
    std::fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir() && m.uid() == euid() && m.mode() & 0o077 == 0)
}

fn euid() -> u32 {
    rustix::process::geteuid().as_raw()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn dir(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("oneauto-net-store-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700)).unwrap();
        d
    }

    fn saved(name: &str, pass: Option<&str>) -> Saved {
        Saved {
            ssid: name.as_bytes().to_vec(),
            sec: if pass.is_some() { Security::Psk } else { Security::Open },
            hidden: false,
            secret: pass.and_then(Secret::new),
        }
    }

    #[test]
    fn round_trip_newest_first_and_capped() {
        let mut nets = Vec::new();
        for i in 0..40 {
            add(&mut nets, saved(&format!("Net {i}"), Some("password1")));
        }
        add(&mut nets, saved("Net 39", None));
        assert_eq!(nets.len(), MAX);
        assert_eq!(nets[0], saved("Net 39", None));
        assert_eq!(parse(&render(&nets)), nets);
    }

    #[test]
    fn the_file_is_private_and_nothing_else_is_read() {
        let d = dir("perm");
        assert!(dir_ok(&d));
        let nets = vec![saved("Test Net", Some("correct horse"))];
        save(&d, &nets).unwrap();
        let m = std::fs::metadata(d.join(FILE)).unwrap();
        assert_eq!(m.mode() & 0o777, 0o600, "0600, whatever the umask");
        assert_eq!(load(&d).unwrap(), nets);
        let text = std::fs::read_to_string(d.join(FILE)).unwrap();
        assert!(!text.contains("correct horse") && !text.contains("Test Net"), "hex, not plain: {text}");
        // Readable by others: refused (and the next save makes it private again).
        std::fs::set_permissions(d.join(FILE), std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(load(&d).is_err());
        save(&d, &nets).unwrap();
        assert_eq!(load(&d).unwrap(), nets);
        // A link in its place: not followed.
        std::fs::remove_file(d.join(FILE)).unwrap();
        std::os::unix::fs::symlink(d.join("elsewhere"), d.join(FILE)).unwrap();
        std::fs::write(d.join("elsewhere"), render(&nets)).unwrap();
        assert!(load(&d).is_err());
        // A planted temporary file is replaced, never written through.
        std::fs::remove_file(d.join(FILE)).unwrap();
        std::os::unix::fs::symlink(d.join("target"), d.join(format!("{FILE}.tmp"))).unwrap();
        save(&d, &nets).unwrap();
        assert!(!d.join("target").exists());
        // An open directory isn't the helper's store.
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!dir_ok(&d));
        assert_eq!(load(&dir("none")).unwrap(), vec![], "no file: no networks");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn bad_lines_are_skipped() {
        let good = render(&[saved("A", Some("password1"))]);
        let text = format!("zz psk 0 -\n open 0 -\n41 psk 0 -\n41 open 2 -\n41 wep 0 -\n{good}{good}\n");
        assert_eq!(parse(&text), vec![saved("A", Some("password1"))], "a secured one needs a passphrase; duplicates go");
    }
}
