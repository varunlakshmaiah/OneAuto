// SPDX-License-Identifier: GPL-3.0-or-later
//! The maintainer's release tool (docs/design/ota-design.md §8), run by tools/release-ota.sh in a container on the maintainer's Mac:
//! the only program that reads a private seed. Never prints one.
//!   keygen SEED_FILE                 a new seed (refuses to overwrite one); prints its public key
//!   pubkey SEED_FILE                 the seed's public key
//!   pack RELEASE IMAGES SEED OUT     a bundle from a build's images/ (slot/, rpi-firmware/start4.elf and fixup4.dat,
//!                                    rootfs.squashfs) and the image's /etc/oneauto/release
//!   index BUNDLE URL NOTES SEED OUT  the signed index naming BUNDLE at URL, with NOTES (one line each)
//!   verify FILE KEYS                 a bundle or an index checked against KEYS (one hex key a line)

use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use oneauto_update::format::{self, Release, hex, hex32, public_key, read_header, sha256, verify_payload};
use oneauto_update::index::{self, Index, MAX_NOTE, MAX_NOTES};
use oneauto_update::slots::Slot;

fn main() -> ExitCode {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let a: Vec<&str> = a.iter().map(String::as_str).collect();
    let r = match a.as_slice() {
        ["keygen", seed] => keygen(Path::new(seed)),
        ["pubkey", seed] => read_seed(Path::new(seed)).map(|s| println!("{}", hex(&public_key(&s)))),
        ["pack", release, images, seed, out] => pack(Path::new(release), Path::new(images), Path::new(seed), Path::new(out)),
        ["index", bundle, url, notes, seed, out] => make_index(Path::new(bundle), url, Path::new(notes), Path::new(seed), Path::new(out)),
        ["verify", file, keys] => verify(Path::new(file), Path::new(keys)),
        _ => {
            eprintln!("usage: oneauto-release keygen SEED | pubkey SEED | pack RELEASE IMAGES SEED OUT | index BUNDLE URL NOTES SEED OUT | verify FILE KEYS");
            return ExitCode::from(2);
        }
    };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("oneauto-release: {e}");
            ExitCode::FAILURE
        }
    }
}

fn keygen(path: &Path) -> Result<(), String> {
    let mut seed = [0u8; 32];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut seed).map_err(|_| "no randomness")?;
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| format!("{}: {e} (a key is never overwritten)", path.display()))?;
    f.write_all(format!("{}\n", hex(&seed)).as_bytes()).map_err(|e| e.to_string())?;
    f.sync_all().map_err(|e| e.to_string())?;
    println!("{}", hex(&public_key(&seed)));
    Ok(())
}

fn read_seed(path: &Path) -> Result<[u8; 32], String> {
    let s = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    hex32(s.trim()).ok_or_else(|| format!("{} is not a seed (64 hex digits)", path.display()))
}

fn read(p: &Path) -> Result<Vec<u8>, String> {
    fs::read(p).map_err(|e| format!("{}: {e}", p.display()))
}

/// Every file under `dir`, relative, sorted: the slot's directory.
fn files(dir: &Path, rel: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let mut entries: Vec<_> = fs::read_dir(dir.join(rel)).map_err(|e| format!("{}: {e}", dir.join(rel).display()))?.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let r = rel.join(e.file_name());
        if e.file_type().map_err(|e| e.to_string())?.is_dir() { files(dir, &r, out)? } else { out.push(r) }
    }
    Ok(())
}

fn pack(release: &Path, images: &Path, seed: &Path, out: &Path) -> Result<(), String> {
    let text = String::from_utf8(read(release)?).map_err(|_| "the release file isn't text")?;
    let lines: Vec<&str> = text.lines().collect();
    let r = Release::parse(&lines, 1).map_err(|e| format!("{}: {e}", release.display()))?;
    let firmware = [sha256(&read(&images.join("rpi-firmware/start4.elf"))?), sha256(&read(&images.join("rpi-firmware/fixup4.dat"))?)];
    let slot = images.join("slot");
    let mut names = Vec::new();
    files(&slot, Path::new(""), &mut names)?;
    let mut boot: Vec<(String, Vec<u8>)> = Vec::new();
    for n in &names {
        let name = n.to_str().ok_or("a file name that isn't UTF-8")?.to_string();
        let mut d = read(&slot.join(n))?;
        if name == "cmdline.txt" {
            // The image's slot A cmdline; the helper writes each slot's root= itself.
            let s = String::from_utf8(d).map_err(|_| "cmdline.txt isn't text")?;
            let args = s.trim_end().strip_prefix(&format!("root=PARTUUID={} ", Slot::A.partuuid())).ok_or("cmdline.txt doesn't start with slot A's root=")?;
            d = format!("{args}\n").into_bytes();
        }
        boot.push((name, d));
    }
    // config.txt, then cmdline.txt, then the rest in name order.
    boot.sort_by_key(|(n, _)| (n != "config.txt", n != "cmdline.txt", n.clone()));
    let refs: Vec<(&str, &[u8])> = boot.iter().map(|(n, d)| (n.as_str(), d.as_slice())).collect();
    let root = read(&images.join("rootfs.squashfs"))?;
    let bundle = format::pack(&r, firmware, &refs, &root, &read_seed(seed)?).map_err(|e| e.to_string())?;
    write_whole(out, &bundle)?;
    println!("{}: {} {} ({} bytes, {} boot files)", out.display(), r.version, r.kind.as_str(), bundle.len(), refs.len());
    Ok(())
}

fn write_whole(out: &Path, data: &[u8]) -> Result<(), String> {
    let tmp = out.with_extension("part");
    fs::write(&tmp, data).and_then(|()| fs::rename(&tmp, out)).map_err(|e| format!("{}: {e}", out.display()))
}

fn make_index(bundle: &Path, url: &str, notes: &Path, seed: &Path, out: &Path) -> Result<(), String> {
    let seed = read_seed(seed)?;
    let data = read(bundle)?;
    let h = read_header(&mut data.as_slice(), &[public_key(&seed)]).map_err(|e| format!("{}: {e}", bundle.display()))?;
    let text = String::from_utf8(read(notes)?).map_err(|_| "the notes aren't UTF-8 text")?;
    let notes: Vec<String> = text.lines().map(str::trim_end).filter(|l| !l.is_empty()).map(String::from).collect();
    if notes.len() > MAX_NOTES || notes.iter().any(|n| n.chars().count() > MAX_NOTE) {
        return Err(format!("the notes: at most {MAX_NOTES} lines of at most {MAX_NOTE} characters"));
    }
    let i = Index { release: h.manifest.release, size: data.len() as u64, sha256: sha256(&data), url: url.into(), notes };
    let f = index::make(&i, &seed).map_err(|e| e.to_string())?;
    write_whole(out, &f)?;
    println!("{}: {} {} -> {url}", out.display(), i.release.version, i.release.kind.as_str());
    Ok(())
}

fn verify(file: &Path, keys: &Path) -> Result<(), String> {
    let keys: Vec<[u8; 32]> = String::from_utf8(read(keys)?).unwrap_or_default().lines().filter_map(|l| hex32(l.trim())).collect();
    if keys.is_empty() {
        return Err("no keys in the keys file".into());
    }
    let mut f = fs::File::open(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let mut magic = [0u8; 8];
    f.read_exact(&mut magic).map_err(|e| e.to_string())?;
    if magic == format::MAGIC {
        let data = read(file)?;
        let mut r = data.as_slice();
        let h = read_header(&mut r, &keys).map_err(|e| e.to_string())?;
        verify_payload(&mut r, &h.manifest).map_err(|e| e.to_string())?;
        if !r.is_empty() {
            return Err("bytes after the root image".into());
        }
        let m = h.manifest;
        println!("bundle {} {} build {} from {}: {} boot files, root {} bytes; signed and whole", m.release.version, m.release.kind.as_str(), m.release.build, m.release.from, m.boot.len(), m.root.len);
    } else {
        let i = index::parse(&read(file)?, &keys).map_err(|e| e.to_string())?;
        println!("index {} {}: {} bytes at {}; {} notes; signed", i.release.version, i.release.kind.as_str(), i.size, i.url, i.notes.len());
    }
    Ok(())
}
