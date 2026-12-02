// SPDX-License-Identifier: GPL-3.0-or-later
//! Finding an update file on a drive: the top directory only, signed files only, the newest one newer than now.

use std::fs;
use std::path::PathBuf;

mod common;

use common::{SEED, bundle_with, release, v};
use oneauto_update::format::{Kind, Release, public_key};
use oneauto_update::source::{scan, scan_why};

fn update(version: &str, seed: &[u8; 32]) -> Vec<u8> {
    bundle_with(&release(version, Kind::Car, "0.5.0"), b"root", seed)
}

fn running(version: &str) -> Release {
    release(version, Kind::Car, "0.1.0")
}

fn drive(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("oneauto-update-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(d.join("sub")).unwrap();
    d
}

#[test]
fn the_newest_signed_update_newer_than_the_running_one() {
    let d = drive("pick");
    fs::write(d.join("oneauto-0.6.0.oaupd"), update("0.6.0", &SEED)).unwrap();
    fs::write(d.join("ONEAUTO-0.8.0.OAUPD"), update("0.8.0", &SEED)).unwrap();
    fs::write(d.join("oneauto-0.9.0.oaupd"), update("0.9.0", &[9; 32])).unwrap(); // someone else's key
    fs::write(d.join("._oneauto-0.9.9.oaupd"), update("0.9.9", &SEED)).unwrap(); // macOS's AppleDouble name: skipped
    fs::write(d.join("sub/oneauto-1.0.0.oaupd"), update("1.0.0", &SEED)).unwrap(); // not in the top directory
    fs::write(d.join("broken.oaupd"), b"ONEAUTO\x01 garbage").unwrap();
    fs::write(d.join("oneauto-0.9.5-dev.oaupd"), bundle_with(&release("0.9.5", Kind::Dev, "0.5.0"), b"r", &SEED)).unwrap();
    fs::write(d.join("oneauto-0.9.6.oaupd"), bundle_with(&release("0.9.6", Kind::Car, "0.8.0"), b"r", &SEED)).unwrap();
    fs::write(d.join("notes.txt"), b"hello").unwrap();
    let keys = [public_key(&SEED)];
    // 0.9.5 is the dev image's, and 0.9.6 needs 0.8.0 first: neither is for a car on 0.7.0.
    let found = scan(&[d.as_path()], &keys, &running("0.7.0")).unwrap();
    assert_eq!(found.release.version, v("0.8.0"));
    assert_eq!(found.path, d.join("ONEAUTO-0.8.0.OAUPD"));
    assert_eq!(scan(&[d.as_path()], &keys, &running("0.8.0")).unwrap().release.version, v("0.9.6"), "now 0.9.6 fits");
    assert_eq!(scan(&[d.as_path()], &keys, &running("0.9.6")), None, "nothing newer");
    let missing = d.join("not-mounted");
    assert_eq!(scan(&[missing.as_path()], &keys, &running("0.1.0")), None);
    fs::remove_dir_all(&d).unwrap();
}

#[test]
fn a_file_whose_length_disagrees_with_its_manifest_is_skipped() {
    let d = drive("len");
    let mut f = update("0.8.0", &SEED);
    f.pop();
    fs::write(d.join("cut.oaupd"), f).unwrap();
    assert_eq!(scan(&[d.as_path()], &[public_key(&SEED)], &running("0.7.0")), None);
    fs::remove_dir_all(&d).unwrap();
}

#[test]
fn when_nothing_fits_it_says_why() {
    let keys = [public_key(&SEED)];
    let why = |d: &PathBuf, now: &str| scan_why(&[d.as_path()], &keys, &running(now)).unwrap_err();
    assert!(scan_why(&[], &keys, &running("0.7.0")).unwrap_err().starts_with("No USB drive is mounted (sticks must be exFAT, FAT32, ext4 or NTFS"));

    let d = drive("why");
    let name = d.file_name().unwrap().to_string_lossy().into_owned();
    assert_eq!(why(&d, "0.7.0"), format!("Checked 1 drive ({name}): no .oaupd file at the top"));
    fs::write(d.join("sub/oneauto-0.8.0.oaupd"), update("0.8.0", &SEED)).unwrap();
    assert_eq!(why(&d, "0.7.0"), format!("Checked 1 drive ({name}): sub/oneauto-0.8.0.oaupd is in a folder: put the file at the top of the drive"));

    // The owner's stick: the dev image's file on a car image.
    fs::write(d.join("oneauto-0.12.1-dev.oaupd"), bundle_with(&release("0.12.1", Kind::Dev, "0.5.0"), b"r", &SEED)).unwrap();
    assert!(why(&d, "0.7.0").ends_with("oneauto-0.12.1-dev.oaupd is for the dev image, and this is the car image"), "{}", why(&d, "0.7.0"));
    fs::remove_file(d.join("oneauto-0.12.1-dev.oaupd")).unwrap();
    fs::write(d.join("a.oaupd"), update("0.8.0", &SEED)).unwrap();
    assert!(why(&d, "0.8.0").ends_with("a.oaupd is 0.8.0, not newer than 0.8.0"));
    assert!(why(&d, "0.1.0").ends_with("a.oaupd (0.8.0) installs only over 0.5.0 or later, and this is 0.1.0"));
    fs::remove_file(d.join("a.oaupd")).unwrap();

    fs::write(d.join("b.oaupd"), update("0.8.0", &[9; 32])).unwrap();
    assert!(why(&d, "0.7.0").ends_with("b.oaupd is not signed by a trusted key"), "{}", why(&d, "0.7.0"));
    let mut cut = update("0.8.0", &SEED);
    cut.truncate(cut.len() - 1);
    fs::write(d.join("b.oaupd"), cut).unwrap();
    assert!(why(&d, "0.7.0").contains("b.oaupd is incomplete ("), "{}", why(&d, "0.7.0"));
    // More than 8: only 8 are opened.
    for i in 0..9 {
        fs::write(d.join(format!("x{i}.oaupd")), b"ONEAUTO\x01 garbage").unwrap();
    }
    fs::remove_file(d.join("b.oaupd")).unwrap();
    assert_eq!(why(&d, "0.7.0"), format!("Checked 1 drive ({name}): more than 8 .oaupd files at the top of {name}, and only 8 were read"));
    fs::remove_dir_all(&d).unwrap();
}
