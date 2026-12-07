// SPDX-License-Identifier: GPL-3.0-or-later
//! oneauto-mappack: make an offline map pack on a computer and copy it to OneAuto's card or a USB drive.
//! Run `oneauto-mappack help`; the walk-through is docs/user/offline-maps.md. Not part of the image.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use oneauto_mappack::builders::Real;
use oneauto_mappack::fetch::{self, TERMS};
use oneauto_mappack::http::{Curl, Http};
use oneauto_mappack::pack::{self, BuildArgs};
use oneauto_mappack::{pmtiles, regions};
use oneauto_navtypes::Bbox;

const HELP: &str = "oneauto-mappack: offline map packs for OneAuto

  list-regions [--urls]                         the built-in regions (India's states and union territories, cities, countries)
  fetch (--region NAME | --bbox W,S,E,N) --out DIR --accept-terms
        [--margin KM] [--maxzoom N] [--date YYYYMMDD | --tiles-url URL] [--pbf-url URL] [--cache DIR] [--tiles-only]
                                                download the region's vector tiles to DIR/tiles.pmtiles (a bbox extract by
                                                HTTP range requests from a Protomaps daily build) and the OpenStreetMap
                                                extract to the cache folder; --margin KM grows the box on every side so
                                                neighbouring packs overlap and a route can cross from one to the other
  build --pbf FILE --tiles FILE --out DIR --id ID --name NAME --bbox W,S,E,N [--margin KM] [--source TEXT]
                                                make the pack folder DIR (tiles, route graph, place index, manifest)
  verify DIR                                    check a pack: manifest, checksums, PMTiles header, sizes
  install --pack DIR --to MAPS [--force]        copy a pack into the maps folder of the card or USB drive and verify the copy
";

fn args(v: &[String]) -> Result<(HashMap<String, String>, Vec<String>), String> {
    let (mut m, mut pos) = (HashMap::new(), Vec::new());
    let mut it = v.iter().peekable();
    while let Some(a) = it.next() {
        if let Some(k) = a.strip_prefix("--") {
            let flag = matches!(k, "accept-terms" | "tiles-only" | "force" | "urls");
            let val = if flag { String::new() } else { it.next().ok_or(format!("--{k} needs a value"))?.clone() };
            m.insert(k.to_string(), val);
        } else {
            pos.push(a.clone());
        }
    }
    Ok((m, pos))
}

fn need<'a>(m: &'a HashMap<String, String>, k: &str) -> Result<&'a str, String> {
    m.get(k).map(String::as_str).ok_or(format!("--{k} is required (try `oneauto-mappack help`)"))
}

fn region_or_bbox(m: &HashMap<String, String>) -> Result<(Bbox, Option<&'static regions::Region>), String> {
    let (b, r) = region_or_bbox_raw(m)?;
    let km = m.get("margin").map(|v| v.parse::<f64>().ok().filter(|k| (0.0..=100.0).contains(k)).ok_or("--margin is kilometres, 0 to 100")).transpose()?;
    Ok((km.map_or(b, |k| regions::grow(b, k)), r))
}

fn region_or_bbox_raw(m: &HashMap<String, String>) -> Result<(Bbox, Option<&'static regions::Region>), String> {
    match (m.get("region"), m.get("bbox")) {
        (Some(n), None) => {
            let r = regions::find(n).ok_or_else(|| format!("no region named {n:?}; see `oneauto-mappack list-regions`, or use --bbox"))?;
            Ok((regions::bbox(r), Some(r)))
        }
        (None, Some(b)) => Ok((regions::parse_bbox(b)?, None)),
        _ => Err("give exactly one of --region NAME and --bbox W,S,E,N".into()),
    }
}

fn say(m: &str) {
    eprintln!("{m}");
}

fn fetch_cmd(m: &HashMap<String, String>, http: &dyn Http) -> Result<(), String> {
    if !m.contains_key("accept-terms") {
        return Err(TERMS.to_string());
    }
    let (bbox, region) = region_or_bbox(m)?;
    let out = PathBuf::from(need(m, "out")?);
    let maxz = m.get("maxzoom").map(|z| z.parse::<u8>().map_err(|_| "--maxzoom is a number 0 to 15".to_string())).transpose()?;
    let url = match (m.get("tiles-url"), m.get("date")) {
        (Some(u), _) => u.clone(),
        (None, Some(d)) if d.len() == 8 && d.bytes().all(|c| c.is_ascii_digit()) => format!("{}/{d}.pmtiles", fetch::BUILD_URL),
        (None, Some(_)) => return Err("--date is YYYYMMDD".into()),
        (None, None) => fetch::latest_build(http, fetch::today_days())?,
    };
    std::fs::create_dir_all(&out).map_err(|e| format!("{}: {e}", out.display()))?;
    say(&format!("tiles from {url}"));
    let dest = out.join("tiles.pmtiles");
    let st = pmtiles::extract(http, &url, bbox, maxz, &dest, &mut |s| say(s))?;
    say(&format!("{} tiles ({} distinct, {} MB) in {} requests: {}", st.tiles, st.contents, st.bytes >> 20, st.requests, dest.display()));

    let mut next = format!("oneauto-mappack build --tiles {} --out PACKDIR --id ID --name NAME --bbox {},{},{},{}", dest.display(), bbox.west, bbox.south, bbox.east, bbox.north);
    if !m.contains_key("tiles-only") {
        let pbf = match (m.get("pbf-url"), region.map(|r| r.pbf).or_else(|| regions::pbf_for_bbox(&bbox))) {
            (Some(u), _) => u.clone(),
            (None, Some(p)) => regions::pbf_url(p),
            (None, None) => {
                say(&format!(
                    "no built-in OpenStreetMap extract holds this box. Give one with --pbf-url, or order one from BBBike (https://extract.bbbike.org/?sw_lng={}&sw_lat={}&ne_lng={}&ne_lat={}&format=osm.pbf), download it and pass it to build with --pbf.",
                    bbox.west, bbox.south, bbox.east, bbox.north
                ));
                return Ok(());
            }
        };
        let cache = fetch::cache_dir(m.get("cache").map(String::as_str))?;
        std::fs::create_dir_all(&cache).map_err(|e| format!("{}: {e}", cache.display()))?;
        let file = cache.join(pbf.rsplit('/').next().unwrap_or("extract.osm.pbf"));
        say(&format!("OpenStreetMap data {pbf} -> {} (resumes if stopped; a big file, only fetched once)", file.display()));
        http.download(&pbf, &file)?;
        next += &format!(" --pbf {}", file.display());
    }
    say(&format!("next: {next}"));
    Ok(())
}

fn run(a: &[String]) -> Result<(), String> {
    let (cmd, rest) = a.split_first().ok_or(HELP.to_string())?;
    let (m, pos) = args(rest)?;
    match cmd.as_str() {
        "list-regions" => {
            for r in regions::REGIONS {
                let [w, s, e, n] = r.bbox;
                let tail = if m.contains_key("urls") { regions::pbf_url(r.pbf) } else { String::new() };
                println!("{:<8} {:<42} {w},{s},{e},{n} {tail}", r.kind, r.name);
            }
            Ok(())
        }
        "fetch" => fetch_cmd(&m, &Curl),
        "build" => {
            let (bbox, _) = region_or_bbox(&m)?;
            let a = BuildArgs {
                pbf: m.get("pbf").map(PathBuf::from),
                tiles: need(&m, "tiles")?.into(),
                out: need(&m, "out")?.into(),
                id: need(&m, "id")?.into(),
                name: need(&m, "name")?.into(),
                bbox,
                source: m.get("source").cloned().unwrap_or_else(|| "OpenStreetMap".into()),
                created: fetch::yyyymmdd(fetch::today_days()).chars().enumerate().fold(String::new(), |mut s, (i, c)| {
                    if i == 4 || i == 6 {
                        s.push('-');
                    }
                    s.push(c);
                    s
                }),
            };
            for n in pack::build(&a, &Real, &mut |s| say(s))? {
                say(&format!("note: {n}"));
            }
            say(&format!("pack ready: {} ({} MB). Next: oneauto-mappack install --pack {} --to <card or drive>/maps", a.out.display(), pack::size(&a.out) >> 20, a.out.display()));
            Ok(())
        }
        "verify" => {
            let dir = pos.first().ok_or("verify needs the pack folder")?;
            let bad = pack::verify(Path::new(dir), &mut |s| say(s))?;
            if bad.is_empty() {
                println!("ok: {dir}");
                Ok(())
            } else {
                Err(bad.join("\n"))
            }
        }
        "install" => {
            let d = pack::install(Path::new(need(&m, "pack")?), Path::new(need(&m, "to")?), m.contains_key("force"))?;
            println!("installed {}; eject the card or drive properly before unplugging it", d.display());
            Ok(())
        }
        "help" | "--help" | "-h" => {
            print!("{HELP}");
            Ok(())
        }
        c => Err(format!("unknown command {c:?}\n\n{HELP}")),
    }
}

fn main() -> ExitCode {
    let a: Vec<String> = std::env::args().skip(1).collect();
    match run(&a) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}
