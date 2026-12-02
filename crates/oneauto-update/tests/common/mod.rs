// SPDX-License-Identifier: GPL-3.0-or-later
//! What the tests share: a test key (never an image's), a release, and a small build's boot files.
#![allow(dead_code)]

use oneauto_update::format::{Kind, Release, Version, pack, sha256};

/// The test seed. Images trust it only in the QEMU harness, which adds it to a copy of the root (tools/qemu-ota.sh).
pub const SEED: [u8; 32] = [7; 32];
pub const OTHER: [u8; 32] = [8; 32];
pub const FIRMWARE: [[u8; 32]; 2] = [[0x51; 32], [0xf1; 32]];

pub fn v(s: &str) -> Version {
    Version::parse(s).unwrap()
}

pub fn release(version: &str, kind: Kind, from: &str) -> Release {
    Release { version: v(version), build: "2026-12-01.abc1234".into(), kind, from: v(from) }
}

pub fn boot() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("config.txt", b"kernel=Image\ndevice_tree=bcm2711-rpi-4-b.dtb\ndtoverlay=vc4-kms-v3d-pi4\n".to_vec()),
        ("cmdline.txt", b"rootfstype=squashfs ro rootwait quiet\n".to_vec()),
        ("Image", vec![3; 200_000]),
        ("bcm2711-rpi-4-b.dtb", vec![4; 500]),
        ("overlays/README", Vec::new()),
        ("overlays/vc4-kms-v3d-pi4.dtbo", vec![5; 300]),
    ]
}

/// A car bundle of `version` (from 0.1.0) with `root`, signed by `seed`.
pub fn bundle_with(r: &Release, root: &[u8], seed: &[u8; 32]) -> Vec<u8> {
    let b = boot();
    let refs: Vec<(&str, &[u8])> = b.iter().map(|(n, d)| (*n, d.as_slice())).collect();
    pack(r, FIRMWARE, &refs, root, seed).unwrap()
}

pub fn bundle(version: &str, root: &[u8]) -> Vec<u8> {
    bundle_with(&release(version, Kind::Car, "0.1.0"), root, &SEED)
}

pub fn h(data: &[u8]) -> String {
    sha256(data).iter().map(|b| format!("{b:02x}")).collect()
}

/// A tiny xorshift: the random-bytes tests are the same on every run.
pub fn rng(mut x: u64) -> impl FnMut() -> u64 {
    move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    }
}
