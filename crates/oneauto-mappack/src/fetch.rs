// SPDX-License-Identifier: GPL-3.0-or-later
//! `fetch`: which Protomaps daily build to read, and where the tool keeps downloads.
//!
//! The vector tiles come from Protomaps' public daily basemap builds of the whole world, one PMTiles file per day at
//! `https://build.protomaps.com/YYYYMMDD.pmtiles` (about 120 GB, never downloaded whole: `pmtiles::extract` reads the
//! header, the directories and only the tiles of the region with HTTP range requests). Protomaps' terms and the
//! OpenStreetMap licence apply to what is fetched; the tool makes the user accept them (`--accept-terms`).

use std::path::PathBuf;

use crate::http::Http;
use crate::pmtiles::{HEADER, Header};

pub const BUILD_URL: &str = "https://build.protomaps.com";
pub const TERMS: &str = "The map tiles come from Protomaps' public basemap builds (https://protomaps.com) and are made from OpenStreetMap data\n\
(c) OpenStreetMap contributors, licensed under the ODbL (https://www.openstreetmap.org/copyright). The road and place data\n\
comes from OpenStreetMap through Geofabrik (https://download.geofabrik.de). Using them means keeping the attribution\n\
that the pack carries and following those terms. Pass --accept-terms to say you have read and accept them.";

/// The day `days` since 1970-01-01 as YYYYMMDD (civil calendar, proleptic Gregorian).
pub fn yyyymmdd(days: i64) -> String {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}{m:02}{d:02}")
}

pub fn today_days() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| (d.as_secs() / 86_400) as i64)
}

/// The URL of the newest daily build that answers, trying yesterday first and going back at most a week (a build
/// not yet published or taken down is skipped); its header must parse.
pub fn latest_build(http: &dyn Http, today: i64) -> Result<String, String> {
    let mut last = String::new();
    for back in 1..=7 {
        let url = format!("{BUILD_URL}/{}.pmtiles", yyyymmdd(today - back));
        match http.get_range(&url, 0, HEADER as u64).and_then(|b| Header::parse(&b)) {
            Ok(_) => return Ok(url),
            Err(e) => last = e,
        }
    }
    Err(format!("no Protomaps daily build in the last week answered ({last}); pass --tiles-url or --date"))
}

/// Where downloads are kept: `--cache`, else the platform's cache folder.
pub fn cache_dir(explicit: Option<&str>) -> Result<PathBuf, String> {
    if let Some(c) = explicit {
        return Ok(c.into());
    }
    let env = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    let base = if cfg!(windows) {
        env("LOCALAPPDATA")
    } else if cfg!(target_os = "macos") {
        env("HOME").map(|h| h.join("Library/Caches"))
    } else {
        env("XDG_CACHE_HOME").or_else(|| env("HOME").map(|h| h.join(".cache")))
    };
    base.map(|b| b.join("oneauto-mappack")).ok_or_else(|| "no cache folder found; pass --cache DIR".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    struct Only(String, Vec<u8>);
    impl Http for Only {
        fn get_range(&self, url: &str, _: u64, len: u64) -> Result<Vec<u8>, String> {
            if url == self.0 { Ok(self.1[..len as usize].to_vec()) } else { Err("HTTP 404".into()) }
        }
        fn download(&self, _: &str, _: &Path) -> Result<(), String> {
            Err("no".into())
        }
    }

    #[test]
    fn dates() {
        assert_eq!(yyyymmdd(0), "19700101");
        assert_eq!(yyyymmdd(20_453), "20251231");
        assert_eq!(yyyymmdd(11_016), "20000229");
        assert_eq!(yyyymmdd(-1), "19691231");
    }

    #[test]
    fn newest_answering_build_is_chosen() {
        let hdr = Header { max_zoom: 15, internal: 2, ..Header::default() }.to_bytes().to_vec();
        let today = 20_453; // 2025-12-31: yesterday 20251230, three days back 20251228
        let http = Only(format!("{BUILD_URL}/20251228.pmtiles"), hdr);
        assert_eq!(latest_build(&http, today).unwrap(), format!("{BUILD_URL}/20251228.pmtiles"));
        let none = Only("x".into(), vec![0; 200]);
        assert!(latest_build(&none, today).unwrap_err().contains("--tiles-url"));
    }
}
