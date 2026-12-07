// SPDX-License-Identifier: GPL-3.0-or-later
//! The software rasteriser: a decoded vector tile (crate::mvt) to 256×256 RGB in a style (crate::style). No unsafe, no
//! allocation from tile data beyond the polygon being filled, every coordinate clamped before it indexes. Polygons are
//! filled with 4 sub-scanlines per pixel row and exact coverage along the row (even-odd, so holes work); lines are
//! distance fields (round joins, round or butt caps). Shapes of one colour are drawn into one coverage mask and
//! composited once (`Canvas::flush`), so overlapping roads of a class do not darken at crossings and a dense tile costs
//! a few passes over 64 K pixels, not one per feature.
//!
//! Overzoom: a tile deeper than the archive's deepest is drawn from its ancestor's data (`View::child`): the same
//! shapes, scaled and shifted, with the widths of the requested zoom.
//!
//! Labels (`text`): place names, road names along roads and, from zoom 16, POI names, drawn last with a halo and
//! collision (priority place > road class > POI). `labels` still lists the place names in tile pixels.

mod text;

use crate::mvt::{Feature, Geom, Layer, Tile};
use oneauto_maps::proto::LabelLang;
use crate::style::{self, Palette, Road, Rgb};

#[cfg(test)]
mod tests;

pub const SIZE: usize = 256;
const SUB: usize = 4;

/// Where the wanted tile lies in the tile whose data is drawn: `dz` levels down, at (`tx`, `ty`) among its 2^dz².
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    pub dz: u8,
    pub tx: u32,
    pub ty: u32,
}

impl View {
    pub const WHOLE: View = View { dz: 0, tx: 0, ty: 0 };

    /// Tile z/x/y drawn from its ancestor at zoom `data_z` (at most z).
    pub fn child(z: u8, x: u32, y: u32, data_z: u8) -> View {
        let dz = z.saturating_sub(data_z).min(30);
        View { dz, tx: x & ((1u32 << dz) - 1), ty: y & ((1u32 << dz) - 1) }
    }
}

struct Canvas {
    rgb: Vec<u8>,
    mask: Vec<f32>,
    /// The mask's touched box: x0, y0, x1, y1 (end exclusive).
    dirty: [usize; 4],
}

const CLEAN: [usize; 4] = [SIZE, SIZE, 0, 0];

impl Canvas {
    fn new(bg: Rgb) -> Canvas {
        Canvas { rgb: bg.iter().copied().cycle().take(SIZE * SIZE * 3).collect(), mask: vec![0.0; SIZE * SIZE], dirty: CLEAN }
    }

    fn touch(&mut self, x0: usize, y0: usize, x1: usize, y1: usize) {
        let d = &mut self.dirty;
        (d[0], d[1], d[2], d[3]) = (d[0].min(x0), d[1].min(y0), d[2].max(x1), d[3].max(y1));
    }

    /// The mask painted in `col`, then cleared.
    fn flush(&mut self, col: Rgb) {
        let [x0, y0, x1, y1] = self.dirty;
        for y in y0..y1 {
            for x in x0..x1 {
                let m = std::mem::take(&mut self.mask[y * SIZE + x]).min(1.0);
                if m > 0.0 {
                    for (c, &t) in self.rgb[(y * SIZE + x) * 3..][..3].iter_mut().zip(&col) {
                        *c = (f32::from(*c) + (f32::from(t) - f32::from(*c)) * m + 0.5) as u8;
                    }
                }
            }
        }
        self.dirty = CLEAN;
    }

    /// Adds the area inside `rings` (even-odd: a ring inside another is a hole) to the mask.
    fn fill(&mut self, rings: &[Vec<(f32, f32)>]) {
        let mut edges: Vec<[f32; 4]> = Vec::new(); // y0, x0, y1, x1 with y0 < y1
        let (mut lo, mut hi) = ((f32::MAX, f32::MAX), (f32::MIN, f32::MIN));
        for r in rings {
            for (i, &(ax, ay)) in r.iter().enumerate() {
                let (bx, by) = r[(i + 1) % r.len()];
                (lo, hi) = ((lo.0.min(ax), lo.1.min(ay)), (hi.0.max(ax), hi.1.max(ay)));
                if ay < by {
                    edges.push([ay, ax, by, bx]);
                } else if by < ay {
                    edges.push([by, bx, ay, ax]);
                }
            }
        }
        let (y0, y1) = (lo.1.max(0.0) as usize, (hi.1.min(SIZE as f32).ceil().max(0.0)) as usize);
        let (x0, x1) = (lo.0.max(0.0) as usize, (hi.0.min(SIZE as f32).ceil().max(0.0)) as usize);
        if edges.is_empty() || y0 >= y1 || x0 >= x1 || hi.0 < 0.0 || hi.1 < 0.0 || lo.0 >= SIZE as f32 || lo.1 >= SIZE as f32 {
            return;
        }
        edges.sort_by(|a, b| a[0].total_cmp(&b[0]));
        self.touch(x0, y0, x1, y1);
        let (mut next, mut active, mut xs): (usize, Vec<[f32; 4]>, Vec<f32>) = (0, Vec::new(), Vec::new());
        let w = 1.0 / SUB as f32;
        for y in y0..y1 {
            let mut acc = [0f32; SIZE + 1];
            for s in 0..SUB {
                let sy = y as f32 + (s as f32 + 0.5) * w;
                while next < edges.len() && edges[next][0] <= sy {
                    active.push(edges[next]);
                    next += 1;
                }
                active.retain(|e| e[2] > sy);
                xs.clear();
                xs.extend(active.iter().map(|e| e[1] + (sy - e[0]) * (e[3] - e[1]) / (e[2] - e[0])));
                xs.sort_by(f32::total_cmp);
                for p in xs.as_chunks::<2>().0 {
                    let (a, b) = (p[0].clamp(0.0, SIZE as f32), p[1].clamp(0.0, SIZE as f32));
                    let (ia, ib) = (a as usize, b as usize);
                    if ia == ib {
                        acc[ia] += (b - a) * w;
                    } else {
                        acc[ia] += (ia as f32 + 1.0 - a) * w;
                        acc[ia + 1..ib].iter_mut().for_each(|c| *c += w);
                        acc[ib] += (b - ib as f32) * w;
                    }
                }
            }
            for x in x0..x1 {
                let m = &mut self.mask[y * SIZE + x];
                *m = (*m + acc[x]).min(1.0);
            }
        }
    }

    /// Adds a line `hw` wide on each side (half width) to the mask: round joins, and round caps or butt ones.
    fn stroke(&mut self, pts: &[(f32, f32)], hw: f32, round: bool) {
        let n = pts.len();
        for (i, w) in pts.windows(2).enumerate() {
            let ((ax, ay), (bx, by)) = (w[0], w[1]);
            let (dx, dy) = (bx - ax, by - ay);
            let len2 = dx * dx + dy * dy;
            if len2 < 1e-6 {
                continue;
            }
            let len = len2.sqrt();
            let r = hw + 1.0;
            let x0 = (ax.min(bx) - r).floor().max(0.0);
            let y0 = (ay.min(by) - r).floor().max(0.0);
            let x1 = (ax.max(bx) + r).ceil().min(SIZE as f32);
            let y1 = (ay.max(by) + r).ceil().min(SIZE as f32);
            if x0 >= x1 || y0 >= y1 {
                continue;
            }
            let (x0, y0, x1, y1) = (x0 as usize, y0 as usize, x1 as usize, y1 as usize);
            self.touch(x0, y0, x1, y1);
            let (cut_a, cut_b) = (!round && i == 0, !round && i == n - 2);
            for y in y0..y1 {
                for x in x0..x1 {
                    let (px, py) = (x as f32 + 0.5 - ax, y as f32 + 0.5 - ay);
                    let along = (px * dx + py * dy) / len;
                    let t = (along / len).clamp(0.0, 1.0);
                    let (ex, ey) = (px - t * dx, py - t * dy);
                    let mut c = (hw + 0.5 - (ex * ex + ey * ey).sqrt()).clamp(0.0, 1.0);
                    if cut_a {
                        c = c.min((along + 0.5).clamp(0.0, 1.0));
                    }
                    if cut_b {
                        c = c.min((len - along + 0.5).clamp(0.0, 1.0));
                    }
                    let m = &mut self.mask[y * SIZE + x];
                    *m = m.max(c);
                }
            }
        }
    }
}

struct Xf {
    s: f64,
    ox: f64,
    oy: f64,
}

impl Xf {
    fn new(extent: u32, v: View) -> Xf {
        let k = f64::from(1u32 << v.dz.min(30));
        Xf { s: SIZE as f64 * k / f64::from(extent), ox: SIZE as f64 * f64::from(v.tx), oy: SIZE as f64 * f64::from(v.ty) }
    }

    fn pt(&self, p: [i32; 2]) -> (f32, f32) {
        // Clamped: a point a million pixels away draws the same as one at the edge's far side, and stays finite.
        ((f64::from(p[0]) * self.s - self.ox).clamp(-1e6, 1e6) as f32, (f64::from(p[1]) * self.s - self.oy).clamp(-1e6, 1e6) as f32)
    }
}

fn kind_of<'a>(l: &'a Layer, f: &Feature, key: Option<u32>) -> &'a str {
    l.str(f, key).unwrap_or("")
}

fn polys(c: &mut Canvas, l: &Layer, v: View, mut keep: impl FnMut(&Feature) -> bool) {
    let xf = Xf::new(l.extent, v);
    for f in l.feats.iter().filter(|f| f.geom == Geom::Poly && keep(f)) {
        let rings: Vec<Vec<(f32, f32)>> = f.parts.iter().map(|r| r.iter().map(|&p| xf.pt(p)).collect()).collect();
        c.fill(&rings);
    }
}

fn lines(c: &mut Canvas, l: &Layer, v: View, width: f32, round: bool, mut keep: impl FnMut(&Feature) -> bool) {
    let xf = Xf::new(l.extent, v);
    for f in l.feats.iter().filter(|f| f.geom == Geom::Line && keep(f)) {
        for p in &f.parts {
            let pts: Vec<(f32, f32)> = p.iter().map(|&q| xf.pt(q)).collect();
            c.stroke(&pts, width / 2.0, round);
        }
    }
}

/// Tile `tile` (drawn at zoom `z`, seen through `view`) in `pal`, as 256×256 RGB, its labels in the default language.
pub fn render(tile: &Tile, pal: &Palette, z: u8, view: View) -> Vec<u8> {
    render_in(tile, pal, z, view, LabelLang::Auto)
}

/// `render`, the labels' names chosen by `lang`.
pub fn render_in(tile: &Tile, pal: &Palette, z: u8, view: View, lang: LabelLang) -> Vec<u8> {
    let mut c = Canvas::new(pal.earth);
    let layers = |name: &'static str| tile.layers.iter().filter(move |l| l.name == name);

    for l in layers("landuse").chain(layers("natural")) {
        let k = l.key("kind");
        polys(&mut c, l, view, |f| style::is_green(kind_of(l, f, k)));
    }
    c.flush(pal.park);

    for l in layers("water") {
        polys(&mut c, l, view, |_| true);
    }
    c.flush(pal.water);
    for l in layers("water") {
        let k = l.key("kind");
        for kind in ["stream", "drain", "ditch", "river", "canal"] {
            if let Some(w) = style::waterway_width(kind, z) {
                lines(&mut c, l, view, w, true, |f| kind_of(l, f, k) == kind);
            }
        }
    }
    c.flush(pal.water);

    if z >= style::BUILDING_MIN_ZOOM {
        for l in layers("buildings") {
            polys(&mut c, l, view, |_| true);
        }
        c.flush(pal.building);
    }

    for l in layers("boundaries") {
        let k = l.key("kind");
        for kind in ["region", "country"] {
            if let Some(w) = style::boundary_width(kind, z) {
                lines(&mut c, l, view, w, false, |f| kind_of(l, f, k) == kind);
            }
        }
    }
    c.flush(pal.boundary);

    if let Some(w) = style::rail_width(z) {
        for l in layers("roads") {
            let k = l.key("kind");
            lines(&mut c, l, view, w, false, |f| kind_of(l, f, k) == "rail");
        }
        c.flush(pal.rail);
    }

    for (class, colors) in style::ROADS.iter().zip(&pal.road) {
        let Some(w) = class.width(z) else { continue };
        let casing = style::casing(w);
        for (pass, (width, col)) in [(w + 2.0 * casing, colors.casing), (w, colors.fill)].into_iter().enumerate() {
            if pass == 0 && casing == 0.0 {
                continue;
            }
            for l in layers("roads") {
                let k = l.key("kind");
                // Tunnels (`level` below 0) are drawn like the rest: schema v4's `kind_detail` and `level` are unused.
                lines(&mut c, l, view, width, true, |f| Road::of(kind_of(l, f, k)) == Some(*class));
            }
            c.flush(col);
        }
    }
    text::draw(&mut c, tile, pal, z, view, lang);
    c.rgb
}

/// What a label would say and where (tile pixels, the wanted tile's own).
#[derive(Clone, Debug, PartialEq)]
pub struct Label {
    pub text: String,
    pub kind: String,
    pub x: f32,
    pub y: f32,
}

/// The names of the tile's places (`places` points with a `name`), (what `text::draw` draws first).
pub fn labels(tile: &Tile, view: View) -> Vec<Label> {
    let mut out = Vec::new();
    for l in tile.layers.iter().filter(|l| l.name == "places") {
        let (name, kind, xf) = (l.key("name"), l.key("kind"), Xf::new(l.extent, view));
        for f in l.feats.iter().filter(|f| f.geom == Geom::Point) {
            let (Some(t), Some(p)) = (l.str(f, name), f.parts.first().and_then(|p| p.first())) else { continue };
            let (x, y) = xf.pt(*p);
            if (0.0..SIZE as f32).contains(&x) && (0.0..SIZE as f32).contains(&y) {
                out.push(Label { text: t.into(), kind: kind_of(l, f, kind).into(), x, y });
            }
        }
    }
    out
}
