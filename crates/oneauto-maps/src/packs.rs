// SPDX-License-Identifier: GPL-3.0-or-later
//! Map packs (docs/design/offline-maps.md section 1): the folders in the `maps` directories of Internal storage and
//! each USB drive, each with a `manifest.json` and its `tiles.pmtiles`, `route.oar`, `search.oas`; and a loose
//! `maps/*.pmtiles` file as a tiles-only pack. Discovery only: nothing here opens a pack's data files (that stays with
//! the restricted readers), it reads manifests, at most 16 KiB each, with a small bounded JSON reader of its own, and
//! looks at names and sizes without following a link. Every pack is `Usable` or `Unusable(reason)`; one bad pack never
//! stops the others. Std only (plus the navtypes' plain types): the host tool includes this file by path (it must
//! build where `oneauto-maps`' sockets don't).
//! Precedence when packs overlap: the smaller bbox first (the more detailed, local pack), then the newer `created`,
//! then the id; a loose file (no known bbox) comes last.

use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use oneauto_navtypes::{Bbox, LatLon};

/// Largest manifest read.
pub const MANIFEST_MAX: u64 = 16 * 1024;
/// Packs kept at most (the same bound as the map files opened), and directory entries looked at per `maps` folder.
pub const PACKS: usize = 16;
const ENTRIES: usize = 256;
/// A data file larger than this is refused (no real pack is; it bounds a corrupt size).
const FILE_MAX: u64 = 1 << 40;
/// The highest zoom a manifest may name.
const ZOOM_MAX: u8 = 22;

#[derive(Clone, Debug, PartialEq)]
pub enum PackState {
    Usable,
    Unusable(String),
}

/// How a pack's tiles are drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TileKind {
    Mvt,
    Png,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Pack {
    pub id: String,
    pub name: String,
    /// The pack's folder (a loose file: the `maps` folder).
    pub dir: PathBuf,
    /// Where the pack covers; None: not known (a loose file), so it is taken to cover everywhere, last.
    pub bbox: Option<Bbox>,
    pub created: String,
    pub attribution: String,
    pub kind: TileKind,
    pub min_zoom: u8,
    pub max_zoom: u8,
    pub tiles: Option<PathBuf>,
    pub route: Option<PathBuf>,
    pub search: Option<PathBuf>,
    /// The manifest's checksums of the tiles, route and search files, in that order (None: not given).
    pub sha256: [Option<String>; 3],
    pub loose: bool,
    pub state: PackState,
}

impl Pack {
    pub fn usable(&self) -> bool {
        self.state == PackState::Usable
    }

    fn unusable(id: String, dir: &Path, why: impl Into<String>) -> Pack {
        Pack {
            name: id.clone(),
            id,
            dir: dir.to_path_buf(),
            bbox: None,
            created: String::new(),
            attribution: String::new(),
            kind: TileKind::Mvt,
            min_zoom: 0,
            max_zoom: ZOOM_MAX,
            tiles: None,
            route: None,
            search: None,
            sha256: [None, None, None],
            loose: false,
            state: PackState::Unusable(why.into()),
        }
    }

    fn area(&self) -> f64 {
        self.bbox.map_or(f64::INFINITY, |b| (b.east - b.west) * (b.north - b.south))
    }

    fn covers(&self, p: LatLon) -> bool {
        self.bbox.is_none_or(|b| b.contains(p))
    }
}

/// The most packs one route may cross (a chain of neighbours); more is a cross-country trip for a bigger pack.
pub const MAX_CHAIN: usize = 4;

/// All the packs found, in precedence order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Packs {
    packs: Vec<Pack>,
}

impl Packs {
    /// The `maps` folders of each volume under `media` (`/run/media`), scanned.
    pub fn scan_media(media: &Path) -> Packs {
        // The same folders as tiles::map_dirs (not called: this file is also built on its own by the host tool).
        let mut dirs: Vec<PathBuf> = fs::read_dir(media).into_iter().flatten().flatten().filter(|e| e.file_name() != "dashcam").map(|e| e.path().join("maps")).filter(|p| p.is_dir()).collect();
        dirs.sort();
        Packs::scan(&dirs)
    }

    /// The packs in `dirs` (each a `maps` folder): folders with a manifest, and loose `.pmtiles` files.
    pub fn scan(dirs: &[PathBuf]) -> Packs {
        let mut packs: Vec<Pack> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for d in dirs {
            let mut entries: Vec<PathBuf> = fs::read_dir(d).into_iter().flatten().flatten().map(|e| e.path()).collect();
            entries.sort();
            entries.truncate(ENTRIES);
            for p in entries {
                if packs.len() >= PACKS {
                    break;
                }
                // Hidden names (macOS's ._ files and .Trashes, the installer's .part folders) are never packs.
                if p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.')) {
                    continue;
                }
                let Ok(meta) = fs::symlink_metadata(&p) else { continue };
                let stem = p.file_stem().map_or(String::new(), |s| s.to_string_lossy().into_owned());
                let mut pack = if meta.is_dir() {
                    read_pack(&p)
                } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("pmtiles")) && p.is_file() {
                    loose(d, &p, stem)
                } else {
                    continue;
                };
                if pack.usable() && !seen.insert(pack.id.clone()) {
                    pack.state = PackState::Unusable(format!("another pack already has the id {}", pack.id));
                }
                packs.push(pack);
            }
        }
        // Usable first, then the smaller area, the newer, the id.
        packs.sort_by(|a, b| {
            (!a.usable()).cmp(&!b.usable()).then(a.area().total_cmp(&b.area())).then_with(|| b.created.cmp(&a.created)).then_with(|| a.id.cmp(&b.id))
        });
        Packs { packs }
    }

    /// Every pack found, the usable ones first in precedence order, then the unusable ones.
    pub fn list(&self) -> &[Pack] {
        &self.packs
    }

    fn usable(&self) -> impl Iterator<Item = &Pack> {
        self.packs.iter().filter(|p| p.usable())
    }

    /// The usable packs with tiles that cover `p` at `zoom`, best first. Zooms above a pack's maximum are covered (the
    /// tiles are drawn larger); below its minimum they are not.
    pub fn covering(&self, p: LatLon, zoom: u8) -> Vec<&Pack> {
        self.usable().filter(|k| k.tiles.is_some() && k.covers(p) && zoom >= k.min_zoom).collect()
    }

    /// The tile files, best first: what the Map page opens.
    pub fn tile_files(&self) -> Vec<&Path> {
        self.usable().filter_map(|k| k.tiles.as_deref()).collect()
    }

    /// The road graph of the best pack covering `p` that has one.
    pub fn route_file(&self, p: LatLon) -> Option<&Path> {
        self.usable().filter(|k| k.covers(p)).find_map(|k| k.route.as_deref())
    }

    /// The shortest chain of usable packs with a road graph (at most `MAX_CHAIN`, `skip`ped ids left out) that takes a
    /// route from `from` to `to`: the first covers `from`, the last `to`, each next one overlaps the one before (their
    /// boxes share an area; a route can only cross where both graphs hold the road). A single pack when one covers both.
    pub fn route_chain(&self, from: LatLon, to: LatLon, skip: &[String]) -> Option<Vec<&Pack>> {
        let ps: Vec<&Pack> = self.usable().filter(|p| p.route.is_some() && p.bbox.is_some() && !skip.contains(&p.id)).collect();
        let mut paths: Vec<Vec<usize>> = (0..ps.len()).filter(|&i| ps[i].covers(from)).map(|i| vec![i]).collect();
        for _ in 0..MAX_CHAIN {
            if let Some(p) = paths.iter().find(|p| p.last().is_some_and(|&l| ps[l].covers(to))) {
                return Some(p.iter().map(|&i| ps[i]).collect());
            }
            let mut next = Vec::new();
            for p in &paths {
                let Some(&last) = p.last() else { continue };
                for j in 0..ps.len() {
                    if !p.contains(&j) && ps[last].bbox.zip(ps[j].bbox).is_some_and(|(a, b)| a.overlap(&b).is_some()) {
                        next.push([p.as_slice(), &[j]].concat());
                    }
                }
            }
            paths = next;
        }
        None
    }

    /// Every place index, best first.
    pub fn search_files(&self) -> Vec<&Path> {
        self.usable().filter_map(|k| k.search.as_deref()).collect()
    }
}

fn loose(maps: &Path, file: &Path, stem: String) -> Pack {
    Pack {
        name: stem.clone(),
        id: stem,
        dir: maps.to_path_buf(),
        tiles: Some(file.to_path_buf()),
        loose: true,
        state: PackState::Usable,
        ..Pack::unusable(String::new(), maps, "")
    }
}

fn read_pack(dir: &Path) -> Pack {
    let fallback = dir.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned());
    match parse_pack(dir) {
        Ok(p) => p,
        Err(why) => Pack::unusable(fallback, dir, why),
    }
}

/// The pack in folder `dir`: its manifest read (bounded, not through a link) and checked.
pub fn parse_pack(dir: &Path) -> Result<Pack, String> {
    let mpath = dir.join("manifest.json");
    let meta = fs::symlink_metadata(&mpath).map_err(|_| "no manifest.json".to_string())?;
    if !meta.is_file() {
        return Err("manifest.json is not a plain file".into());
    }
    if meta.len() > MANIFEST_MAX {
        return Err(format!("manifest.json is larger than {} KiB", MANIFEST_MAX / 1024));
    }
    let mut bytes = Vec::new();
    fs::File::open(&mpath).and_then(|f| f.take(MANIFEST_MAX + 1).read_to_end(&mut bytes)).map_err(|e| format!("manifest.json: {e}"))?;
    if bytes.len() as u64 > MANIFEST_MAX {
        return Err("manifest.json grew while read".into());
    }
    let text = std::str::from_utf8(&bytes).map_err(|_| "manifest.json is not UTF-8")?;
    parse_manifest(dir, text)
}

/// A manifest's text checked, its files looked for in `dir`.
pub fn parse_manifest(dir: &Path, text: &str) -> Result<Pack, String> {
    let j = Json::parse(text)?;
    let Json::Obj(_) = j else { return Err("manifest is not an object".into()) };
    match j.get("format") {
        Some(Json::Num(n)) if *n == 1.0 => {}
        Some(Json::Num(n)) => return Err(format!("manifest format {n} is not supported (this OneAuto reads 1)")),
        _ => return Err("manifest has no format number".into()),
    }
    let id = j.str("id", 1, 40)?.ok_or("manifest has no id")?;
    if !id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_') {
        return Err("id may hold only a-z, 0-9, - and _".into());
    }
    let name = j.str("name", 1, 100)?.ok_or("manifest has no name")?;
    let Some(Json::Arr(b)) = j.get("bbox") else { return Err("manifest has no bbox".into()) };
    let n: Vec<f64> = b.iter().filter_map(|v| if let Json::Num(n) = v { Some(*n) } else { None }).collect();
    if n.len() != 4 || b.len() != 4 {
        return Err("bbox must be four numbers: west, south, east, north".into());
    }
    let bbox = Bbox { west: n[0], south: n[1], east: n[2], north: n[3] };
    if !(-180.0..=180.0).contains(&bbox.west)
        || !(-180.0..=180.0).contains(&bbox.east)
        || !(-90.0..=90.0).contains(&bbox.south)
        || !(-90.0..=90.0).contains(&bbox.north)
        || bbox.west >= bbox.east
        || bbox.south >= bbox.north
    {
        return Err("bbox is out of range or empty".into());
    }
    let created = j.str("created", 0, 10)?.unwrap_or_default();
    if !created.is_empty() && !(created.len() == 10 && created.bytes().enumerate().all(|(i, c)| if i == 4 || i == 7 { c == b'-' } else { c.is_ascii_digit() })) {
        return Err("created must be a date, YYYY-MM-DD".into());
    }
    let attribution = j.str("attribution", 0, 300)?.unwrap_or_default();
    j.str("source", 0, 300)?;
    let Some(t) = j.get("tiles") else { return Err("manifest has no tiles".into()) };
    let kind = match t.str("kind", 1, 8)?.as_deref() {
        Some("mvt") => TileKind::Mvt,
        Some("png") => TileKind::Png,
        _ => return Err("tiles.kind must be \"mvt\" or \"png\"".into()),
    };
    let zoom = |k: &str, d: u8| match t.get(k) {
        None => Ok(d),
        Some(Json::Num(z)) if (0.0..=f64::from(ZOOM_MAX)).contains(z) && z.fract() == 0.0 => Ok(*z as u8),
        _ => Err(format!("tiles.{k} must be a whole number 0 to {ZOOM_MAX}")),
    };
    let (min_zoom, max_zoom) = (zoom("minzoom", 0)?, zoom("maxzoom", ZOOM_MAX)?);
    if min_zoom > max_zoom {
        return Err("tiles.minzoom is above maxzoom".into());
    }
    let (tiles, tsum) = data_file(dir, t, "tiles")?;
    let mut route_sum = None;
    let route = match j.get("route") {
        None => None,
        Some(r) => {
            if let Some(p) = r.str("profile", 0, 16)?
                && p != "car"
            {
                return Err(format!("route.profile {p} is not supported (car)"));
            }
            let (p, sum) = data_file(dir, r, "route")?;
            route_sum = sum;
            Some(p)
        }
    };
    let (search, search_sum) = match j.get("search").map(|s| data_file(dir, s, "search")).transpose()? {
        Some((p, sum)) => (Some(p), sum),
        None => (None, None),
    };
    Ok(Pack {
        id,
        name,
        dir: dir.to_path_buf(),
        bbox: Some(bbox),
        created,
        attribution,
        kind,
        min_zoom,
        max_zoom,
        tiles: Some(tiles),
        route,
        search,
        sha256: [tsum, route_sum, search_sum],
        loose: false,
        state: PackState::Usable,
    })
}

/// A section's `file`: a bare name in the pack's folder (no separator, no `..`, no dot name), a regular file (no link),
/// not empty and not absurdly large; its `sha256`, when given, 64 hex digits.
fn data_file(dir: &Path, sect: &Json, what: &str) -> Result<(PathBuf, Option<String>), String> {
    let name = sect.str("file", 1, 64)?.ok_or_else(|| format!("{what} has no file"))?;
    if name.starts_with('.') || name.contains(['/', '\\', '\0']) {
        return Err(format!("{what}.file {name:?} is not a plain file name in the pack's folder"));
    }
    let sum = sect.str("sha256", 0, 64)?;
    if let Some(h) = &sum
        && (h.len() != 64 || !h.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err(format!("{what}.sha256 is not 64 hex digits"));
    }
    let p = dir.join(&name);
    let m = fs::symlink_metadata(&p).map_err(|_| format!("{what} file {name} is missing"))?;
    if !m.is_file() {
        return Err(format!("{what} file {name} is not a plain file (a link or a folder)"));
    }
    if m.len() == 0 || m.len() > FILE_MAX {
        return Err(format!("{what} file {name} has an impossible size"));
    }
    Ok((p, sum))
}

/// JSON as far as manifests need: bounded depth, strict syntax.
#[derive(Debug, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

const DEPTH: u32 = 8;

impl Json {
    pub fn parse(s: &str) -> Result<Json, String> {
        let mut p = Parser { b: s.as_bytes(), i: 0 };
        let v = p.value(0)?;
        p.ws();
        if p.i != p.b.len() {
            return Err(format!("manifest has text after its end (byte {})", p.i));
        }
        Ok(v)
    }

    /// A member of an object (of repeated names, the first).
    pub fn get(&self, k: &str) -> Option<&Json> {
        if let Json::Obj(m) = self { m.iter().find(|(n, _)| n == k).map(|(_, v)| v) } else { None }
    }

    /// A string member of `min..=max` bytes: None when absent, an error when another type or out of bounds.
    pub fn str(&self, k: &str, min: usize, max: usize) -> Result<Option<String>, String> {
        match self.get(k) {
            None => Ok(None),
            Some(Json::Str(s)) if (min..=max).contains(&s.len()) && !s.contains('\0') => Ok(Some(s.clone())),
            Some(Json::Str(_)) => Err(format!("{k} must be {min} to {max} bytes")),
            Some(_) => Err(format!("{k} must be a string")),
        }
    }
}

struct Parser<'a> {
    b: &'a [u8],
    i: usize,
}

impl Parser<'_> {
    fn ws(&mut self) {
        while self.b.get(self.i).is_some_and(|c| matches!(c, b' ' | b'\t' | b'\n' | b'\r')) {
            self.i += 1;
        }
    }

    fn eat(&mut self, c: u8) -> Result<(), String> {
        self.ws();
        if self.b.get(self.i) == Some(&c) {
            self.i += 1;
            Ok(())
        } else {
            Err(format!("manifest: expected '{}' at byte {}", c as char, self.i))
        }
    }

    fn lit(&mut self, w: &str, v: Json) -> Result<Json, String> {
        if self.b[self.i..].starts_with(w.as_bytes()) {
            self.i += w.len();
            Ok(v)
        } else {
            Err(format!("manifest: bad value at byte {}", self.i))
        }
    }

    fn value(&mut self, depth: u32) -> Result<Json, String> {
        if depth > DEPTH {
            return Err("manifest is nested too deeply".into());
        }
        self.ws();
        match self.b.get(self.i) {
            Some(b'{') => {
                self.i += 1;
                let mut m = Vec::new();
                self.ws();
                if self.b.get(self.i) == Some(&b'}') {
                    self.i += 1;
                    return Ok(Json::Obj(m));
                }
                loop {
                    self.ws();
                    let k = self.string()?;
                    self.eat(b':')?;
                    m.push((k, self.value(depth + 1)?));
                    self.ws();
                    match self.b.get(self.i) {
                        Some(b',') => self.i += 1,
                        Some(b'}') => {
                            self.i += 1;
                            return Ok(Json::Obj(m));
                        }
                        _ => return Err(format!("manifest: expected ',' or '}}' at byte {}", self.i)),
                    }
                }
            }
            Some(b'[') => {
                self.i += 1;
                let mut a = Vec::new();
                self.ws();
                if self.b.get(self.i) == Some(&b']') {
                    self.i += 1;
                    return Ok(Json::Arr(a));
                }
                loop {
                    a.push(self.value(depth + 1)?);
                    self.ws();
                    match self.b.get(self.i) {
                        Some(b',') => self.i += 1,
                        Some(b']') => {
                            self.i += 1;
                            return Ok(Json::Arr(a));
                        }
                        _ => return Err(format!("manifest: expected ',' or ']' at byte {}", self.i)),
                    }
                }
            }
            Some(b'"') => Ok(Json::Str(self.string()?)),
            Some(b't') => self.lit("true", Json::Bool(true)),
            Some(b'f') => self.lit("false", Json::Bool(false)),
            Some(b'n') => self.lit("null", Json::Null),
            Some(c) if *c == b'-' || c.is_ascii_digit() => {
                let st = self.i;
                while self.b.get(self.i).is_some_and(|c| matches!(c, b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9')) {
                    self.i += 1;
                }
                let n: f64 = std::str::from_utf8(&self.b[st..self.i])
                    .ok()
                    .and_then(|t| t.parse().ok())
                    .filter(|n: &f64| n.is_finite())
                    .ok_or_else(|| format!("manifest: bad number at byte {st}"))?;
                Ok(Json::Num(n))
            }
            _ => Err(format!("manifest: unexpected input at byte {}", self.i)),
        }
    }

    fn hex4(&mut self) -> Result<u32, String> {
        let h = self.b.get(self.i..self.i + 4).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u32::from_str_radix(h, 16).ok());
        self.i += 4;
        h.ok_or_else(|| "manifest: bad \\u escape".to_string())
    }

    fn string(&mut self) -> Result<String, String> {
        if self.b.get(self.i) != Some(&b'"') {
            return Err(format!("manifest: expected a string at byte {}", self.i));
        }
        self.i += 1;
        let mut out: Vec<u8> = Vec::new();
        loop {
            let c = *self.b.get(self.i).ok_or("manifest: string not closed")?;
            self.i += 1;
            match c {
                b'"' => return String::from_utf8(out).map_err(|_| "manifest: bad UTF-8 in a string".to_string()),
                0..=0x1f => return Err("manifest: control character in a string".into()),
                b'\\' => {
                    let e = *self.b.get(self.i).ok_or("manifest: string not closed")?;
                    self.i += 1;
                    let ch = match e {
                        b'"' | b'\\' | b'/' => e as char,
                        b'n' => '\n',
                        b't' => '\t',
                        b'r' => '\r',
                        b'b' => '\u{8}',
                        b'f' => '\u{c}',
                        b'u' => {
                            let mut u = self.hex4()?;
                            if (0xd800..0xdc00).contains(&u) {
                                if self.b.get(self.i..self.i + 2) != Some(b"\\u") {
                                    return Err("manifest: lone surrogate".into());
                                }
                                self.i += 2;
                                let lo = self.hex4()?;
                                if !(0xdc00..0xe000).contains(&lo) {
                                    return Err("manifest: lone surrogate".into());
                                }
                                u = 0x10000 + ((u - 0xd800) << 10) + (lo - 0xdc00);
                            }
                            char::from_u32(u).ok_or("manifest: bad \\u escape")?
                        }
                        _ => return Err("manifest: bad escape".into()),
                    };
                    let mut buf = [0; 4];
                    out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                }
                _ => out.push(c),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("oneauto-packs-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn manifest(id: &str, bbox: &str, created: &str, extra: &str) -> String {
        format!(
            r#"{{"format":1,"id":"{id}","name":"Pack {id}","bbox":{bbox},"created":"{created}","tiles":{{"file":"tiles.pmtiles","kind":"mvt","minzoom":0,"maxzoom":15}}{extra}}}"#
        )
    }

    fn pack(maps: &Path, id: &str, manifest: &str, with: &[&str]) {
        let d = maps.join(id);
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("manifest.json"), manifest).unwrap();
        for f in with {
            fs::write(d.join(f), b"x").unwrap();
        }
    }

    fn reason(p: &Pack) -> &str {
        match &p.state {
            PackState::Unusable(w) => w,
            PackState::Usable => "",
        }
    }

    /// Hostile manifest.json (any USB drive's): a valid one with bytes changed, cut short, or nested and padded to the
    /// parser's limits is refused or read, never a panic; one that is read has a sane box and zooms.
    #[test]
    fn mutated_manifests_never_panic() {
        let d = tmp("fuzz");
        fs::write(d.join("tiles.pmtiles"), b"x").unwrap();
        let good = manifest("fz", "[77.3,12.7,77.9,13.2]", "2026-12-01", "");
        assert!(parse_manifest(&d, &good).is_ok());
        let mut s: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut rnd = || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            s
        };
        let b = good.as_bytes();
        for n in 0..b.len() {
            if let Ok(t) = std::str::from_utf8(&b[..n]) {
                let _ = parse_manifest(&d, t);
            }
        }
        let mut read = 0;
        for _ in 0..20_000 {
            let mut c = b.to_vec();
            for _ in 0..1 + rnd() % 4 {
                let i = (rnd() as usize) % c.len();
                c[i] = b"{}[]\",:\\u-+.e0123456789tfn \x00\xff"[(rnd() as usize) % 29];
            }
            if let Ok(t) = std::str::from_utf8(&c)
                && let Ok(p) = parse_manifest(&d, t)
            {
                read += 1;
                let bb = p.bbox.unwrap();
                assert!(bb.west < bb.east && bb.south < bb.north && p.min_zoom <= p.max_zoom);
            }
        }
        assert!(read > 0);
        for t in ["[".repeat(100_000), "{\"a\":".repeat(100_000), format!("\"{}", "\\u00e9".repeat(100_000)), format!("[{}]", "1,".repeat(200_000)), "-".repeat(1_000_000), format!("{{\"id\":\"{}\"}}", "x".repeat(1_000_000))] {
            let _ = parse_manifest(&d, &t);
        }
    }

    #[test]
    fn route_chains_follow_overlapping_boxes() {
        let m = tmp("chain");
        let route = r#","route":{"file":"route.oar","profile":"car"}"#;
        let files = ["tiles.pmtiles", "route.oar"];
        // a (77.0-77.5), b (77.4-78.0) and c (77.9-78.5) overlap in turn; d touches c's edge only; t has no road graph.
        for (id, w, e, extra) in [("a", 77.0, 77.5, route), ("b", 77.4, 78.0, route), ("c", 77.9, 78.5, route), ("d", 78.5, 79.0, route), ("t", 77.0, 78.5, "")] {
            let f: &[&str] = if extra.is_empty() { &files[..1] } else { &files };
            pack(&m, id, &manifest(id, &format!("[{w},12.0,{e},13.0]"), "2026-12-03", extra), f);
        }
        let ps = Packs::scan(std::slice::from_ref(&m));
        let at = |lon: f64| LatLon::new(12.5, lon);
        let ids = |v: Option<Vec<&Pack>>| v.map(|v| v.iter().map(|p| p.id.clone()).collect::<Vec<_>>());
        assert_eq!(ids(ps.route_chain(at(77.1), at(77.2), &[])), Some(vec!["a".into()]));
        assert_eq!(ids(ps.route_chain(at(77.1), at(77.7), &[])), Some(vec!["a".into(), "b".into()]));
        assert_eq!(ids(ps.route_chain(at(77.1), at(78.4), &[])), Some(vec!["a".into(), "b".into(), "c".into()]));
        // Touching boxes are not an overlap; a pack without a road graph is no link; a skipped pack is left out.
        assert_eq!(ps.route_chain(at(77.1), at(78.7), &[]), None);
        assert_eq!(ps.route_chain(at(77.1), at(78.4), &["b".into()]), None);
    }

    #[test]
    fn good_pack_with_route_and_search() {
        let m = tmp("good");
        let man = manifest("blr", "[77.3,12.7,77.9,13.2]", "2026-12-03", r#","route":{"file":"route.oar","profile":"car"},"search":{"file":"search.oas"},"attribution":"(c) OSM ©""#);
        pack(&m, "blr", &man, &["tiles.pmtiles", "route.oar", "search.oas"]);
        let ps = Packs::scan(std::slice::from_ref(&m));
        assert_eq!(ps.list().len(), 1);
        let p = &ps.list()[0];
        assert!(p.usable(), "{:?}", p.state);
        assert_eq!((p.id.as_str(), p.max_zoom), ("blr", 15));
        assert_eq!(p.attribution, "(c) OSM \u{a9}");
        let inside = LatLon::new(12.97, 77.59);
        assert_eq!(ps.covering(inside, 10).len(), 1);
        assert!(ps.covering(LatLon::new(28.6, 77.2), 10).is_empty());
        assert_eq!(ps.route_file(inside), Some(m.join("blr/route.oar").as_path()));
        assert_eq!(ps.route_file(LatLon::new(28.6, 77.2)), None);
        assert_eq!(ps.search_files(), vec![m.join("blr/search.oas").as_path()]);
        assert_eq!(ps.covering(inside, 18).len(), 1, "overzoom is covered");
    }

    #[test]
    fn bad_manifests_are_unusable_with_a_reason() {
        let m = tmp("bad");
        let ok = manifest("a", "[1,1,2,2]", "2026-01-01", "");
        pack(&m, "nojson", "{not json", &["tiles.pmtiles"]);
        pack(&m, "format2", &ok.replace("\"format\":1", "\"format\":2"), &["tiles.pmtiles"]);
        pack(&m, "nobbox", &ok.replace("[1,1,2,2]", "[2,1,1,2]"), &["tiles.pmtiles"]);
        pack(&m, "nofile", &ok, &[]);
        pack(&m, "badid", &ok.replace("\"a\"", "\"A b\""), &["tiles.pmtiles"]);
        pack(&m, "badkind", &ok.replace("mvt", "svg"), &["tiles.pmtiles"]);
        pack(&m, "deep", &format!("{}1{}", "[".repeat(40), "]".repeat(40)), &[]);
        fs::create_dir_all(m.join("empty")).unwrap();
        let ps = Packs::scan(&[m]);
        assert_eq!(ps.list().len(), 8);
        assert!(ps.list().iter().all(|p| !p.usable()));
        let why = |id: &str| reason(ps.list().iter().find(|p| p.id == id).unwrap()).to_string();
        assert!(why("format2").contains("format 2"), "{}", why("format2"));
        assert!(why("nobbox").contains("bbox"));
        assert!(why("nofile").contains("missing"));
        assert!(why("badid").contains("id"));
        assert!(why("badkind").contains("kind"));
        assert!(why("deep").contains("deeply"), "{}", why("deep"));
        assert!(why("empty").contains("no manifest"));
        assert!(ps.covering(LatLon::new(1.5, 1.5), 3).is_empty());
    }

    #[test]
    fn escaping_paths_are_refused() {
        let m = tmp("esc");
        fs::write(m.join("secret.bin"), b"x").unwrap();
        for (i, f) in ["../secret.bin", "/etc/passwd", "sub/tiles.pmtiles", "..", ".hidden"].iter().enumerate() {
            let man = manifest(&format!("p{i}"), "[1,1,2,2]", "2026-01-01", "").replace("tiles.pmtiles", f);
            pack(&m, &format!("p{i}"), &man, &[]);
        }
        let ps = Packs::scan(std::slice::from_ref(&m));
        assert_eq!(ps.list().len(), 5);
        assert!(ps.list().iter().all(|p| !p.usable() && reason(p).contains("plain file name")), "{:?}", ps.list().iter().map(reason).collect::<Vec<_>>());
        // A link as the data file or as the manifest.
        let d = m.join("lnk");
        fs::create_dir_all(&d).unwrap();
        std::os::unix::fs::symlink(m.join("secret.bin"), d.join("tiles.pmtiles")).unwrap();
        fs::write(d.join("manifest.json"), manifest("lnk", "[1,1,2,2]", "2026-01-01", "")).unwrap();
        let d2 = m.join("lnk2");
        fs::create_dir_all(&d2).unwrap();
        std::os::unix::fs::symlink(d.join("manifest.json"), d2.join("manifest.json")).unwrap();
        let ps = Packs::scan(&[m]);
        for id in ["lnk", "lnk2"] {
            let p = ps.list().iter().find(|p| p.id == id).unwrap();
            assert!(!p.usable() && reason(p).contains("plain file"), "{id}: {}", reason(p));
        }
    }

    #[test]
    fn huge_manifest_is_refused_unread() {
        let m = tmp("huge");
        let pad = " ".repeat(20_000);
        pack(&m, "big", &format!("{}{pad}", manifest("big", "[1,1,2,2]", "2026-01-01", "")), &["tiles.pmtiles"]);
        let ps = Packs::scan(&[m]);
        assert!(reason(&ps.list()[0]).contains("larger than 16 KiB"));
    }

    #[test]
    fn overlapping_packs_smaller_first_then_newer() {
        let m = tmp("ovl");
        let t = ["tiles.pmtiles"];
        pack(&m, "country", &manifest("country", "[68,6,98,36]", "2026-12-01", ""), &t);
        pack(&m, "state-old", &manifest("state-old", "[74,11,78,18]", "2026-06-01", ""), &t);
        pack(&m, "state-new", &manifest("state-new", "[74,11,78,18]", "2026-11-01", ""), &t);
        pack(&m, "city", &manifest("city", "[77.3,12.7,77.9,13.2]", "2026-01-01", ""), &t);
        fs::write(m.join("old.pmtiles"), b"x").unwrap();
        let ps = Packs::scan(&[m]);
        let ids = |p: LatLon| ps.covering(p, 8).iter().map(|k| k.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(LatLon::new(12.97, 77.59)), ["city", "state-new", "state-old", "country", "old"]);
        assert_eq!(ids(LatLon::new(30.0, 70.0)), ["country", "old"]);
    }

    #[test]
    fn loose_files_are_tiles_only_packs() {
        let m = tmp("loose");
        fs::write(m.join("World.PMTILES"), b"x").unwrap();
        fs::write(m.join("notes.txt"), b"x").unwrap();
        fs::write(m.join("._World.pmtiles"), b"x").unwrap();
        let ps = Packs::scan(std::slice::from_ref(&m));
        assert_eq!(ps.list().len(), 1);
        let p = &ps.list()[0];
        assert!(p.usable() && p.loose && p.id == "World" && p.bbox.is_none());
        assert_eq!(ps.tile_files(), vec![m.join("World.PMTILES").as_path()]);
        assert!(ps.route_file(LatLon::new(0.0, 0.0)).is_none() && ps.search_files().is_empty());
        assert_eq!(ps.covering(LatLon::new(-33.0, 151.0), 5).len(), 1);
    }

    #[test]
    fn duplicate_ids_across_two_volumes() {
        let (a, b) = (tmp("va"), tmp("vb"));
        let man = manifest("same", "[1,1,2,2]", "2026-01-01", "");
        pack(&a, "same", &man, &["tiles.pmtiles"]);
        pack(&b, "same", &man, &["tiles.pmtiles"]);
        let ps = Packs::scan(&[a, b]);
        assert_eq!(ps.list().iter().filter(|p| p.usable()).count(), 1);
        assert!(reason(&ps.list()[1]).contains("already has the id"));
    }

    #[test]
    fn json_reader_basics() {
        let j = Json::parse(r#" {"a":[1,-2.5e1,true,null],"s":"xé😀\n"} "#).unwrap();
        assert_eq!(j.get("s"), Some(&Json::Str("x\u{e9}\u{1f600}\n".into())));
        for bad in ["", "{", "[1,]", r#"{"a":1} x"#, r#""\ud800""#, "1e999", "\"a\u{1}\""] {
            assert!(Json::parse(bad).is_err(), "{bad:?}");
        }
    }
}
