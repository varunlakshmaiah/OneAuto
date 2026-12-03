// SPDX-License-Identifier: GPL-3.0-or-later
//! `build`, `verify` and `install`: a pack folder made, checked and copied. The checks use the very manifest reader the
//! image uses (crate::packs), so a pack that verifies here is one the unit lists as usable.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use oneauto_navtypes::Bbox;

use crate::builders::Builders;
use crate::packs::{self, Json, TileKind};
use crate::pmtiles::{HEADER, Header};
use crate::sha256;

pub const ATTRIBUTION: &str = "\u{a9} OpenStreetMap contributors (ODbL); map tiles \u{a9} Protomaps";
/// FAT32's largest file, plus one: a pack file this large does not go on a FAT32 USB drive.
const FAT32: u64 = 4 << 30;

pub struct BuildArgs {
    pub pbf: Option<PathBuf>,
    pub tiles: PathBuf,
    pub out: PathBuf,
    pub id: String,
    pub name: String,
    pub bbox: Bbox,
    pub source: String,
    /// YYYY-MM-DD.
    pub created: String,
}

fn esc(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o + "\""
}

fn read_header(p: &Path) -> Result<(Header, u64), String> {
    let mut f = fs::File::open(p).map_err(|e| format!("{}: {e}", p.display()))?;
    let len = f.metadata().map_err(|e| e.to_string())?.len();
    let mut b = [0u8; HEADER];
    f.read_exact(&mut b).map_err(|_| format!("{} is too short to be a PMTiles file", p.display()))?;
    let h = Header::parse(&b).map_err(|e| format!("{}: {e}", p.display()))?;
    h.check(len).map_err(|e| format!("{}: {e}", p.display()))?;
    Ok((h, len))
}

fn copy_hashed(from: &Path, to: &Path) -> Result<String, String> {
    fs::copy(from, to).map_err(|e| format!("copy {}: {e}", from.display()))?;
    sha256::file(to, &mut |_| {}).map_err(|e| format!("{}: {e}", to.display()))
}

/// The pack folder `a.out` assembled. Returns notes for the user (what was left out and why).
pub fn build(a: &BuildArgs, b: &dyn Builders, progress: &mut dyn FnMut(&str)) -> Result<Vec<String>, String> {
    let mut notes = Vec::new();
    if a.id.is_empty() || a.id.len() > 40 || !a.id.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-' || c == b'_') {
        return Err("--id may hold 1 to 40 of a-z, 0-9, - and _".into());
    }
    if a.name.is_empty() || a.name.len() > 100 {
        return Err("--name must be 1 to 100 characters".into());
    }
    let (h, _) = read_header(&a.tiles)?;
    let kind = match h.tile_type {
        1 => "mvt",
        2 => "png",
        t => return Err(format!("tile type {t} is not supported (1 vector, 2 PNG)")),
    };
    fs::create_dir_all(&a.out).map_err(|e| format!("{}: {e}", a.out.display()))?;
    if a.out.join("manifest.json").exists() {
        return Err(format!("{} already holds a pack; choose another --out or delete it", a.out.display()));
    }
    progress("copying the tiles");
    let tsum = copy_hashed(&a.tiles, &a.out.join("tiles.pmtiles"))?;
    let (mut route, mut search) = (None, None);
    match (&a.pbf, b.available()) {
        (Some(pbf), true) => {
            progress("building the road graph (route.oar)");
            let p = a.out.join("route.oar");
            b.route(pbf, &p, a.bbox, progress).map_err(|e| format!("route build: {e}"))?;
            route = Some(sha256::file(&p, &mut |_| {}).map_err(|e| e.to_string())?);
            progress("building the place index (search.oas)");
            let p = a.out.join("search.oas");
            b.search(pbf, &p, a.bbox, progress).map_err(|e| format!("search build: {e}"))?;
            search = Some(sha256::file(&p, &mut |_| {}).map_err(|e| e.to_string())?);
        }
        (Some(_), false) => notes.push("this oneauto-mappack was built without the with-route-search feature: the pack has tiles only (no routing, no place search)".into()),
        (None, _) => notes.push("no --pbf given: the pack has tiles only (no routing, no place search)".into()),
    }
    let mut m = format!(
        "{{\n  \"format\": 1,\n  \"id\": {},\n  \"name\": {},\n  \"bbox\": [{}, {}, {}, {}],\n  \"created\": {},\n  \"source\": {},\n",
        esc(&a.id),
        esc(&a.name),
        a.bbox.west,
        a.bbox.south,
        a.bbox.east,
        a.bbox.north,
        esc(&a.created),
        esc(&a.source)
    );
    m += &format!("  \"tiles\": {{ \"file\": \"tiles.pmtiles\", \"kind\": \"{kind}\", \"minzoom\": {}, \"maxzoom\": {}, \"sha256\": \"{tsum}\" }},\n", h.min_zoom, h.max_zoom);
    if let Some(s) = route {
        m += &format!("  \"route\": {{ \"file\": \"route.oar\", \"profile\": \"car\", \"sha256\": \"{s}\" }},\n");
    }
    if let Some(s) = search {
        m += &format!("  \"search\": {{ \"file\": \"search.oas\", \"sha256\": \"{s}\" }},\n");
    }
    m += &format!("  \"attribution\": {}\n}}\n", esc(ATTRIBUTION));
    fs::write(a.out.join("manifest.json"), m).map_err(|e| e.to_string())?;
    let problems = verify(&a.out, &mut |_| {})?;
    if !problems.is_empty() {
        return Err(format!("the pack just built does not verify: {}", problems.join("; ")));
    }
    Ok(notes)
}

/// Problems found in the pack folder `dir` (empty: it is sound). Err: it could not be looked at at all.
pub fn verify(dir: &Path, tick: &mut dyn FnMut(&str)) -> Result<Vec<String>, String> {
    let pack = packs::parse_pack(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let text = fs::read_to_string(dir.join("manifest.json")).map_err(|e| e.to_string())?;
    let j = Json::parse(&text)?;
    let mut bad = Vec::new();
    for (sect, path) in [("tiles", &pack.tiles), ("route", &pack.route), ("search", &pack.search)] {
        let Some(p) = path else { continue };
        let want = j.get(sect).and_then(|s| s.str("sha256", 0, 64).ok().flatten());
        let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let len = fs::metadata(p).map_err(|e| e.to_string())?.len();
        tick(&format!("checking {name} ({} MB)", len >> 20));
        match want {
            None => bad.push(format!("{name}: the manifest has no sha256 for it")),
            Some(w) => {
                let got = sha256::file(p, &mut |_| {}).map_err(|e| format!("{name}: {e}"))?;
                if !got.eq_ignore_ascii_case(&w) {
                    bad.push(format!("{name}: sha256 differs from the manifest (damaged or changed)"));
                }
            }
        }
    }
    let t = pack.tiles.as_ref().ok_or("no tiles")?;
    match read_header(t) {
        Err(e) => bad.push(e),
        Ok((h, _)) => {
            let kind = if h.tile_type == 2 { TileKind::Png } else { TileKind::Mvt };
            if kind != pack.kind || !matches!(h.tile_type, 1 | 2) {
                bad.push("tiles.kind does not match the PMTiles tile type".into());
            }
            if (h.min_zoom, h.max_zoom) != (pack.min_zoom, pack.max_zoom) {
                bad.push(format!("tiles zoom {}..{} in the manifest, {}..{} in the file", pack.min_zoom, pack.max_zoom, h.min_zoom, h.max_zoom));
            }
        }
    }
    Ok(bad)
}

/// Bytes of the files a pack holds (manifest included).
pub fn size(dir: &Path) -> u64 {
    fs::read_dir(dir).into_iter().flatten().flatten().filter_map(|e| e.metadata().ok()).filter(|m| m.is_file()).map(|m| m.len()).sum()
}

fn bar(done: u64, total: u64, what: &str) {
    let w = 30;
    let pct = (done * 100).checked_div(total).unwrap_or(100);
    let n = (pct as usize * w / 100).min(w);
    eprint!("\r[{}{}] {pct:3}% {} MB / {} MB  {what}   ", "#".repeat(n), " ".repeat(w - n), done >> 20, total >> 20);
    let _ = std::io::stderr().flush();
}

/// The pack in `src` copied to `maps/<id>` under `to_maps` (a `maps` folder, made if missing), then every file read back
/// and checked against the manifest. An older pack of the same id is replaced only with `force`, and only after the
/// new copy verified. Returns the pack's folder.
pub fn install(src: &Path, to_maps: &Path, force: bool) -> Result<PathBuf, String> {
    let bad = verify(src, &mut |m| eprintln!("{m}"))?;
    if !bad.is_empty() {
        return Err(format!("the pack does not verify, not copying it: {}", bad.join("; ")));
    }
    let pack = packs::parse_pack(src)?;
    let dest = to_maps.join(&pack.id);
    if dest.exists() && !force {
        return Err(format!("{} already exists; use --force to replace it", dest.display()));
    }
    fs::create_dir_all(to_maps).map_err(|e| format!("{}: {e}", to_maps.display()))?;
    let part = to_maps.join(format!(".{}.part", pack.id));
    let _ = fs::remove_dir_all(&part);
    fs::create_dir(&part).map_err(|e| format!("{}: {e}", part.display()))?;
    let files: Vec<PathBuf> = [pack.tiles.clone(), pack.route.clone(), pack.search.clone()].into_iter().flatten().collect();
    let total: u64 = files.iter().filter_map(|f| fs::metadata(f).ok()).map(|m| m.len()).sum();
    if files.iter().any(|f| fs::metadata(f).is_ok_and(|m| m.len() >= FAT32)) {
        eprintln!("note: a file here is 4 GB or more; a USB drive formatted FAT32 can't hold it (use exFAT or ext4)");
    }
    let mut done = 0u64;
    let result = (|| -> Result<(), String> {
        for f in &files {
            let name = f.file_name().unwrap();
            let (mut r, mut w) = (fs::File::open(f).map_err(|e| e.to_string())?, fs::File::create(part.join(name)).map_err(|e| format!("{}: {e}", part.display()))?);
            let mut buf = vec![0u8; 1 << 20];
            loop {
                let n = r.read(&mut buf).map_err(|e| e.to_string())?;
                if n == 0 {
                    break;
                }
                w.write_all(&buf[..n]).map_err(|e| format!("writing {}: {e} (is the drive full?)", part.display()))?;
                done += n as u64;
                bar(done, total, &name.to_string_lossy());
            }
            w.sync_all().map_err(|e| e.to_string())?;
        }
        eprintln!();
        fs::copy(src.join("manifest.json"), part.join("manifest.json")).map_err(|e| e.to_string())?;
        let bad = verify(&part, &mut |m| eprintln!("{m} (the copy)"))?;
        if bad.is_empty() { Ok(()) } else { Err(format!("the copy does not verify: {}", bad.join("; "))) }
    })();
    if let Err(e) = result {
        let _ = fs::remove_dir_all(&part);
        return Err(e);
    }
    if dest.exists() {
        let old = to_maps.join(format!(".{}.old", pack.id));
        let _ = fs::remove_dir_all(&old);
        fs::rename(&dest, &old).map_err(|e| e.to_string())?;
        fs::rename(&part, &dest).map_err(|e| e.to_string())?;
        let _ = fs::remove_dir_all(&old);
    } else {
        fs::rename(&part, &dest).map_err(|e| e.to_string())?;
    }
    Ok(dest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pmtiles::{Entry, assemble};

    pub fn tmpdir(n: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("oneauto-mappack-pack-{n}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    struct Fakes;
    impl Builders for Fakes {
        fn available(&self) -> bool {
            true
        }
        fn route(&self, _: &Path, out: &Path, _: Bbox, _: &mut dyn FnMut(&str)) -> Result<(), String> {
            fs::write(out, b"route").map_err(|e| e.to_string())
        }
        fn search(&self, _: &Path, out: &Path, _: Bbox, _: &mut dyn FnMut(&str)) -> Result<(), String> {
            fs::write(out, b"search").map_err(|e| e.to_string())
        }
    }

    fn tiles(d: &Path) -> PathBuf {
        let data = d.join("d.tmp");
        fs::write(&data, b"tiledata").unwrap();
        let h = Header { internal: 1, tile_type: 1, tile_comp: 2, min_zoom: 0, max_zoom: 12, clustered: true, ..Header::default() };
        let p = d.join("in.pmtiles");
        assemble(&p, &data, h, &[Entry { id: 0, offset: 0, length: 8, run: 1 }], b"{}", 0).unwrap();
        p
    }

    fn args(d: &Path, out: &str, pbf: bool) -> BuildArgs {
        BuildArgs { pbf: pbf.then(|| d.join("x.osm.pbf")), tiles: tiles(d), out: d.join(out), id: "blr".into(), name: "Bengaluru \"city\"".into(), bbox: Bbox { west: 77.3, south: 12.7, east: 77.9, north: 13.2 }, source: "OpenStreetMap 2026-12-01".into(), created: "2026-12-03".into() }
    }

    #[test]
    fn build_verify_and_install_round_trip() {
        let d = tmpdir("rt");
        let notes = build(&args(&d, "pack", true), &Fakes, &mut |_| {}).unwrap();
        assert!(notes.is_empty());
        assert!(verify(&d.join("pack"), &mut |_| {}).unwrap().is_empty());
        // The image's reader lists it as usable, with the name's quotes intact.
        let ps = packs::Packs::scan(&[d.join("pack").parent().unwrap().to_path_buf()]);
        let p = ps.list().iter().find(|p| p.id == "blr").unwrap();
        assert!(p.usable(), "{:?}", p.state);
        assert_eq!(p.name, "Bengaluru \"city\"");
        assert!(p.route.is_some() && p.search.is_some());

        let maps = d.join("card/maps");
        let dest = install(&d.join("pack"), &maps, false).unwrap();
        assert_eq!(dest, maps.join("blr"));
        assert!(verify(&dest, &mut |_| {}).unwrap().is_empty());
        assert!(install(&d.join("pack"), &maps, false).unwrap_err().contains("--force"));
        install(&d.join("pack"), &maps, true).unwrap();
        // Nothing hidden is left behind, and the scan sees one usable pack.
        assert_eq!(fs::read_dir(&maps).unwrap().count(), 1);
        assert!(packs::Packs::scan(&[maps]).list().iter().all(|p| p.usable()));
    }

    #[test]
    fn tiles_only_without_the_builders_and_damage_is_found() {
        let d = tmpdir("dmg");
        let notes = build(&args(&d, "pack", false), &crate::builders::Real, &mut |_| {}).unwrap();
        assert_eq!(notes.len(), 1);
        let t = d.join("pack/tiles.pmtiles");
        let mut b = fs::read(&t).unwrap();
        let n = b.len();
        b[n - 1] ^= 1;
        fs::write(&t, b).unwrap();
        let bad = verify(&d.join("pack"), &mut |_| {}).unwrap();
        assert!(bad.iter().any(|m| m.contains("sha256 differs")), "{bad:?}");
        assert!(install(&d.join("pack"), &d.join("m"), false).unwrap_err().contains("does not verify"));
        assert!(!d.join("m/blr").exists());
    }

    #[test]
    fn bad_arguments_and_files_are_refused() {
        let d = tmpdir("bad");
        let mut a = args(&d, "p1", false);
        a.id = "Bad Id".into();
        assert!(build(&a, &Fakes, &mut |_| {}).unwrap_err().contains("--id"));
        let a = args(&d, "p2", false);
        fs::write(&a.tiles, vec![0u8; 200]).unwrap();
        assert!(build(&a, &Fakes, &mut |_| {}).unwrap_err().contains("not a PMTiles"));
        // A manifest naming a file outside the folder does not verify.
        let p = d.join("p3");
        fs::create_dir_all(&p).unwrap();
        fs::write(p.join("manifest.json"), r#"{"format":1,"id":"x","name":"x","bbox":[1,1,2,2],"tiles":{"file":"../in.pmtiles","kind":"mvt"}}"#).unwrap();
        assert!(verify(&p, &mut |_| {}).is_err());
    }
}
