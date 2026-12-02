// SPDX-License-Identifier: GPL-3.0-or-later
//! The map reader as root starts it: the real `oneauto-maps` process, its limits and filters on, read through the
//! protocol and through OneAuto's tile store: a map file read back; crafted files (random bytes, cut short, bytes
//! flipped, decompression bombs) each ending in a reason, the process alive and its memory bounded; killed
//! mid-request, a new one started and the tiles served again; and what a tile costs (an ignored bench). Linux only,
//! as the process is.
#![cfg(target_os = "linux")]

use std::io::{self, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oneauto_mapread::fixture;
use oneauto_maps::proto::{self, Reply};
use oneauto_maps::tiles::{BUDGET, Connect, TILE_BYTES, Tiles};

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("oneauto-mapproc-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join("media/usb-1/maps")).unwrap();
    d
}

/// The process, on a socket of its own in `d`, reading `d/media`; killed when dropped.
struct Reader {
    child: Child,
    sock: PathBuf,
}

impl Reader {
    fn start(d: &Path) -> Reader {
        let sock = d.join("sock");
        let child = Command::new(env!("CARGO_BIN_EXE_oneauto-maps")).arg(&sock).arg(d.join("media")).spawn().unwrap();
        let r = Reader { child, sock };
        for _ in 0..500 {
            if UnixStream::connect(&r.sock).is_ok() {
                return r;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        panic!("the reader never listened");
    }

    fn link(&self) -> UnixStream {
        let s = UnixStream::connect(&self.sock).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        s
    }

    fn status(&self, key: &str) -> String {
        let s = std::fs::read_to_string(format!("/proc/{}/status", self.child.id())).unwrap();
        s.lines().find_map(|l| l.strip_prefix(key)).unwrap_or_default().trim().to_string()
    }

    fn alive(&mut self) -> bool {
        self.child.try_wait().unwrap().is_none()
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn ask(s: &mut UnixStream, line: &str) -> io::Result<Reply> {
    s.write_all(format!("{line}\n").as_bytes())?;
    proto::read(s)
}

fn map(d: &Path, name: &str) -> String {
    d.join("media/usb-1/maps").join(name).to_string_lossy().into_owned()
}

/// Its limits and filters are on before it reads anything; a map file reads back, tile for tile.
#[test]
fn the_process_reads_a_map_with_its_limits_on() {
    let d = dir("reads");
    let tiles = fixture::png_tiles(0..=2);
    std::fs::write(map(&d, "a.pmtiles"), fixture::pmtiles(&tiles, 2, true, "© OpenStreetMap contributors")).unwrap();
    let r = Reader::start(&d);
    assert_eq!((r.status("Seccomp:"), r.status("NoNewPrivs:")), ("2".into(), "1".into()), "the filters are on");
    let limits = std::fs::read_to_string(format!("/proc/{}/limits", r.child.id())).unwrap();
    assert!(limits.lines().any(|l| l.starts_with("Max address space") && l.contains("268435456")), "{limits}");
    assert!(limits.lines().any(|l| l.starts_with("Max file size") && l.split_whitespace().nth(3) == Some("0")), "{limits}");
    let mut s = r.link();
    assert!(matches!(ask(&mut s, &format!("open {}", map(&d, "a.pmtiles"))).unwrap(), Reply::File(i) if i.max_zoom == 2));
    for (z, x, y, _) in &tiles {
        assert_eq!(ask(&mut s, &format!("tile {z} {x} {y}")).unwrap(), Reply::Tile(Arc::new(oneauto_maps::synth::tile(*z, *x, *y))));
    }
    assert_eq!(ask(&mut s, "tile 3 0 0").unwrap(), Reply::Absent);
    assert!(matches!(ask(&mut s, "open /etc/passwd").unwrap(), Reply::Refused(_)));
}

fn rnd(seed: &mut u64) -> u64 {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 7;
    *seed ^= *seed << 17;
    *seed
}

/// Crafted files against the process: random bytes, a real archive cut short and with bytes flipped, a directory,
/// leaf and tile that inflate past their caps, a directory of too many entries, an image that says it is huge. Each
/// open or tile is answered (read, refused or closed with a reason); the process never stops and its memory stays
/// bounded.
#[test]
fn crafted_files_end_in_a_reason_never_a_crash_or_a_growth() {
    let d = dir("crafted");
    let good = fixture::pmtiles(&fixture::png_tiles(0..=1), 2, true, "x");
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut files: Vec<Vec<u8>> = (0..good.len()).step_by(13).map(|n| good[..n].to_vec()).collect();
    for _ in 0..150 {
        let mut b = good.clone();
        for _ in 0..1 + rnd(&mut seed) % 8 {
            let i = (rnd(&mut seed) as usize) % b.len();
            b[i] = rnd(&mut seed) as u8;
        }
        files.push(b);
        let mut junk = b"PMTiles\x03".to_vec();
        junk.extend((0..rnd(&mut seed) % 600).map(|_| rnd(&mut seed) as u8));
        files.push(junk);
    }
    let bomb = fixture::gzip(&vec![0u8; 32 << 20]);
    let one = |len: usize, run: u64| fixture::gzip(&fixture::dir(&[(0, 0, len as u64, run)]));
    files.push(fixture::archive([&bomb, b"", b"", b""], [2, 1, 2], (0, 0), 1));
    files.push(fixture::archive([&one(bomb.len(), 0), b"", &bomb, b"x"], [2, 1, 2], (0, 0), 1));
    files.push(fixture::archive([&one(bomb.len(), 1), b"", b"", &bomb], [2, 2, 2], (0, 0), 1));
    let mut many = Vec::new();
    fixture::varint(&mut many, 1 << 21);
    many.resize(8 << 20, 1);
    files.push(fixture::archive([&fixture::gzip(&many), b"", b"", b""], [2, 1, 2], (0, 0), 1));
    let mut huge = fixture::png_tiles(0..=0).remove(0).3;
    huge[16..24].copy_from_slice(&[0, 0, 0x75, 0x30, 0, 0, 0x75, 0x30]);
    let mut crc = flate2::Crc::new();
    crc.update(&huge[12..29]);
    huge[29..33].copy_from_slice(&crc.sum().to_be_bytes());
    files.push(fixture::archive([&one(huge.len(), 1), b"", b"", &huge], [2, 1, 2], (0, 0), 1));

    let mut r = Reader::start(&d);
    let path = map(&d, "f.pmtiles");
    let (mut read, mut refused, mut closed) = (0, 0, 0);
    for b in &files {
        std::fs::write(&path, b).unwrap();
        let mut s = r.link();
        match ask(&mut s, &format!("open {path}")).unwrap() {
            Reply::Refused(why) => {
                assert!(!why.is_empty());
                refused += 1;
            }
            Reply::File(_) => {
                read += 1;
                for t in ["tile 0 0 0", "tile 1 0 1", "tile 1 1 1", "tile 1 1 0"] {
                    match ask(&mut s, t).unwrap() {
                        Reply::Broken(0, why) => {
                            assert!(why.starts_with("tile "), "{why}");
                            closed += 1;
                        }
                        Reply::Tile(p) => assert_eq!(p.len(), TILE_BYTES),
                        Reply::Absent => {}
                        other => panic!("{other:?}"),
                    }
                }
            }
            other => panic!("{other:?}"),
        }
    }
    assert!(r.alive(), "the reader never stopped");
    let peak: u64 = r.status("VmHWM:").trim_end_matches(" kB").trim().parse().unwrap();
    println!("{} files: {read} read, {refused} refused, {closed} closed at a tile; the reader's peak {} MiB", files.len(), peak / 1024);
    assert!(refused > 0 && closed > 0);
    assert!(peak < 128 * 1024, "the reader's memory peaked at {peak} kB");
}

/// The reader killed mid-request (as a crash or its watchdog would end it): OneAuto's tile store starts another and
/// its tiles come again; the files stay read.
#[test]
fn killed_mid_request_a_new_reader_serves() {
    let d = dir("killed");
    std::fs::write(map(&d, "a.pmtiles"), fixture::pmtiles(&fixture::png_tiles(0..=3), 2, false, "x")).unwrap();
    let readers: Arc<Mutex<Vec<Reader>>> = Arc::default();
    let starts = Arc::new(AtomicU32::new(0));
    let (rs, n, dd) = (readers.clone(), starts.clone(), d.clone());
    let connect: Connect = Arc::new(move || {
        n.fetch_add(1, SeqCst);
        let r = Reader::start(&dd);
        let s = r.link();
        rs.lock().unwrap().push(r);
        Ok(s)
    });
    let mut t = Tiles::start(d.join("media"), BUDGET, connect);
    fn until(t: &mut Tiles, k: (u8, u32, u32)) -> Option<oneauto_maps::tiles::Px> {
        for _ in 0..2500 {
            t.poll();
            if let Some(p) = t.get(k, true) {
                return Some(p);
            }
            if t.ready() && !t.waiting() {
                return None;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        panic!("no answer for {k:?}");
    }
    assert!(until(&mut t, (3, 1, 1)).is_some());
    readers.lock().unwrap()[0].child.kill().unwrap();
    let got: Vec<bool> = (0..8).map(|x| until(&mut t, (3, x, 2)).is_some()).collect();
    assert!(got.iter().all(|g| *g), "every tile, the one it stopped on asked again: {got:?}");
    assert_eq!(starts.load(SeqCst), 2);
    assert!(t.refused.is_empty() && t.files.len() == 1, "{:?}", t.refused);
}

/// What a tile costs through the process: decoded (a 256 px PNG) and copied, tiles a second; the copy alone (a
/// socket's 192 KiB). `cargo test --release -p oneauto-mapread --test process -- --ignored --nocapture`.
#[test]
#[ignore = "a bench: prints tiles a second"]
fn throughput() {
    let d = dir("bench");
    let tiles = fixture::png_tiles(0..=5);
    std::fs::write(map(&d, "b.pmtiles"), fixture::pmtiles(&tiles, 2, true, "x")).unwrap();
    let r = Reader::start(&d);
    let mut s = r.link();
    ask(&mut s, &format!("open {}", map(&d, "b.pmtiles"))).unwrap();
    let start = Instant::now();
    for (z, x, y, _) in &tiles {
        assert!(matches!(ask(&mut s, &format!("tile {z} {x} {y}")).unwrap(), Reply::Tile(_)));
    }
    let per = start.elapsed() / tiles.len() as u32;
    // The copy alone: the same frame, already made, through a socket pair to this thread.
    let (mut a, mut b) = UnixStream::pair().unwrap();
    let px = Reply::Tile(Arc::new(vec![7; TILE_BYTES]));
    let n = 2000;
    let w = std::thread::spawn(move || (0..n).for_each(|_| proto::write(&mut a, &px).unwrap()));
    let start = Instant::now();
    (0..n).for_each(|_| assert!(matches!(proto::read(&mut b).unwrap(), Reply::Tile(_))));
    let copy = start.elapsed() / n;
    w.join().unwrap();
    println!(
        "map reader: {} PNG tiles, {per:?} a tile decoded and sent ({:.0} tiles a second, one link); the 192 KiB copy alone {copy:?} ({:.0} a second)",
        tiles.len(),
        1.0 / per.as_secs_f64(),
        1.0 / copy.as_secs_f64()
    );
}
