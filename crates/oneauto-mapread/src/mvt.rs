// SPDX-License-Identifier: GPL-3.0-or-later
//! A bounded Mapbox Vector Tile decoder (spec 2.1) with its own minimal protobuf reader. The input is untrusted (a tile
//! from any USB drive's PMTiles file): every count is capped (layers, features, points, keys, values, string bytes), a
//! length is checked against the bytes left before it is used, nothing is allocated from a length alone, and nothing
//! here panics. A tile past a cap is an error, not a partial tile. Only packed `tags` and `geometry` are read (the
//! spec's form; unpacked ones are ignored, as an unknown field is).

#[cfg(test)]
mod tests;

pub const MAX_LAYERS: usize = 32;
pub const MAX_FEATURES: usize = 250_000;
/// Points in a whole tile (a dense z14 city tile has some hundred thousand).
pub const MAX_POINTS: usize = 4_000_000;
pub const MAX_KEYS: usize = 4096;
pub const MAX_VALUES: usize = 250_000;
/// A name or key longer than this is refused (the longest real names are a few hundred bytes).
pub const MAX_STR: usize = 1024;
/// All strings' bytes in a tile.
pub const MAX_STR_TOTAL: usize = 8 << 20;
pub const MAX_TAGS: usize = 1 << 22;
/// A layer's coordinate grid: 4096 is usual; the cap keeps scaling sane.
pub const MAX_EXTENT: u32 = 1 << 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Geom {
    Point,
    Line,
    Poly,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Val {
    Str(String),
    Num(f64),
    Bool(bool),
}

#[derive(Clone, Debug)]
pub struct Feature {
    pub geom: Geom,
    /// Key and value indexes, alternating (checked in range at decode).
    pub tags: Vec<u32>,
    /// Points (one each), lines (2 or more points), or rings (3 or more points, not closed again at the end).
    pub parts: Vec<Vec<[i32; 2]>>,
}

#[derive(Clone, Debug)]
pub struct Layer {
    pub name: String,
    pub extent: u32,
    pub keys: Vec<String>,
    pub vals: Vec<Val>,
    pub feats: Vec<Feature>,
}

#[derive(Clone, Debug, Default)]
pub struct Tile {
    pub layers: Vec<Layer>,
}

impl Layer {
    pub fn key(&self, name: &str) -> Option<u32> {
        self.keys.iter().position(|k| k == name).map(|i| i as u32)
    }

    pub fn val(&self, f: &Feature, key: u32) -> Option<&Val> {
        f.tags.as_chunks::<2>().0.iter().find(|t| t[0] == key).and_then(|t| self.vals.get(t[1] as usize))
    }

    pub fn str(&self, f: &Feature, key: Option<u32>) -> Option<&str> {
        match self.val(f, key?)? {
            Val::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn num(&self, f: &Feature, key: Option<u32>) -> Option<f64> {
        match self.val(f, key?)? {
            Val::Num(n) => Some(*n),
            _ => None,
        }
    }
}

type R<T> = Result<T, &'static str>;

struct Rd<'a>(&'a [u8]);

impl<'a> Rd<'a> {
    fn varint(&mut self) -> R<u64> {
        let mut v = 0u64;
        for i in 0..10 {
            let (&c, rest) = self.0.split_first().ok_or("cut short")?;
            self.0 = rest;
            v |= u64::from(c & 0x7f) << (7 * i);
            if c & 0x80 == 0 {
                return Ok(v);
            }
        }
        Err("a varint too long")
    }

    /// The next field's number and wire type, or None at the end.
    fn field(&mut self) -> R<Option<(u64, u8)>> {
        if self.0.is_empty() {
            return Ok(None);
        }
        let t = self.varint()?;
        Ok(Some((t >> 3, (t & 7) as u8)))
    }

    fn bytes(&mut self) -> R<&'a [u8]> {
        let n = usize::try_from(self.varint()?).map_err(|_| "a length past the data")?;
        self.take(n).map_err(|_| "a length past the data")
    }

    fn take(&mut self, n: usize) -> R<&'a [u8]> {
        if n > self.0.len() {
            return Err("cut short");
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }

    fn skip(&mut self, wire: u8) -> R<()> {
        match wire {
            0 => self.varint().map(drop),
            1 => self.take(8).map(drop),
            2 => self.bytes().map(drop),
            5 => self.take(4).map(drop),
            _ => Err("an unknown wire type"),
        }
    }
}

struct Budget {
    feats: usize,
    points: usize,
    strs: usize,
    tags: usize,
}

fn string(b: &[u8], bud: &mut Budget) -> R<String> {
    if b.len() > MAX_STR {
        return Err("a string too long");
    }
    bud.strs += b.len();
    if bud.strs > MAX_STR_TOTAL {
        return Err("too many string bytes");
    }
    Ok(String::from_utf8_lossy(b).into_owned())
}

fn value(b: &[u8], bud: &mut Budget) -> R<Val> {
    let mut r = Rd(b);
    let mut v = Val::Str(String::new());
    while let Some((n, w)) = r.field()? {
        v = match (n, w) {
            (1, 2) => Val::Str(string(r.bytes()?, bud)?),
            (2, 5) => Val::Num(f64::from(f32::from_le_bytes(r.take(4)?.try_into().map_err(|_| "cut short")?))),
            (3, 1) => Val::Num(f64::from_le_bytes(r.take(8)?.try_into().map_err(|_| "cut short")?)),
            (4, 0) => Val::Num(r.varint()? as i64 as f64),
            (5, 0) => Val::Num(r.varint()? as f64),
            (6, 0) => {
                let z = r.varint()?;
                Val::Num(((z >> 1) as i64 ^ -((z & 1) as i64)) as f64)
            }
            (7, 0) => Val::Bool(r.varint()? != 0),
            (_, w) => {
                r.skip(w)?;
                v
            }
        };
    }
    Ok(v)
}

fn zig(v: u64) -> i32 {
    let v = v as u32;
    ((v >> 1) as i32) ^ -((v & 1) as i32)
}

/// A feature's geometry commands decoded to parts, the points counted against the tile's budget.
fn geometry(b: &[u8], geom: Geom, bud: &mut Budget) -> R<Vec<Vec<[i32; 2]>>> {
    let mut r = Rd(b);
    let (mut x, mut y) = (0i32, 0i32);
    let (mut parts, mut cur): (Vec<Vec<[i32; 2]>>, Vec<[i32; 2]>) = (Vec::new(), Vec::new());
    let min = if geom == Geom::Poly { 3 } else { 2 };
    let flush = |parts: &mut Vec<Vec<[i32; 2]>>, cur: &mut Vec<[i32; 2]>| {
        let c = std::mem::take(cur);
        if geom != Geom::Point && c.len() >= min {
            parts.push(c);
        }
    };
    while !r.0.is_empty() {
        let c = r.varint()?;
        let (id, count) = (c & 7, c >> 3);
        match id {
            1 | 2 => {
                if count == 0 || (id == 2 && cur.is_empty() && geom != Geom::Point) {
                    return Err("a bad geometry command");
                }
                for _ in 0..count {
                    let (dx, dy) = (zig(r.varint()?), zig(r.varint()?));
                    // Saturated, not wrapped: a hostile delta can't wrap a point back into the tile.
                    (x, y) = (x.saturating_add(dx).clamp(-(1 << 30), 1 << 30), y.saturating_add(dy).clamp(-(1 << 30), 1 << 30));
                    bud.points += 1;
                    if bud.points > MAX_POINTS {
                        return Err("too many points");
                    }
                    if id == 1 {
                        if geom == Geom::Point {
                            parts.push(vec![[x, y]]);
                        } else {
                            flush(&mut parts, &mut cur);
                            cur.push([x, y]);
                        }
                    } else {
                        cur.push([x, y]);
                    }
                }
            }
            7 => {
                if geom != Geom::Poly || count != 1 {
                    return Err("a bad ClosePath");
                }
                flush(&mut parts, &mut cur);
            }
            _ => return Err("an unknown geometry command"),
        }
    }
    if geom != Geom::Point {
        flush(&mut parts, &mut cur);
    }
    Ok(parts)
}

fn feature(b: &[u8], nkeys: usize, nvals: usize, bud: &mut Budget) -> R<Feature> {
    let mut r = Rd(b);
    let (mut tags, mut gt, mut geo) = (Vec::new(), 0u64, &b[..0]);
    while let Some((n, w)) = r.field()? {
        match (n, w) {
            (2, 2) => {
                let mut t = Rd(r.bytes()?);
                while !t.0.is_empty() {
                    tags.push(u32::try_from(t.varint()?).map_err(|_| "a tag out of range")?);
                    bud.tags += 1;
                    if bud.tags > MAX_TAGS {
                        return Err("too many tags");
                    }
                }
            }
            (3, 0) => gt = r.varint()?,
            (4, 2) => geo = r.bytes()?,
            (_, w) => r.skip(w)?,
        }
    }
    if tags.len() % 2 != 0 || tags.as_chunks::<2>().0.iter().any(|t| t[0] as usize >= nkeys || t[1] as usize >= nvals) {
        return Err("a tag past the layer's keys or values");
    }
    let geom = match gt {
        1 => Geom::Point,
        2 => Geom::Line,
        3 => Geom::Poly,
        _ => return Err("an unknown geometry type"),
    };
    Ok(Feature { geom, tags, parts: geometry(geo, geom, bud)? })
}

fn layer(b: &[u8], bud: &mut Budget) -> R<Layer> {
    let mut l = Layer { name: String::new(), extent: 4096, keys: Vec::new(), vals: Vec::new(), feats: Vec::new() };
    let mut raw = Vec::new();
    let mut r = Rd(b);
    // The features' tags are checked against the final key and value counts (the strings may follow the features in
    // the file), so the features are kept raw until the layer is read.
    while let Some((n, w)) = r.field()? {
        match (n, w) {
            (1, 2) => l.name = string(r.bytes()?, bud)?,
            (2, 2) => {
                bud.feats += 1;
                if bud.feats > MAX_FEATURES {
                    return Err("too many features");
                }
                raw.push(r.bytes()?);
            }
            (3, 2) => {
                if l.keys.len() >= MAX_KEYS {
                    return Err("too many keys");
                }
                l.keys.push(string(r.bytes()?, bud)?);
            }
            (4, 2) => {
                if l.vals.len() >= MAX_VALUES {
                    return Err("too many values");
                }
                l.vals.push(value(r.bytes()?, bud)?);
            }
            (5, 0) => {
                l.extent = u32::try_from(r.varint()?).ok().filter(|e| (1..=MAX_EXTENT).contains(e)).ok_or("an extent out of range")?;
            }
            (_, w) => r.skip(w)?,
        }
    }
    for f in raw {
        l.feats.push(feature(f, l.keys.len(), l.vals.len(), bud)?);
    }
    Ok(l)
}

/// `b` (a decompressed tile) decoded, within the caps above.
pub fn decode(b: &[u8]) -> Result<Tile, String> {
    let mut bud = Budget { feats: 0, points: 0, strs: 0, tags: 0 };
    let (mut r, mut t) = (Rd(b), Tile::default());
    let e = |e: &str| format!("not a vector tile OneAuto reads ({e})");
    while let Some((n, w)) = r.field().map_err(e)? {
        if (n, w) == (3, 2) {
            if t.layers.len() >= MAX_LAYERS {
                return Err(e("too many layers"));
            }
            t.layers.push(layer(r.bytes().map_err(e)?, &mut bud).map_err(e)?);
        } else {
            r.skip(w).map_err(e)?;
        }
    }
    Ok(t)
}
