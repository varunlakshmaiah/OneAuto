// SPDX-License-Identifier: GPL-3.0-or-later
//! Task 30, the pure parts (R161): M3U, M3U8 and PLS from a drive, every entry resolved inside its own source.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Component, Path, PathBuf};

use oneauto::media::playlist::{parse_m3u, parse_pls, parse_saved, save_m3u8};
use oneauto::media::queue::QItem;
use oneauto::media::sources::Source;

/// A source with Music/Album/{01 a.mp3, 02 b.flac}, Music/Video.mp4, Music/notes.txt, Music/a -> b.mp3 (a file),
/// .hidden/x.mp3, and links: Music/out (to a folder outside), Music/evil.mp3 (to /etc/passwd), Music/inner.mp3
/// (to a file inside).
fn source(name: &str) -> Source {
    let base = std::env::temp_dir().join(format!("oneauto-playlist-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let root = base.join("root");
    for f in ["Music/Album/01 a.mp3", "Music/Album/02 b.flac", "Music/Video.mp4", "Music/notes.txt", "Music/a -> b.mp3", ".hidden/x.mp3", "Playlists/road.m3u"] {
        fs::create_dir_all(root.join(f).parent().unwrap()).unwrap();
        fs::write(root.join(f), "x").unwrap();
    }
    fs::create_dir_all(base.join("outside")).unwrap();
    fs::write(base.join("outside/x.mp3"), "x").unwrap();
    symlink(base.join("outside"), root.join("Music/out")).unwrap();
    symlink("/etc/passwd", root.join("Music/evil.mp3")).unwrap();
    symlink("Album/01 a.mp3", root.join("Music/inner.mp3")).unwrap();
    Source { id: "usb-1234".into(), root, name: "Stick".into(), bytes: 0, removable: true }
}

fn rels(items: &[QItem]) -> Vec<&str> {
    assert!(items.iter().all(|i| i.source == "usb-1234"));
    items.iter().map(|i| i.rel.to_str().unwrap()).collect()
}

#[test]
fn m3u_relative_and_windows_paths() {
    let s = source("relative");
    let m3u = "\u{feff}#EXTM3U\r\n#EXTINF:123,Artist - Title\r\n../Music/Album/01 a.mp3\r\n..\\Music\\Album\\02 b.flac\r\n\r\n  ./../Music/./Video.mp4  \r\n\
               ../Music//Album/01 a.mp3\n../Music/a -> b.mp3\n# a comment\n";
    let items = parse_m3u(m3u.as_bytes(), Path::new("Playlists"), &s);
    assert_eq!(rels(&items), ["Music/Album/01 a.mp3", "Music/Album/02 b.flac", "Music/Video.mp4", "Music/Album/01 a.mp3", "Music/a -> b.mp3"]);
    // At the root, and a Latin-1 M3U naming a UTF-8 file.
    fs::write(s.root.join("Music/Album/café.mp3"), "x").unwrap();
    assert_eq!(rels(&parse_m3u(b"Music/Album/caf\xe9.mp3\nMusic\\Video.mp4", Path::new(""), &s)), ["Music/Album/café.mp3", "Music/Video.mp4"]);
}

#[test]
fn m3u_rejects_absolute_dotdot_and_other_volume() {
    let s = source("rejects");
    let root = s.root.display().to_string();
    let deep = format!("{}Music/Album/01 a.mp3", "../".repeat(10_000));
    let bad = [
        format!("{root}/Music/Album/01 a.mp3"), // absolute, even inside the source
        "/Music/Album/01 a.mp3".into(),
        "/run/media/usb-other/a.mp3".into(),
        "C:\\Music\\Album\\01 a.mp3".into(),
        "c:Music/Album/01 a.mp3".into(),
        "\\\\server\\share\\a.mp3".into(),
        "//server/share/a.mp3".into(),
        "http://example.com/a.mp3".into(),
        "file:///run/media/usb-1234/Music/Album/01 a.mp3".into(),
        "../../../../../../../../etc/passwd".into(),
        "../../root/Music/Album/01 a.mp3".into(), // out and back in by name: still out first
        deep,
        "Album/../../../outside/x.mp3".into(),
        "../Music/Album/01 a.mp3\0.txt".into(),
        "../Music/Album/missing.mp3".into(),
        "../Music/Album".into(),
        "../Music/notes.txt".into(),
        "road.m3u".into(),
        "../.hidden/x.mp3".into(),
        "../Music/out/x.mp3".into(), // through a link to a folder outside
        "../Music/evil.mp3".into(),  // a link to a file outside
        "../Music/inner.mp3".into(), // a link, even to a file inside
        format!("../Music/{}.mp3", "a".repeat(1 << 20)),
    ];
    let m3u = bad.join("\n");
    assert_eq!(rels(&parse_m3u(m3u.as_bytes(), Path::new("Playlists"), &s)), Vec::<&str>::new());
    assert!(parse_m3u(b"Music/Album/01 a.mp3", Path::new("/"), &s).is_empty(), "an absolute base");
    assert!(parse_m3u(b"Album/01 a.mp3", Path::new("../Music"), &s).is_empty(), "a base out of the source");
    let mut ok = String::from("../Music/Album/01 a.mp3\n");
    ok.push_str(&"..\\".repeat(100_000));
    assert_eq!(rels(&parse_m3u(ok.as_bytes(), Path::new("Playlists"), &s)), ["Music/Album/01 a.mp3"]);
}

#[test]
fn pls_entries_in_order() {
    let s = source("pls");
    let pls = "[playlist]\r\nFile2=..\\Music\\Album\\02 b.flac\r\nTitle2=B\r\nFile10=../Music/Video.mp4\r\nfile1 = ../Music/Album/01 a.mp3\r\nLength1=-1\r\n\
               File3=/etc/passwd\r\nFileX=../Music/Video.mp4\r\nFile99999999999=../Music/Video.mp4\r\nNumberOfEntries=3\r\nVersion=2\r\n";
    assert_eq!(rels(&parse_pls(pls.as_bytes(), Path::new("Playlists"), &s)), ["Music/Album/01 a.mp3", "Music/Album/02 b.flac", "Music/Video.mp4"]);
}

#[test]
fn playlist_caps_hold() {
    let s = source("caps");
    // At most 10,000 entries: the first 10,000 lines that name something are tried, found or not.
    let mut m3u = "../Music/Album/missing.mp3\n".to_string();
    m3u.push_str(&"../Music/Album/01 a.mp3\n".repeat(10_005));
    assert_eq!(parse_m3u(m3u.as_bytes(), Path::new("Playlists"), &s).len(), 9_999);
    let pls: String = (1..=10_005).map(|i| format!("File{i}=../Music/Video.mp4\n")).collect();
    assert_eq!(parse_pls(pls.as_bytes(), Path::new("Playlists"), &s).len(), 10_000);
    // 4 MiB a file: what follows is not read.
    let mut big = "#\n".repeat(2 * 1024 * 1024).into_bytes();
    big.extend_from_slice(b"../Music/Album/01 a.mp3\n");
    assert!(parse_m3u(&big, Path::new("Playlists"), &s).is_empty());
}

#[test]
fn playlist_random_bytes_never_panic() {
    let s = source("random");
    let mut x: u64 = 0x1234_5678_9abc_def1;
    let mut rnd = move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    // Biased towards playlist syntax and the source's own names, so entries reach the resolver and the file checks.
    const ALPHA: &[u8] = b"../\\\n#EXTM3U:INF,File1=[playlist]Music/Album/01 a.mp3Video.mp4outevilinner.hidden\0\r\xe9";
    for i in 0..10_000 {
        let n = (rnd() % 300) as usize;
        let bytes: Vec<u8> = (0..n).map(|_| if rnd() % 5 == 0 { rnd() as u8 } else { ALPHA[(rnd() as usize) % ALPHA.len()] }).collect();
        let base = [Path::new(""), Path::new("Playlists"), Path::new("Music/Album")][i % 3];
        for item in parse_m3u(&bytes, base, &s).into_iter().chain(parse_pls(&bytes, base, &s)) {
            assert!(item.rel.components().all(|c| matches!(c, Component::Normal(_))), "{item:?}");
            let meta = fs::symlink_metadata(s.root.join(&item.rel)).unwrap();
            assert!(meta.is_file() && !item.rel.starts_with("Music/out"), "{item:?}");
        }
    }
}

#[test]
fn qitem_rel_is_inside_the_source() {
    let s = source("inside");
    let items = parse_m3u(b"../Music/Album/01 a.mp3", Path::new("Playlists"), &s);
    assert_eq!(items, [QItem { source: "usb-1234".into(), rel: PathBuf::from("Music/Album/01 a.mp3") }]);
}

/// R161's "Save queue": `media/playlists/<name>.m3u8` on the data partition, each entry relative to its source's root under a line
/// naming the source, written atomically, and read back against the sources mounted then.
#[test]
fn saved_queue_roundtrip_atomic() {
    let s = source("saved");
    let card = Source { id: "internal".into(), root: s.root.join("Music"), name: "Card".into(), bytes: 0, removable: false };
    let dir = s.root.parent().unwrap().join("data/media/playlists");
    let item = |src: &Source, rel: &str| QItem { source: src.id.clone(), rel: rel.into() };
    let queue = vec![item(&s, "Music/Album/01 a.mp3"), item(&card, "Album/02 b.flac"), item(&s, "Music/Video.mp4"), item(&s, "Music/a -> b.mp3")];
    let path = save_m3u8(&dir, "  Road/trip: 2026\n", &queue).unwrap();
    assert_eq!(path, dir.join("Road_trip_ 2026.m3u8"), "slashes, colons and controls made safe, blanks trimmed");
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.starts_with("#EXTM3U\n#ONEAUTO-SOURCE:usb-1234\nMusic/Album/01 a.mp3\n#ONEAUTO-SOURCE:internal\nAlbum/02 b.flac\n#ONEAUTO-SOURCE:usb-1234\n"), "{text}");
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1, "no temp file left");
    let mounted = [s.clone(), card.clone()];
    assert_eq!(parse_saved(text.as_bytes(), &mounted), queue);
    // A source not mounted now: its entries are left out, the others kept.
    assert_eq!(parse_saved(text.as_bytes(), std::slice::from_ref(&card)), [queue[1].clone()]);
    // Saving again under the same name replaces the list.
    save_m3u8(&dir, "Road/trip: 2026", &queue[..1]).unwrap();
    assert_eq!(parse_saved(&fs::read(&path).unwrap(), &mounted), queue[..1]);
    // Names that are nothing once made safe are refused; a long one is cut.
    for bad in ["", "   ", "..", ".", "/", "\n\t"] {
        assert!(save_m3u8(&dir, bad, &queue).is_err(), "{bad:?}");
    }
    let long = save_m3u8(&dir, &"ä".repeat(300), &queue).unwrap();
    assert!(long.file_name().unwrap().len() <= 255, "{}", long.display());
    assert_eq!(save_m3u8(&dir, ".hidden", &queue).unwrap(), dir.join("hidden.m3u8"), "never a hidden file");
}

#[test]
fn saved_queue_refuses_what_parse_m3u_refuses() {
    let s = source("saved-hostile");
    let text = "#EXTM3U\n#ONEAUTO-SOURCE:usb-1234\n/etc/passwd\n../../x.mp3\nMusic/evil.mp3\nMusic/out/x.mp3\n.hidden/x.mp3\nMusic/notes.txt\nMusic/Album/01 a.mp3\n\
                #ONEAUTO-SOURCE:nowhere\nMusic/Album/02 b.flac\n#ONEAUTO-SOURCE:\nMusic/Album/02 b.flac\n";
    assert_eq!(rels(&parse_saved(text.as_bytes(), std::slice::from_ref(&s))), ["Music/Album/01 a.mp3"]);
    // Entries before any source line belong to none.
    assert_eq!(parse_saved(b"Music/Album/01 a.mp3\n", std::slice::from_ref(&s)), []);
    // At most 10,000 entries are written, and read.
    let many = vec![QItem { source: s.id.clone(), rel: "Music/Album/01 a.mp3".into() }; 10_050];
    let dir = s.root.parent().unwrap().join("data");
    let path = save_m3u8(&dir, "many", &many).unwrap();
    assert_eq!(parse_saved(&fs::read(&path).unwrap(), std::slice::from_ref(&s)).len(), 10_000);
    // Random bytes never panic.
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    for _ in 0..2_000 {
        let len = (next(&mut seed) % 600) as usize;
        let mut b: Vec<u8> = (0..len).map(|_| next(&mut seed) as u8).collect();
        if next(&mut seed).is_multiple_of(2) {
            b.splice(0..0, b"#ONEAUTO-SOURCE:usb-1234\n".iter().copied());
        }
        let _ = parse_saved(&b, std::slice::from_ref(&s));
    }
}

fn next(s: &mut u64) -> u64 {
    *s ^= *s << 13;
    *s ^= *s >> 7;
    *s ^= *s << 17;
    *s
}
