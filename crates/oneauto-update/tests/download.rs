// SPDX-License-Identifier: GPL-3.0-or-later
//! The download (docs/design/ota-design.md §4 step 2) against a local HTTP server that cuts connections, redirects, ignores
//! ranges and refuses, through the `Fetch` seam: resume, free space, backoff, definite refusals, the final hash; and
//! the index check. The test client below is plain HTTP; the unit's is the `net` branch's HTTPS fetch (seam(net)).

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{SEED, release};
use oneauto_update::download::{DlError, Fetch, FetchError, FileFetch, Want, check_index, download};
use oneauto_update::format::{Kind, public_key, sha256};
use oneauto_update::index::{Index, make};

/// How the server misbehaves.
#[derive(Default)]
struct Tricks {
    /// Close the connection after this many body bytes, on the first `cuts` requests.
    cut_after: usize,
    cuts: AtomicUsize,
    /// Answer 200 with the whole body to a range request.
    ignore_range: bool,
    /// Answer every request with this status.
    status: Option<u16>,
    /// Requests seen, with their Range header.
    seen: Mutex<Vec<(String, Option<u64>)>>,
}

/// Serves `files` (path -> bytes) on 127.0.0.1; `/latest/NAME` redirects to `/v1/NAME`, which redirects again to
/// `/assets/NAME`, as GitHub's latest-release alias does.
fn serve(files: Vec<(&'static str, Vec<u8>)>, tricks: Arc<Tricks>) -> String {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            let (files, t) = (files.clone(), tricks.clone());
            std::thread::spawn(move || answer(s, &files, &t));
        }
    });
    base
}

fn answer(mut s: TcpStream, files: &[(&str, Vec<u8>)], t: &Tricks) {
    let mut r = BufReader::new(s.try_clone().unwrap());
    let mut line = String::new();
    r.read_line(&mut line).unwrap();
    let path = line.split(' ').nth(1).unwrap_or("/").to_string();
    let mut from = None;
    loop {
        let mut h = String::new();
        if r.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
            break;
        }
        if let Some(v) = h.to_ascii_lowercase().strip_prefix("range: bytes=") {
            from = v.trim().trim_end_matches('-').parse().ok();
        }
    }
    t.seen.lock().unwrap().push((path.clone(), from));
    if let Some(code) = t.status {
        let _ = write!(s, "HTTP/1.1 {code} Nope\r\nContent-Length: 0\r\n\r\n");
        return;
    }
    if let Some(name) = path.strip_prefix("/latest/") {
        let _ = write!(s, "HTTP/1.1 302 Found\r\nLocation: /v1/{name}\r\nContent-Length: 0\r\n\r\n");
        return;
    }
    if let Some(name) = path.strip_prefix("/v1/") {
        let _ = write!(s, "HTTP/1.1 302 Found\r\nLocation: /assets/{name}?sig=x\r\nContent-Length: 0\r\n\r\n");
        return;
    }
    let name = path.trim_start_matches("/assets/").split('?').next().unwrap();
    let Some((_, body)) = files.iter().find(|(n, _)| *n == name) else {
        let _ = write!(s, "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
        return;
    };
    let from = from.filter(|_| !t.ignore_range).unwrap_or(0) as usize;
    let part = &body[from.min(body.len())..];
    let head = if from > 0 {
        format!("HTTP/1.1 206 Partial\r\nContent-Range: bytes {from}-{}/{}\r\nContent-Length: {}\r\n\r\n", body.len() - 1, body.len(), part.len())
    } else {
        format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", part.len())
    };
    let _ = s.write_all(head.as_bytes());
    let cut = t.cuts.load(SeqCst) > 0 && t.cut_after < part.len();
    if cut {
        t.cuts.fetch_sub(1, SeqCst);
        let _ = s.write_all(&part[..t.cut_after]);
    } else {
        let _ = s.write_all(part);
    }
}

/// A plain HTTP/1.1 client with the seam's contract: redirects (at most 5), Range from `from`, at most `limit` bytes.
struct Http;

impl Fetch for Http {
    fn reachable(&self) -> bool {
        true
    }

    fn get(&self, url: &str, from: u64, limit: u64, out: &mut dyn Write) -> Result<u64, FetchError> {
        let mut url = url.to_string();
        for _ in 0..6 {
            let rest = url.strip_prefix("http://").ok_or_else(|| FetchError::Refused("not http".into()))?;
            let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
            let mut s = TcpStream::connect(host).map_err(|e| FetchError::Network(e.to_string()))?;
            let range = if from > 0 { format!("Range: bytes={from}-\r\n") } else { String::new() };
            write!(s, "GET {path} HTTP/1.1\r\nHost: {host}\r\n{range}Connection: close\r\n\r\n").unwrap();
            let mut r = BufReader::new(s);
            let mut status = String::new();
            r.read_line(&mut status).map_err(|e| FetchError::Network(e.to_string()))?;
            let code: u16 = status.split(' ').nth(1).and_then(|c| c.parse().ok()).ok_or(FetchError::Network("no status".into()))?;
            let (mut len, mut loc) = (None, None);
            loop {
                let mut h = String::new();
                r.read_line(&mut h).map_err(|e| FetchError::Network(e.to_string()))?;
                if h == "\r\n" || h.is_empty() {
                    break;
                }
                let l = h.to_ascii_lowercase();
                if let Some(v) = l.strip_prefix("content-length: ") {
                    len = v.trim().parse::<u64>().ok();
                }
                if l.starts_with("location: ") {
                    loc = Some(h[10..].trim().to_string());
                }
            }
            match code {
                302 => {
                    url = format!("http://{host}{}", loc.unwrap());
                    continue;
                }
                200 if from > 0 => return Err(FetchError::Refused("the server ignored the range".into())),
                200 | 206 => {}
                c => return Err(FetchError::Refused(format!("HTTP {c}"))),
            }
            let want = len.unwrap_or(0).min(limit);
            let n = std::io::copy(&mut r.take(want), out).map_err(|e| FetchError::Network(e.to_string()))?;
            return if n < len.unwrap_or(0).min(limit) { Err(FetchError::Network(format!("cut after {n} bytes"))) } else { Ok(n) };
        }
        Err(FetchError::Refused("too many redirects".into()))
    }
}

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("oneauto-dl-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn payload(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i * 7 + i / 251) as u8).collect()
}

fn want(base: &str, body: &[u8]) -> Want {
    Want { url: format!("{base}/latest/b.oaupd"), size: body.len() as u64, sha256: sha256(body) }
}

fn plenty() -> std::io::Result<u64> {
    Ok(1 << 30)
}

fn run(w: &Want, d: &Path, free: fn() -> std::io::Result<u64>) -> (Result<PathBuf, DlError>, Vec<Duration>) {
    let mut sleeps = Vec::new();
    let r = download(&Http, w, d, free, &mut |_, _| {}, &AtomicBool::new(false), &mut |t| sleeps.push(t));
    (r, sleeps)
}

#[test]
fn a_download_through_two_redirects_resumes_after_cuts_with_backoff() {
    let body = payload(300_000);
    let t = Arc::new(Tricks { cut_after: 70_000, cuts: AtomicUsize::new(3), ..Tricks::default() });
    let base = serve(vec![("b.oaupd", body.clone())], t.clone());
    let d = dir("resume");
    let w = want(&base, &body);
    let (r, sleeps) = run(&w, &d, plenty);
    let path = r.unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), body);
    assert_eq!(sleeps, [2, 4, 8].map(Duration::from_secs), "a backoff after each cut");
    // Each attempt starts again at the stable URL (GitHub's signed asset URLs expire) and asks for what is missing.
    let asked: Vec<Option<u64>> = t.seen.lock().unwrap().iter().filter(|(p, _)| p.starts_with("/latest/")).map(|s| s.1).collect();
    assert_eq!(asked, [None, Some(70_000), Some(140_000), Some(210_000)]);
    // Done already: a second call fetches nothing.
    let n = t.seen.lock().unwrap().len();
    assert_eq!(run(&w, &d, plenty).0.unwrap(), path);
    assert_eq!(t.seen.lock().unwrap().len(), n);
}

#[test]
fn a_power_cut_keeps_the_part_and_the_next_start_resumes_it() {
    let body = payload(200_000);
    let d = dir("powercut");
    let w = Want { url: "http://127.0.0.1:9/never".into(), size: body.len() as u64, sha256: sha256(&body) };
    // What a power cut leaves: the part (journaled ext4 keeps what was synced) and the note of what it is.
    std::fs::write(d.join("oneauto.oaupd.part"), &body[..120_000]).unwrap();
    let t = Arc::new(Tricks::default());
    let base = serve(vec![("b.oaupd", body.clone())], t.clone());
    let w2 = Want { url: format!("{base}/latest/b.oaupd"), ..w.clone() };
    // A part with no note is not trusted: it starts again.
    assert!(run(&w2, &d, plenty).0.is_ok());
    assert_eq!(t.seen.lock().unwrap()[0].1, None);
    // With the note, the next download of the same bundle resumes where the part ends.
    std::fs::remove_file(d.join("oneauto.oaupd")).unwrap();
    std::fs::write(d.join("oneauto.oaupd.part"), &body[..120_000]).unwrap();
    t.seen.lock().unwrap().clear();
    assert!(run(&w2, &d, plenty).0.is_ok());
    assert_eq!(t.seen.lock().unwrap()[0].1, Some(120_000));
}

#[test]
fn another_bundle_starts_afresh_and_a_bad_hash_is_thrown_away() {
    let (a, b) = (payload(50_000), payload(60_000).iter().map(|x| x ^ 0x5a).collect::<Vec<u8>>());
    let t = Arc::new(Tricks { cut_after: 20_000, cuts: AtomicUsize::new(1), ..Tricks::default() });
    let base = serve(vec![("b.oaupd", a.clone()), ("c.oaupd", b.clone())], t.clone());
    let d = dir("fresh");
    // Stopped (the maintainer's Stop, or the page closed): nothing fetched.
    let wa = want(&base, &a);
    let r = download(&Http, &wa, &d, plenty, &mut |_, _| {}, &AtomicBool::new(true), &mut |_| {});
    assert_eq!(r, Err(DlError::Cancelled));
    let wb = Want { url: format!("{base}/latest/c.oaupd"), size: b.len() as u64, sha256: sha256(&b) };
    assert_eq!(std::fs::read(run(&wb, &d, plenty).0.unwrap()).unwrap(), b);
    // An index whose hash doesn't match what the server sends: refused, nothing kept.
    let wrong = Want { sha256: [0; 32], ..want(&base, &a) };
    assert_eq!(run(&wrong, &d, plenty).0, Err(DlError::Hash));
    assert!(!d.join("oneauto.oaupd").exists() && !d.join("oneauto.oaupd.part").exists());
}

#[test]
fn a_refusal_ends_at_once_and_a_server_ignoring_ranges_restarts_once() {
    let body = payload(40_000);
    let d = dir("refuse");
    let t = Arc::new(Tricks { status: Some(404), ..Tricks::default() });
    let base = serve(vec![("b.oaupd", body.clone())], t.clone());
    let (r, sleeps) = run(&want(&base, &body), &d, plenty);
    assert!(matches!(r, Err(DlError::Refused(ref w)) if w.contains("404")), "{r:?}");
    assert!(sleeps.is_empty(), "no retry after a definite refusal");
    assert_eq!(t.seen.lock().unwrap().len(), 1);

    let d = dir("norange");
    let t = Arc::new(Tricks { ignore_range: true, cut_after: 10_000, cuts: AtomicUsize::new(1), ..Tricks::default() });
    let base = serve(vec![("b.oaupd", body.clone())], t.clone());
    assert_eq!(std::fs::read(run(&want(&base, &body), &d, plenty).0.unwrap()).unwrap(), body);
}

#[test]
fn no_room_is_said_before_anything_is_fetched_and_retries_are_bounded() {
    let body = payload(40_000);
    let t = Arc::new(Tricks::default());
    let base = serve(vec![("b.oaupd", body.clone())], t.clone());
    let d = dir("room");
    let (r, _) = run(&want(&base, &body), &d, || Ok(16 << 20));
    assert_eq!(r, Err(DlError::NoRoom { need: 40_000 + (16 << 20), free: 16 << 20 }));
    assert!(t.seen.lock().unwrap().is_empty());
    // A server that cuts every time: eight tries, each after a longer wait, capped at 60 s.
    let t = Arc::new(Tricks { cut_after: 1000, cuts: AtomicUsize::new(1000), ..Tricks::default() });
    let base = serve(vec![("b.oaupd", body.clone())], t.clone());
    let (r, sleeps) = run(&want(&base, &body), &dir("bounded"), plenty);
    assert!(matches!(r, Err(DlError::Network(_))), "{r:?}");
    assert_eq!(sleeps, [2, 4, 8, 16, 32, 60, 60].map(Duration::from_secs));
}

#[test]
fn a_stale_bundle_is_removed_when_the_room_is_short() {
    let body = payload(40_000);
    let base = serve(vec![("b.oaupd", body.clone())], Arc::new(Tricks::default()));
    let d = dir("stale");
    let (stale, keep) = (d.join("update.oaupd"), d.join("notes.txt"));
    std::fs::write(&stale, b"an older bundle copied in by hand").unwrap();
    std::fs::write(&keep, b"not a bundle").unwrap();
    // Room for the download only once the stale bundle is gone.
    let free = || Ok(if stale.exists() { 16 << 20 } else { 17 << 20 });
    let r = download(&Http, &want(&base, &body), &d, free, &mut |_, _| {}, &AtomicBool::new(false), &mut |_| {});
    assert_eq!(std::fs::read(r.unwrap()).unwrap(), body);
    assert!(!stale.exists() && keep.exists());
}

#[test]
fn the_index_check_and_what_it_says_when_nothing_is_published() {
    let i = Index {
        release: release("0.10.0", Kind::Car, "0.9.0"),
        size: 10,
        sha256: [1; 32],
        url: "https://github.com/o/r/releases/download/v0.10.0/x.oaupd".into(),
        notes: vec!["New".into()],
    };
    let t = Arc::new(Tricks::default());
    let base = serve(vec![("oneauto-car.idx", make(&i, &SEED).unwrap()), ("junk.idx", vec![b'x'; 9000])], t);
    let keys = [public_key(&SEED)];
    assert_eq!(check_index(&Http, &format!("{base}/latest/oneauto-car.idx"), &keys), Ok(i));
    // A private repository answers 404 to a request without a token: "not published yet".
    let e = check_index(&Http, &format!("{base}/latest/missing.idx"), &keys).unwrap_err();
    assert!(e.to_string().contains("aren't published yet"), "{e}");
    let e = check_index(&Http, &format!("{base}/latest/junk.idx"), &keys).unwrap_err();
    assert!(e.to_string().contains("signed OneAuto index"), "{e}");
    let e = check_index(&Http, "http://127.0.0.1:9/x.idx", &keys).unwrap_err();
    assert!(e.to_string().contains("couldn't reach"), "{e}");
}

#[test]
fn the_file_source_reads_from_an_offset() {
    let d = dir("file");
    let body = payload(5000);
    std::fs::write(d.join("x.oaupd"), &body).unwrap();
    let mut out = Vec::new();
    let url = format!("file://{}", d.join("x.oaupd").display());
    assert_eq!(FileFetch.get(&url, 1000, 1 << 20, &mut out), Ok(4000));
    assert_eq!(out, &body[1000..]);
    assert!(matches!(FileFetch.get("file:///no/such", 0, 10, &mut out), Err(FetchError::Refused(_))));
    assert!(matches!(FileFetch.get("https://x", 0, 10, &mut out), Err(FetchError::Refused(_))));
    let w = Want { url, size: body.len() as u64, sha256: sha256(&body) };
    let r = download(&FileFetch, &w, &dir("file2"), plenty, &mut |_, _| {}, &AtomicBool::new(false), &mut |_| {});
    assert_eq!(std::fs::read(r.unwrap()).unwrap(), body);
}
