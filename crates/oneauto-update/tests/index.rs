// SPDX-License-Identifier: GPL-3.0-or-later
//! The signed index: signature first, then every field's rules; random bytes never panic.

mod common;

use common::{OTHER, SEED, release, rng};
use oneauto_update::Error;
use oneauto_update::format::{Kind, public_key};
use oneauto_update::index::{Index, MAX_INDEX, make, parse};

fn index() -> Index {
    Index {
        release: release("0.10.0", Kind::Car, "0.9.0"),
        size: 36_741_120,
        sha256: [0xab; 32],
        url: "https://github.com/o/r/releases/download/v0.10.0/oneauto-0.10.0-car.oaupd".into(),
        notes: vec!["Over-the-air updates.".into(), "Fixes: the volume keys — all of them.".into()],
    }
}

/// `text` (the lines before the signature) signed as the release tool signs it.
fn signed(text: &str) -> Vec<u8> {
    let mut out = text.as_bytes().to_vec();
    let sig = oneauto_update::format::sign(&out, &SEED).unwrap();
    out.extend_from_slice(format!("sig {}\n", oneauto_update::format::hex(&sig)).as_bytes());
    out
}

fn body() -> String {
    let f = make(&index(), &SEED).unwrap();
    let s = String::from_utf8(f).unwrap();
    s[..s.rfind("sig ").unwrap()].to_string()
}

#[test]
fn made_index_reads_back() {
    let f = make(&index(), &SEED).unwrap();
    assert_eq!(parse(&f, &[public_key(&OTHER), public_key(&SEED)]), Ok(index()));
    let mut none = index();
    none.notes.clear();
    assert_eq!(parse(&make(&none, &SEED).unwrap(), &[public_key(&SEED)]).unwrap().notes, Vec::<String>::new());
}

#[test]
fn any_changed_byte_or_another_key_is_refused() {
    let f = make(&index(), &SEED).unwrap();
    assert_eq!(parse(&f, &[public_key(&OTHER)]), Err(Error::Signature));
    for i in 0..f.len() - 1 {
        let mut bad = f.clone();
        bad[i] ^= 0x01;
        assert!(parse(&bad, &[public_key(&SEED)]).is_err(), "byte {i} flipped was accepted");
    }
    for cut in 0..f.len() {
        assert!(parse(&f[..cut], &[public_key(&SEED)]).is_err(), "cut at {cut} accepted");
    }
}

#[test]
fn each_field_is_checked_even_when_signed() {
    let ok = body();
    assert!(parse(&signed(&ok), &[public_key(&SEED)]).is_ok());
    for (from, to) in [
        ("oneauto-index 1", "oneauto-index 2"),
        ("version 0.10.0", "version ten"),
        ("build 2026-12-01.abc1234", "build a b"),
        ("kind car", "kind boat"),
        ("from 0.9.0", "from 0.11.0"),
        ("size 36741120", "size 0"),
        ("size 36741120", "size -1"),
        ("size 36741120", "size 99999999999999"),
        ("sha256 abab", "sha256 zzab"),
        ("url https://", "url ftp://"),
        ("url https://github.com", "url https://git hub.com"),
        ("note Over", "nite Over"),
        ("note Over-the-air updates.", "note tab\there"),
    ] {
        let t = ok.replacen(from, to, 1);
        assert_ne!(t, ok, "{from:?} not in the index");
        assert!(parse(&signed(&t), &[public_key(&SEED)]).is_err(), "{from:?} -> {to:?} accepted");
    }
    let long = ok.replacen("note Over-the-air updates.", &format!("note {}", "é".repeat(161)), 1);
    assert!(parse(&signed(&long), &[public_key(&SEED)]).is_err(), "a note over 160 characters");
    let many = ok.clone() + &"note x\n".repeat(23);
    assert!(parse(&signed(&many), &[public_key(&SEED)]).is_err(), "25 notes");
    let url = ok.replacen("url https://", &format!("url https://{}", "x".repeat(600)), 1);
    assert!(parse(&signed(&url), &[public_key(&SEED)]).is_err(), "a 600-byte URL");
}

#[test]
fn size_is_bounded_before_the_signature() {
    let mut big = vec![b'x'; MAX_INDEX as usize + 1];
    *big.last_mut().unwrap() = b'\n';
    assert!(matches!(parse(&big, &[public_key(&SEED)]), Err(Error::Manifest { .. })));
}

#[test]
fn random_bytes_never_panic() {
    let mut rnd = rng(0x1234_5678_9abc_def1);
    let keys = [public_key(&SEED)];
    let good = make(&index(), &SEED).unwrap();
    for _ in 0..20_000 {
        let n = (rnd() % 400) as usize;
        let mut buf: Vec<u8> = (0..n).map(|_| rnd() as u8).collect();
        if rnd().is_multiple_of(3) {
            buf = good.clone();
            for _ in 0..(1 + rnd() % 4) {
                let i = (rnd() as usize) % buf.len();
                buf[i] = rnd() as u8;
            }
        }
        if rnd().is_multiple_of(2) {
            buf.extend_from_slice(b"\nsig ");
            buf.extend((0..128).map(|_| b"0123456789abcdef"[(rnd() % 16) as usize]));
            buf.push(b'\n');
        }
        let _ = parse(&buf, &keys);
    }
}
