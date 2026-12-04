// SPDX-License-Identifier: GPL-3.0-or-later
//! Map labels. Barlow Condensed Bold (SIL OFL, crates/oneauto/ui/fonts/race) is read with skrifa; each glyph's outline is
//! flattened once (cached per character, in em units) and filled with the rasteriser's own `Canvas::fill`, so text is
//! antialiased and can be rotated for free. A label is drawn into the coverage mask, grown into a halo
//! (`Palette::halo`, painted first) and then painted in `Palette::text`.
//!
//! Scripts: the font covers Latin (with Latin Extended). A character it lacks (Devanagari, Kannada, Tamil, ...) is skipped,
//! never drawn as a box, and a label that ends up with no glyph at all is dropped; `name:en` is used instead of `name`
//! when the local name is not fully drawable. Those scripts need shaping (conjuncts, reordering) and a font per script,
//! which is not in the image yet.
//!
//! Tile edges: a label belongs to the one tile that holds its anchor and is drawn whole or not at all. A road label must lie
//! entirely inside the tile (2 px margin), so a road gets its labels where a straight stretch long enough fits; a place
//! or POI whose anchor is inside is slid inward to fit. Nothing is ever cut at an edge and no neighbour repeats it.
//! Collision: labels are placed in priority order (places by size, roads by class then length, POIs) and one that would
//! touch an earlier label's glyph boxes is dropped. A name is drawn at most twice on a road tile.

use super::{Canvas, SIZE, View, Xf, kind_of};
use crate::mvt::{Geom, Tile};
use crate::style::{Palette, Road};
use skrifa::instance::{LocationRef, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::{FontRef, MetadataProvider};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

static FONT: &[u8] = include_bytes!("../../../oneauto/ui/fonts/race/BarlowCondensed-Bold.ttf");
const MARGIN: f32 = 2.0;
/// Baseline sits this far (em) below the text's vertical centre.
const BASE: f32 = 0.35;

pub(super) struct Glyph {
    /// Closed polylines in em units, y up.
    rings: Vec<Vec<(f32, f32)>>,
    adv: f32,
}

type Pts = Vec<(f32, f32)>;
type Run = Vec<(Arc<Glyph>, f32)>;

struct Pen {
    rings: Vec<Vec<(f32, f32)>>,
    s: f32,
}

impl Pen {
    fn last(&self) -> (f32, f32) {
        self.rings.last().and_then(|r| r.last()).copied().unwrap_or((0.0, 0.0))
    }
    fn p(&self, x: f32, y: f32) -> (f32, f32) {
        (x * self.s, y * self.s)
    }
}

impl OutlinePen for Pen {
    fn move_to(&mut self, x: f32, y: f32) {
        let p = self.p(x, y);
        self.rings.push(vec![p]);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        let p = self.p(x, y);
        if let Some(r) = self.rings.last_mut() {
            r.push(p);
        }
    }
    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        let (a, c, b) = (self.last(), self.p(cx, cy), self.p(x, y));
        for i in 1..=6 {
            let t = i as f32 / 6.0;
            let u = 1.0 - t;
            self.line_to_raw((u * u * a.0 + 2.0 * u * t * c.0 + t * t * b.0, u * u * a.1 + 2.0 * u * t * c.1 + t * t * b.1));
        }
    }
    fn curve_to(&mut self, c1x: f32, c1y: f32, c2x: f32, c2y: f32, x: f32, y: f32) {
        let (a, c1, c2, b) = (self.last(), self.p(c1x, c1y), self.p(c2x, c2y), self.p(x, y));
        for i in 1..=8 {
            let t = i as f32 / 8.0;
            let u = 1.0 - t;
            let k = [u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t];
            self.line_to_raw((k[0] * a.0 + k[1] * c1.0 + k[2] * c2.0 + k[3] * b.0, k[0] * a.1 + k[1] * c1.1 + k[2] * c2.1 + k[3] * b.1));
        }
    }
    fn close(&mut self) {}
}

impl Pen {
    fn line_to_raw(&mut self, p: (f32, f32)) {
        if let Some(r) = self.rings.last_mut() {
            r.push(p);
        }
    }
}

fn font() -> Option<&'static FontRef<'static>> {
    static F: OnceLock<Option<FontRef<'static>>> = OnceLock::new();
    F.get_or_init(|| FontRef::new(FONT).ok()).as_ref()
}

/// The glyph for `ch`, from the cache; None when the font lacks it (or it is a control character).
fn glyph(ch: char) -> Option<Arc<Glyph>> {
    // Only glyphs the font has are kept (a few hundred at most): a hostile tile's names of a million distinct
    // characters the font lacks would otherwise grow this map by tens of MB for the process's life; a miss is one charmap lookup.
    static CACHE: OnceLock<Mutex<HashMap<char, Arc<Glyph>>>> = OnceLock::new();
    let mut cache = CACHE.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    if let Some(g) = cache.get(&ch) {
        return Some(g.clone());
    }
    let g = make(ch)?;
    cache.insert(ch, g.clone());
    Some(g)
}

fn make(ch: char) -> Option<Arc<Glyph>> {
    if ch.is_control() {
        return None;
    }
    let f = font()?;
    let gid = f.charmap().map(ch).filter(|g| g.to_u32() != 0)?;
    let upem = f.metrics(Size::unscaled(), LocationRef::default()).units_per_em as f32;
    let adv = f.glyph_metrics(Size::unscaled(), LocationRef::default()).advance_width(gid)? / upem;
    let mut pen = Pen { rings: Vec::new(), s: 1.0 / upem };
    if let Some(o) = f.outline_glyphs().get(gid) {
        o.draw(DrawSettings::unhinted(Size::unscaled(), LocationRef::default()), &mut pen).ok()?;
    }
    Some(Arc::new(Glyph { rings: pen.rings, adv }))
}

/// A text laid out on one line: (glyph, pen position in em), total width in em; None when nothing in it can be drawn.
/// The bool says every character was drawable.
fn lay(text: &str) -> Option<(Run, f32, bool)> {
    let (mut out, mut pen, mut whole) = (Vec::new(), 0.0, true);
    for ch in text.chars().take(48) {
        match glyph(ch) {
            Some(g) => {
                let a = g.adv;
                out.push((g, pen));
                pen += a;
            }
            None => whole = false,
        }
    }
    out.iter().any(|(g, _)| !g.rings.is_empty()).then_some((out, pen, whole))
}

/// Width in pixels of `text` at `px`, counting only the characters the font has (a test hook).
#[cfg(test)]
pub(super) fn width(text: &str, px: f32) -> f32 {
    lay(text).map_or(0.0, |l| l.1 * px)
}

/// Glyph boxes already taken: x0, y0, x1, y1.
#[derive(Default)]
struct Taken(Vec<[f32; 4]>);

impl Taken {
    fn hit(&self, b: &[[f32; 4]]) -> bool {
        b.iter().any(|a| self.0.iter().any(|t| a[0] < t[2] && t[0] < a[2] && a[1] < t[3] && t[1] < a[3]))
    }
}

struct Placed {
    glyphs: Run,
    width: f32,
    px: f32,
    cx: f32,
    cy: f32,
    cos: f32,
    sin: f32,
}

impl Placed {
    /// One box per glyph (the rotated cell's bounding box, 1.5 px of air), so a slanted label does not claim its whole
    /// bounding box.
    fn boxes(&self) -> Vec<[f32; 4]> {
        self.glyphs
            .iter()
            .filter(|(g, _)| !g.rings.is_empty())
            .map(|(g, pen)| {
                let (lx, hw, hh) = ((pen + g.adv / 2.0 - self.width / 2.0) * self.px, g.adv * self.px / 2.0, self.px * 0.5);
                let (mx, my) = (self.cx + lx * self.cos, self.cy + lx * self.sin);
                let (ex, ey) = (hw * self.cos.abs() + hh * self.sin.abs() + 1.5, hw * self.sin.abs() + hh * self.cos.abs() + 1.5);
                [mx - ex, my - ey, mx + ex, my + ey]
            })
            .collect()
    }

    fn inside(boxes: &[[f32; 4]]) -> bool {
        boxes.iter().all(|b| b[0] >= MARGIN && b[1] >= MARGIN && b[2] <= SIZE as f32 - MARGIN && b[3] <= SIZE as f32 - MARGIN)
    }

    fn paint(&self, c: &mut Canvas, pal: &Palette) {
        for (g, pen) in &self.glyphs {
            let rings: Vec<Vec<(f32, f32)>> = g
                .rings
                .iter()
                .map(|r| {
                    r.iter()
                        .map(|&(gx, gy)| {
                            let (lx, ly) = ((pen + gx - self.width / 2.0) * self.px, (BASE - gy) * self.px);
                            (self.cx + lx * self.cos - ly * self.sin, self.cy + lx * self.sin + ly * self.cos)
                        })
                        .collect()
                })
                .collect();
            c.fill(&rings);
        }
        let [x0, y0, x1, y1] = c.dirty;
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        // Halo: the text mask grown by a disc of radius ~2 (21 taps), painted first; then the text over it.
        let (hx0, hy0, hx1, hy1) = (x0.saturating_sub(2), y0.saturating_sub(2), (x1 + 2).min(SIZE), (y1 + 2).min(SIZE));
        let mut grown = vec![0f32; (hx1 - hx0) * (hy1 - hy0)];
        for y in y0..y1 {
            for x in x0..x1 {
                let m = c.mask[y * SIZE + x];
                if m <= 0.0 {
                    continue;
                }
                for dy in -2i32..=2 {
                    for dx in -2i32..=2 {
                        if dx * dx + dy * dy > 5 {
                            continue;
                        }
                        let (gx, gy) = ((x as i32 + dx) as usize, (y as i32 + dy) as usize);
                        if (hx0..hx1).contains(&gx) && (hy0..hy1).contains(&gy) {
                            let g = &mut grown[(gy - hy0) * (hx1 - hx0) + gx - hx0];
                            *g = g.max(m);
                        }
                    }
                }
            }
        }
        let text: Vec<f32> = (y0..y1).flat_map(|y| (x0..x1).map(move |x| (x, y))).map(|(x, y)| c.mask[y * SIZE + x]).collect();
        for y in hy0..hy1 {
            c.mask[y * SIZE + hx0..y * SIZE + hx1].copy_from_slice(&grown[(y - hy0) * (hx1 - hx0)..][..hx1 - hx0]);
        }
        c.touch(hx0, hy0, hx1, hy1);
        c.flush(pal.halo);
        for (i, y) in (y0..y1).enumerate() {
            c.mask[y * SIZE + x0..y * SIZE + x1].copy_from_slice(&text[i * (x1 - x0)..][..x1 - x0]);
        }
        c.touch(x0, y0, x1, y1);
        c.flush(pal.text);
    }
}

/// The drawable name of feature `f`: `name`, or `name:en` when the local one has characters the font lacks.
fn name_of(l: &crate::mvt::Layer, f: &crate::mvt::Feature, keys: (Option<u32>, Option<u32>)) -> Option<Named> {
    let named = |n: &str, (glyphs, width, _): (Run, f32, bool)| Named { glyphs, width, text: n.to_string() };
    let local = l.str(f, keys.0);
    if let Some(n) = local
        && let Some(r @ (_, _, true)) = lay(n)
    {
        return Some(named(n, r));
    }
    if let Some(n) = l.str(f, keys.1)
        && let Some(r) = lay(n)
    {
        return Some(named(n, r));
    }
    let n = local?;
    lay(n).map(|r| named(n, r))
}

#[derive(Clone)]
struct Named {
    glyphs: Run,
    width: f32,
    text: String,
}

/// Draws the tile's labels onto the canvas (after every shape).
pub(super) fn draw(c: &mut Canvas, tile: &Tile, pal: &Palette, z: u8, view: View) {
    if font().is_none() {
        return;
    }
    let mut taken = Taken::default();
    let put = |c: &mut Canvas, taken: &mut Taken, p: &Placed| -> bool {
        let b = p.boxes();
        if !Placed::inside(&b) || taken.hit(&b) {
            return false;
        }
        p.paint(c, pal);
        taken.0.extend(b);
        true
    };

    // Places, biggest first.
    let mut places: Vec<(u8, f32, (f32, f32), Named)> = Vec::new();
    for l in tile.layers.iter().filter(|l| l.name == "places") {
        let (keys, kind, detail, xf) = ((l.key("name"), l.key("name:en")), l.key("kind"), l.key("kind_detail"), Xf::new(l.extent, view));
        for f in l.feats.iter().filter(|f| f.geom == Geom::Point) {
            let k = if kind_of(l, f, detail).is_empty() { kind_of(l, f, kind) } else { kind_of(l, f, detail) };
            let Some((rank, px, min_z)) = place_class(k) else { continue };
            let (Some(n), Some(p)) = (name_of(l, f, keys), f.parts.first().and_then(|p| p.first())) else { continue };
            let (x, y) = xf.pt(*p);
            if z >= min_z && (0.0..SIZE as f32).contains(&x) && (0.0..SIZE as f32).contains(&y) {
                places.push((rank, px, (x, y), n));
            }
        }
    }
    places.sort_by_key(|a| a.0);
    for (_, px, (x, y), Named { glyphs, width, .. }) in places {
        // Slid inward so the whole word fits in this tile.
        let (hw, hh) = (width * px / 2.0 + MARGIN + 3.0, px * 0.5 + MARGIN + 3.0);
        if 2.0 * hw > SIZE as f32 {
            continue;
        }
        let p = Placed { glyphs, width, px, cx: x.clamp(hw, SIZE as f32 - hw), cy: y.clamp(hh, SIZE as f32 - hh), cos: 1.0, sin: 0.0 };
        put(c, &mut taken, &p);
    }

    // Roads: by class, longest first; each name at most twice.
    let mut roads: Vec<(Road, f32, Pts, Named)> = Vec::new();
    for l in tile.layers.iter().filter(|l| l.name == "roads") {
        let (keys, kind, xf) = ((l.key("name"), l.key("name:en")), l.key("kind"), Xf::new(l.extent, view));
        for f in l.feats.iter().filter(|f| f.geom == Geom::Line) {
            let Some(class) = Road::of(kind_of(l, f, kind)).filter(|r| *r >= Road::Minor && r.width(z).is_some()) else { continue };
            let Some(n) = name_of(l, f, keys) else { continue };
            for part in &f.parts {
                let pts: Vec<(f32, f32)> = part.iter().map(|&q| xf.pt(q)).collect();
                let len: f32 = pts.windows(2).map(|s| (s[1].0 - s[0].0).hypot(s[1].1 - s[0].1)).sum();
                roads.push((class, len, pts, n.clone()));
            }
        }
    }
    roads.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.total_cmp(&a.1)));
    let mut used: HashMap<String, u8> = HashMap::new();
    for (class, len, pts, Named { glyphs, width, text }) in roads {
        let n = used.entry(text).or_insert(0);
        let px = (class.width(z).unwrap_or(10.0) * 0.9).clamp(10.0, 15.0);
        if *n >= 2 || width * px + 8.0 > len {
            continue;
        }
        let found = along(&pts, glyphs, width, px, |p| {
            let b = p.boxes();
            Placed::inside(&b) && !taken.hit(&b)
        });
        if found.is_some_and(|p| put(c, &mut taken, &p)) {
            *n += 1;
        }
    }

    // POIs: names only, from zoom 16.
    if z >= 16 {
        let mut drawn = 0;
        for l in tile.layers.iter().filter(|l| l.name == "pois") {
            let (keys, xf) = ((l.key("name"), l.key("name:en")), Xf::new(l.extent, view));
            for f in l.feats.iter().filter(|f| f.geom == Geom::Point) {
                let (Some(Named { glyphs, width, .. }), Some(p)) = (name_of(l, f, keys), f.parts.first().and_then(|p| p.first())) else { continue };
                let (x, y) = xf.pt(*p);
                if drawn < 16 && (0.0..SIZE as f32).contains(&x) && (0.0..SIZE as f32).contains(&y) {
                    let hw = width * 11.0 / 2.0 + MARGIN + 3.0;
                    let p = Placed { glyphs, width, px: 11.0, cx: x.clamp(hw, SIZE as f32 - hw), cy: y.clamp(10.0, SIZE as f32 - 10.0), cos: 1.0, sin: 0.0 };
                    drawn += u8::from(put(c, &mut taken, &p));
                }
            }
        }
    }
}

/// (rank, pixel size, first zoom) of a `places` kind or kind_detail; None for those not labelled.
fn place_class(k: &str) -> Option<(u8, f32, u8)> {
    Some(match k {
        "city" => (0, 22.0, 4),
        "town" | "locality" => (1, 18.0, 7),
        "village" | "macrohood" => (2, 15.0, 11),
        "hamlet" | "suburb" | "neighbourhood" | "quarter" => (3, 13.0, 13),
        _ => return None,
    })
}

/// A label on the straightest stretch of `pts` that is long enough, nearest the tile's middle, as far as `ok` accepts it.
fn along(pts: &[(f32, f32)], glyphs: Run, width: f32, px: f32, ok: impl Fn(&Placed) -> bool) -> Option<Placed> {
    let need = width * px;
    let mut cum = vec![0f32];
    for s in pts.windows(2) {
        cum.push(cum.last()? + (s[1].0 - s[0].0).hypot(s[1].1 - s[0].1));
    }
    let total = *cum.last()?;
    let at = |d: f32| -> (f32, f32) {
        let i = cum.partition_point(|&c| c <= d).clamp(1, pts.len() - 1);
        let t = ((d - cum[i - 1]) / (cum[i] - cum[i - 1]).max(1e-6)).clamp(0.0, 1.0);
        (pts[i - 1].0 + (pts[i].0 - pts[i - 1].0) * t, pts[i - 1].1 + (pts[i].1 - pts[i - 1].1) * t)
    };
    let step = (need / 4.0).max(total / 48.0).max(4.0);
    let mut best: Option<(f32, Placed)> = None;
    let mut s = 0.0;
    while s + need <= total + 0.01 {
        let (a, b) = (at(s), at(s + need));
        let ang = (b.1 - a.1).atan2(b.0 - a.0);
        // Every segment in the window must lie within 25 degrees of the chord.
        let straight = pts.windows(2).zip(cum.windows(2)).filter(|(_, c)| c[1] > s && c[0] < s + need).all(|(w, _)| {
            let d = ((w[1].1 - w[0].1).atan2(w[1].0 - w[0].0) - ang).rem_euclid(std::f32::consts::TAU);
            d.min(std::f32::consts::TAU - d) < 0.44
        });
        if straight {
            // Upright text: never upside down.
            let ang = if ang.cos() < 0.0 { ang + std::f32::consts::PI } else { ang };
            let (cx, cy) = ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0);
            let p = Placed { glyphs: glyphs.clone(), width, px, cx, cy, cos: ang.cos(), sin: ang.sin() };
            let dist = (cx - 128.0).hypot(cy - 128.0);
            if best.as_ref().is_none_or(|(d, _)| dist < *d) && ok(&p) {
                best = Some((dist, p));
            }
        }
        s += step;
    }
    best.map(|b| b.1)
}
