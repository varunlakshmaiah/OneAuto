// SPDX-License-Identifier: GPL-3.0-or-later
//! Which display mode to use: the connector's preferred one, at exactly 60 Hz (spec 7.2).

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ModeChoice {
    pub width: u16,
    pub height: u16,
    /// Rounded Hz, as the kernel reports it; 59 is 59.94 and counts as 60.
    pub refresh: u32,
    pub preferred: bool,
}

/// The index of the mode to use: the `want`ed size at 59/60 Hz (the display mode setting, R39), else
/// the preferred mode at 59/60 Hz, else the preferred resolution at 59/60 Hz, else the largest
/// 59/60 Hz mode. Never a higher refresh rate.
pub fn pick_mode(modes: &[ModeChoice], want: Option<(u16, u16)>) -> Result<usize, String> {
    if modes.is_empty() {
        return Err("no display connected".into());
    }
    let at_60 = |m: &ModeChoice| matches!(m.refresh, 59 | 60);
    if let Some((w, h)) = want {
        if let Some(i) = modes.iter().position(|m| at_60(m) && (m.width, m.height) == (w, h)) {
            return Ok(i);
        }
        log::warn!("display: no 60 Hz {w}x{h} mode; using the display's own choice");
    }
    let preferred = modes.iter().find(|m| m.preferred);
    let found = modes
        .iter()
        .position(|m| m.preferred && at_60(m))
        .or_else(|| preferred.and_then(|p| modes.iter().position(|m| at_60(m) && (m.width, m.height) == (p.width, p.height))))
        .or_else(|| {
            let area = |i: &usize| u32::from(modes[*i].width) * u32::from(modes[*i].height);
            // The first of the largest: max_by_key would take the last.
            (0..modes.len()).filter(|&i| at_60(&modes[i])).rev().max_by_key(area)
        });
    found.ok_or_else(|| {
        let offered: Vec<_> = modes.iter().map(|m| format!("{}x{}@{}", m.width, m.height, m.refresh)).collect();
        format!("no 60 Hz mode; offered: {}", offered.join(", "))
    })
}

/// The mode for a second screen: `pick_mode` among the modes up to 1920x1080, so a 4K monitor's preferred mode (two 33 MB
/// buffers from CMA, and a Pi 4 refuses two 4K60 outputs anyway) is never taken. Index into `modes`.
pub fn pick_mode_capped(modes: &[ModeChoice]) -> Result<usize, String> {
    let fits: Vec<usize> = (0..modes.len()).filter(|&i| modes[i].width <= 1920 && modes[i].height <= 1080).collect();
    let sub: Vec<ModeChoice> = fits.iter().map(|&i| modes[i]).collect();
    pick_mode(&sub, None).map(|i| fits[i]).map_err(|e| format!("{e} (up to 1920x1080)"))
}

/// The sizes the settings page offers (R39, R46): each one with a 59/60 Hz mode, once, in the connector's order.
pub fn modes_60(modes: &[ModeChoice]) -> Vec<(u16, u16)> {
    let mut sizes = Vec::new();
    for m in modes.iter().filter(|m| matches!(m.refresh, 59 | 60)) {
        if !sizes.contains(&(m.width, m.height)) {
            sizes.push((m.width, m.height));
        }
    }
    sizes
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Rule 3, which tests/display.rs does not reach: a 4K TV that prefers 30 Hz.
    #[test]
    fn no_60hz_twin_takes_the_first_largest_60hz_mode() {
        let m = |width, height, refresh, preferred| ModeChoice { width, height, refresh, preferred };
        let modes = [m(3840, 2160, 30, true), m(1280, 720, 60, false), m(1920, 1080, 60, false), m(1920, 1080, 59, false)];
        assert_eq!(pick_mode(&modes, None), Ok(2));
        assert_eq!(pick_mode(&modes[1..], None), Ok(1), "no preferred mode at all");
    }

    #[test]
    fn a_second_screen_never_takes_a_mode_above_1080p() {
        let m = |width, height, refresh, preferred| ModeChoice { width, height, refresh, preferred };
        // A 4K monitor: its preferred 4K60 is skipped for the best 1080p60.
        let modes = [m(3840, 2160, 60, true), m(1920, 1080, 60, false), m(1280, 720, 60, false), m(1920, 1080, 30, false)];
        assert_eq!(pick_mode_capped(&modes), Ok(1));
        assert_eq!(pick_mode(&modes, None), Ok(0), "the main screen's rule would take 4K");
        // A 1080p monitor's own preferred mode stays.
        assert_eq!(pick_mode_capped(&[m(1280, 720, 60, false), m(1920, 1080, 60, true)]), Ok(1));
        // Only 4K modes: an error, not 4K.
        assert!(pick_mode_capped(&[m(3840, 2160, 60, true)]).is_err());
    }
}
