// SPDX-License-Identifier: GPL-3.0-or-later
//! Staging a download on the media partition (design 4a) against a fake p4: a directory that is writable only while the
//! window is open, with the other files of the partition (the music) watched for any change. Power cuts are simulated
//! by stopping the download after every k bytes (a panic in the fetch: no code of the download runs after it, except
//! the window guard, whose effect the fake's reboot repeats anyway).

use std::cell::Cell;
use std::io::{self, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use oneauto_update::download::{DlError, Fetch, FetchError, Want};
use oneauto_update::format::sha256;
use oneauto_update::staging::{Media, Staged, stage};

struct Fake {
    root: PathBuf,
    rw: Cell<bool>,
    opens: Cell<u32>,
    closes: Cell<u32>,
    fail_open: bool,
}

impl Fake {
    fn new(name: &str) -> Fake {
        let root = std::env::temp_dir().join(format!("oneauto-stage-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("Music")).unwrap();
        std::fs::write(root.join("Music/a.flac"), [1u8; 5000]).unwrap();
        Fake { root, rw: Cell::new(false), opens: Cell::new(0), closes: Cell::new(0), fail_open: false }
    }
    fn dir(&self) -> PathBuf {
        self.root.join("oneauto-update")
    }
    fn music(&self) -> Vec<u8> {
        std::fs::read(self.root.join("Music/a.flac")).unwrap()
    }
    /// The next boot: p4 is mounted read-only.
    fn reboot(&self) {
        self.rw.set(false);
    }
}

impl Media for Fake {
    fn open(&self) -> io::Result<PathBuf> {
        if self.fail_open {
            return Err(io::Error::other("no helper"));
        }
        self.opens.set(self.opens.get() + 1);
        self.rw.set(true);
        std::fs::create_dir_all(self.dir())?;
        Ok(self.dir())
    }
    fn close(&self) -> io::Result<()> {
        self.closes.set(self.closes.get() + 1);
        self.rw.set(false);
        Ok(())
    }
}

/// Serves `body`; `cut` stops it after that many bytes by panicking while the window is open.
struct Mem<'a> {
    body: Vec<u8>,
    cut: Option<usize>,
    media: &'a Fake,
    saw_rw: Cell<bool>,
}

impl Fetch for Mem<'_> {
    fn reachable(&self) -> bool {
        true
    }
    fn get(&self, _: &str, from: u64, limit: u64, out: &mut dyn Write) -> Result<u64, FetchError> {
        let b = &self.body[from as usize..];
        let b = &b[..b.len().min(limit as usize)];
        if let Some(k) = self.cut {
            let k = k.saturating_sub(from as usize).min(b.len());
            out.write_all(&b[..k]).map_err(|e| FetchError::Network(e.to_string()))?;
            if k < b.len() {
                self.saw_rw.set(self.media.rw.get());
                panic!("power cut");
            }
        }
        out.write_all(b).map_err(|e| FetchError::Network(e.to_string()))?;
        Ok(b.len() as u64)
    }
}

fn body(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i * 13 + i / 97) as u8).collect()
}

fn go(f: &Mem, m: &Fake, data: &Path, data_free: u64, media: bool) -> Result<Staged, DlError> {
    let w = Want { url: "x".into(), size: f.body.len() as u64, sha256: sha256(&f.body) };
    let free = move || Ok(data_free);
    let mfree = |_: &Path| Ok(64u64 << 20);
    stage(f, &w, data, &free, media.then_some((m as &dyn Media, &mfree as &dyn Fn(&Path) -> io::Result<u64>)), &mut |_, _| {}, &AtomicBool::new(false), &mut |_| {})
}

fn data_dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("oneauto-stage-data-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn data_partition_stays_the_default() {
    let (m, d) = (Fake::new("default"), data_dir("default"));
    let f = Mem { body: body(60_000), cut: None, media: &m, saw_rw: Cell::new(false) };
    let r = go(&f, &m, &d, 1 << 30, true).unwrap();
    assert!(matches!(r, Staged::Data(_)));
    assert_eq!(m.opens.get(), 0, "p4 is never made writable when p5 has room");
}

#[test]
fn media_only_when_data_is_short_and_always_closed_and_verified() {
    let (m, d) = (Fake::new("media"), data_dir("media"));
    let f = Mem { body: body(60_000), cut: None, media: &m, saw_rw: Cell::new(false) };
    let r = go(&f, &m, &d, 1 << 20, true).unwrap();
    let Staged::Media(p) = r else { panic!("expected media") };
    assert_eq!(std::fs::read(&p).unwrap(), f.body);
    assert!(!m.rw.get());
    assert_eq!((m.opens.get(), m.closes.get()), (1, 1));
    assert_eq!(m.music(), vec![1u8; 5000]);
}

#[test]
fn without_the_option_a_short_data_partition_is_just_no_room() {
    let (m, d) = (Fake::new("off"), data_dir("off"));
    let f = Mem { body: body(1000), cut: None, media: &m, saw_rw: Cell::new(false) };
    assert!(matches!(go(&f, &m, &d, 1 << 20, false), Err(DlError::NoRoom { .. })));
    assert_eq!(m.opens.get(), 0);
}

#[test]
fn a_missing_helper_is_a_plain_error_and_nothing_stays_open() {
    let mut m = Fake::new("nohelper");
    m.fail_open = true;
    let d = data_dir("nohelper");
    let f = Mem { body: body(1000), cut: None, media: &m, saw_rw: Cell::new(false) };
    assert!(matches!(go(&f, &m, &d, 1 << 20, true), Err(DlError::Io(_))));
    assert!(!m.rw.get());
}

#[test]
fn a_wrong_hash_never_leaves_the_final_file_and_closes_the_window() {
    let (m, d) = (Fake::new("hash"), data_dir("hash"));
    let f = Mem { body: body(5000), cut: None, media: &m, saw_rw: Cell::new(false) };
    let mut w = Want { url: "x".into(), size: 5000, sha256: sha256(&f.body) };
    w.sha256[0] ^= 1;
    let free = || Ok(1u64 << 20);
    let mfree = |_: &Path| Ok(64u64 << 20);
    let r = stage(&f, &w, &d, &free, Some((&m, &mfree)), &mut |_, _| {}, &AtomicBool::new(false), &mut |_| {});
    assert!(matches!(r, Err(DlError::Hash)));
    assert!(!m.dir().join("oneauto.oaupd").exists());
    assert!(!m.rw.get());
}

/// A power cut after each 1/16th of the body: the partition is read-only on the next boot, the music is untouched, the
/// final name never exists half-written, and the retry resumes and completes.
#[test]
fn power_cut_at_every_point_in_the_window() {
    let total = 64_000;
    for step in 1..16 {
        let (m, d) = (Fake::new(&format!("cut{step}")), data_dir(&format!("cut{step}")));
        let f = Mem { body: body(total), cut: Some(total * step / 16), media: &m, saw_rw: Cell::new(false) };
        let r = catch_unwind(AssertUnwindSafe(|| go(&f, &m, &d, 1 << 20, true)));
        assert!(r.is_err(), "the cut happened");
        assert!(f.saw_rw.get(), "the cut was inside the window");
        m.reboot();
        assert!(!m.dir().join("oneauto.oaupd").exists(), "no final file after a cut (step {step})");
        assert_eq!(m.music(), vec![1u8; 5000], "music untouched (step {step})");
        let again = Mem { body: body(total), cut: None, media: &m, saw_rw: Cell::new(false) };
        let Staged::Media(p) = go(&again, &m, &d, 1 << 20, true).unwrap() else { panic!() };
        assert_eq!(std::fs::read(p).unwrap(), body(total), "resumed to the same bytes (step {step})");
        assert!(!m.rw.get());
    }
}
