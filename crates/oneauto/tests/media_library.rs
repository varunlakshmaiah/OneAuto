// SPDX-License-Identifier: GPL-3.0-or-later
//! Task 23, the pure parts (R156): tags through lofty, the per-volume index on the data partition and the incremental scan.

use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant, SystemTime};

use lofty::config::WriteOptions;
use lofty::prelude::*;
use lofty::tag::{Tag, TagType};
use oneauto::media::browse::Kind;
use oneauto::media::library::{AlbumKey, Entry, Hit, Index, Library, Ref};
use oneauto::media::queue::QItem;
use oneauto::media::scan::scan;
use oneauto::media::sources::Source;
use oneauto::media::tags::{Tags, read_tags};

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("oneauto-library-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

fn source(root: &Path) -> Source {
    Source { id: "usb-1".into(), root: root.into(), name: "Stick".into(), bytes: 0, removable: true }
}

/// PCM WAV, 2 channels.
fn wav(rate: u32, bits: u16, ms: u32) -> Vec<u8> {
    let block = 2 * bits / 8;
    let data = rate / 1000 * ms * u32::from(block);
    let mut v = b"RIFF".to_vec();
    v.extend((36 + data).to_le_bytes());
    v.extend(b"WAVEfmt ");
    v.extend(16u32.to_le_bytes());
    v.extend(1u16.to_le_bytes());
    v.extend(2u16.to_le_bytes());
    v.extend(rate.to_le_bytes());
    v.extend((rate * u32::from(block)).to_le_bytes());
    v.extend(block.to_le_bytes());
    v.extend(bits.to_le_bytes());
    v.extend(b"data");
    v.extend(data.to_le_bytes());
    v.resize(v.len() + data as usize, 0);
    v
}

/// A FLAC of STREAMINFO alone: lofty's properties come from it.
fn flac(rate: u32, bits: u8, samples: u64) -> Vec<u8> {
    let mut v = b"fLaC\x80\x00\x00\x22".to_vec(); // last block, STREAMINFO, 34 bytes
    v.extend(4096u16.to_be_bytes());
    v.extend(4096u16.to_be_bytes());
    v.extend([0; 6]);
    let packed = (u64::from(rate) << 44) | (1u64 << 41) | (u64::from(bits - 1) << 36) | samples;
    v.extend(packed.to_be_bytes());
    v.extend([0; 16]);
    v
}

/// MPEG-1 Layer III, 128 kb/s, 44.1 kHz: 40 frames of 417 bytes, about 1.04 s.
fn mp3() -> Vec<u8> {
    let mut v = Vec::new();
    for _ in 0..40 {
        let mut frame = vec![0u8; 417];
        frame[..4].copy_from_slice(&[0xff, 0xfb, 0x90, 0x44]);
        v.extend(frame);
    }
    v
}

/// AIFF, 2 channels: COMM (with the 80-bit rate) and SSND.
fn aiff(rate: u32, bits: u16, frames: u32) -> Vec<u8> {
    let data = frames * 2 * u32::from(bits / 8);
    let exp = 16383 + 31 - rate.leading_zeros() as u16;
    let mantissa = u64::from(rate) << (63 - (31 - rate.leading_zeros()));
    let mut v = b"FORM".to_vec();
    v.extend((4 + 26 + 16 + data).to_be_bytes());
    v.extend(b"AIFFCOMM");
    v.extend(18u32.to_be_bytes());
    v.extend(2u16.to_be_bytes());
    v.extend(frames.to_be_bytes());
    v.extend(bits.to_be_bytes());
    v.extend(exp.to_be_bytes());
    v.extend(mantissa.to_be_bytes());
    v.extend(b"SSND");
    v.extend((8 + data).to_be_bytes());
    v.extend([0; 8]);
    v.resize(v.len() + data as usize, 0);
    v
}

struct Meta<'a> {
    title: &'a str,
    artist: &'a str,
    album: &'a str,
    album_artist: Option<&'a str>,
    track: u32,
    disc: u32,
    year: &'a str,
}

/// Writes `bytes` to `path`, then a tag of `kind` with `m` into it through lofty.
fn tagged(path: &Path, bytes: &[u8], kind: TagType, m: &Meta) {
    fs::write(path, bytes).unwrap();
    let mut tag = Tag::new(kind);
    tag.set_title(m.title.into());
    tag.set_artist(m.artist.into());
    tag.set_album(m.album.into());
    if let Some(a) = m.album_artist {
        tag.insert_text(ItemKey::AlbumArtist, a.into());
    }
    tag.set_track(m.track);
    tag.set_disk(m.disc);
    tag.insert_text(ItemKey::RecordingDate, m.year.into());
    tag.save_to_path(path, WriteOptions::default()).unwrap();
}

const META: Meta = Meta { title: "Tone", artist: "OneAuto CI", album: "Synthetic", album_artist: Some("Various"), track: 3, disc: 2, year: "2001" };

#[test]
fn tags_for_each_audio_fixture() {
    let d = dir("fixtures");
    #[allow(clippy::type_complexity)] // a test's table of cases
    let cases: [(&str, Vec<u8>, TagType, u32, Option<u8>, u64); 4] = [
        ("a.wav", wav(44100, 16, 1000), TagType::Id3v2, 44100, Some(16), 1000),
        ("a.flac", flac(96000, 24, 192_000), TagType::VorbisComments, 96000, Some(24), 2000),
        ("a.mp3", mp3(), TagType::Id3v2, 44100, None, 1044),
        ("a.aiff", aiff(48000, 24, 24_000), TagType::Id3v2, 48000, Some(24), 500),
    ];
    for (name, bytes, kind, rate, bits, ms) in cases {
        let p = d.join(name);
        tagged(&p, &bytes, kind, &META);
        let t = read_tags(&p).unwrap_or_else(|| panic!("{name}: no tags"));
        let strings = (t.title.as_deref(), t.artist.as_deref(), t.album.as_deref(), t.album_artist.as_deref());
        assert_eq!(strings, (Some("Tone"), Some("OneAuto CI"), Some("Synthetic"), Some("Various")), "{name}");
        assert_eq!((t.track, t.disc, t.year, t.rate, t.bits), (Some(3), Some(2), Some(2001), Some(rate), bits), "{name}");
        let got = t.duration_ms.unwrap_or_else(|| panic!("{name}: no duration"));
        assert!(got.abs_diff(ms) <= 30, "{name}: {got} ms, not about {ms}");
    }
}

#[test]
fn tag_strings_are_made_safe_and_capped() {
    let d = dir("safe");
    let long = format!("a\tb\u{1b}c{}", "x".repeat(1000));
    let m = Meta { title: &long, artist: "  ", album: "ok", album_artist: None, ..META };
    let p = d.join("a.flac");
    tagged(&p, &flac(44100, 16, 44100), TagType::VorbisComments, &m);
    let t = read_tags(&p).unwrap();
    let title = t.title.unwrap();
    assert!(title.starts_with("a\u{fffd}b\u{fffd}cxxx") && title.chars().count() == 255, "{title:?}");
    assert_eq!((t.artist, t.album.as_deref(), t.album_artist), (None, Some("ok"), None), "blank is no tag");
}

#[test]
fn read_tags_random_bytes_never_panic() {
    let d = dir("random-tags");
    let mut x: u64 = 0xdead_beef_cafe_f00d;
    let mut rnd = move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    // Each format's magic first, so the bytes reach lofty's parsers rather than its type guess.
    let magics: [&[u8]; 9] = [b"ID3\x04\x00\x00", b"fLaC", b"OggS\x00\x02", b"RIFF\xff\xff\x00\x00WAVE", b"FORM\x00\x01\x00\x00AIFF", b"\x00\x00\x00\x20ftypM4A ", b"MAC ", b"\xff\xfb\x90\x44", b"wvpk"];
    let names = ["x.mp3", "x.flac", "x.ogg", "x.wav", "x.aiff", "x.m4a", "x.ape", "x.mp3", "x.wv"];
    for i in 0..3000 {
        let k = i % magics.len();
        let mut bytes = magics[k].to_vec();
        let n = (rnd() % 2000) as usize;
        bytes.extend((0..n).map(|_| if rnd() % 3 == 0 { 0xff } else { rnd() as u8 }));
        let p = d.join(names[k]);
        fs::write(&p, &bytes).unwrap();
        if let Some(t) = read_tags(&p) {
            assert!(t.title.iter().chain(&t.artist).chain(&t.album).all(|s| s.chars().count() <= 255 && !s.chars().any(char::is_control)));
        }
    }
}

#[test]
fn read_tags_reads_at_most_64_mib() {
    // 2 GiB of zeros named .mp3 (sparse): lofty's frame-sync search would read all of it, byte by byte.
    let d = dir("big");
    let p = d.join("noise.mp3");
    fs::File::create(&p).unwrap().set_len(2 << 30).unwrap();
    let start = Instant::now();
    assert_eq!(read_tags(&p), None);
    assert!(start.elapsed() < Duration::from_secs(20), "{:?}", start.elapsed());
    // A tagged file whose audio runs past the cap still has its tags and length: lofty seeks over the audio.
    let q = d.join("long.flac");
    tagged(&q, &flac(44100, 16, 44100 * 600), TagType::VorbisComments, &META);
    fs::File::options().append(true).open(&q).unwrap().set_len(100 << 20).unwrap();
    let t = read_tags(&q).unwrap();
    assert_eq!((t.title.as_deref(), t.duration_ms), (Some("Tone"), Some(600_000)));
}

#[test]
fn wma_falls_back_to_file_name_then_learns() {
    let d = dir("wma");
    fs::write(d.join("Old Song.wma"), b"0&\xb2\x75\x8e\x66\xcf\x11 not an ASF lofty reads").unwrap();
    assert_eq!(read_tags(&d.join("Old Song.wma")), None);
    let mut index = scan(&source(&d), &Index::default(), &AtomicBool::new(false));
    assert_eq!(index.entries.len(), 1);
    assert_eq!((index.entries[0].kind, index.entries[0].tags.title.as_deref()), (Kind::Audio, Some("Old Song")));
    // The pipeline's TAG messages at play time.
    index.learn(Path::new("Old Song.wma"), Tags { title: Some("Real Title".into()), artist: Some("A\u{7}rtist".into()), ..Tags::default() });
    index.learn(Path::new("Old Song.wma"), Tags { album: Some("Album".into()), ..Tags::default() });
    index.learn(Path::new("not indexed.wma"), Tags { title: Some("ignored".into()), ..Tags::default() });
    let t = &index.entries[0].tags;
    assert_eq!((t.title.as_deref(), t.artist.as_deref(), t.album.as_deref()), (Some("Real Title"), Some("A\u{fffd}rtist"), Some("Album")));
    assert_eq!(index.entries.len(), 1);
}

fn entry(rel: &str, kind: Kind, tags: Tags) -> Entry {
    Entry { rel: rel.into(), size: 1, mtime: 0, kind, tags }
}

fn song(rel: &str, artist: &str, album: &str, album_artist: Option<&str>, disc: Option<u32>, track: Option<u32>) -> Entry {
    let s = |v: &str| Some(v.to_string()).filter(|v| !v.is_empty());
    let tags = Tags { title: Some(rel.into()), artist: s(artist), album: s(album), album_artist: album_artist.map(str::to_string), disc, track, ..Tags::default() };
    entry(rel, Kind::Audio, tags)
}

#[test]
fn index_tsv_roundtrip_escapes_tabs_newlines() {
    let d = dir("roundtrip");
    let full = Tags {
        title: Some("Tab\there\nnew\\line\r".into()),
        artist: Some("Ärtist".into()),
        album: Some("Album".into()),
        album_artist: Some("AA".into()),
        track: Some(1),
        disc: Some(2),
        year: Some(1999),
        duration_ms: Some(123_456),
        rate: Some(96000),
        bits: Some(24),
    };
    let odd = PathBuf::from(OsStr::from_bytes(b"Music/a\tb\nc\\d\\x41 \xff\xfe.flac"));
    let index = Index {
        entries: vec![
            Entry { rel: odd.clone(), size: u64::MAX, mtime: -5, kind: Kind::Audio, tags: full },
            Entry { rel: "Video/clip.mkv".into(), size: 0, mtime: i64::MAX, kind: Kind::Video, tags: Tags { title: Some("clip".into()), ..Tags::default() } },
            entry("bare.mp3", Kind::Audio, Tags::default()),
        ],
    };
    let p = d.join("library-usb-1.tsv");
    index.save(&p).unwrap();
    assert_eq!(Index::load(&p), index);
    assert_eq!(fs::read(&p).unwrap().iter().filter(|&&b| b == b'\n').count(), 4, "a header and one line an entry");
    assert!(!d.join("library-usb-1.tsv.tmp").exists());
    assert_eq!(Index::load(&d.join("missing.tsv")), Index::default());
    fs::write(&p, "not an index\nbare.mp3\t1\t0\ta\t\t\t\t\t\t\t\t\t\t\n").unwrap();
    assert_eq!(Index::load(&p), Index::default(), "no header: rescanned");
}

#[test]
fn index_load_drops_bad_lines() {
    let d = dir("bad-lines");
    let p = d.join("library-x.tsv");
    // rel, size, mtime, kind, title, artist, album, album artist, track, disc, year, duration, rate, bits
    let line = |rel: &str, size: &str, kind: &str, title: &str, bits: &str| [rel, size, "0", kind, title, "", "", "", "", "", "", "", "", bits].join("\t");
    let lines = [
        line("/abs.mp3", "1", "a", "", ""),
        line("../up.mp3", "1", "a", "", ""),
        line("a/../b.mp3", "1", "a", "", ""),
        line("", "1", "a", "", ""),
        line("x\\x00.mp3", "1", "a", "", ""),
        line("x.mp3", "nope", "a", "", ""),
        line("x.mp3", "1", "q", "", ""),
        line("x.mp3", "1", "a", "", "").rsplit_once('\t').unwrap().0.to_string(),
        format!("{}\textra", line("x.mp3", "1", "a", "", "")),
        line("x.mp3", "1", "a", "bad\\escape", ""),
        line("x.mp3", "1", "a", "not\\xffutf8", ""),
        line("x.mp3", "1", "a", "", "256"),
        line("ok.mp3", "1", "a", "T", "24"),
    ];
    fs::write(&p, format!("oneauto-library 1\n{}\n", lines.join("\n"))).unwrap();
    let index = Index::load(&p);
    assert_eq!(index.entries.iter().map(|e| e.rel.to_str().unwrap()).collect::<Vec<_>>(), ["ok.mp3"]);
    assert_eq!((index.entries[0].tags.title.as_deref(), index.entries[0].tags.bits), (Some("T"), Some(24)));
}

#[test]
fn index_random_bytes_never_panic() {
    let d = dir("random-index");
    let p = d.join("library-r.tsv");
    let mut x: u64 = 0x0123_4567_89ab_cdef;
    let mut rnd = move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    let valid = Index { entries: vec![song("a/b.mp3", "A", "B", None, Some(1), Some(2)), entry("v.mkv", Kind::Video, Tags::default())] };
    valid.save(&p).unwrap();
    let base = fs::read(&p).unwrap();
    const ALPHA: &[u8] = b"oneauto-library 1\n\t\\xtnr0123456789av/.";
    for i in 0..10_000 {
        let bytes: Vec<u8> = if i % 2 == 0 {
            let mut b = base.clone(); // a valid index, damaged
            for _ in 0..1 + rnd() % 4 {
                let at = (rnd() as usize) % b.len();
                b[at] = if rnd() % 2 == 0 { rnd() as u8 } else { ALPHA[(rnd() as usize) % ALPHA.len()] };
            }
            b
        } else {
            let mut b = b"oneauto-library 1\n".to_vec();
            b.extend((0..rnd() % 300).map(|_| if rnd() % 4 == 0 { rnd() as u8 } else { ALPHA[(rnd() as usize) % ALPHA.len()] }));
            b
        };
        fs::write(&p, &bytes).unwrap();
        for e in Index::load(&p).entries {
            assert!(!e.rel.as_os_str().is_empty() && e.rel.components().all(|c| matches!(c, Component::Normal(_))), "{e:?}");
        }
    }
}

#[test]
fn incremental_scan_reuses_unchanged() {
    let d = dir("incremental");
    let src = source(&d);
    let m = |title| Meta { title, ..META };
    tagged(&d.join("a.wav"), &wav(44100, 16, 100), TagType::Id3v2, &m("A"));
    tagged(&d.join("b.wav"), &wav(44100, 16, 100), TagType::Id3v2, &m("B"));
    tagged(&d.join("same size.wav"), &wav(44100, 16, 100), TagType::Id3v2, &m("S"));
    fs::create_dir(d.join("Video")).unwrap();
    fs::write(d.join("Video/clip.mp4"), [0u8; 64]).unwrap();
    fs::write(d.join("notes.txt"), "not media").unwrap();
    fs::write(d.join("list.m3u"), "a.wav").unwrap();
    fs::write(d.join("gone.wav"), wav(8000, 16, 10)).unwrap();
    let stop = AtomicBool::new(false);
    let mut old = scan(&src, &Index::default(), &stop);
    let mut rels: Vec<&str> = old.entries.iter().map(|e| e.rel.to_str().unwrap()).collect();
    rels.sort();
    assert_eq!(rels, ["Video/clip.mp4", "a.wav", "b.wav", "gone.wav", "same size.wav"]);
    let clip = old.entries.iter().find(|e| e.kind == Kind::Video).unwrap();
    assert_eq!(clip.tags.title.as_deref(), Some("clip"), "a video is named by its file");
    // A tag learnt at play time, which only a reused entry keeps.
    old.learn(Path::new("a.wav"), Tags { title: Some("Learnt".into()), ..Tags::default() });
    old.learn(Path::new("same size.wav"), Tags { title: Some("Learnt".into()), ..Tags::default() });
    // b.wav changes size; same size.wav changes only its mtime; c.wav is new; gone.wav goes.
    tagged(&d.join("b.wav"), &wav(44100, 16, 200), TagType::Id3v2, &m("B2"));
    let f = fs::File::options().write(true).open(d.join("same size.wav")).unwrap();
    f.set_modified(SystemTime::now() - Duration::from_secs(3600)).unwrap();
    tagged(&d.join("c.wav"), &wav(44100, 16, 100), TagType::Id3v2, &m("C"));
    fs::remove_file(d.join("gone.wav")).unwrap();
    let new = scan(&src, &old, &stop);
    let title = |rel: &str| new.entries.iter().find(|e| e.rel == Path::new(rel)).map(|e| e.tags.title.clone().unwrap());
    assert_eq!(
        [title("a.wav"), title("b.wav"), title("same size.wav"), title("c.wav"), title("gone.wav"), title("Video/clip.mp4")],
        [Some("Learnt".into()), Some("B2".into()), Some("S".into()), Some("C".into()), None, Some("clip".into())]
    );
}

#[test]
fn caps_50000_and_4_volumes_16mib() {
    let d = dir("caps");
    // 50,000 entries a volume.
    let many = Index { entries: (0..50_001).map(|i| entry(&format!("{i}.mp3"), Kind::Audio, Tags::default())).collect() };
    let p = d.join("library-many.tsv");
    many.save(&p).unwrap();
    assert_eq!(Index::load(&p).entries.len(), 50_000);
    // 16 MiB a file: entries past it are not written (the next scan finds them again).
    let long = "é".repeat(255);
    let big = Tags { title: Some(long.clone()), artist: Some(long.clone()), album: Some(long.clone()), album_artist: Some(long), ..Tags::default() };
    let heavy = Index { entries: (0..10_000).map(|i| entry(&format!("{i}.flac"), Kind::Audio, big.clone())).collect() };
    let p = d.join("library-heavy.tsv");
    heavy.save(&p).unwrap();
    let size = fs::metadata(&p).unwrap().len();
    let loaded = Index::load(&p).entries.len();
    assert!(size <= 16 << 20 && (7_000..10_000).contains(&loaded), "{size} bytes, {loaded} entries");
    fs::write(&p, vec![b'x'; (16 << 20) + 1]).unwrap();
    assert_eq!(Index::load(&p), Index::default(), "a file over 16 MiB is not read");
    // 4 volumes and 16 MiB in all: the least recently saved go, other files stay.
    let d = dir("volumes");
    let old = |name: &str, bytes: usize, age_s: u64| {
        fs::write(d.join(name), vec![b'x'; bytes]).unwrap();
        let f = fs::File::options().write(true).open(d.join(name)).unwrap();
        f.set_modified(SystemTime::now() - Duration::from_secs(age_s)).unwrap();
    };
    old("library-v1.tsv", 1000, 10);
    old("library-v2.tsv", 9 << 20, 20);
    old("library-v3.tsv", 8 << 20, 30); // would pass 16 MiB
    old("library-v4.tsv", 1000, 40);
    old("library-v5.tsv", 1000, 50); // a fifth volume
    old("resume.toml", 1000, 60);
    old("bad.txt", 1000, 60);
    Index { entries: vec![entry("a.mp3", Kind::Audio, Tags::default())] }.save(&d.join("library-new.tsv")).unwrap();
    let mut left: Vec<String> = fs::read_dir(&d).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    left.sort();
    assert_eq!(left, ["bad.txt", "library-new.tsv", "library-v1.tsv", "library-v2.tsv", "library-v4.tsv", "resume.toml"]);
}

#[test]
fn album_grouping_by_album_artist_then_artist() {
    let index = Index {
        entries: vec![
            song("A/Hits/1.mp3", "A", "Hits", None, None, Some(1)),
            song("B/Hits/1.mp3", "B", "Hits", None, None, Some(1)),
            song("Now/1.mp3", "X", "Now 1", Some("Various Artists"), None, Some(1)),
            song("Now/2.mp3", "Y", "Now 1", Some("Various Artists"), None, Some(2)),
            song("loose.mp3", "", "", None, None, None),
            entry("clip.mkv", Kind::Video, Tags { artist: Some("V".into()), album: Some("Hits".into()), ..Tags::default() }),
        ],
    };
    let key = |artist: &str, album: &str| AlbumKey { artist: artist.into(), album: album.into() };
    assert_eq!(index.artists(), ["", "A", "B", "Various Artists"]);
    assert_eq!(index.albums(None), [key("", ""), key("A", "Hits"), key("B", "Hits"), key("Various Artists", "Now 1")]);
    assert_eq!(index.albums(Some("A")), [key("A", "Hits")]);
    assert_eq!(index.albums(Some("X")), [], "a track artist of a compilation is not its album's artist");
    let rels = |v: Vec<&Entry>| v.iter().map(|e| e.rel.to_str().unwrap().to_string()).collect::<Vec<_>>();
    assert_eq!(rels(index.songs(&key("Various Artists", "Now 1"))), ["Now/1.mp3", "Now/2.mp3"]);
    assert_eq!(rels(index.songs(&key("", ""))), ["loose.mp3"]);
    assert_eq!(rels(index.videos()), ["clip.mkv"]);
}

#[test]
fn track_disc_order() {
    let s = |rel, disc, track| song(rel, "A", "Al", None, disc, track);
    let index = Index {
        entries: vec![
            s("d2t1.mp3", Some(2), Some(1)),
            s("b.mp3", None, None),
            s("d1t2.mp3", Some(1), Some(2)),
            s("t10.mp3", None, Some(10)),
            s("a.mp3", None, None),
            s("d1t1.mp3", Some(1), Some(1)),
            s("t3.mp3", None, Some(3)),
        ],
    };
    let order: Vec<&str> = index.songs(&AlbumKey { artist: "A".into(), album: "Al".into() }).iter().map(|e| e.rel.to_str().unwrap()).collect();
    assert_eq!(order, ["d1t1.mp3", "d1t2.mp3", "t3.mp3", "t10.mp3", "a.mp3", "b.mp3", "d2t1.mp3"], "no disc is disc 1; untracked last, by name");
}

#[test]
fn all_songs_by_title_then_path() {
    let mut a = song("x/Song 10.mp3", "A", "Al", None, None, None);
    a.tags.title = Some("Song 10".into());
    let mut b = song("y/song 2.flac", "B", "Bl", None, None, None);
    b.tags.title = Some("song 2".into());
    let mut c = song("a/song 2.mp3", "C", "Cl", None, None, None);
    c.tags.title = Some("song 2".into());
    let index = Index { entries: vec![a, entry("v.mkv", Kind::Video, Tags::default()), b, c] };
    let order: Vec<&str> = index.all_songs().iter().map(|e| e.rel.to_str().unwrap()).collect();
    assert_eq!(order, ["a/song 2.mp3", "y/song 2.flac", "x/Song 10.mp3"], "numbers by value, ties by path, no videos");
}

#[test]
fn videos_in_natural_order() {
    let v = |rel| entry(rel, Kind::Video, Tags::default());
    let index = Index { entries: vec![v("Ep 10.mkv"), v("Ep 2.mkv"), song("x.mp3", "A", "B", None, None, None), v("ep 1.mkv")] };
    assert_eq!(index.videos().iter().map(|e| e.rel.to_str().unwrap()).collect::<Vec<_>>(), ["ep 1.mkv", "Ep 2.mkv", "Ep 10.mkv"]);
}

#[test]
fn scan_thread_low_priority() {
    let d = dir("priority");
    fs::write(d.join("a.wav"), wav(8000, 16, 10)).unwrap();
    let src = source(&d);
    let (nice, ioprio) = std::thread::spawn(move || {
        scan(&src, &Index::default(), &AtomicBool::new(false));
        // SAFETY: plain syscalls on this thread's own id.
        unsafe {
            let tid = libc::gettid();
            (libc::getpriority(libc::PRIO_PROCESS, tid as libc::id_t), libc::syscall(libc::SYS_ioprio_get, 1, tid))
        }
    })
    .join()
    .unwrap();
    assert_eq!(nice, 19);
    assert_eq!(ioprio >> 13, 3, "IOPRIO_CLASS_IDLE");
    // SAFETY: as above; the test's own thread keeps its priority.
    let own = unsafe { libc::syscall(libc::SYS_ioprio_get, 1, libc::gettid()) };
    assert_ne!(own >> 13, 3);
}

#[test]
fn scan_stops_when_source_removed() {
    let d = dir("stop");
    for i in 0..50 {
        fs::write(d.join(format!("{i}.wav")), wav(8000, 16, 10)).unwrap();
    }
    let src = source(&d);
    let old = scan(&src, &Index::default(), &AtomicBool::new(false));
    assert_eq!(old.entries.len(), 50);
    fs::write(d.join("new.wav"), wav(8000, 16, 10)).unwrap();
    let start = Instant::now();
    assert_eq!(scan(&src, &old, &AtomicBool::new(true)), old, "stopped: the old index, not a part of a new one");
    assert!(start.elapsed() < Duration::from_secs(2));
    let gone = source(&d.join("unmounted"));
    assert_eq!(scan(&gone, &old, &AtomicBool::new(false)), old, "a source that can't be read keeps its index");
}

// Task 23's screens and Task 25's search work on `Library`: every mounted source's index as one, sorted once.

fn titled(rel: &str, title: &str, artist: &str, album: &str) -> Entry {
    let s = |v: &str| Some(v.to_string()).filter(|v| !v.is_empty());
    entry(rel, Kind::Audio, Tags { title: s(title), artist: s(artist), album: s(album), ..Tags::default() })
}

fn two_sources() -> Library {
    let card = Index { entries: vec![titled("a/1.flac", "Yesterday", "The Beatles", "Help!"), titled("a/2.flac", "Help!", "The Beatles", "Help!"), entry("v/clip 10.mkv", Kind::Video, Tags { title: Some("clip 10".into()), ..Tags::default() })] };
    let stick = Index { entries: vec![titled("x.mp3", "Été Indien", "Joe Dassin", "L'Album de son vivant"), titled("y.mp3", "10 Ans", "Björk", "Debut"), titled("z.mp3", "2 Ans", "Björk", "Debut"), entry("v/clip 9.mkv", Kind::Video, Tags::default())] };
    Library::new(vec![("internal".into(), Arc::new(card)), ("usb-1".into(), Arc::new(stick))])
}

fn title(l: &Library, r: Ref) -> String {
    l.entry(r).1.tags.title.clone().unwrap_or_default()
}

#[test]
fn library_merges_sources_into_tabs() {
    let l = two_sources();
    assert_eq!(l.artists(), ["Björk", "Joe Dassin", "The Beatles"]);
    let albums: Vec<&str> = l.albums().iter().map(|a| a.key.album.as_str()).collect();
    assert_eq!(albums, ["Debut", "Help!", "L'Album de son vivant"]);
    // All songs by title, in natural order ("2 Ans" before "10 Ans"), whichever source each is on.
    let songs: Vec<String> = l.songs().iter().map(|&r| title(&l, r)).collect();
    assert_eq!(songs, ["2 Ans", "10 Ans", "Été Indien", "Help!", "Yesterday"]);
    assert_eq!(l.entry(l.songs()[0]).0, "usb-1");
    let videos: Vec<&Path> = l.videos().iter().map(|&r| l.entry(r).1.rel.as_path()).collect();
    assert_eq!(videos, [Path::new("v/clip 9.mkv"), Path::new("v/clip 10.mkv")]);
    // Artist, then album, then songs in disc and track order (here untracked: by file name).
    let b = l.artist("The Beatles").unwrap();
    let theirs = l.albums_of(&l.artists()[b]);
    assert_eq!(theirs.len(), 1);
    let help = &l.albums()[theirs[0]];
    assert_eq!(help.songs.iter().map(|&r| title(&l, r)).collect::<Vec<_>>(), ["Yesterday", "Help!"]);
    assert_eq!(l.album(&help.key), Some(theirs[0]));
    assert_eq!(l.album(&AlbumKey { artist: "Nobody".into(), album: "Help!".into() }), None);
    assert_eq!(l.item(help.songs[0]), QItem { source: "internal".into(), rel: "a/1.flac".into() });
}

#[test]
fn library_of_nothing_is_empty() {
    let l = Library::new(Vec::new());
    assert!(l.artists().is_empty() && l.albums().is_empty() && l.songs().is_empty() && l.videos().is_empty());
    assert_eq!(l.search("a", 10), []);
}

#[test]
fn search_case_and_accent_insensitive() {
    let l = two_sources();
    let songs = |q: &str| l.search(q, 50).into_iter().filter_map(|h| if let Hit::Song(r) = h { Some(title(&l, r)) } else { None }).collect::<Vec<_>>();
    assert_eq!(songs("ete"), ["Été Indien"]);
    assert_eq!(songs("ÉTÉ IND"), ["Été Indien"]);
    assert_eq!(songs("YESTER"), ["Yesterday"]);
    // A name decomposed as macOS writes it (e + U+0301) is the same name.
    assert_eq!(songs("e\u{301}te\u{301}"), ["Été Indien"]);
    // Words start anywhere in a name, and punctuation is a space.
    assert_eq!(songs("indien"), ["Été Indien"]);
    assert_eq!(songs("help"), ["Help!"]);
    assert_eq!(l.search("bjork", 10), [Hit::Artist(0)]);
    assert_eq!(l.search("  joe   dassin! ", 10), [Hit::Artist(1)]);
    // The file name counts too.
    assert_eq!(l.search("clip 9", 10).len(), 1);
    assert_eq!(l.search("", 10), []);
    assert_eq!(l.search("!!", 10), []);
    assert_eq!(l.search("zzz", 10), []);
}

#[test]
fn search_ranks_artists_albums_songs() {
    let l = two_sources();
    let help = l.album(&AlbumKey { artist: "The Beatles".into(), album: "Help!".into() }).unwrap();
    let hits = l.search("help", 10);
    assert_eq!(hits.len(), 2, "{hits:?}");
    assert_eq!(hits[0], Hit::Album(help));
    assert!(matches!(hits[1], Hit::Song(r) if title(&l, r) == "Help!"));
    let hits = l.search("the beatles", 10);
    assert_eq!(hits, [Hit::Artist(2)], "an artist's songs are found through the artist");
    let l2 = Library::new(vec![("internal".into(), Arc::new(Index { entries: vec![titled("d.flac", "Debut", "Debut", "Debut")] }))]);
    assert_eq!(l2.search("deb", 10), [Hit::Artist(0), Hit::Album(0), Hit::Song(l2.songs()[0])]);
}

#[test]
fn search_limit() {
    let entries = (0..300).map(|i| titled(&format!("love song {i}.mp3"), &format!("Love {i}"), "", "")).collect();
    let l = Library::new(vec![("internal".into(), Arc::new(Index { entries }))]);
    assert_eq!(l.search("love", 25).len(), 25);
    assert_eq!(l.search("love", 1000).len(), 300, "each song once, though its title and file name both match");
    assert_eq!(l.search("love", 0), []);
}

/// 50,000 songs: built once, then each keystroke is a lookup in the sorted word index, not a pass over the songs.
#[test]
fn search_50000_fast() {
    let words = ["red", "blue", "green", "night", "day", "love", "road", "rain", "fire", "heart"];
    let entries: Vec<Entry> = (0..50_000)
        .map(|i| titled(&format!("Artist {}/Album {}/{i:05} Track.flac", i % 997, i % 4999), &format!("{} {} {i}", words[i % 10], words[i / 10 % 10]), &format!("Artist {}", i % 997), &format!("Album {}", i % 4999)))
        .collect();
    let start = Instant::now();
    let l = Library::new(vec![("internal".into(), Arc::new(Index { entries }))]);
    let built = start.elapsed();
    assert_eq!(l.songs().len(), 50_000);
    assert_eq!(l.artists().len(), 997);
    let typed = ["r", "re", "red", "red ", "red b", "red bl", "red blu", "red blue", "red blue 1", "red blue 12"];
    let start = Instant::now();
    for q in typed {
        assert!(!l.search(q, 100).is_empty(), "{q}");
    }
    let per_key = start.elapsed() / typed.len() as u32;
    eprintln!("50,000 songs: built in {built:?}, {per_key:?} a keystroke");
    // A pass over 50,000 songs' four names per key takes far longer than this in a debug build.
    assert!(per_key < Duration::from_millis(5), "{per_key:?} a keystroke");
    assert_eq!(l.search("red blue 12", 1000).len(), 11, "1210 and 12010 to 12910: red is i % 10 == 0, blue i / 10 % 10 == 1");
}
