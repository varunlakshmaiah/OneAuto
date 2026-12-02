// SPDX-License-Identifier: GPL-3.0-or-later
//! build.rs's icon rasteriser: `icons.txt`'s shapes, as signed distances on a 24-unit grid, into 8-bit alpha
//! masks with one pixel of anti-aliasing, packed with a run-length code that `ui::icons` unpacks at tier 2.

/// The scales each icon is drawn at: 480, 600, 720 and 1080 lines, so on those screens an icon shown at its base
/// size is drawn pixel for pixel (Slint's software renderer scales images nearest-neighbour). Other heights take
/// the nearest above, scaled down.
pub const SCALES: [f32; 4] = [1.0, 1.25, 1.5, 2.25];

pub struct Icon {
    pub name: String,
    /// The base size in pixels at 480 lines.
    pub w: u32,
    pub h: u32,
    shapes: Vec<(bool, Shape)>,
    /// Another icon's shapes at this size, flipped left to right or not.
    copy: Option<(String, bool)>,
}

#[derive(Clone)]
enum Shape {
    /// A stroke of the given width along a polyline (closed or not).
    Line(Vec<(f32, f32)>, bool, f32),
    Fill(Vec<(f32, f32)>),
    Circle((f32, f32), f32, f32),
    Disc((f32, f32), f32),
    /// Centre, radius, from and to in degrees, stroke width.
    Arc((f32, f32), f32, f32, f32, f32),
    RoundRect([f32; 5], f32),
    RoundFill([f32; 5]),
}

fn num(s: &str, line: &str) -> f32 {
    s.parse().unwrap_or_else(|_| panic!("icons.txt: {s:?} is not a number in {line:?}"))
}

fn point(s: &str, line: &str) -> (f32, f32) {
    let (x, y) = s.split_once(',').unwrap_or_else(|| panic!("icons.txt: {s:?} is not x,y in {line:?}"));
    (num(x, line), num(y, line))
}

/// Every icon in `text`, mirrors resolved.
pub fn parse(text: &str) -> Vec<Icon> {
    let mut icons: Vec<Icon> = Vec::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let (head, body) = line.split_once([':', '=']).unwrap_or_else(|| panic!("icons.txt: no ':' or '=' in {line:?}"));
        let mut head = head.split_whitespace();
        let (name, size) = (head.next().unwrap().to_string(), head.next().unwrap_or_else(|| panic!("icons.txt: no size in {line:?}")));
        let (w, h) = match size.split_once('x') {
            Some((w, h)) => (num(w, line) as u32, num(h, line) as u32),
            None => (num(size, line) as u32, num(size, line) as u32),
        };
        if line.contains('=') {
            let mut words = body.split_whitespace();
            let other = words.next().unwrap().to_string();
            assert!(icons.iter().any(|i| i.name == other), "icons.txt: {name} copies {other}, which comes later or not at all");
            icons.push(Icon { name, w, h, shapes: Vec::new(), copy: Some((other, words.next() == Some("mirror"))) });
            continue;
        }
        let mut width = 2.0;
        let mut shapes = Vec::new();
        for prim in body.split(';').map(str::trim) {
            let (cut, prim) = match prim.strip_prefix('-') {
                Some(p) => (true, p),
                None => (false, prim),
            };
            let mut it = prim.split_whitespace();
            let op = it.next().unwrap_or_else(|| panic!("icons.txt: an empty shape in {line:?}"));
            let args: Vec<&str> = it.collect();
            let pts = || args.iter().map(|a| point(a, line)).collect::<Vec<_>>();
            let shape = match op {
                "w" => {
                    width = num(args[0], line);
                    continue;
                }
                "p" => Shape::Line(pts(), false, width),
                "z" => Shape::Line(pts(), true, width),
                "f" => Shape::Fill(pts()),
                "c" => Shape::Circle(point(args[0], line), num(args[1], line), width),
                "d" => Shape::Disc(point(args[0], line), num(args[1], line)),
                "a" => Shape::Arc(point(args[0], line), num(args[1], line), num(args[2], line), num(args[3], line), width),
                "r" | "b" => {
                    let ((x, y), (w, h)) = (point(args[0], line), point(args[1], line));
                    let r = [x, y, w, h, num(args[2], line)];
                    if op == "r" { Shape::RoundRect(r, width) } else { Shape::RoundFill(r) }
                }
                _ => panic!("icons.txt: unknown shape {op:?} in {line:?}"),
            };
            shapes.push((cut, shape));
        }
        icons.push(Icon { name, w, h, shapes, copy: None });
    }
    icons
}

type V = (f32, f32);

fn sub(a: V, b: V) -> V {
    (a.0 - b.0, a.1 - b.1)
}

fn len(a: V) -> f32 {
    a.0.hypot(a.1)
}

/// The distance from `p` to the segment `a`-`b`.
fn seg(p: V, a: V, b: V) -> f32 {
    let (pa, ba) = (sub(p, a), sub(b, a));
    let dd = ba.0 * ba.0 + ba.1 * ba.1;
    let t = if dd == 0.0 { 0.0 } else { ((pa.0 * ba.0 + pa.1 * ba.1) / dd).clamp(0.0, 1.0) };
    len((pa.0 - ba.0 * t, pa.1 - ba.1 * t))
}

fn polyline(p: V, pts: &[V], closed: bool) -> f32 {
    let open = pts.windows(2).map(|w| seg(p, w[0], w[1]));
    let close = closed.then(|| seg(p, pts[pts.len() - 1], pts[0]));
    open.chain(close).fold(f32::MAX, f32::min)
}

/// Negative inside (even-odd).
fn polygon(p: V, pts: &[V]) -> f32 {
    let d = polyline(p, pts, true);
    let mut inside = false;
    for i in 0..pts.len() {
        let (a, b) = (pts[i], pts[(i + 1) % pts.len()]);
        if (a.1 > p.1) != (b.1 > p.1) && p.0 < a.0 + (p.1 - a.1) / (b.1 - a.1) * (b.0 - a.0) {
            inside = !inside;
        }
    }
    if inside { -d } else { d }
}

fn round_rect(p: V, [x, y, w, h, r]: [f32; 5]) -> f32 {
    let (cx, cy) = (x + w / 2.0, y + h / 2.0);
    let q = ((p.0 - cx).abs() - w / 2.0 + r, (p.1 - cy).abs() - h / 2.0 + r);
    len((q.0.max(0.0), q.1.max(0.0))) + q.0.max(q.1).min(0.0) - r
}

fn arc(p: V, c: V, r: f32, a0: f32, a1: f32) -> f32 {
    let d = sub(p, c);
    let along = (d.1.atan2(d.0).to_degrees() - a0).rem_euclid(360.0);
    if along <= a1 - a0 {
        return (len(d) - r).abs();
    }
    let end = |a: f32| (c.0 + r * a.to_radians().cos(), c.1 + r * a.to_radians().sin());
    len(sub(p, end(a0))).min(len(sub(p, end(a1))))
}

impl Shape {
    /// The signed distance from `p`, in grid units: negative inside.
    fn distance(&self, p: V) -> f32 {
        match self {
            Shape::Line(pts, closed, w) => polyline(p, pts, *closed) - w / 2.0,
            Shape::Fill(pts) => polygon(p, pts),
            Shape::Circle(c, r, w) => (len(sub(p, *c)) - r).abs() - w / 2.0,
            Shape::Disc(c, r) => len(sub(p, *c)) - r,
            Shape::Arc(c, r, a0, a1, w) => arc(p, *c, *r, *a0, *a1) - w / 2.0,
            Shape::RoundRect(rect, w) => round_rect(p, *rect).abs() - w / 2.0,
            Shape::RoundFill(rect) => round_rect(p, *rect),
        }
    }
}

/// `icon` at `scale`: its pixel size and one alpha byte per pixel, rows top to bottom. `all` resolves a copy.
pub fn draw(icon: &Icon, scale: f32, all: &[Icon]) -> (u32, u32, Vec<u8>) {
    let (w, h) = ((icon.w as f32 * scale).round() as u32, (icon.h as f32 * scale).round() as u32);
    if let Some((other, mirror)) = &icon.copy {
        let source = all.iter().find(|i| &i.name == other).unwrap();
        let resized = Icon { name: icon.name.clone(), w: icon.w, h: icon.h, shapes: Vec::new(), copy: None };
        let (_, _, pixels) = draw(&Icon { shapes: source.shapes.iter().map(|(c, s)| (*c, s.clone())).collect(), ..resized }, scale, all);
        if !mirror {
            return (w, h, pixels);
        }
        let flipped = pixels.chunks(w as usize).flat_map(|row| row.iter().rev().copied()).collect();
        return (w, h, flipped);
    }
    let k = w as f32 / 24.0; // pixels per grid unit
    let cover = |d: f32| (0.5 - d * k).clamp(0.0, 1.0);
    let mut out = Vec::with_capacity((w * h) as usize);
    for y in 0..h {
        for x in 0..w {
            let p = ((x as f32 + 0.5) / k, (y as f32 + 0.5) / k);
            let (mut ink, mut cut) = (0f32, 0f32);
            for (minus, s) in &icon.shapes {
                let c = cover(s.distance(p));
                if *minus { cut = cut.max(c) } else { ink = ink.max(c) }
            }
            out.push((ink * (1.0 - cut) * 255.0).round() as u8);
        }
    }
    (w, h, out)
}

/// Runs of 0 and of 255 as the byte and a count (1 to 255); every other byte as itself.
pub fn pack(pixels: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < pixels.len() {
        let v = pixels[i];
        if v == 0 || v == 255 {
            let n = pixels[i..].iter().take(255).take_while(|&&p| p == v).count();
            out.extend([v, n as u8]);
            i += n;
        } else {
            out.push(v);
            i += 1;
        }
    }
    out
}
