// SPDX-License-Identifier: GPL-3.0-or-later
//! The update file: signature first, then the manifest's rules, then each file's hash while it streams.

mod common;

use common::{FIRMWARE, OTHER, SEED, boot, bundle, bundle_with, h, release, rng, v};
use oneauto_update::Error;
use oneauto_update::format::{
    Header, Kind, MAGIC, MAX_MANIFEST, Version, copy_verified, parse_manifest, public_key, read_header, verify_payload,
};

fn file(version: &str, root: &[u8]) -> Vec<u8> {
    bundle(version, root)
}

fn manifest(lines: &[&str]) -> String {
    lines.join("\n") + "\n"
}

/// A manifest with the required files, `extra` boot lines after them, and `root_len`.
fn text(extra: &[String], root_len: u64) -> String {
    let fw = format!("firmware {} {}", h(b"s"), h(b"f"));
    let mut l: Vec<String> = ["version 0.7.0", "build 2026-12-01.abc", "kind car", "from 0.6.0", "board pi4", &fw].map(String::from).to_vec();
    for (n, d) in boot().iter().take(4) {
        l.push(format!("boot {} {} {n}", d.len(), h(d)));
    }
    l.push(format!("boot 0 {} overlays/README", h(b"")));
    l.extend(extra.iter().cloned());
    l.push(format!("root {root_len} {}", h(b"")));
    manifest(&l.iter().map(String::as_str).collect::<Vec<_>>())
}

#[test]
fn packed_file_reads_back_and_its_files_verify() {
    let root = vec![9u8; 150_000];
    let f = file("0.7.0", &root);
    let mut r = f.as_slice();
    let Header { manifest, len } = read_header(&mut r, &[public_key(&SEED)]).unwrap();
    assert_eq!(manifest.release, release("0.7.0", Kind::Car, "0.1.0"));
    assert_eq!(manifest.firmware, FIRMWARE);
    assert_eq!(manifest.boot.len(), 6);
    assert_eq!(manifest.boot[0].name, "config.txt");
    assert_eq!(len + manifest.payload_len(), f.len() as u64, "the header and payload are the whole file");
    let mut out = Vec::new();
    for e in manifest.boot.iter().chain([&manifest.root]) {
        let mut got = Vec::new();
        copy_verified(&mut r, e, |off, d| {
            assert_eq!(off, got.len() as u64);
            got.extend_from_slice(d);
            Ok(())
        })
        .unwrap();
        out.push(got);
    }
    assert_eq!(out.last().unwrap(), &root);
    assert!(r.is_empty());
}

#[test]
fn another_key_or_any_changed_header_byte_is_refused() {
    let f = bundle_with(&release("0.7.0", Kind::Dev, "0.7.0"), &[1, 2, 3], &SEED);
    assert_eq!(read_header(&mut f.as_slice(), &[public_key(&OTHER)]).unwrap_err(), Error::Signature);
    // A second trusted key (rotation) is tried too.
    assert!(read_header(&mut f.as_slice(), &[public_key(&OTHER), public_key(&SEED)]).is_ok());
    let m = u32::from_le_bytes(f[8..12].try_into().unwrap()) as usize;
    for i in 0..12 + m + 64 {
        let mut bad = f.clone();
        bad[i] ^= 0x01;
        assert!(read_header(&mut bad.as_slice(), &[public_key(&SEED)]).is_err(), "byte {i} flipped was accepted");
    }
}

#[test]
fn a_changed_payload_byte_fails_that_files_hash() {
    let mut f = file("0.7.0", &[1, 2, 3]);
    let n = f.len();
    f[n - 2] ^= 0x80; // inside root
    let mut r = f.as_slice();
    let hd = read_header(&mut r, &[public_key(&SEED)]).unwrap();
    for e in &hd.manifest.boot {
        copy_verified(&mut r, e, |_, _| Ok(())).unwrap();
    }
    assert_eq!(copy_verified(&mut r, &hd.manifest.root, |_, _| Ok(())), Err(Error::Hash("root".into())));
}

#[test]
fn a_cut_short_file_is_truncated_not_a_panic() {
    let f = file("0.7.0", &[1; 1000]);
    let m = u32::from_le_bytes(f[8..12].try_into().unwrap()) as usize;
    let hd = read_header(&mut f.as_slice(), &[public_key(&SEED)]).unwrap();
    // Inside each field of the header, and at each part's first and last byte.
    let mut cuts = vec![0, 5, 8, 11, 12, 12 + m / 2, 12 + m, 12 + m + 63];
    let mut at = hd.len;
    for e in hd.manifest.boot.iter().chain([&hd.manifest.root]).filter(|e| e.len > 0) {
        cuts.extend([at as usize + 1, (at + e.len) as usize - 1]);
        at += e.len;
    }
    for cut in cuts {
        let mut r = &f[..cut];
        let res = read_header(&mut r, &[public_key(&SEED)]).and_then(|hd| {
            for e in hd.manifest.boot.iter().chain([&hd.manifest.root]) {
                copy_verified(&mut r, e, |_, _| Ok(()))?;
            }
            Ok(())
        });
        assert_eq!(res, Err(Error::Truncated), "cut at {cut}");
    }
}

#[test]
fn the_manifest_length_is_bounded_before_anything_is_allocated() {
    let mut f = MAGIC.to_vec();
    f.extend_from_slice(&u32::MAX.to_le_bytes());
    assert_eq!(read_header(&mut f.as_slice(), &[public_key(&SEED)]).unwrap_err(), Error::ManifestLen(u32::MAX));
    let mut f = MAGIC.to_vec();
    f.extend_from_slice(&(MAX_MANIFEST + 1).to_le_bytes());
    assert!(matches!(read_header(&mut f.as_slice(), &[]), Err(Error::ManifestLen(_))));
    assert_eq!(read_header(&mut &b"PK\x03\x04 a zip file"[..], &[]).unwrap_err(), Error::Magic);
}

#[test]
fn manifest_rules() {
    assert!(parse_manifest(&text(&[], 10)).is_ok());
    let bad = |extra: &[&str], root_len: u64| {
        let e: Vec<String> = extra.iter().map(|s| s.to_string()).collect();
        parse_manifest(&text(&e, root_len)).is_err()
    };
    let z = h(b"");
    // Names stay inside the slot's directory, so nothing reaches recovery.bin or another slot.
    for name in ["../config.txt", "/recovery.bin", "a/Image", "overlays/x/y.dtbo", ".hidden", "Image gz", "", "é"] {
        assert!(bad(&[&format!("boot 0 {z} {name}")], 10), "{name:?} accepted");
    }
    assert!(bad(&[&format!("boot 0 {z} Image")], 10), "a duplicate");
    assert!(bad(&[&format!("boot 0 {z} {}", "x".repeat(65))], 10), "a long name");
    assert!(bad(&[&format!("boot 33554433 {z} Image")], 10), "a boot file over 32 MiB");
    assert!(bad(&[], 0), "an empty root");
    assert!(bad(&[], (2 << 30) + 1), "a root bigger than the slot");
    assert!(parse_manifest(&text(&[], 2 << 30)).is_ok(), "a root as big as the slot (R116: 2 GiB)");
    assert!(bad(&["boot 1 00 Image"], 10), "a short hash");
    assert!(bad(&["colour blue"], 10), "an unknown line");
    // Each head line: its value, its key, its place.
    let t = text(&[], 10);
    for (from, to) in [
        ("board pi4", "board pi5"),
        ("version 0.7.0", "version seven"),
        ("version 0.7.0", "version 0.5.0"), // older than its from
        ("build 2026-12-01.abc", "build "),
        ("build 2026-12-01.abc", "build a/b"),
        ("build 2026-12-01.abc", &format!("build {}", "x".repeat(65))),
        ("kind car", "kind truck"),
        ("kind car", "kind Car"),
        ("from 0.6.0", "from 0.8.0"),
        ("from 0.6.0", "from"),
        ("firmware ", "firmware 00 "),
        ("firmware ", "fw "),
    ] {
        assert!(parse_manifest(&t.replacen(from, to, 1)).is_err(), "{from:?} -> {to:?} accepted");
    }
    let swap = |a: &str, b: &str| t.replace(a, "TMP").replace(b, a).replace("TMP", b);
    assert!(parse_manifest(&swap("kind car", "build 2026-12-01.abc")).is_err(), "the head lines' order");
    assert!(parse_manifest(&swap("board pi4", "from 0.6.0")).is_err());
    let swapped = text(&[], 10).replace(" config.txt", " TMP").replace(" cmdline.txt", " config.txt").replace(" TMP", " cmdline.txt");
    assert!(parse_manifest(&swapped).is_err(), "config.txt and cmdline.txt come first");
    let no_readme: String = text(&[], 10).lines().filter(|l| !l.ends_with("README")).map(|l| format!("{l}\n")).collect();
    assert!(parse_manifest(&no_readme).is_err(), "overlays/README makes the slot's overlays its own");
    assert!(parse_manifest(&format!("{}root 1 {z}\n", text(&[], 10))).is_err(), "two roots");
    assert!(parse_manifest(&text(&[], 10).replace("\n", "\r\n")).is_err());
}

#[test]
fn versions_order_as_semver() {
    let order = ["0.5.9", "0.6.0-beta.1", "0.6.0-beta.2", "0.6.0-beta.10", "0.6.0-rc.1", "0.6.0", "0.6.1", "0.10.0", "1.0.0"];
    let v: Vec<Version> = order.iter().map(|s| Version::parse(s).unwrap()).collect();
    for w in v.windows(2) {
        assert!(w[0] < w[1], "{} < {}", w[0], w[1]);
    }
    assert_eq!(Version::parse("0.6.0-beta.1").unwrap().to_string(), "0.6.0-beta.1");
    for s in ["", "1", "1.2", "1.2.3.4", "1.2.x", "-1.2.3", "1.2.3-", "1.2.3-a b", "99999999999.0.0"] {
        assert!(Version::parse(s).is_none(), "{s:?}");
    }
}

#[test]
fn random_bytes_never_panic() {
    let mut rnd = rng(0x9e37_79b9_7f4a_7c15);
    let keys = [public_key(&SEED)];
    for _ in 0..20_000 {
        let n = (rnd() % 200) as usize;
        let mut buf: Vec<u8> = (0..n).map(|_| rnd() as u8).collect();
        if n >= 12 && rnd().is_multiple_of(2) {
            buf[..8].copy_from_slice(&MAGIC);
            buf[8..12].copy_from_slice(&((rnd() % 300) as u32).to_le_bytes());
        }
        let _ = read_header(&mut buf.as_slice(), &keys);
        // The parser behind the signature gets random text too, made of manifest-ish words.
        let words = ["version", "build", "kind", "car", "from", "firmware", "board", "boot", "root", "pi4", "0.7.0", "1", "config.txt", "\n", " ", "ff", "-1"];
        let t: String = (0..(rnd() % 30)).map(|_| words[(rnd() % words.len() as u64) as usize]).collect();
        let _ = parse_manifest(&t);
        let _ = parse_manifest(&String::from_utf8_lossy(&buf));
        let _ = Version::parse(&String::from_utf8_lossy(&buf[..n.min(12)]));
    }
}

#[test]
fn a_tampered_part_fails_the_check_before_any_write() {
    let f = file("0.7.0", &[9; 5000]);
    let hd = read_header(&mut f.as_slice(), &[public_key(&SEED)]).unwrap();
    let mut at = hd.len as usize;
    // One byte changed in each part in turn: verify_payload, which writes nothing, names that part.
    for e in hd.manifest.boot.iter().chain([&hd.manifest.root]) {
        if e.len > 0 {
            let mut bad = f.clone();
            bad[at + e.len as usize / 2] ^= 0x40;
            let mut r = &bad[hd.len as usize..];
            assert_eq!(verify_payload(&mut r, &hd.manifest), Err(Error::Hash(e.name.clone())), "{}", e.name);
        }
        at += e.len as usize;
    }
    assert_eq!(verify_payload(&mut &f[hd.len as usize..], &hd.manifest), Ok(()));
}

#[test]
fn pack_refuses_what_the_device_would() {
    let b = boot();
    let refs: Vec<(&str, &[u8])> = b.iter().map(|(n, d)| (*n, d.as_slice())).collect();
    let r = release("0.7.0", Kind::Car, "0.1.0");
    assert!(oneauto_update::format::pack(&r, FIRMWARE, &refs[1..], b"root", &SEED).is_err(), "no config.txt first");
    assert!(oneauto_update::format::pack(&r, FIRMWARE, &refs, b"", &SEED).is_err(), "an empty root");
    assert_eq!(v("0.7.0"), Version::parse("0.7.0").unwrap());
}
