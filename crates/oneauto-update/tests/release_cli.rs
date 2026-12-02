// SPDX-License-Identifier: GPL-3.0-or-later
//! The maintainer's release tool as tools/release-ota.sh runs it: keygen, pack from a build's images/, index, verify.

use std::path::{Path, PathBuf};
use std::process::Command;

fn tool(args: &[&str]) -> (bool, String) {
    let o = Command::new(env!("CARGO_BIN_EXE_oneauto-release")).args(args).output().unwrap();
    (o.status.success(), String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr))
}

fn put(p: &Path, d: &[u8]) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, d).unwrap();
}

fn images(dir: &Path) -> PathBuf {
    let i = dir.join("images");
    put(&i.join("rpi-firmware/start4.elf"), b"start4");
    put(&i.join("rpi-firmware/fixup4.dat"), b"fixup4");
    put(&i.join("rootfs.squashfs"), &[0x68; 100_000]);
    put(&i.join("slot/config.txt"), b"# the board's\nkernel=Image\ndevice_tree=bcm2711-rpi-4-b.dtb\ndtoverlay=vc4-kms-v3d-pi4\n");
    put(&i.join("slot/cmdline.txt"), b"root=PARTUUID=0ea0be4b-06 rootfstype=squashfs ro rootwait panic=5 quiet\n");
    put(&i.join("slot/Image"), &[1; 5000]);
    put(&i.join("slot/bcm2711-rpi-4-b.dtb"), &[2; 50]);
    put(&i.join("slot/overlays/README"), b"");
    put(&i.join("slot/overlays/vc4-kms-v3d-pi4.dtbo"), &[3; 30]);
    put(&dir.join("release"), b"version 0.10.0\nbuild 8c3eeb9abcde\nkind car\nfrom 0.1.0\n");
    i
}

#[test]
fn keygen_pack_index_verify() {
    let d = std::env::temp_dir().join(format!("oneauto-release-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    let s = |p: &Path| p.to_str().unwrap().to_string();
    let (seed, keys, bundle, idx, notes) = (d.join("seed"), d.join("keys"), d.join("b.oaupd"), d.join("car.idx"), d.join("notes"));
    let (ok, pubkey) = tool(&["keygen", &s(&seed)]);
    assert!(ok, "{pubkey}");
    assert_eq!(pubkey.trim().len(), 64);
    assert!(!std::fs::read_to_string(&seed).unwrap().contains(pubkey.trim()), "the file holds the seed, not the public key");
    assert_eq!(std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&seed).unwrap().permissions()) & 0o777, 0o600);
    assert!(!tool(&["keygen", &s(&seed)]).0, "a seed is never overwritten");
    assert_eq!(tool(&["pubkey", &s(&seed)]).1, pubkey);
    std::fs::write(&keys, &pubkey).unwrap();

    let i = images(&d);
    let (ok, out) = tool(&["pack", &s(&d.join("release")), &s(&i), &s(&seed), &s(&bundle)]);
    assert!(ok, "{out}");
    assert!(!out.contains(&std::fs::read_to_string(&seed).unwrap().trim().to_string()), "the seed printed");
    let (ok, out) = tool(&["verify", &s(&bundle), &s(&keys)]);
    assert!(ok && out.contains("bundle 0.10.0 car build 8c3eeb9abcde from 0.1.0: 6 boot files"), "{out}");
    // The bundle's cmdline.txt has no root=: the helper writes each slot's.
    let data = std::fs::read(&bundle).unwrap();
    let text = String::from_utf8_lossy(&data);
    assert!(text.contains("rootfstype=squashfs ro rootwait panic=5 quiet\n") && !text.contains("root=PARTUUID"));

    std::fs::write(&notes, "Over-the-air updates.\n\nFixes the volume keys.\n").unwrap();
    let url = "https://github.com/o/r/releases/download/v0.10.0/oneauto-0.10.0-car.oaupd";
    let (ok, out) = tool(&["index", &s(&bundle), url, &s(&notes), &s(&seed), &s(&idx)]);
    assert!(ok, "{out}");
    let (ok, out) = tool(&["verify", &s(&idx), &s(&keys)]);
    assert!(ok && out.contains(&format!("index 0.10.0 car: {} bytes at {url}; 2 notes", data.len())), "{out}");

    // A changed byte, another key, a cmdline that isn't slot A's, notes too long: refused.
    let mut bad = data.clone();
    let n = bad.len() - 10;
    bad[n] ^= 1;
    std::fs::write(d.join("bad.oaupd"), &bad).unwrap();
    assert!(!tool(&["verify", &s(&d.join("bad.oaupd")), &s(&keys)]).0);
    std::fs::write(d.join("other"), "00".repeat(32)).unwrap();
    assert!(!tool(&["verify", &s(&bundle), &s(&d.join("other"))]).0);
    put(&i.join("slot/cmdline.txt"), b"rootfstype=squashfs ro\n");
    assert!(!tool(&["pack", &s(&d.join("release")), &s(&i), &s(&seed), &s(&d.join("x.oaupd"))]).0);
    std::fs::write(&notes, "x".repeat(161)).unwrap();
    assert!(!tool(&["index", &s(&bundle), url, &s(&notes), &s(&seed), &s(&idx)]).0);
    std::fs::remove_dir_all(&d).unwrap();
}
