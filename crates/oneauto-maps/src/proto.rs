// SPDX-License-Identifier: GPL-3.0-or-later
//! The map reader's protocol: OneAuto and its map reader (`oneauto-maps`, crates/oneauto-mapread, its own restricted
//! process) over a Unix stream socket. OneAuto sends a line; the reader answers each with one frame: an 8-byte head
//! (its kind, three zero bytes, the payload's length, little-endian), then the payload. Nothing here reads a map file:
//! a tile comes as pixels in the one format OneAuto draws (256×256 RGB, rows top to bottom), checked by its length
//! alone; a file's description is a short line of numbers and two texts, each bounded and range-checked.

use std::io::{self, Read, Write};
use std::sync::Arc;

use crate::tiles::{Key, Px, TILE_BYTES};

/// A request line's longest, its newline included (a path in a `maps` folder is far shorter).
pub const LINE: usize = 4096;
/// A text payload's longest: a file's description, a reason.
pub const TEXT: usize = 1024;
/// Zoom levels past this are refused (4^z must fit a PMTiles tile id).
pub const MAX_ZOOM: u8 = 24;

/// How a vector map is drawn (a raster map has one look; the style is ignored for it).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Style {
    Day,
    Night,
}

/// Which name a map label shows where a place has several (`[map] label_language`): `Auto`, the name in the local script
/// where it can be drawn, else English; `Local`, the local names (`name`, then the regional ones) before English;
/// `English`, `name:en` first.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LabelLang {
    #[default]
    Auto,
    Local,
    English,
}

impl LabelLang {
    pub const ALL: [LabelLang; 3] = [LabelLang::Auto, LabelLang::Local, LabelLang::English];

    pub fn word(self) -> &'static str {
        match self {
            LabelLang::Auto => "auto",
            LabelLang::Local => "local",
            LabelLang::English => "english",
        }
    }

    pub fn parse(w: &str) -> Option<LabelLang> {
        LabelLang::ALL.into_iter().find(|l| l.word() == w)
    }
}

/// What OneAuto asks.
#[derive(Clone, Debug, PartialEq)]
pub enum Req {
    /// Open this map file (a path in a volume's `maps` folder: the reader checks it).
    Open(String),
    /// Tile z/x/y from the most detailed open file that has it (a vector one in the day style).
    Tile(Key),
    /// The same tile in an explicit style: the line `tile z x y night` (or `day`). `Tile` and its line are unchanged.
    Styled(Key, Style),
    /// The same with the labels' language: `tile z x y night local`. The two lines above are unchanged (they say `auto`).
    Labeled(Key, Style, LabelLang),
}

impl Req {
    pub fn line(&self) -> String {
        match self {
            Req::Open(p) => format!("open {p}\n"),
            Req::Tile((z, x, y)) => format!("tile {z} {x} {y}\n"),
            Req::Styled((z, x, y), s) => format!("tile {z} {x} {y} {}\n", if *s == Style::Day { "day" } else { "night" }),
            Req::Labeled((z, x, y), s, l) => format!("tile {z} {x} {y} {} {}\n", if *s == Style::Day { "day" } else { "night" }, l.word()),
        }
    }

    /// A line without its newline; None if it is not a request (a tile off the world included).
    pub fn parse(line: &str) -> Option<Req> {
        if let Some(p) = line.strip_prefix("open ") {
            return (!p.is_empty() && !p.contains('\n')).then(|| Req::Open(p.into()));
        }
        let mut w = line.strip_prefix("tile ")?.split(' ');
        let (z, x, y) = (w.next()?.parse::<u8>().ok()?, w.next()?.parse::<u32>().ok()?, w.next()?.parse::<u32>().ok()?);
        let style = match w.next() {
            None => None,
            Some("day") => Some(Style::Day),
            Some("night") => Some(Style::Night),
            Some(_) => return None,
        };
        let lang = match w.next() {
            None => None,
            Some(l) => Some(LabelLang::parse(l)?),
        };
        if lang.is_some() && style.is_none() {
            return None;
        }
        if w.next().is_some() || z > MAX_ZOOM || u64::from(x) >= 1 << z || u64::from(y) >= 1 << z {
            return None;
        }
        Some(match (style, lang) {
            (Some(s), Some(l)) => Req::Labeled((z, x, y), s, l),
            (Some(s), None) => Req::Styled((z, x, y), s),
            _ => Req::Tile((z, x, y)),
        })
    }
}

/// A map file's description, as the reader found it.
#[derive(Clone, Debug, PartialEq)]
pub struct Info {
    pub name: String,
    pub attribution: String,
    pub min_zoom: u8,
    pub max_zoom: u8,
    /// West, south, east, north, in degrees.
    pub bounds: [f64; 4],
    /// Zoom, longitude, latitude: where the map opens.
    pub center: (u8, f64, f64),
}

/// The reader's answer to one request.
#[derive(Clone, Debug, PartialEq)]
pub enum Reply {
    /// `open`: the file is read; its description.
    File(Info),
    /// `open`: the file can't be read, and why.
    Refused(String),
    /// `tile`: its pixels.
    Tile(Px),
    /// `tile`: no open file has it.
    Absent,
    /// `tile`: a file (its place among this link's `open` requests, from 0) can't be read after all, and why; the
    /// reader has closed it.
    Broken(usize, String),
}

pub fn bad(why: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why.into())
}

/// Text as the page shows it: no control characters, at most `n` characters.
pub fn clean(s: &str, n: usize) -> String {
    s.chars().filter(|c| !c.is_control()).take(n).collect()
}

fn lon_ok(v: f64) -> bool {
    (-180.0..=180.0).contains(&v)
}

fn lat_ok(v: f64) -> bool {
    (-90.0..=90.0).contains(&v)
}

impl Info {
    /// In range: zooms at most `MAX_ZOOM`, the lowest first, degrees on the globe.
    pub fn sane(&self) -> bool {
        let [w, s, e, n] = self.bounds;
        self.min_zoom <= self.max_zoom && self.max_zoom <= MAX_ZOOM && self.center.0 <= MAX_ZOOM && lon_ok(w) && lon_ok(e) && lat_ok(s) && lat_ok(n) && lon_ok(self.center.1) && lat_ok(self.center.2)
    }

    fn text(&self) -> String {
        let [w, s, e, n] = self.bounds;
        let (cz, clon, clat) = self.center;
        format!("{} {} {cz} {clon} {clat} {w} {s} {e} {n}\t{}\t{}", self.min_zoom, self.max_zoom, clean(&self.name, 200), clean(&self.attribution, 200))
    }

    fn parse(t: &str) -> Option<Info> {
        let mut parts = t.split('\t');
        let (nums, name, attribution) = (parts.next()?, parts.next()?, parts.next()?);
        let mut n = nums.split(' ');
        let mut zoom = || n.next()?.parse::<u8>().ok();
        let (min_zoom, max_zoom, cz) = (zoom()?, zoom()?, zoom()?);
        let f: Vec<f64> = n.map(|v| v.parse::<f64>().ok()).collect::<Option<_>>()?;
        let [clon, clat, w, s, e, north] = f[..] else { return None };
        let i = Info { name: clean(name, 200), attribution: clean(attribution, 200), min_zoom, max_zoom, bounds: [w, s, e, north], center: (cz, clon, clat) };
        (parts.next().is_none() && i.sane()).then_some(i)
    }
}

/// The reader's side: one reply, whole.
pub fn write(w: &mut impl Write, r: &Reply) -> io::Result<()> {
    let text;
    let (kind, body): (u8, &[u8]) = match r {
        Reply::File(i) => {
            text = i.text();
            (b'F', text.as_bytes())
        }
        Reply::Refused(why) => {
            text = clean(why, 300);
            (b'R', text.as_bytes())
        }
        Reply::Tile(px) if px.len() == TILE_BYTES => (b'T', &px[..]),
        Reply::Tile(_) => return Err(bad("a tile not 256×256 RGB")),
        Reply::Absent => (b'N', &[]),
        Reply::Broken(i, why) => {
            text = format!("{i} {}", clean(why, 300));
            (b'E', text.as_bytes())
        }
    };
    let mut head = [kind, 0, 0, 0, 0, 0, 0, 0];
    head[4..].copy_from_slice(&(body.len() as u32).to_le_bytes());
    w.write_all(&head)?;
    w.write_all(body)
}

/// OneAuto's side: one reply, checked before anything is kept: a known kind, a tile's exact length, a text's bound,
/// a description's ranges. Anything else is an error (the reader is not trusted to be well: its link is closed).
pub fn read(r: &mut impl Read) -> io::Result<Reply> {
    let mut head = [0u8; 8];
    r.read_exact(&mut head)?;
    let len = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
    let fits = match head[0] {
        b'T' => len == TILE_BYTES,
        b'N' => len == 0,
        b'F' | b'R' | b'E' => len <= TEXT,
        _ => false,
    };
    if !fits || head[1..4] != [0, 0, 0] {
        return Err(bad(format!("a reply that is not one (kind {}, {len} bytes)", head[0])));
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body)?;
    if head[0] == b'T' {
        return Ok(Reply::Tile(Arc::new(body)));
    }
    let text = String::from_utf8_lossy(&body);
    Ok(match head[0] {
        b'N' => Reply::Absent,
        b'F' => Reply::File(Info::parse(&text).ok_or_else(|| bad("a file's description out of range"))?),
        b'R' => Reply::Refused(clean(&text, 300)),
        _ => {
            let (i, why) = text.split_once(' ').ok_or_else(|| bad("a broken file's reply without its place"))?;
            Reply::Broken(i.parse().map_err(|_| bad("a broken file's place is not a number"))?, clean(why, 300))
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info() -> Info {
        Info { name: "Tamil Nadu".into(), attribution: "© OpenStreetMap contributors".into(), min_zoom: 0, max_zoom: 14, bounds: [76.0, 8.0, 80.5, 13.6], center: (10, 79.0, 11.0) }
    }

    #[test]
    fn requests_round_trip_and_junk_is_not_one() {
        for r in [Req::Open("/run/media/usb-1/maps/a b.pmtiles".into()), Req::Tile((12, 3423, 1763)), Req::Styled((3, 1, 2), Style::Night), Req::Styled((0, 0, 0), Style::Day), Req::Labeled((5, 1, 2), Style::Night, LabelLang::Local), Req::Labeled((5, 1, 2), Style::Day, LabelLang::English), Req::Labeled((5, 1, 2), Style::Day, LabelLang::Auto)] {
            assert_eq!(Req::parse(r.line().trim_end_matches('\n')), Some(r));
        }
        for junk in ["tile 2 4 0", "tile 25 0 0", "tile 1 0", "tile 1 0 0 0", "open ", "close x", "tile -1 0 0", "tile 1 0 0 dusk", "tile 1 0 0 day x", "tile 1 2 0 night", "tile 1 0 0 local", "tile 1 0 0 day klingon", "tile 1 0 0 day local x"] {
            assert_eq!(Req::parse(junk), None, "{junk}");
        }
    }

    #[test]
    fn replies_round_trip() {
        let px: Px = Arc::new((0..TILE_BYTES).map(|i| i as u8).collect());
        for r in [Reply::File(info()), Reply::Refused("a vector map".into()), Reply::Tile(px), Reply::Absent, Reply::Broken(3, "tile 1/0/0: cut short".into())] {
            let mut b = Vec::new();
            write(&mut b, &r).unwrap();
            assert_eq!(read(&mut &b[..]).unwrap(), r);
        }
        // Tabs and newlines in a name can't split the description.
        let mut b = Vec::new();
        write(&mut b, &Reply::File(Info { name: "a\tb\nc".into(), ..info() })).unwrap();
        assert!(matches!(read(&mut &b[..]).unwrap(), Reply::File(i) if i.name == "abc"));
    }

    /// The reader is not trusted to be well: a wrong length, an unknown kind, a description out of range, cut short:
    /// each an error, and nothing is allocated past the bounds.
    #[test]
    fn a_reply_out_of_bounds_is_an_error() {
        let head = |k: u8, len: u32| [&[k, 0, 0, 0][..], &len.to_le_bytes()].concat();
        let mut cases = vec![head(b'T', 255 * 256 * 3), head(b'T', u32::MAX), head(b'N', 1), head(b'F', TEXT as u32 + 1), head(b'X', 0), head(b'E', 4), vec![b'N', 0]];
        cases[5].extend_from_slice(b"x y ");
        let mut far = Vec::new();
        write(&mut far, &Reply::File(Info { max_zoom: 30, ..info() })).unwrap();
        cases.push(far);
        let mut off = Vec::new();
        write(&mut off, &Reply::File(Info { bounds: [0.0, -95.0, 1.0, 1.0], ..info() })).unwrap();
        cases.push(off);
        let mut short = Vec::new();
        write(&mut short, &Reply::Tile(Arc::new(vec![0; TILE_BYTES]))).unwrap();
        short.truncate(1000);
        cases.push(short);
        for c in cases {
            assert!(read(&mut &c[..]).is_err(), "{:?}", &c[..c.len().min(12)]);
        }
        assert!(write(&mut Vec::new(), &Reply::Tile(Arc::new(vec![0; 10]))).is_err());
    }
}
