// SPDX-License-Identifier: GPL-3.0-or-later
//! Settings › Connections › Maps (load tier 3: nothing here runs until the page is first opened): the map packs the
//! navigation helper finds, one row each, the Check files action (every usable pack's files hashed against its manifest,
//! one pack after the other, with progress), free space on the volumes the packs are on, and the attribution.

use std::path::Path;

use oneauto_navd::client::{CheckReport, ErrKind, NavError, PackInfo, Pending, Progress};

use crate::nav::{self, Nav};

/// Where the volumes are mounted (free space is asked of each volume that holds a pack).
const MEDIA: &str = "/run/media";

pub struct Page {
    nav: Nav,
    media: std::path::PathBuf,
    asking: Option<Pending<Vec<PackInfo>>>,
    packs: Vec<PackInfo>,
    listed: Option<NavError>,
    /// The check: the packs still to do, the one running, what was found so far.
    queue: Vec<String>,
    running: Option<(String, Pending<CheckReport>)>,
    found: Vec<String>,
    checked: usize,
    progress: Option<Progress>,
    /// The check ran (the line is its result, not the hint).
    ran: bool,
    dirty: bool,
}

fn size(b: u64) -> String {
    if b >= 1 << 30 { format!("{:.1} GB", b as f64 / 1e9) } else { format!("{} MB", (b + (1 << 19)) >> 20) }
}

fn volume_name(v: &str) -> String {
    if v == "internal" { "Internal storage".into() } else { format!("USB drive {}", v.trim_start_matches("usb-")) }
}

impl Page {
    pub fn real() -> Page {
        Page::with(nav::real(), MEDIA.into())
    }

    pub fn with(nav: Nav, media: std::path::PathBuf) -> Page {
        Page { nav, media, asking: None, packs: Vec::new(), listed: None, queue: Vec::new(), running: None, found: Vec::new(), checked: 0, progress: None, ran: false, dirty: true }
    }

    /// The page shown: the packs listed again (a drive plugged in since).
    pub fn open(&mut self) {
        if self.running.is_none() {
            self.asking = Some(self.nav.packs());
        }
        self.dirty = true;
    }

    /// Check files: each usable pack in turn.
    pub fn check(&mut self) {
        if self.running.is_some() || !self.queue.is_empty() {
            return;
        }
        self.queue = self.packs.iter().filter(|p| p.unusable.is_none()).map(|p| p.id.clone()).rev().collect();
        (self.found, self.checked, self.ran) = (Vec::new(), 0, true);
        self.dirty = true;
        if self.queue.is_empty() {
            self.ran = false;
        }
    }

    /// Takes in what came: true when the page's text changed.
    pub fn poll(&mut self) -> bool {
        if let Some(a) = self.asking.as_mut()
            && let Some(r) = a.try_get()
        {
            self.asking = None;
            match r {
                Ok(p) => (self.packs, self.listed) = (p, None),
                Err(e) => (self.packs, self.listed) = (Vec::new(), Some(e)),
            }
            self.dirty = true;
        }
        if self.running.is_none()
            && let Some(id) = self.queue.pop()
        {
            self.running = Some((id.clone(), self.nav.check(&id)));
            self.dirty = true;
        }
        if let Some((id, job)) = self.running.as_mut() {
            self.progress = job.progress();
            let before = self.progress.clone();
            match job.try_get() {
                Some(r) => {
                    let id = id.clone();
                    match r {
                        Ok(rep) if rep.ok() => {}
                        Ok(rep) => self.found.extend(rep.files.iter().filter_map(|f| f.1.as_ref().map(|why| format!("{id}: {} {why}", f.0)))),
                        Err(e) => self.found.push(format!("{id}: {}", e.msg)),
                    }
                    self.checked += 1;
                    (self.running, self.progress) = (None, None);
                    self.dirty = true;
                }
                None => self.dirty |= before.is_some(),
            }
        }
        std::mem::take(&mut self.dirty)
    }

    /// One row a pack: its name and the facts.
    pub fn rows(&self) -> Vec<(String, String)> {
        self.packs
            .iter()
            .map(|p| {
                let mut f = vec![size(p.size)];
                if let Some([w, s, e, n]) = p.bbox {
                    f.push(format!("{:.2}°..{:.2}°E, {:.2}°..{:.2}°N", w, e, s, n));
                } else {
                    f.push("covers everywhere".into());
                }
                if !p.created.is_empty() {
                    f.push(p.created.clone());
                }
                f.push(volume_name(&p.volume));
                f.push(format!("{}{}", if p.has_route { "routes" } else { "no routes" }, if p.has_search { ", search" } else { ", no search" }));
                f.push(match &p.unusable {
                    None => "usable".into(),
                    Some(why) => format!("NOT usable: {why}"),
                });
                (p.name.clone(), f.join(" · "))
            })
            .collect()
    }

    /// The check's state: the hint, the progress, or the result.
    pub fn check_text(&self) -> String {
        if let Some(e) = &self.listed {
            return if e.kind == ErrKind::Unavailable { "The map helper did not answer. It starts when it is first needed: try again.".into() } else { e.msg.clone() };
        }
        if let Some((id, job)) = &self.running {
            let _ = job;
            return match &self.progress {
                Some(p) if p.total > 0 => format!("Checking {id}: {} {} %", p.file, (p.done.min(p.total) * 100 / p.total)),
                _ => format!("Checking {id} ..."),
            };
        }
        if !self.queue.is_empty() {
            return "Checking ...".into();
        }
        if !self.ran {
            return "Check files reads every file of each pack and compares it with its checksum: it takes a minute for a large pack, and the map keeps working meanwhile.".into();
        }
        if self.found.is_empty() {
            format!("Checked {} pack{}: every file is sound.", self.checked, if self.checked == 1 { "" } else { "s" })
        } else {
            format!("Checked {} pack{}. Problems: {}", self.checked, if self.checked == 1 { "" } else { "s" }, self.found.join("; "))
        }
    }

    /// Free space of each volume that holds a pack, and the attribution of the packs in use.
    pub fn note(&self) -> String {
        let mut vols: Vec<&str> = self.packs.iter().map(|p| p.volume.as_str()).filter(|v| !v.is_empty()).collect();
        vols.sort_unstable();
        vols.dedup();
        let mut lines: Vec<String> = vols.iter().filter_map(|v| free(&self.media.join(v)).map(|f| format!("{}: {f}", volume_name(v)))).collect();
        let mut credits: Vec<&str> = self.packs.iter().filter(|p| p.unusable.is_none()).map(|p| p.attribution.as_str()).filter(|a| !a.is_empty()).collect();
        credits.sort_unstable();
        credits.dedup();
        lines.extend(credits.iter().map(|c| c.to_string()));
        lines.join("\n")
    }
}

/// "12.3 GB free of 30.0 GB" for the volume mounted at `at`.
fn free(at: &Path) -> Option<String> {
    let s = rustix::fs::statvfs(at).ok()?;
    let (total, free) = (s.f_blocks * s.f_frsize, s.f_bavail * s.f_frsize);
    Some(format!("{} free of {}", size(free), size(total)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn until(p: &mut Page, mut f: impl FnMut(&Page) -> bool) {
        let end = Instant::now() + Duration::from_secs(5);
        while !f(p) {
            p.poll();
            assert!(Instant::now() < end, "timed out: {}", p.check_text());
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn the_page_lists_packs_and_checks_them_one_after_the_other() {
        let mut p = Page::with(Nav::demo(), std::env::temp_dir());
        p.open();
        until(&mut p, |p| !p.packs.is_empty());
        let rows = p.rows();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, "Demo city");
        assert!(rows[0].1.contains("usable") && rows[0].1.contains("routes, search") && rows[0].1.contains("12 MB"), "{}", rows[0].1);
        assert!(p.note().contains("OpenStreetMap"));
        assert!(p.check_text().starts_with("Check files reads"));
        p.check();
        until(&mut p, |p| p.running.is_none() && p.queue.is_empty() && p.checked == 1);
        assert_eq!(p.check_text(), "Checked 1 pack: every file is sound.");
    }

    #[test]
    fn an_unusable_pack_says_why_and_a_missing_helper_is_said() {
        let mut p = Page::with(Nav::demo(), std::env::temp_dir());
        p.packs = vec![PackInfo {
            id: "bad".into(),
            name: "Bad".into(),
            volume: "usb-1234".into(),
            attribution: String::new(),
            created: String::new(),
            bbox: None,
            vector: true,
            min_zoom: 0,
            max_zoom: 1,
            loose: true,
            has_route: false,
            has_search: false,
            size: 5 << 30,
            unusable: Some("manifest format 2 is not supported".into()),
        }];
        let r = p.rows();
        assert!(r[0].1.contains("NOT usable: manifest format 2") && r[0].1.contains("USB drive 1234") && r[0].1.contains("5.4 GB"), "{}", r[0].1);
        p.check();
        assert!(p.queue.is_empty() && p.check_text().starts_with("Check files reads"), "nothing usable to check");
        p.listed = Some(NavError::new(ErrKind::Unavailable, "x"));
        assert!(p.check_text().contains("did not answer"));
    }
}
