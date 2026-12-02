// SPDX-License-Identifier: GPL-3.0-or-later
//! f-install: the support bundle (Settings › System › About › "Save a support bundle"): what a problem in the car needs
//! to be diagnosed without SSH, in one text file: the versions, the health and diagnostics page's text, the devices'
//! states, the boot times, the settings and the log's tail. Everything goes through `redact` first: no network name,
//! passphrase, phone or tyre-sensor identifier, Bluetooth address or position leaves the unit in it.
//!
//! The file is written to the data partition (`DIR`), then root's oneauto-power copies it to the card's boot partition
//! (`b`), the FAT one a computer reads (USB drives are mounted read-only, R147).

use std::path::{Path, PathBuf};

/// Where the bundles go on the data partition (the newest few kept).
pub const DIR: &str = "/var/lib/oneauto/support";
/// The log's tail taken, and the bundles kept.
pub const LOG_TAIL: u64 = 256 * 1024;
pub const KEEP: usize = 3;

/// What a bundle is made of, each a block of text (`collect`).
#[derive(Clone, Debug, Default)]
pub struct Inputs {
    pub versions: String,
    pub health: String,
    pub devices: String,
    pub boot: String,
    pub settings: String,
    pub log_tail: String,
    /// Names known to be private (the phone's name, paired phones, the saved networks, the tyre sensors' ids):
    /// replaced wherever they appear.
    pub known: Vec<String>,
}

/// The bundle's text, redacted.
pub fn collect(i: &Inputs, when: &str) -> String {
    let mut s = format!("OneAuto support bundle, {when}\nNetwork names, passphrases, phone and sensor identifiers, Bluetooth addresses and positions are removed.\n");
    for (title, body) in [("Versions", &i.versions), ("Health and diagnostics", &i.health), ("Devices", &i.devices), ("Boot times", &i.boot), ("Settings", &i.settings), ("Log (the last 256 KB)", &i.log_tail)] {
        s += &format!("\n===== {title} =====\n{}\n", body.trim_end());
    }
    redact(&s, &i.known)
}

/// The words after which a value is private, to the end of its line.
const SECRET_KEYS: [&str; 9] = ["psk", "passphrase", "password", "secret", "ssid", "wpa_passphrase", "sae_password", "tyres", "imu_mount"];
/// The words before a position's numbers.
const POSITION_KEYS: [&str; 4] = ["pos.lat", "pos.lon", "lat", "lon"];

/// Removes what must not leave the unit: each `known` string; the value after a secret's key (`psk=…`, `ssid "…"`,
/// `tyres = […]`); Bluetooth and Wi-Fi addresses (six hex pairs); positions (a coordinate pair, or a value after
/// `lat`/`lon`). Bounded: works line by line, never panics on any bytes.
pub fn redact(text: &str, known: &[String]) -> String {
    let mut out = String::with_capacity(text.len());
    // L2 (security review 0.12.0): pretty-printed debug puts a position's key and its number on lines of their own
    // ("Lat,", then "12.9716,"): the line after a lone position key goes too.
    let mut after_key = false;
    for line in text.split_inclusive('\n') {
        let mut l = line.to_string();
        for k in known.iter().filter(|k| k.chars().count() >= 3) {
            l = l.replace(k.as_str(), "[private]");
        }
        l = macs(&l);
        l = secret_values(&l);
        let word = l.trim().trim_end_matches([',', ':', '(', ')']).to_ascii_lowercase();
        if std::mem::replace(&mut after_key, POSITION_KEYS.contains(&word.as_str()) || word == "alt") && l.chars().any(|c| c.is_ascii_digit()) {
            l = format!("[position removed]{}", if l.ends_with('\n') { "\n" } else { "" });
        }
        l = coordinates(&l);
        out += &l;
    }
    out
}

/// L2: the user's place names (`/var/lib/oneauto/places.txt`, a line each: `home|fav <lat> <lon> <name>`), for `known`.
pub fn place_names(text: &str) -> Vec<String> {
    text.lines().filter_map(|l| l.splitn(4, ' ').nth(3)).map(|n| n.trim().to_string()).filter(|n| !n.is_empty()).take(200).collect()
}

/// Six hex pairs joined by ':' or '-' (a MAC address): "xx:xx:xx:xx:xx:xx".
fn macs(l: &str) -> String {
    let b = l.as_bytes();
    let mut out = String::with_capacity(l.len());
    let mut i = 0;
    while i < b.len() {
        let is_mac = b.len() - i >= 17
            && (0..6).all(|p| b[i + p * 3].is_ascii_hexdigit() && b[i + p * 3 + 1].is_ascii_hexdigit())
            && (0..5).all(|p| matches!(b[i + p * 3 + 2], b':' | b'-'))
            && (i == 0 || !b[i - 1].is_ascii_hexdigit());
        if is_mac {
            out += "xx:xx:xx:xx:xx:xx";
            i += 17;
        } else {
            let c = l[i..].chars().next().unwrap_or(' ');
            out.push(c);
            i += c.len_utf8().max(1);
        }
    }
    out
}

/// `key=value`, `key: value`, `key = value`, `key "value"` for a secret's key: the value replaced.
fn secret_values(l: &str) -> String {
    let lower = l.to_ascii_lowercase();
    for key in SECRET_KEYS {
        let mut from = 0;
        while let Some(at) = lower[from..].find(key).map(|p| p + from) {
            let end = at + key.len();
            let word_start = at == 0 || !lower.as_bytes()[at - 1].is_ascii_alphanumeric();
            let rest = &l[end..];
            let sep = rest.trim_start().chars().next();
            if word_start && matches!(sep, Some('=' | ':' | '"' | '\'' | '[')) || word_start && rest.starts_with(' ') && rest.trim_start().len() < rest.len() && sep.is_some_and(|c| c.is_ascii_hexdigit() || c == '"') {
                let line_end = l.ends_with('\n');
                return format!("{}{key} [private]{}", &l[..at], if line_end { "\n" } else { "" });
            }
            from = end;
        }
    }
    l.to_string()
}

/// A coordinate pair ("12.97160, 77.59460": two decimals of four places or more), or a number after a position's
/// key: replaced.
fn coordinates(l: &str) -> String {
    let lower = l.to_ascii_lowercase();
    if POSITION_KEYS.iter().any(|k| lower.split(|c: char| !(c.is_ascii_alphanumeric() || c == '.')).any(|w| w == *k)) && l.chars().any(|c| c.is_ascii_digit()) {
        return format!("[position removed]{}", if l.ends_with('\n') { "\n" } else { "" });
    }
    let fine = |w: &str| {
        let w = w.trim_matches(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-'));
        w.split_once('.').is_some_and(|(a, b)| !a.trim_start_matches('-').is_empty() && a.trim_start_matches('-').len() <= 3 && b.len() >= 4 && a.trim_start_matches('-').bytes().all(|c| c.is_ascii_digit()) && b.bytes().all(|c| c.is_ascii_digit()))
    };
    let words: Vec<&str> = l.split([' ', ',', ';', '(', ')']).filter(|w| !w.is_empty()).collect();
    if words.windows(2).any(|p| fine(p[0]) && fine(p[1])) {
        return format!("[position removed]{}", if l.ends_with('\n') { "\n" } else { "" });
    }
    l.to_string()
}

/// The last `max` bytes of a file (from a line's start), read through the data partition's rules; empty if none.
pub fn tail(path: &Path, max: u64) -> String {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(path) else { return String::new() };
    let len = f.metadata().map_or(0, |m| m.len());
    if !f.metadata().is_ok_and(|m| m.is_file()) || f.seek(SeekFrom::Start(len.saturating_sub(max))).is_err() {
        return String::new();
    }
    let mut buf = Vec::new();
    let _ = f.take(max).read_to_end(&mut buf);
    let text = String::from_utf8_lossy(&buf).into_owned();
    match (len > max, text.find('\n')) {
        (true, Some(n)) => text[n + 1..].to_string(),
        _ => text,
    }
}

/// Writes the bundle as `support-<stamp>.txt` in `dir` (made if missing), keeping the newest `KEEP`; its path.
pub fn save(dir: &Path, stamp: &str, text: &str) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let stamp: String = stamp.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').take(32).collect();
    let path = dir.join(format!("support-{stamp}.txt"));
    crate::data::write_atomic(&path, text.as_bytes())?;
    let mut old: Vec<PathBuf> = std::fs::read_dir(dir)?.flatten().map(|e| e.path()).filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("support-") && n.ends_with(".txt"))).collect();
    old.sort();
    for p in old.iter().take(old.len().saturating_sub(KEEP)) {
        let _ = std::fs::remove_file(p);
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_things_are_removed() {
        let known = vec!["Pixel of Alex".to_string(), "HomeNet".to_string()];
        let text = "phone: Pixel of Alex connected\n\
                    bt: device 0C:A8:A7:12:34:56 bonded, AA 0c-a8-a7-12-34-56\n\
                    net: joining HomeNet\n\
                    wpa: psk=\"correct horse battery\"\n\
                    status ssid 486f6d654e6574\n\
                    tyres = [\"ford-1a2b3c\", \"\", \"\", \"\"]\n\
                    gnss: fix at 12.97160, 77.59460, 12 sats\n\
                    pos.lat 12.9716\n\
                    video: 1920x1080@60, 59.94 Hz, frame 0.0167 s\n\
                    version 0.11.0\n";
        let r = redact(text, &known);
        for gone in ["Pixel of Alex", "0C:A8", "0c-a8", "HomeNet", "correct horse", "486f6d654e6574", "ford-1a2b3c", "12.97160", "77.59460", "12.9716"] {
            assert!(!r.contains(gone), "{gone} left in:\n{r}");
        }
        for kept in ["video: 1920x1080@60, 59.94 Hz, frame 0.0167 s", "version 0.11.0", "xx:xx:xx:xx:xx:xx"] {
            assert!(r.contains(kept), "{kept} lost:\n{r}");
        }
        assert_eq!(r.lines().count(), text.lines().count(), "line for line");
    }

    /// L2 (security review 0.12.0): a planted corpus: a pretty-printed position (key and number on lines of their own),
    /// a saved network, a place's name, a message's text: none of them left.
    #[test]
    fn a_planted_corpus_leaves_nothing_private() {
        let places = "home 12.97160 77.59460 Grandma's house\nfav 13.1 80.2 The quiet lake\njunk\n";
        let mut known = place_names(places);
        assert_eq!(known, ["Grandma's house", "The quiet lake"]);
        known.extend(["HomeNet".to_string(), "meet me at the north gate".to_string()]);
        let text = "Info {\n    values: [\n        (\n            Lat,\n            12.9716,\n        ),\n        (\n            Lon,\n            77.5946,\n        ),\n        (\n            Speed,\n            40.0,\n        ),\n    ],\n}\n\
                    net: saved HomeNet, joining\n\
                    places: Grandma's house, The quiet lake\n\
                    mesh: meet me at the north gate\n";
        let r = redact(text, &known);
        for gone in ["12.9716", "77.5946", "HomeNet", "Grandma", "quiet lake", "north gate"] {
            assert!(!r.contains(gone), "{gone} left in:\n{r}");
        }
        assert!(r.contains("40.0"), "a speed is not a position:\n{r}");
    }

    #[test]
    fn random_bytes_never_panic() {
        let mut x = 0x9e37_79b9_7f4a_7c15_u64;
        for _ in 0..500 {
            let s: String = (0..200)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    char::from_u32((x % 0x2FF) as u32).unwrap_or('?')
                })
                .collect();
            let _ = redact(&s, &["ab".into(), "é€x".into()]);
        }
    }

    #[test]
    fn a_bundle_is_saved_and_only_the_newest_kept() {
        let dir = std::env::temp_dir().join(format!("oneauto-support-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let log = dir.join("log");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&log, "first line\n".repeat(100) + "last line\n").unwrap();
        assert_eq!(tail(&log, 30), "first line\nlast line\n", "from a whole line on");
        let i = Inputs { versions: "0.11.0".into(), log_tail: tail(&log, 64), known: vec!["Secret Phone".into()], health: "phone Secret Phone ok".into(), ..Default::default() };
        let text = collect(&i, "2026-12-01 14:05");
        assert!(text.contains("===== Versions =====\n0.11.0") && !text.contains("Secret Phone"));
        for n in 0..5 {
            save(&dir.join("out"), &format!("2026-12-01-140{n}"), &text).unwrap();
        }
        let left: Vec<_> = std::fs::read_dir(dir.join("out")).unwrap().flatten().map(|e| e.file_name().into_string().unwrap()).collect();
        assert_eq!(left.len(), KEEP);
        assert!(save(&dir.join("out"), "../../x", "t").unwrap().starts_with(dir.join("out")), "no path out of the directory");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
