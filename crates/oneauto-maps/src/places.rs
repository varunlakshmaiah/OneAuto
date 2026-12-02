// SPDX-License-Identifier: GPL-3.0-or-later
//! Saved places (home and favourites) and the breadcrumb track of the current drive, both on the data partition and
//! bounded, and the track as GPX for a USB drive. The files are read back as untrusted text: a malformed line is
//! skipped, never a panic.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::merc;

/// Places kept at most, and a name's characters.
pub const PLACES: usize = 200;
pub const NAME: usize = 40;
/// The track's points at most: past it every other point goes (the drive keeps its shape, at half the detail).
pub const TRACK: usize = 20_000;
/// A new point once the car has moved this far, metres.
pub const STEP_M: f64 = 10.0;
/// The places file read at most.
const PLACES_BYTES: u64 = 64 << 10;

#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    pub name: String,
    pub lat: f64,
    pub lon: f64,
    pub home: bool,
}

fn clean(name: &str) -> String {
    name.chars().filter(|c| !c.is_control()).take(NAME).collect::<String>().trim().to_string()
}

fn coord(lat: &str, lon: &str) -> Option<(f64, f64)> {
    let (lat, lon) = (lat.parse::<f64>().ok()?, lon.parse::<f64>().ok()?);
    ((-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lon)).then_some((lat, lon))
}

/// The places file: a line each, `home|fav <lat> <lon> <name>`; at most one home, at most `PLACES`.
pub fn parse_places(text: &str) -> Vec<Place> {
    let mut out: Vec<Place> = Vec::new();
    for line in text.lines() {
        let mut f = line.splitn(4, ' ');
        let (Some(kind), Some(lat), Some(lon)) = (f.next(), f.next(), f.next()) else { continue };
        let (Some((lat, lon)), true) = (coord(lat, lon), kind == "home" || kind == "fav") else { continue };
        let Some(name) = f.next().map(clean).filter(|n| !n.is_empty()) else { continue };
        let home = kind == "home" && !out.iter().any(|p| p.home);
        out.push(Place { name, lat, lon, home });
        if out.len() >= PLACES {
            break;
        }
    }
    out
}

pub fn places_text(places: &[Place]) -> String {
    places.iter().map(|p| format!("{} {:.6} {:.6} {}\n", if p.home { "home" } else { "fav" }, p.lat, p.lon, clean(&p.name))).collect()
}

pub fn load_places(path: &Path) -> Vec<Place> {
    oneauto_data::read_text(path, PLACES_BYTES).map(|t| parse_places(&t)).unwrap_or_default()
}

pub fn save_places(path: &Path, places: &[Place]) -> std::io::Result<()> {
    oneauto_data::write_atomic(path, places_text(places).as_bytes())
}

/// The breadcrumb track of this drive: in memory and appended to its file a point at a time (a new drive empties the
/// file at its first point).
#[derive(Debug, Default)]
pub struct Track {
    /// Latitude, longitude, Unix seconds.
    pub points: Vec<(f64, f64, i64)>,
    path: Option<PathBuf>,
    file: Option<File>,
    /// Writing failed once: the track goes on in memory only.
    pub failed: Option<String>,
}

impl Track {
    pub fn new(path: Option<PathBuf>) -> Track {
        Track { path, ..Default::default() }
    }

    /// The car at `lat`, `lon` at Unix time `t`: a point if it moved `STEP_M` since the last. True when added.
    pub fn add(&mut self, lat: f64, lon: f64, t: i64) -> bool {
        if self.points.last().is_some_and(|p| merc::distance_m((p.0, p.1), (lat, lon)) < STEP_M) {
            return false;
        }
        self.points.push((lat, lon, t));
        if self.points.len() > TRACK {
            let mut i = 0;
            self.points.retain(|_| {
                i += 1;
                i % 2 == 1
            });
            self.rewrite();
        } else {
            self.append();
        }
        true
    }

    fn line(p: &(f64, f64, i64)) -> String {
        format!("{:.6} {:.6} {}\n", p.0, p.1, p.2)
    }

    fn fail(&mut self, e: std::io::Error) {
        self.file = None;
        self.failed.get_or_insert_with(|| e.to_string());
    }

    fn append(&mut self) {
        let Some(path) = self.path.clone().filter(|_| self.failed.is_none()) else { return };
        if self.file.is_none() {
            // The first point of this drive: the file is emptied (the last drive's track goes).
            match oneauto_data::open(&path, OpenOptions::new().write(true).create(true).truncate(true)) {
                Ok(f) => self.file = Some(f),
                Err(e) => return self.fail(e),
            }
        }
        let line = self.points.last().map(Self::line).unwrap_or_default();
        if let Some(Err(e)) = self.file.as_mut().map(|f| f.write_all(line.as_bytes())) {
            self.fail(e);
        }
    }

    fn rewrite(&mut self) {
        let Some(path) = self.path.clone().filter(|_| self.failed.is_none()) else { return };
        self.file = None;
        let body: String = self.points.iter().map(Self::line).collect();
        let reopened = oneauto_data::write_atomic(&path, body.as_bytes()).and_then(|_| oneauto_data::open(&path, OpenOptions::new().append(true)));
        match reopened {
            Ok(f) => self.file = Some(f),
            Err(e) => self.fail(e),
        }
    }

    /// The track as GPX 1.1, one track segment.
    pub fn gpx(&self, name: &str) -> String {
        let mut s = format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<gpx version=\"1.1\" creator=\"OneAuto\" xmlns=\"http://www.topografix.com/GPX/1/1\">\n<trk><name>{}</name><trkseg>\n", xml(name));
        for p in &self.points {
            s += &format!("<trkpt lat=\"{:.6}\" lon=\"{:.6}\"><time>{}</time></trkpt>\n", p.0, p.1, iso(p.2));
        }
        s + "</trkseg></trk>\n</gpx>\n"
    }
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// Unix seconds as ISO 8601 UTC ("2026-12-01T09:30:00Z"), by the days-from-civil algorithm.
pub fn iso(t: i64) -> String {
    let (days, secs) = (t.div_euclid(86_400), t.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", secs / 3600, secs / 60 % 60, secs % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_round_trip_and_junk_is_skipped() {
        let p = vec![
            Place { name: "Home".into(), lat: 13.0827, lon: 80.2707, home: true },
            Place { name: "Well by the temple".into(), lat: -1.5, lon: -170.25, home: false },
        ];
        assert_eq!(parse_places(&places_text(&p)), p);
        let junk = "home 95 80 x\nfav 1 2\nnope 1 2 x\nhome 1 2 first\nhome 3 4 second\nfav nan 2 x\n\u{0}\u{1}\nfav 1 2 a\u{7}b";
        let got = parse_places(junk);
        assert_eq!(got.iter().map(|p| (p.name.as_str(), p.home)).collect::<Vec<_>>(), [("first", true), ("second", false), ("ab", false)]);
        let many: String = (0..500).map(|i| format!("fav 1 2 p{i}\n")).collect();
        assert_eq!(parse_places(&many).len(), PLACES);
    }

    #[test]
    fn the_track_is_bounded_and_written_as_it_goes() {
        let dir = std::env::temp_dir().join(format!("oneauto-maps-track-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("track.txt");
        std::fs::write(&path, "the last drive\n").unwrap();
        let mut t = Track::new(Some(path.clone()));
        assert!(t.add(13.0, 80.0, 0));
        assert!(!t.add(13.00001, 80.0, 1), "a metre on: no point");
        assert!(t.add(13.001, 80.0, 2), "110 m on");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "13.000000 80.000000 0\n13.001000 80.000000 2\n", "the last drive's track gone");
        for i in 0..TRACK as i64 {
            t.add(13.002 + i as f64 * 0.0002, 80.0, 3 + i);
        }
        assert!(t.points.len() <= TRACK && t.points.len() > TRACK / 2 - 10, "{}", t.points.len());
        assert_eq!(std::fs::read_to_string(&path).unwrap().lines().count(), t.points.len(), "the file follows");
        assert!(t.failed.is_none());
        // A track that can't be written goes on in memory.
        let mut t = Track::new(Some(dir.join("no/such/dir/track.txt")));
        assert!(t.add(1.0, 2.0, 0) && t.failed.is_some() && t.add(1.1, 2.0, 1));
    }

    #[test]
    fn gpx_and_its_times() {
        assert_eq!(iso(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso(1_796_121_000), "2026-12-01T10:30:00Z");
        assert_eq!(iso(951_782_400), "2000-02-29T00:00:00Z");
        let t = Track { points: vec![(13.0, 80.0, 0)], ..Default::default() };
        let g = t.gpx("Drive <1>");
        assert!(g.contains("<name>Drive &lt;1&gt;</name>") && g.contains("<trkpt lat=\"13.000000\" lon=\"80.000000\"><time>1970-01-01T00:00:00Z</time></trkpt>"), "{g}");
    }
}
