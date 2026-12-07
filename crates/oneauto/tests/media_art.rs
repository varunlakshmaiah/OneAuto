// SPDX-License-Identifier: GPL-3.0-or-later
//! Task 24 (R156): album art from tags and folder images, decoded in Rust with caps, cached on the data partition, off the UI thread.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app::AppSink;
use lofty::config::WriteOptions;
use lofty::picture::{MimeType, Picture, PictureType};
use lofty::prelude::*;
use lofty::tag::{Tag, TagType};
use oneauto::media::art::{Art, Cache, Job, Loader, Lru, NOW_PX, ROW_PX, decode, find};

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("oneauto-art-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

/// A `w` x `h` PNG of one colour, RGB or (with `alpha`) RGBA.
fn png(w: u32, h: u32, rgb: [u8; 3], alpha: bool) -> Vec<u8> {
    let mut out = Vec::new();
    let mut e = png::Encoder::new(&mut out, w, h);
    e.set_color(if alpha { png::ColorType::Rgba } else { png::ColorType::Rgb });
    e.set_depth(png::BitDepth::Eight);
    let px: Vec<u8> = if alpha { [rgb[0], rgb[1], rgb[2], 255].to_vec() } else { rgb.to_vec() };
    e.write_header().unwrap().write_image_data(&px.repeat((w * h) as usize)).unwrap();
    out
}

/// A `w` x `h` baseline JPEG (4:2:0) of one colour, from GStreamer's jpegenc (fixtures are made, never committed).
fn jpeg(w: u32, h: u32, rgb: [u8; 3]) -> Vec<u8> {
    gst::init().unwrap();
    let colour = u32::from_be_bytes([0xff, rgb[0], rgb[1], rgb[2]]);
    let p = gst::parse::launch(&format!(
        "videotestsrc num-buffers=1 pattern=solid-color foreground-color={colour} ! video/x-raw,format=I420,width={w},height={h} ! jpegenc quality=95 ! appsink name=sink"
    ))
    .unwrap()
    .downcast::<gst::Pipeline>()
    .unwrap();
    let sink = p.by_name("sink").unwrap().downcast::<AppSink>().unwrap();
    p.set_state(gst::State::Playing).unwrap();
    let sample = sink.try_pull_sample(gst::ClockTime::from_seconds(10)).expect("jpegenc made a picture");
    let bytes = sample.buffer().unwrap().map_readable().unwrap().to_vec();
    p.set_state(gst::State::Null).unwrap();
    bytes
}

/// MPEG-1 Layer III frames, as tests/media_library.rs makes them.
fn mp3() -> Vec<u8> {
    let mut v = Vec::new();
    for _ in 0..40 {
        let mut frame = vec![0u8; 417];
        frame[..4].copy_from_slice(&[0xff, 0xfb, 0x90, 0x44]);
        v.extend(frame);
    }
    v
}

/// An MP3 at `path` with these pictures in its ID3v2 tag.
fn mp3_with(path: &Path, pictures: Vec<(PictureType, MimeType, Vec<u8>)>) {
    fs::write(path, mp3()).unwrap();
    let mut tag = Tag::new(TagType::Id3v2);
    tag.set_title("Tone".into());
    for (kind, mime, data) in pictures {
        tag.push_picture(Picture::unchecked(data).pic_type(kind).mime_type(mime).build());
    }
    tag.save_to_path(path, WriteOptions::default()).unwrap();
}

/// The colour in the middle of `a`.
fn middle(a: &Art) -> [u8; 4] {
    let i = ((a.height / 2 * a.width + a.width / 2) * 4) as usize;
    a.rgba[i..i + 4].try_into().unwrap()
}

fn near(a: [u8; 4], b: [u8; 4]) -> bool {
    a.iter().zip(b).all(|(x, y)| x.abs_diff(y) <= 6)
}

/// As `near`, for a JPEG: videotestsrc's colour to I420 and jpegenc's 4:2:0 move a solid colour by up to about 20.
fn near_jpeg(a: [u8; 4], b: [u8; 4]) -> bool {
    a.iter().zip(b).all(|(x, y)| x.abs_diff(y) <= 32)
}

#[test]
fn embedded_art_from_mp3_fixture() {
    let d = dir("embedded");
    fs::create_dir_all(d.join("Album")).unwrap();
    // The front cover wins over a picture before it; the folder's cover.jpg is not needed.
    let back = (PictureType::CoverBack, MimeType::Png, png(40, 40, [0, 0, 255], false));
    let front = (PictureType::CoverFront, MimeType::Png, png(600, 300, [255, 0, 0], true));
    mp3_with(&d.join("Album/a.mp3"), vec![back.clone(), front]);
    fs::write(d.join("Album/cover.png"), png(8, 8, [0, 255, 0], false)).unwrap();
    let art = find(&d, Path::new("Album/a.mp3"), ROW_PX).expect("art");
    assert_eq!((art.width, art.height), (128, 64), "scaled to fit 128 px, its shape kept");
    assert_eq!(art.rgba.len(), 128 * 64 * 4);
    assert!(near(middle(&art), [255, 0, 0, 255]), "{:?}", middle(&art));
    // With no front cover, the first picture; never scaled up.
    mp3_with(&d.join("Album/b.mp3"), vec![back]);
    let art = find(&d, Path::new("Album/b.mp3"), NOW_PX).unwrap();
    assert_eq!((art.width, art.height), (40, 40));
    assert!(near(middle(&art), [0, 0, 255, 255]));
    // A JPEG picture too.
    mp3_with(&d.join("Album/c.mp3"), vec![(PictureType::CoverFront, MimeType::Jpeg, jpeg(320, 240, [200, 100, 50]))]);
    let art = find(&d, Path::new("Album/c.mp3"), ROW_PX).unwrap();
    assert_eq!((art.width, art.height), (128, 96));
    assert!(near_jpeg(middle(&art), [200, 100, 50, 255]), "{:?}", middle(&art));
}

#[test]
fn folder_jpg_fallback() {
    let d = dir("folder");
    fs::create_dir_all(d.join("A")).unwrap();
    mp3_with(&d.join("A/a.mp3"), Vec::new());
    assert_eq!(find(&d, Path::new("A/a.mp3"), ROW_PX), None, "no art anywhere");
    // Any case, as FAT and exFAT keep it; cover before folder before front.
    fs::write(d.join("A/Front.png"), png(16, 16, [0, 0, 255], false)).unwrap();
    assert!(near(middle(&find(&d, Path::new("A/a.mp3"), ROW_PX).unwrap()), [0, 0, 255, 255]));
    fs::write(d.join("A/FOLDER.JPG"), jpeg(64, 64, [0, 200, 0])).unwrap();
    assert!(near_jpeg(middle(&find(&d, Path::new("A/a.mp3"), ROW_PX).unwrap()), [0, 200, 0, 255]));
    fs::write(d.join("A/cover.jpeg"), jpeg(64, 64, [200, 0, 0])).unwrap();
    let art = find(&d, Path::new("A/a.mp3"), ROW_PX).unwrap();
    assert!(near_jpeg(middle(&art), [200, 0, 0, 255]), "{:?}", middle(&art));
    // A link named cover.jpg is not followed; nor is a folder of that name taken.
    let e = dir("folder-links");
    fs::create_dir_all(e.join("B/cover.jpg")).unwrap();
    std::os::unix::fs::symlink(d.join("A/cover.jpeg"), e.join("B/folder.jpg")).unwrap();
    fs::write(e.join("B/b.wav"), b"RIFF").unwrap();
    assert_eq!(find(&e, Path::new("B/b.wav"), ROW_PX), None);
    // Nor a track that is itself a link, or a path out of the root.
    std::os::unix::fs::symlink(d.join("A/a.mp3"), e.join("B/l.mp3")).unwrap();
    fs::write(e.join("B/front.png"), png(4, 4, [1, 2, 3], false)).unwrap();
    assert!(find(&e, Path::new("B/l.mp3"), ROW_PX).is_none());
    assert!(find(&e, Path::new("../x/a.mp3"), ROW_PX).is_none());
    assert!(find(&e, Path::new("/etc/passwd"), ROW_PX).is_none());
}

/// O-12: the CI fixtures as an encoder writes them (tools/make-media-fixtures.sh), each cover its own colour: an MP3's
/// ID3 APIC (red), a FLAC PICTURE block (green), an MP4 covr atom (blue); and a file with none beside a cover.jpg.
/// Each shows at a row's size and at Now Playing's.
#[test]
fn covers_in_encoded_fixtures() {
    let fixtures = PathBuf::from(std::env::var("ONEAUTO_MEDIA_FIXTURES").expect("ONEAUTO_MEDIA_FIXTURES is unset: run tools/ci.sh, which makes the fixtures"));
    for (name, rgb) in [("mp3-128.mp3", [255, 0, 0]), ("art-flac.flac", [0, 255, 0]), ("art-aac.m4a", [0, 0, 255])] {
        for px in [ROW_PX, NOW_PX] {
            let art = find(&fixtures, Path::new(name), px).unwrap_or_else(|| panic!("{name}: no art"));
            assert_eq!((art.width, art.height), (64, 64), "{name}: never scaled up");
            assert!(near(middle(&art), [rgb[0], rgb[1], rgb[2], 255]), "{name}: {:?}", middle(&art));
        }
    }
    assert_eq!(find(&fixtures, Path::new("flac-s16-44k1.flac"), ROW_PX), None, "no cover in it or beside it");
    let d = dir("fixture-folder");
    fs::copy(fixtures.join("flac-s16-44k1.flac"), d.join("01.flac")).unwrap();
    fs::write(d.join("cover.jpg"), jpeg(300, 300, [250, 200, 0])).unwrap();
    let art = find(&d, Path::new("01.flac"), ROW_PX).expect("the folder's cover.jpg");
    assert_eq!((art.width, art.height), (128, 128));
    assert!(near_jpeg(middle(&art), [250, 200, 0, 255]), "{:?}", middle(&art));
}

#[test]
fn oversized_art_skipped() {
    let d = dir("oversized");
    fs::create_dir_all(d.join("A")).unwrap();
    // Over 4096 px a side, embedded: skipped, so the folder's cover is used.
    mp3_with(&d.join("A/a.mp3"), vec![(PictureType::CoverFront, MimeType::Png, png(4097, 2, [9, 9, 9], false))]);
    fs::write(d.join("A/cover.png"), png(10, 10, [0, 255, 0], false)).unwrap();
    assert!(near(middle(&find(&d, Path::new("A/a.mp3"), ROW_PX).unwrap()), [0, 255, 0, 255]));
    assert_eq!(decode(&png(2, 4097, [9, 9, 9], false), ROW_PX), None);
    assert_eq!(decode(&jpeg(4100, 16, [9, 9, 9]), ROW_PX), None);
    assert!(decode(&png(4096, 1, [9, 9, 9], false), ROW_PX).is_some(), "4096 is allowed");
    // A file over 4 MiB, whatever it holds.
    let mut big = png(64, 64, [1, 1, 1], false);
    big.resize((4 << 20) + 1, 0);
    assert_eq!(decode(&big, ROW_PX), None);
    fs::write(d.join("A/cover.png"), &big).unwrap();
    assert_eq!(find(&d, Path::new("A/a.mp3"), ROW_PX), None);
    // 16-bit and palette PNGs come out as 8-bit RGBA.
    let mut out = Vec::new();
    let mut e = png::Encoder::new(&mut out, 3, 3);
    e.set_color(png::ColorType::Grayscale);
    e.set_depth(png::BitDepth::Sixteen);
    e.write_header().unwrap().write_image_data(&[0x80u8; 18]).unwrap();
    let grey = decode(&out, ROW_PX).unwrap();
    assert!(near(middle(&grey), [128, 128, 128, 255]), "{:?}", middle(&grey));
}

fn next(s: &mut u64) -> u64 {
    *s ^= *s << 13;
    *s ^= *s >> 7;
    *s ^= *s << 17;
    *s
}

/// Random bytes behind each format's magic, every truncation of real pictures, and bit flips: never a panic.
#[test]
fn art_random_bytes_never_panic() {
    let real = [jpeg(48, 32, [10, 200, 30]), png(48, 32, [10, 200, 30], true)];
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    for _ in 0..3_000 {
        let len = (next(&mut seed) % 2048) as usize;
        let mut b: Vec<u8> = (0..len).map(|_| next(&mut seed) as u8).collect();
        let magic: &[u8] = if next(&mut seed).is_multiple_of(2) { &[0xff, 0xd8, 0xff] } else { b"\x89PNG\r\n\x1a\n" };
        b.splice(0..0, magic.iter().copied());
        let _ = decode(&b, ROW_PX);
    }
    for r in &real {
        for cut in 0..r.len() {
            let _ = decode(&r[..cut], ROW_PX);
        }
        for _ in 0..1_500 {
            let mut b = r.clone();
            for _ in 0..1 + next(&mut seed) % 8 {
                let i = (next(&mut seed) as usize) % b.len();
                b[i] ^= 1 << (next(&mut seed) % 8);
            }
            if let Some(a) = decode(&b, ROW_PX) {
                assert_eq!(a.rgba.len(), (a.width * a.height * 4) as usize);
                assert!(a.width <= ROW_PX && a.height <= ROW_PX && a.width > 0 && a.height > 0);
            }
        }
    }
    assert!(decode(&real[0], ROW_PX).is_some() && decode(&real[1], ROW_PX).is_some());
}

#[test]
fn cache_atomic_and_capped() {
    let d = dir("cache");
    let cache = Cache::new(d.join("art"), 40_000);
    assert_eq!(cache.get("internal\0a.mp3"), None, "not cached");
    let red = Art { width: 2, height: 1, rgba: vec![255, 0, 0, 255, 255, 0, 0, 255] };
    cache.put("internal\0a.mp3", Some(&red)).unwrap();
    cache.put("internal\0b.mp3", None).unwrap();
    assert_eq!(cache.get("internal\0a.mp3"), Some(Some(red.clone())));
    assert_eq!(cache.get("internal\0b.mp3"), Some(None), "known to have no art");
    let names: Vec<String> = fs::read_dir(d.join("art")).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    assert_eq!(names.len(), 2, "no temp files: {names:?}");
    // Past the cap, the oldest go first.
    // Random pixels, so PNG can't shrink them: about 16 KB a file.
    let noise = |n: u8| {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64 ^ u64::from(n);
        Art { width: 64, height: 64, rgba: (0..64 * 64 * 4).map(|_| next(&mut seed) as u8).collect() }
    };
    for n in 0..20u8 {
        cache.put(&format!("k{n}"), Some(&noise(n))).unwrap();
        std::thread::sleep(Duration::from_millis(5));
    }
    let bytes: u64 = fs::read_dir(d.join("art")).unwrap().map(|e| e.unwrap().metadata().unwrap().len()).sum();
    assert!(bytes <= 40_000, "{bytes} bytes cached");
    assert_eq!(cache.get("k19"), Some(Some(noise(19))), "the newest stays");
    assert_eq!(cache.get("internal\0a.mp3"), None, "the oldest went");
    // A damaged file is a miss, not a panic; a cache that can't be written is only slower.
    let any = fs::read_dir(d.join("art")).unwrap().next().unwrap().unwrap().path();
    fs::write(&any, b"\x89PNG\r\n\x1a\nbroken").unwrap();
    let _ = (0..20u8).map(|n| cache.get(&format!("k{n}"))).count();
    let ro = Cache::new(PathBuf::from("/proc/no-such-dir/art"), 40_000);
    assert!(ro.put("x", Some(&red)).is_err());
    assert_eq!(ro.get("x"), None);
}

#[test]
fn lru_32() {
    let mut lru = Lru::new(32);
    for i in 0..32 {
        lru.put(i, i * 10);
    }
    assert_eq!(lru.get(&0), Some(&0), "used: now the newest");
    lru.put(32, 320);
    assert_eq!(lru.len(), 32);
    assert_eq!(lru.get(&1), None, "the least recently used went");
    assert_eq!(lru.get(&0), Some(&0));
    assert_eq!(lru.get(&32), Some(&320));
    lru.put(32, 321);
    assert_eq!((lru.len(), lru.get(&32)), (32, Some(&321)), "a key again replaces its value");
}

/// The threads of this process named `name`, by id.
fn threads(name: &str) -> Vec<i32> {
    fs::read_dir("/proc/self/task")
        .unwrap()
        .flatten()
        .filter(|t| fs::read_to_string(t.path().join("comm")).is_ok_and(|c| c.trim() == name))
        .filter_map(|t| t.file_name().to_str()?.parse().ok())
        .collect()
}

/// Tier 3: no thread until the first picture is asked for; then one, at nice 19 and idle I/O, off the UI thread.
#[test]
fn loader_lazy_low_priority_and_newest_first() {
    let d = dir("loader");
    fs::create_dir_all(d.join("A")).unwrap();
    for i in 0..3 {
        mp3_with(&d.join(format!("A/{i}.mp3")), vec![(PictureType::CoverFront, MimeType::Png, png(32, 32, [i * 100, 0, 0], false))]);
    }
    let before = threads("art").len();
    let mut loader = Loader::new(Cache::new(d.join("cache"), 1 << 20));
    assert_eq!(threads("art").len(), before, "nothing started by Loader::new");
    let job = |i: u8, px| Job { source: "usb-1".into(), root: d.clone(), rel: format!("A/{i}.mp3").into(), px };
    loader.want(job(0, ROW_PX));
    let mut got = Vec::new();
    let until = Instant::now() + Duration::from_secs(20);
    while got.is_empty() && Instant::now() < until {
        got.extend(loader.take());
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].0, job(0, ROW_PX));
    assert!(near(middle(got[0].1.as_ref().unwrap()), [0, 0, 0, 255]));
    let mine: Vec<i32> = threads("art").into_iter().collect();
    assert!(mine.len() > before, "the loader's thread runs");
    // SAFETY: plain syscalls on another thread's id of this process.
    let (nice, ioprio) = unsafe { (libc::getpriority(libc::PRIO_PROCESS, *mine.last().unwrap() as libc::id_t), libc::syscall(libc::SYS_ioprio_get, 1, *mine.last().unwrap())) };
    assert_eq!(nice, 19);
    assert_eq!(ioprio >> 13, 3, "IOPRIO_CLASS_IDLE");
    // The row thumbnail went to the cache on the data partition; a second ask is answered from it.
    assert_eq!(fs::read_dir(d.join("cache")).unwrap().count(), 1);
    // Rows scrolled past are dropped: at most 16 wait (one more may be in hand), and the newest is done first.
    for i in 0..40 {
        loader.want(Job { rel: format!("A/{}.mp3", i % 3).into(), px: 100 + i, ..job(0, 0) });
    }
    let mut done = Vec::new();
    let until = Instant::now() + Duration::from_secs(30);
    while Instant::now() < until && !done.contains(&139) {
        done.extend(loader.take().into_iter().map(|(j, _)| j.px));
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_secs(2));
    done.extend(loader.take().into_iter().map(|(j, _)| j.px));
    assert!(done.contains(&139), "the newest is done: {done:?}");
    assert!(done.len() <= 19, "{} of 40 done: {done:?}", done.len());
    drop(loader);
    let until = Instant::now() + Duration::from_secs(5);
    while threads("art").len() > before && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(threads("art").len(), before, "the thread ends with its loader");
}
