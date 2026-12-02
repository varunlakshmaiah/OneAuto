// SPDX-License-Identifier: GPL-3.0-or-later
//! Guard: the user-facing source spells no unit. Every value is converted by `units.rs` (Settings › Display & Home ›
//! Units), so a raw "km/h", "°C", "kPa", "psi", "L/100" or a bar after a number, or a hard-coded AM or PM, in the UI, the
//! vehicle model or the display code is a value that ignores the user's choice. Test modules and comments are skipped;
//! what is left is listed here with the reason.

use std::path::Path;

/// (file, text on the line, why it is not a displayed unit).
const ALLOWED: [(&str, &str, &str); 3] = [
    ("src/ui/radio.rs", "\"AM\"", "the radio's AM modulation, not a clock"),
    ("src/ui/mod.rs", "FM, AM and shortwave", "the radio's bands, not a clock"),
    ("ui/drive.slint", "speed-unit:", "the property's default, before set_settings gives the unit in force"),
];

/// The metric unit a value is in, as `chan_tile`'s and `Units::localise`'s argument: the source unit, converted when shown.
const SOURCE_UNIT_CALLS: [&str; 1] = ["chan_tile("];

fn word(s: &str, w: &str) -> bool {
    s.match_indices(w).any(|(i, _)| {
        let before = s[..i].chars().next_back().is_none_or(|c| !c.is_alphanumeric());
        let after = s[i + w.len()..].chars().next().is_none_or(|c| !c.is_alphanumeric());
        before && after
    })
}

/// Why this string literal shows a raw unit, if it does.
fn raw_unit(lit: &str) -> Option<&'static str> {
    for u in ["km/h", "°C", "°F", "kPa", "L/100", "mph"] {
        if lit.contains(u) {
            return Some(u);
        }
    }
    if word(lit, "psi") {
        return Some("psi");
    }
    if lit.match_indices(" bar").any(|(i, _)| lit[..i].chars().next_back().is_some_and(|c| c.is_ascii_digit() || c == '}') && !lit[i + 4..].starts_with(char::is_alphanumeric)) {
        return Some("bar");
    }
    if word(lit, "AM") || word(lit, "PM") {
        return Some("AM/PM");
    }
    None
}

fn scan(root: &Path, dir: &str, ext: &str, out: &mut Vec<String>) {
    let Ok(rd) = std::fs::read_dir(root.join(dir)) else { return };
    for e in rd.flatten() {
        let path = e.path();
        if path.extension().and_then(|x| x.to_str()) != Some(ext) {
            continue;
        }
        let name = format!("{dir}/{}", path.file_name().unwrap().to_string_lossy());
        let text = std::fs::read_to_string(&path).unwrap();
        // Everything from the test module on is a test (they come last).
        let body = text.split("#[cfg(test)]").next().unwrap();
        for (n, line) in body.lines().enumerate() {
            let t = line.trim_start();
            if t.starts_with("//") || SOURCE_UNIT_CALLS.iter().any(|c| line.contains(c)) || ALLOWED.iter().any(|a| name.ends_with(a.0) && line.contains(a.1)) {
                continue;
            }
            // The string literals of the line: the odd pieces between quotes.
            for lit in line.split('"').skip(1).step_by(2) {
                if let Some(u) = raw_unit(lit) {
                    out.push(format!("{name}:{}: {u} in {lit:?}", n + 1));
                }
            }
        }
    }
}

#[test]
fn no_user_facing_file_spells_a_unit() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut bad = Vec::new();
    for dir in ["src/ui", "src/vehicle", "src/display"] {
        scan(root, dir, "rs", &mut bad);
    }
    scan(root, "ui", "slint", &mut bad);
    assert!(bad.is_empty(), "a unit or a clock's AM/PM outside units.rs (use crate::units):\n{}", bad.join("\n"));
}

#[test]
fn the_guard_sees_what_it_should() {
    for (s, found) in [("62 km/h", true), ("{x:.0} °C", true), ("12 psi", true), ("2.2 bar", true), ("{} bar", true), ("the bar", false), ("status bar", false), ("PM", true), ("AM · Sat", true), ("Programme", false), ("bars", false), ("kilometres", false)] {
        assert_eq!(raw_unit(s).is_some(), found, "{s}");
    }
}
