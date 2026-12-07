// SPDX-License-Identifier: GPL-3.0-or-later
//! The look: a core (layout, shapes and type, in ui/theme.slint) × a colour scheme (its colours, here). Any core takes
//! any scheme; the Race core with the Race scheme is the old Race theme, Main with Amber the old OneAuto one.

use slint::{Color, ComponentHandle};

use super::app::{App, Theme};

/// A colour scheme: its name as shown, whether it is light, and its 14 colours.
pub struct Scheme {
    pub name: &'static str,
    pub light: bool,
    /// ground, panel, raised, pressed, line, text, dim, faint, off, accent, on-accent, ok, warn, bad.
    pub c: [u32; 14],
}

const fn s(name: &'static str, light: bool, c: [u32; 14]) -> Scheme {
    Scheme { name, light, c }
}

/// The schemes in `settings::SCHEMES`' order.
pub const SCHEMES: [Scheme; 12] = [
    s("Amber", false, [0x000000, 0x0F1318, 0x1A2029, 0x2A323D, 0x1E252E, 0xEEF1F5, 0xAAB3BF, 0x7D8796, 0x343B45, 0xFFB020, 0x050506, 0x5AD38E, 0xFFB020, 0xFF4D3D]),
    s("Race", false, [0x000000, 0x0D0E10, 0x17191D, 0x2A2D33, 0x1C1E22, 0xF2F3F5, 0xB4B8BF, 0x8C9199, 0x2C2F34, 0xFF5A1F, 0x050506, 0x3BE37A, 0xFFB020, 0xFF4D3D]),
    s("Glacier", false, [0x05080D, 0x0C131C, 0x152130, 0x22344A, 0x1A2736, 0xEAF3FB, 0xA3B4C6, 0x7F93A8, 0x2A3A4D, 0x4CC2FF, 0x031018, 0x4FD6A0, 0xFFC048, 0xFF5A5A]),
    s("Volt", false, [0x000000, 0x0B0C0A, 0x161812, 0x262A1E, 0x1A1D15, 0xF4F7EE, 0xB6BCAA, 0x8C937F, 0x2C3125, 0xC6FF3D, 0x0A0F00, 0x5CF08A, 0xFFC23D, 0xFF4D3D]),
    s("Rosso", false, [0x000000, 0x111111, 0x1C1C1C, 0x2E2E2E, 0x222222, 0xF5F5F5, 0xBDBDBD, 0x929292, 0x333333, 0xFF2A3D, 0x050506, 0x3BE37A, 0xFFB020, 0xFF6A00]),
    s("Ember", false, [0x070504, 0x120D0A, 0x1E1611, 0x33261D, 0x241B15, 0xF6EEE8, 0xC2B3A7, 0x998A7E, 0x3A2E25, 0xFF8A4C, 0x1A0A02, 0x7BD88F, 0xFFC857, 0xFF5D5D]),
    s("Aurora", false, [0x020A0B, 0x091516, 0x102224, 0x1B3639, 0x14292B, 0xE8FAF7, 0x9FC2BD, 0x7A9E99, 0x23403F, 0x2EE6C5, 0x00140F, 0x8BE36A, 0xFFC94D, 0xFF6B6B]),
    s("Synthwave", false, [0x07030E, 0x120A22, 0x1D1236, 0x2E1E52, 0x241640, 0xF7EEFF, 0xC3B2DD, 0x9A88B8, 0x362656, 0xFF3EA5, 0x14000A, 0x3EF0D0, 0xFFD23F, 0xFF6B4A]),
    s("Stealth", false, [0x000000, 0x0A0A0B, 0x141416, 0x232326, 0x1C1C1F, 0xE6E6E8, 0xA7A7AD, 0x84848B, 0x2B2B30, 0xD0D4DA, 0x0A0A0B, 0x8FD19E, 0xE8C468, 0xF07070]),
    s("Heritage", false, [0x030806, 0x0A1410, 0x12221B, 0x1E362C, 0x16291F, 0xF1F5EC, 0xB3C2B2, 0x8A9C8A, 0x26392F, 0xE8C547, 0x1A1400, 0x4FD18B, 0xFFB347, 0xFF6157]),
    // Daylight: ok and warn a shade darker than the design so they read on the ground too (4.5:1).
    s("Daylight", true, [0xE6E9EE, 0xFFFFFF, 0xEEF1F5, 0xDDE2E9, 0xD3D9E1, 0x0E1116, 0x46505E, 0x5F6A79, 0xC7CED8, 0x0058E0, 0xFFFFFF, 0x0E7342, 0x8F5A00, 0xC62828]),
    s("Ultraviolet", false, [0x05040B, 0x0E0C1A, 0x181530, 0x28234A, 0x1E1A38, 0xF0EDFF, 0xB6AEDB, 0x8E86B5, 0x2E2950, 0x9B7BFF, 0x0A0520, 0x5EE3A1, 0xFFC452, 0xFF6380]),
];

/// The cores' names as shown, in `settings::CORES`' order, and what each looks like.
pub const CORES: [(&str, &str); 5] = [
    ("Main", "Rounded cards, side rail"),
    ("Race", "Cut corners, condensed type"),
    ("Cockpit", "Round dials, a pill dock"),
    ("Editorial", "Big type, hairlines, top tabs"),
    ("Mosaic", "Square tiles, edge to edge"),
];

/// A setting's place in its list: an unknown one is the first (Main, Amber).
pub fn index(list: &[&str], v: &str) -> usize {
    list.iter().position(|&x| x == v).unwrap_or(0)
}

pub fn rgb(c: u32) -> Color {
    Color::from_rgb_u8((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

/// The look of `core` and `scheme` (settings' values) on the window.
pub fn apply(app: &App, core: &str, scheme: &str) {
    apply_to(&app.global::<Theme>(), core, scheme);
}

/// The same on a Theme global (the second screen's window has its own).
pub fn apply_to(t: &Theme<'_>, core: &str, scheme: &str) {
    let sc = &SCHEMES[index(&crate::settings::SCHEMES, scheme)];
    let c = sc.c.map(rgb);
    t.set_core(index(&crate::settings::CORES, core) as i32);
    t.set_light(sc.light);
    t.set_ground(c[0]);
    t.set_panel(c[1]);
    t.set_raised(c[2]);
    t.set_pressed(c[3]);
    t.set_line(c[4]);
    t.set_text(c[5]);
    t.set_dim(c[6]);
    t.set_faint(c[7]);
    t.set_off(c[8]);
    t.set_accent(c[9]);
    t.set_on_accent(c[10]);
    t.set_ok(c[11]);
    t.set_warn(c[12]);
    t.set_bad(c[13]);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn luminance(c: u32) -> f64 {
        let lin = |v: u32| {
            let v = (v & 0xFF) as f64 / 255.0;
            if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * lin(c >> 16) + 0.7152 * lin(c >> 8) + 0.0722 * lin(c)
    }

    fn contrast(a: u32, b: u32) -> f64 {
        let (x, y) = (luminance(a), luminance(b));
        (x.max(y) + 0.05) / (x.min(y) + 0.05)
    }

    /// Every scheme, Daylight's light one too: text, dim and the status colours read on the ground, a panel and a
    /// raised control (WCAG's 4.5:1), the faint lines at 3:1, and the accent's own text on it.
    #[test]
    fn every_scheme_reads() {
        assert_eq!(SCHEMES.len(), crate::settings::SCHEMES.len());
        for (s, id) in SCHEMES.iter().zip(crate::settings::SCHEMES) {
            assert_eq!(s.name.to_lowercase(), id);
            for bg in [0, 1, 2] {
                for (i, least) in [(5, 4.5), (6, 4.5), (11, 4.5), (12, 4.5), (13, 4.5), (7, 3.0)] {
                    let r = contrast(s.c[i], s.c[bg]);
                    assert!(r >= least, "{}: colour {i} on {bg} is {r:.2}:1", s.name);
                }
            }
            assert!(contrast(s.c[10], s.c[9]) >= 4.5, "{}: on-accent", s.name);
        }
    }
}
