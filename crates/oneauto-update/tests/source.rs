//! Finding an update file on a drive: the top directory only, signed files only, the newest one newer than now.

use std::fs;
use std::path::PathBuf;

mod common;

use common::{SEED, bundle_with, release, v};
use oneauto_update::format::{Kind, Release, public_key};
use oneauto_update::source::scan;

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
