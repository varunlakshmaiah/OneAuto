// SPDX-License-Identifier: GPL-3.0-or-later
//! Where the video goes on screen, and which content pixel a screen pixel is. The Android Auto
//! layout (`ProjectionLayout`) puts it in a region of the screen; load tier 1, with the projection.

use aa_channels::Projection;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

impl Rect {
    /// Screen pixel (x, y) is in the rect.
    pub fn contains(&self, x: i32, y: i32) -> bool {
        let within = |v: i32, from: i32, span: u32| (0..i64::from(span)).contains(&(i64::from(v) - i64::from(from)));
        within(x, self.x, self.w) && within(y, self.y, self.h)
    }
}

/// The "Android Auto layout" setting (`aa_layout` in settings.toml: "shell", "full", "split" or
/// "strip"): the projection inside the shell, on all of the screen, or beside OneAuto's own widgets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LayoutMode {
    /// b2-split, the maintainer's default: inside the shell, in its page area, the rail and the status bar
    /// around it (no bottom bar: the projection takes its height, short at 800x480).
    #[default]
    Shell,
    Full,
    /// A side strip on the right for the widgets.
    Split,
    /// A thin info strip along the bottom.
    Strip,
}

impl LayoutMode {
    /// Every mode, in the order a settings page steps through them.
    pub const ALL: [Self; 4] = [Self::Shell, Self::Full, Self::Split, Self::Strip];

    /// The settings.toml value, as serde writes it; `None` for any other.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "shell" => Some(Self::Shell),
            "full" => Some(Self::Full),
            "split" => Some(Self::Split),
            "strip" => Some(Self::Strip),
            _ => None,
        }
    }
}

/// Where the projection goes: the mode, and its region in screen pixels. The video is fitted
/// into the region by the KMS plane (the HVS scales it), touches in the region go to the phone,
/// and the rest of the screen is the UI's (seam(ui-shell): the shell draws its widgets there).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProjectionLayout {
    pub mode: LayoutMode,
    pub region: Rect,
}

impl ProjectionLayout {
    /// `mode`'s region on a `screen` (w, h): the shell's page area (Shell); all of it; all but the
    /// right quarter (Split); all but the bottom sixth (Strip). The split's 3/4 and the strip's 5/6 keep a full-screen stream's
    /// downscale at or above 2/3, which vc4 does with its polyphase filter rather than its coarser
    /// trapezoid one. b2-split: the sixth is 80 of the shell's units (`ui::metrics`, 1 at 480 lines),
    /// its 64-unit bar and the 8-unit margins, so the side's keys keep 64 px at 800x480.
    pub fn new(mode: LayoutMode, size: (u32, u32)) -> Self {
        Self::with_nav(crate::ui::Nav::Rail, mode, size)
    }

    /// `new` with the way around of the core: Shell's region is the page area that way leaves (Editorial's tabs, Mosaic's
    /// tile column, Cockpit's dock); the other modes do not show the shell's way around, so they are `new`'s.
    pub fn with_nav(nav: crate::ui::Nav, mode: LayoutMode, (w, h): (u32, u32)) -> Self {
        let region = match mode {
            LayoutMode::Shell => {
                // The tall page's area, its size even: the phone centres its content in the tier frame by halves.
                let (x, y, pw, ph) = crate::ui::page_rect_nav(nav, crate::ui::PageKind::Tall, w, h);
                Rect { x, y, w: pw.max(0) as u32 & !1, h: ph.max(0) as u32 & !1 }
            }
            LayoutMode::Full => Rect { x: 0, y: 0, w, h },
            LayoutMode::Split => Rect { x: 0, y: 0, w: w - w / 4, h },
            LayoutMode::Strip => Rect { x: 0, y: 0, w, h: h - h / 6 },
        };
        Self { mode, region }
    }
}

/// The screen beside `region` that the shell's side takes (b2-split): right of it (Split), else under it (Strip);
/// `None` when the region leaves nothing (Full).
pub fn beside(r: Rect, (w, h): (u32, u32)) -> Option<Rect> {
    let end = |from: i32, span: u32, size: u32| (i64::from(from) + i64::from(span)).clamp(0, i64::from(size)) as u32;
    let (right, below) = (end(r.x, r.w, w), end(r.y, r.h, h));
    if right < w {
        Some(Rect { x: right as i32, y: 0, w: w - right, h })
    } else if below < h {
        Some(Rect { x: 0, y: below as i32, w, h: h - below })
    } else {
        None
    }
}

/// The largest rect of the source's aspect ratio that fits in `area`, centred in it.
pub fn fit(src_w: u32, src_h: u32, area: Rect) -> Rect {
    fit_ratio(u64::from(src_w), u64::from(src_h), area)
}

/// `fit` for a `sw`:`sh` ratio; u64, so a file's pixel aspect ratio times its size cannot overflow.
fn fit_ratio(sw: u64, sh: u64, area: Rect) -> Rect {
    let (sw, sh, aw, ah) = (u128::from(sw.max(1)), u128::from(sh.max(1)), u128::from(area.w), u128::from(area.h));
    let (w, h) = if aw * sh <= ah * sw { (aw, aw * sh / sw) } else { (ah * sw / sh, ah) };
    let (w, h) = (w as u32, h as u32);
    Rect { x: area.x + ((area.w - w) / 2) as i32, y: area.y + ((area.h - h) / 2) as i32, w, h }
}

/// A local video's place on `screen`: its display shape, `w`×`h` pixels each `par` wide, as large as fits and centred
/// (R152). An anamorphic DVD (720×480 at 32:27) fills a 16:9 screen.
pub fn fit_par(w: u32, h: u32, par: (i32, i32), screen: (u32, u32)) -> Rect {
    let (n, d) = if par.0 > 0 && par.1 > 0 { (par.0 as u64, par.1 as u64) } else { (1, 1) };
    fit_ratio(u64::from(w) * n, u64::from(h) * d, Rect { x: 0, y: 0, w: screen.0, h: screen.1 })
}

/// The video plane's source rect: the content area of a decoded `frame`, in the frame's pixels.
pub fn crop(p: &Projection, frame: (u32, u32)) -> Rect {
    // A frame up to 63 px over the tier is the tier plus decoder padding (1088 rows for 1080).
    let picture = |f: u32, t: u32| if (t..t + 64).contains(&f) { t } else { f };
    let scale = |v: u32, f: u32, t: u32| (u64::from(v) * u64::from(picture(f, t)) / u64::from(t)) as u32;
    let (c, (tw, th), (fw, fh)) = (p.content, p.tier, frame);
    Rect { x: scale(c.x, fw, tw) as i32, y: scale(c.y, fh, th) as i32, w: scale(c.w, fw, tw), h: scale(c.h, fh, th) }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Touch {
    /// A content pixel, from the content's top-left: what the phone's touchscreen takes.
    Inside(u32, u32),
    /// Off the content (a letterbox band, or off screen), with the nearest content pixel.
    Outside { clamped: (u32, u32) },
}

/// The content pixel under screen pixel (px, py), with the video placed at `fit` of the content
/// on `screen` (M2 notes 5.4): (p - dst origin) x content size / dst size, rounded to nearest.
pub fn to_touch(px: i32, py: i32, screen: (u32, u32), p: &Projection) -> Touch {
    let c = p.content;
    let dst = fit(c.w, c.h, Rect { x: 0, y: 0, w: screen.0, h: screen.1 });
    let map = |v: i32, from: i32, span: u32, size: u32| {
        let (n, d) = ((i64::from(v) - i64::from(from)) * i64::from(size), i64::from(span.max(1)));
        (2 * n + d).div_euclid(2 * d) // round half up, negatives included
    };
    let (tx, ty) = (map(px, dst.x, dst.w, c.w), map(py, dst.y, dst.h, c.h));
    let last = |size: u32| (i64::from(size) - 1).max(0); // no panic on an empty content area
    let clamped = (tx.clamp(0, last(c.w)) as u32, ty.clamp(0, last(c.h)) as u32);
    if (i64::from(clamped.0), i64::from(clamped.1)) == (tx, ty) { Touch::Inside(clamped.0, clamped.1) } else { Touch::Outside { clamped } }
}

/// The video plane's source and destination rects: the content of the session's projection `p`
/// (before any session, the screen's own) cropped from `frame`, and fitted to `screen`.
pub fn video_rects(p: Option<Projection>, frame: (u32, u32), screen: (u32, u32)) -> (Rect, Rect) {
    let p = p.unwrap_or_else(|| aa_channels::projection(screen.0, screen.1));
    (crop(&p, frame), fit(p.content.w, p.content.h, Rect { x: 0, y: 0, w: screen.0, h: screen.1 }))
}

/// `video_rects` with the video in `region` of the screen: the same crop, fitted to the region and
/// moved there. Only the plane's rects change; the HVS scales, with no CPU work and no copies.
pub fn video_rects_in(p: Option<Projection>, frame: (u32, u32), region: Rect) -> (Rect, Rect) {
    let (src, dst) = video_rects(p, frame, (region.w, region.h));
    (src, Rect { x: dst.x + region.x, y: dst.y + region.y, ..dst })
}
