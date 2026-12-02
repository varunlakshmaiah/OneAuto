// SPDX-License-Identifier: GPL-3.0-or-later
//! Task 6: sources from mountinfo and sysfs (R144), and the bounded folder browser (R148).

use std::cmp::Ordering;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use oneauto::media::browse::{Item, Kind, WalkStats, display_name, kind_of, list, natural_cmp, walk};
use oneauto::media::sources::{MountWatch, Source, notes, sources};

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("oneauto-media-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// A /sys/block with the card (p4 of 14.6 GiB) and two USB disks: sda (one partition), sdb (no table).
fn sys_block(root: &Path) -> PathBuf {
    let sys = root.join("sys/block");
    write(&sys.join("mmcblk0/mmcblk0p4/size"), "30605312\n");
    write(&sys.join("sda/sda1/size"), "120127488\n");
    write(&sys.join("sda/device/vendor"), "SanDisk \n");
    write(&sys.join("sda/device/model"), "Ultra Fit       \n");
    write(&sys.join("sdb/size"), "15728640\n");
    write(&sys.join("sdb/device/vendor"), "Generic\n");
    write(&sys.join("sdb/device/model"), "Card\u{7}Reader\n");
    sys
}

const MOUNTINFO: &str = "\
22 1 179:2 / / ro,relatime shared:1 - squashfs /dev/mmcblk0p2 ro
25 22 0:22 / /run rw,nosuid,nodev - tmpfs tmpfs rw
30 25 0:30 / /run/media rw - tmpfs tmpfs rw
41 30 8:16 / /run/media/usb-0a1b-2c3d ro,nosuid,nodev,noexec,noatime - vfat /dev/sdb ro,uid=0,gid=1001
40 30 179:4 / /run/media/internal ro,nosuid,nodev,noexec,noatime shared:7 - exfat /dev/mmcblk0p4 ro,uid=0,gid=1001
42 30 8:1 / /run/media/usb-9f00 ro,nosuid,nodev,noexec,noatime - ext4 /dev/sda1 ro
43 22 8:2 / /mnt/elsewhere ro - ext4 /dev/sda2 ro
44 42 8:3 / /run/media/usb-9f00/nested ro - ext4 /dev/sda3 ro
";

#[test]
fn sources_from_mountinfo_fixture() {
    let root = dir("mountinfo");
    let found = sources(MOUNTINFO, &sys_block(&root));
    let ids: Vec<&str> = found.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, ["internal", "usb-0a1b-2c3d", "usb-9f00"], "internal first, then by name; /run/media, /mnt and nested mounts left out");
    assert_eq!(
        found[0],
        Source { id: "internal".into(), root: "/run/media/internal".into(), name: "Internal storage".into(), bytes: 30605312 * 512, removable: false }
    );
    assert!(found[1..].iter().all(|s| s.removable));
    assert_eq!(found[2].root, Path::new("/run/media/usb-9f00"));
    assert_eq!(sources("", &root), []);
}

#[test]
fn usb_name_from_sysfs_vendor_model_size() {
    let root = dir("sysfs");
    let found = sources(MOUNTINFO, &sys_block(&root));
    let usb: Vec<(&str, u64)> = found[1..].iter().map(|s| (s.name.as_str(), s.bytes)).collect();
    // sdb: a whole disk, its size its own; sda1: the partition's; the bell in the model replaced.
    assert_eq!(usb, [("Generic Card\u{fffd}Reader", 15728640 * 512), ("SanDisk Ultra Fit", 120127488 * 512)]);
    // No sysfs at all: a plain name, size unknown.
    let bare = sources(MOUNTINFO, &root.join("nothing"));
    assert_eq!(bare.iter().map(|s| (s.name.as_str(), s.bytes)).collect::<Vec<_>>(), [("Internal storage", 0), ("USB drive", 0), ("USB drive", 0)]);
}

#[test]
fn mount_point_escapes_are_decoded() {
    let line = "50 30 8:33 / /run/media/usb-a\\040b ro - exfat /dev/sdc1 ro\n";
    let found = sources(line, Path::new("/nonexistent"));
    assert_eq!(found.iter().map(|s| s.root.clone()).collect::<Vec<_>>(), [PathBuf::from("/run/media/usb-a b")]);
}

#[test]
fn notes_sanitised() {
    let d = dir("notes");
    write(&d.join("sdb1"), "APFS isn't supported. Format it as exFAT on your Mac.\n");
    write(&d.join("sdc1"), &format!("bad\u{1b}[31m {}", "x".repeat(400)));
    fs::write(d.join("sdd1"), b"\xff\xfeHFS+\n").unwrap();
    write(&d.join("sde1"), "  \n");
    std::os::unix::fs::symlink("/etc/passwd", d.join("sdf1")).unwrap();
    // The helper writes `.<dev>.tmp`, then renames it: a half-written note is never shown.
    write(&d.join(".sda1.tmp"), "Mac OS Extended isn't");
    let n = notes(&d);
    assert_eq!(n[0], "sdb1: APFS isn't supported. Format it as exFAT on your Mac.");
    assert!(n[1].starts_with("sdc1: bad\u{fffd}[31m xxx") && n[1].chars().count() <= 255, "{:?}", n[1]);
    assert_eq!(n[2], "sdd1: \u{fffd}\u{fffd}HFS+");
    assert_eq!(n.len(), 3, "the blank note, the link and the dot file are left out: {n:?}");
    for i in 0..12 {
        write(&d.join(format!("sdz{i:02}")), "note");
    }
    assert_eq!(notes(&d).len(), 8);
    assert_eq!(notes(&d.join("missing")), Vec::<String>::new());
}

fn source(root: &Path) -> Source {
    Source { id: "usb-1".into(), root: root.into(), name: "USB".into(), bytes: 0, removable: true }
}

fn names(items: &[Item]) -> Vec<&str> {
    items.iter().map(|i| i.name.as_str()).collect()
}

#[test]
fn list_folders_first_natural_order() {
    let d = dir("order");
    for f in ["10 Ten.mp3", "2 Two.FLAC", "b.txt", "a.m4a", "Clip.mkv", "list.m3u8"] {
        write(&d.join("Album").join(f), "");
    }
    for sub in ["Disc 10", "disc 2", "Art"] {
        fs::create_dir_all(d.join("Album").join(sub)).unwrap();
    }
    let items = list(&source(&d), Path::new("Album")).unwrap();
    assert_eq!(names(&items), ["Art", "disc 2", "Disc 10", "2 Two.FLAC", "10 Ten.mp3", "a.m4a", "Clip.mkv", "list.m3u8"], "b.txt is not media");
    let kinds: Vec<Kind> = items.iter().map(|i| i.kind).collect();
    assert_eq!(kinds[..3], [Kind::Folder; 3]);
    assert_eq!(kinds[3..], [Kind::Audio, Kind::Audio, Kind::Audio, Kind::Video, Kind::Playlist]);
    assert_eq!(items[1].rel, Path::new("Album/disc 2"));
    let inner = list(&source(&d), &items[1].rel).unwrap();
    assert_eq!(inner, []);
    assert_eq!(names(&list(&source(&d), Path::new("")).unwrap()), ["Album"]);
}

#[test]
fn list_refuses_paths_out_of_the_source() {
    let d = dir("escape");
    fs::create_dir_all(d.join("in")).unwrap();
    for bad in ["../", "/etc", "in/../..", "missing"] {
        assert!(list(&source(&d.join("in")), Path::new(bad)).is_err(), "{bad}");
    }
    std::os::unix::fs::symlink(&d, d.join("in/link")).unwrap();
    assert!(list(&source(&d.join("in")), Path::new("link")).is_err(), "not through a link");
}

#[test]
fn list_skips_dotfiles_appledouble_and_system_dirs() {
    let d = dir("skip");
    for f in [".hidden.mp3", "._song.mp3", "song.mp3"] {
        write(&d.join(f), "");
    }
    for sub in [".Trashes", "System Volume Information", "$RECYCLE.BIN", "$Recycle.Bin", "Music"] {
        fs::create_dir_all(d.join(sub)).unwrap();
    }
    assert_eq!(names(&list(&source(&d), Path::new("")).unwrap()), ["Music", "song.mp3"]);
}

#[test]
fn list_skips_symlinks_and_fifos() {
    let d = dir("links");
    write(&d.join("real.mp3"), "");
    fs::create_dir_all(d.join("Real")).unwrap();
    std::os::unix::fs::symlink(d.join("real.mp3"), d.join("link.mp3")).unwrap();
    std::os::unix::fs::symlink(d.join("Real"), d.join("Linked")).unwrap();
    rustix::fs::mknodat(rustix::fs::CWD, d.join("pipe.mp3"), rustix::fs::FileType::Fifo, rustix::fs::Mode::from_raw_mode(0o644), 0).unwrap();
    assert_eq!(names(&list(&source(&d), Path::new("")).unwrap()), ["Real", "real.mp3"]);
}

#[test]
fn list_caps_5000() {
    let d = dir("cap");
    for i in 0..5001 {
        fs::File::create(d.join(format!("{i}.mp3"))).unwrap();
    }
    assert_eq!(list(&source(&d), Path::new("")).unwrap().len(), 5000);
}

#[test]
fn walk_caps_hold() {
    let d = dir("walk");
    // Depth: a file in each of 17 nested folders; the 17th folder is not entered.
    let mut p = d.join("deep");
    for i in 1..=17 {
        p = p.join(format!("d{i}"));
        write(&p.join("f.mp3"), "");
    }
    let mut seen = Vec::new();
    let stats = walk(&source(&d.join("deep")), &mut |rel, meta| {
        assert!(meta.is_file());
        seen.push(rel.to_path_buf());
    });
    assert_eq!(seen.len(), 16, "{seen:?}");
    assert!(seen.iter().all(|r| r.components().count() <= 17 && r.is_relative()));
    assert_eq!(stats, WalkStats { files: 16, dirs: 17, capped: true });
    // Files: 50,001 in 11 folders (under the 5,000 a folder), counted and stopped at 50,000.
    let many = d.join("many");
    for i in 0..50_001 {
        let sub = many.join(format!("{:02}", i % 11));
        if i < 11 {
            fs::create_dir_all(&sub).unwrap();
        }
        fs::File::create(sub.join(format!("{i}.mp3"))).unwrap();
    }
    let mut n = 0;
    let stats = walk(&source(&many), &mut |_, _| n += 1);
    assert_eq!((n, stats.files, stats.capped), (50_000, 50_000, true));
    let stats = walk(&source(&d.join("deep/d1/d2/d3")), &mut |_, _| {});
    assert_eq!(stats, WalkStats { files: 15, dirs: 15, capped: false });
}

#[test]
fn display_name_lossy_and_no_controls() {
    assert_eq!(display_name(OsStr::new("Song.mp3")), "Song.mp3");
    assert_eq!(display_name(OsStr::from_bytes(b"caf\xe9.mp3")), "caf\u{fffd}.mp3");
    assert_eq!(display_name(OsStr::new("a\nb\tc\u{7f}d\u{85}")), "a\u{fffd}b\u{fffd}c\u{fffd}d\u{fffd}");
    let long = "é".repeat(300);
    assert_eq!(display_name(OsStr::new(&long)).chars().count(), 255);
}

#[test]
fn kind_of_case_insensitive() {
    for (name, kind) in [
        ("a.MP3", Some(Kind::Audio)),
        ("b.Flac", Some(Kind::Audio)),
        ("x.tar.opus", Some(Kind::Audio)),
        ("v.MKV", Some(Kind::Video)),
        ("v.m2ts", Some(Kind::Video)),
        ("l.M3U8", Some(Kind::Playlist)),
        ("l.pls", Some(Kind::Playlist)),
        ("mp3", None),
        (".mp3", None),
        ("cover.jpg", None),
        ("noext", None),
        ("", None),
    ] {
        assert_eq!(kind_of(name), kind, "{name}");
    }
    for ext in ["mp3", "m4a", "aac", "flac", "alac", "wav", "aif", "aiff", "ogg", "oga", "opus", "wma", "ape", "ac3", "eac3", "dts", "mka"] {
        assert_eq!(kind_of(&format!("t.{ext}")), Some(Kind::Audio), "{ext}");
    }
    for ext in ["mp4", "m4v", "mov", "mkv", "webm", "avi", "ts", "m2ts", "mts", "flv", "ogv", "mpg", "mpeg", "vob", "wmv"] {
        assert_eq!(kind_of(&format!("t.{ext}")), Some(Kind::Video), "{ext}");
    }
}

#[test]
fn natural_cmp_orders_numbers_by_value() {
    let mut v = vec!["track 10", "Track 2", "track 1", "track 01", "a", "B", "x99999999999999999999999", "x100000000000000000000000"];
    v.sort_by(|a, b| natural_cmp(a, b));
    assert_eq!(v, ["a", "B", "track 01", "track 1", "Track 2", "track 10", "x99999999999999999999999", "x100000000000000000000000"]);
    assert_eq!(natural_cmp("a", "a"), Ordering::Equal);
    assert_ne!(natural_cmp("a", "A"), Ordering::Equal, "a total order: case breaks the tie");
}

#[test]
fn mountinfo_random_lines_never_panic() {
    let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut rnd = move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    // Biased towards mountinfo syntax, so lines reach the field parser and the unescaper.
    const ALPHA: &[u8] = b"/run/media/usb-internal - \\0407 \n:0123456789exfat/dev/sda1";
    let sys = Path::new("/nonexistent");
    for _ in 0..20_000 {
        let n = (rnd() % 160) as usize;
        let bytes: Vec<u8> = (0..n).map(|_| if rnd() % 4 == 0 { rnd() as u8 } else { ALPHA[(rnd() as usize) % ALPHA.len()] }).collect();
        let text = String::from_utf8_lossy(&bytes);
        for s in sources(&text, sys) {
            assert!(s.root.starts_with("/run/media") && !s.id.is_empty() && !s.id.contains('/'), "{s:?}");
        }
    }
}

#[test]
fn mount_watch_is_quiet_without_a_change() {
    let mut w = MountWatch::open().unwrap();
    let start = Instant::now();
    assert!(!w.changed(Duration::from_millis(50)));
    assert!(start.elapsed() >= Duration::from_millis(50));
}
