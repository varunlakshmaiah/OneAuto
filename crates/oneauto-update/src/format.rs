// SPDX-License-Identifier: GPL-3.0-or-later
//! The update file (docs/design/ota-design.md §5): a signed text manifest, then the files it lists, back to back.
//!
//! | bytes | field |
//! |---|---|
//! | 8 | magic `ONEAUTO` and format 1 |
//! | 4 | manifest length M, little-endian, 1 to 16384 |
//! | M | manifest, UTF-8 lines |
//! | 64 | Ed25519 signature of the 12 + M bytes before it |
//! | rest | each `boot` file, then `root`, in manifest order |
//!
//! An integrity check, not secure boot: the maintainer's key signs the manifest, and the manifest's SHA-256s bind every
//! byte after it. Nothing is burned into the chip; the public keys ship in the image. The signature is checked
//! before the manifest is parsed. The root helper reads the file twice: once to check every hash before it writes
//! anything, then again as it writes, hashing what it writes (`copy_verified`).

use std::cmp::Ordering;
use std::fmt;
use std::io::{self, Read};

use ring::{digest, signature};

use crate::Error;
use crate::slots::ROOT_SLOT_BYTES;

pub const MAGIC: [u8; 8] = *b"ONEAUTO\x01";
pub const MAX_MANIFEST: u32 = 16 * 1024;
/// One boot file; Image, the biggest, is 16 MB.
pub const MAX_BOOT_FILE: u64 = 32 << 20;
/// A slot's directory on p1 (design §3): two of them, the debug log and the EEPROM files fit in 64 MiB.
pub const MAX_BOOT_TOTAL: u64 = 20 << 20;
/// config.txt and cmdline.txt are read into memory to be checked.
pub const MAX_SMALL: u64 = 4096;
const MAX_BOOT_FILES: usize = 64;
const CHUNK: usize = 64 * 1024;
/// Every slot has these, and the kernel and DTB its config.txt names. overlays/README makes the firmware read the
/// slot's own overlays/ (the os_prefix rule). The firmware pair is shared at p1's top level (design D2).
pub const REQUIRED: [&str; 3] = ["config.txt", "cmdline.txt", "overlays/README"];

/// x.y.z or x.y.z-pre, ordered as semver orders them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
    /// Empty for a release.
    pub pre: String,
}

impl Version {
    pub fn parse(s: &str) -> Option<Version> {
        let (core, pre) = s.split_once('-').unwrap_or((s, ""));
        let num = |p: &str| p.bytes().all(|b| b.is_ascii_digit()).then(|| p.parse().ok()).flatten();
        let n: Vec<u32> = core.split('.').map(num).collect::<Option<_>>()?;
        let ident = |i: &str| !i.is_empty() && i.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
        if n.len() != 3 || (s.contains('-') && !pre.split('.').all(ident)) || pre.len() > 32 {
            return None;
        }
        Some(Version { major: n[0], minor: n[1], patch: n[2], pre: pre.into() })
    }
}

impl Ord for Version {
    fn cmp(&self, o: &Self) -> Ordering {
        // Semver §11: a pre-release is below its release; identifiers compare numerically when both are numbers.
        let id = |a: &str, b: &str| match (a.parse::<u64>(), b.parse::<u64>()) {
            (Ok(x), Ok(y)) => x.cmp(&y),
            (Ok(_), Err(_)) => Ordering::Less,
            (Err(_), Ok(_)) => Ordering::Greater,
            _ => a.cmp(b),
        };
        let pre = || {
            let (mut a, mut b) = (self.pre.split('.'), o.pre.split('.'));
            loop {
                match (a.next(), b.next()) {
                    (Some(x), Some(y)) if id(x, y) == Ordering::Equal => continue,
                    (Some(x), Some(y)) => return id(x, y),
                    (x, y) => return x.is_some().cmp(&y.is_some()),
                }
            }
        };
        (self.major, self.minor, self.patch).cmp(&(o.major, o.minor, o.patch)).then_with(|| {
            match (self.pre.is_empty(), o.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => pre(),
            }
        })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if !self.pre.is_empty() {
            write!(f, "-{}", self.pre)?;
        }
        Ok(())
    }
}

/// The image a bundle is for: the car's (no shell, no SSH) or the dev image. An update never crosses (design D6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Car,
    Dev,
}

impl Kind {
    pub fn parse(s: &str) -> Option<Kind> {
        match s {
            "car" => Some(Kind::Car),
            "dev" => Some(Kind::Dev),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        if self == Kind::Car { "car" } else { "dev" }
    }
}

/// What a release is: in the bundle's manifest and in the index, both signed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    /// The build's own name (date and commit): letters, digits and `._+-`, at most 64.
    pub build: String,
    pub kind: Kind,
    /// The oldest running version this installs over (a data migration it relies on, design §11).
    pub from: Version,
}

/// A build name: what `/etc/oneauto/release` and the UI show.
pub fn build_ok(b: &str) -> bool {
    !b.is_empty() && b.len() <= 64 && b.bytes().all(|c| c.is_ascii_alphanumeric() || b"._+-".contains(&c))
}

impl Release {
    /// The release's four lines, as both the manifest and the index begin.
    pub fn lines(&self) -> String {
        format!("version {}\nbuild {}\nkind {}\nfrom {}\n", self.version, self.build, self.kind.as_str(), self.from)
    }

    /// The four lines `lines` (version, build, kind, from), the first being line number `first`.
    pub fn parse(lines: &[&str], first: usize) -> Result<Release, Error> {
        let bad = |n: usize, why| Err(Error::Manifest { line: first + n, why });
        let field = |n: usize, key: &str| lines.get(n).and_then(|l| l.strip_prefix(key)?.strip_prefix(' '));
        let Some(version) = field(0, "version").and_then(Version::parse) else { return bad(0, "expected version x.y.z") };
        let Some(build) = field(1, "build").filter(|b| build_ok(b)) else { return bad(1, "expected build <name>") };
        let Some(kind) = field(2, "kind").and_then(Kind::parse) else { return bad(2, "expected kind car or kind dev") };
        let Some(from) = field(3, "from").and_then(Version::parse).filter(|f| *f <= version) else {
            return bad(3, "expected from x.y.z, no newer than the version");
        };
        Ok(Release { version, build: build.into(), kind, from })
    }
}

/// One file of the payload. The root image's name is "root".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub len: u64,
    pub sha256: [u8; 32],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    pub release: Release,
    /// SHA-256 of `start4.elf` and `fixup4.dat`: the firmware pair this build expects at p1's top level, which no
    /// update writes (design D2).
    pub firmware: [[u8; 32]; 2],
    /// The slot directory's files on p1, config.txt and cmdline.txt first.
    pub boot: Vec<Entry>,
    /// The squashfs for the slot's root partition.
    pub root: Entry,
}

impl Manifest {
    /// The bytes after the header.
    pub fn payload_len(&self) -> u64 {
        self.boot.iter().map(|e| e.len).sum::<u64>() + self.root.len
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    pub manifest: Manifest,
    /// 12 + M + 64: where the payload starts. `len + manifest.payload_len()` is the file's length.
    pub len: u64,
}

/// The Ed25519 signature `sig` of `data` by any of `keys`.
pub fn signed_by(data: &[u8], sig: &[u8], keys: &[[u8; 32]]) -> bool {
    keys.iter().any(|k| signature::UnparsedPublicKey::new(&signature::ED25519, k).verify(data, sig).is_ok())
}

/// Reads the header from `r`, checks the signature against each trusted key, then parses the manifest.
/// Reads nothing past the header, and allocates at most 16 KiB before the signature is checked.
pub fn read_header(r: &mut impl Read, keys: &[[u8; 32]]) -> Result<Header, Error> {
    let mut signed = vec![0u8; 12];
    r.read_exact(&mut signed)?;
    if signed[..8] != MAGIC {
        return Err(Error::Magic);
    }
    let m = u32::from_le_bytes([signed[8], signed[9], signed[10], signed[11]]);
    if m == 0 || m > MAX_MANIFEST {
        return Err(Error::ManifestLen(m));
    }
    signed.resize(12 + m as usize, 0);
    r.read_exact(&mut signed[12..])?;
    let mut sig = [0u8; 64];
    r.read_exact(&mut sig)?;
    if !signed_by(&signed, &sig, keys) {
        return Err(Error::Signature);
    }
    let text = std::str::from_utf8(&signed[12..]).map_err(|_| Error::Manifest { line: 0, why: "not UTF-8" })?;
    Ok(Header { manifest: parse_manifest(text)?, len: 12 + m as u64 + 64 })
}

/// A boot file's name: a plain name, or one under overlays/. No other directory and nothing hidden, so a name never
/// leaves the slot's directory (nor reaches recovery.bin, which the Pi's ROM runs from p1's top level).
fn name_ok(n: &str) -> bool {
    let base = n.strip_prefix("overlays/").unwrap_or(n);
    !base.is_empty() && n.len() <= 64 && !base.starts_with('.') && base.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

pub fn hex32(s: &str) -> Option<[u8; 32]> {
    if s.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(s.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(out)
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// `<length> <sha256>` with a plain decimal length.
fn len_hash(len: &str, h: &str) -> Option<(u64, [u8; 32])> {
    Some((len.bytes().all(|b| b.is_ascii_digit()).then(|| len.parse().ok()).flatten()?, hex32(h)?))
}

/// Lines before the boot files: the release's four, `board pi4`, `firmware`.
const HEAD: usize = 6;

/// The manifest's rules (docs/design/ota-design.md §5): the release, `board pi4`, `firmware`, the boot files (config.txt,
/// then cmdline.txt, then the rest), and `root` last. `pack` runs them too, so a file the device would refuse is
/// never built.
pub fn parse_manifest(text: &str) -> Result<Manifest, Error> {
    let bad = |line, why| Err(Error::Manifest { line, why });
    let lines: Vec<&str> = text.strip_suffix('\n').unwrap_or(text).split('\n').collect();
    let last = lines.len();
    if last < HEAD + 1 + REQUIRED.len() || last > HEAD + 1 + MAX_BOOT_FILES {
        return bad(0, "wrong number of lines");
    }
    let release = Release::parse(&lines, 1)?;
    if lines[4] != "board pi4" {
        return bad(5, "not for a Raspberry Pi 4");
    }
    let fw: Vec<&str> = lines[5].split(' ').collect();
    let ["firmware", a, b] = fw.as_slice() else { return bad(6, "expected firmware <sha256> <sha256>") };
    let (Some(a), Some(b)) = (hex32(a), hex32(b)) else { return bad(6, "bad firmware hash") };
    let mut boot: Vec<Entry> = Vec::new();
    for (n, l) in lines.iter().enumerate().take(last - 1).skip(HEAD).map(|(i, l)| (i + 1, l)) {
        let f: Vec<&str> = l.split(' ').collect();
        let ["boot", len, h, name] = f.as_slice() else { return bad(n, "expected boot <length> <sha256> <name>") };
        let Some((len, sha256)) = len_hash(len, h) else { return bad(n, "bad length or hash") };
        if !name_ok(name) {
            return bad(n, "bad file name");
        }
        if boot.iter().any(|e| e.name == *name) {
            return bad(n, "file listed twice");
        }
        let small = *name == "config.txt" || *name == "cmdline.txt";
        if len > if small { MAX_SMALL } else { MAX_BOOT_FILE } {
            return bad(n, "file too big");
        }
        boot.push(Entry { name: name.to_string(), len, sha256 });
    }
    if boot[0].name != "config.txt" || boot[1].name != "cmdline.txt" {
        return bad(HEAD + 1, "config.txt and cmdline.txt come first");
    }
    if !REQUIRED.iter().all(|r| boot.iter().any(|e| e.name == *r)) {
        return bad(0, "a required boot file is missing");
    }
    if boot.iter().map(|e| e.len).sum::<u64>() > MAX_BOOT_TOTAL {
        return bad(0, "boot files over 20 MiB");
    }
    let f: Vec<&str> = lines[last - 1].split(' ').collect();
    let ["root", len, h] = f.as_slice() else { return bad(last, "expected root <length> <sha256>") };
    let Some((len, sha256)) = len_hash(len, h) else { return bad(last, "bad length or hash") };
    if len == 0 || len > ROOT_SLOT_BYTES {
        return bad(last, "root image empty or bigger than the slot");
    }
    Ok(Manifest { release, firmware: [a, b], boot, root: Entry { name: "root".into(), len, sha256 } })
}

/// Streams `e.len` bytes from `r` to `w(offset, chunk)` in 64 KiB chunks, then checks them against the manifest's
/// SHA-256. The bytes are already written when a mismatch shows: install never arms a slot that failed (design §6).
pub fn copy_verified(r: &mut impl Read, e: &Entry, mut w: impl FnMut(u64, &[u8]) -> io::Result<()>) -> Result<(), Error> {
    let mut ctx = digest::Context::new(&digest::SHA256);
    let mut buf = vec![0u8; CHUNK.min(e.len as usize)];
    let mut off = 0;
    while off < e.len {
        let n = CHUNK.min((e.len - off) as usize);
        r.read_exact(&mut buf[..n])?;
        ctx.update(&buf[..n]);
        w(off, &buf[..n])?;
        off += n as u64;
    }
    if ctx.finish().as_ref() != e.sha256 {
        return Err(Error::Hash(e.name.clone()));
    }
    Ok(())
}

/// Reads every part of the payload once and checks its hash, writing nothing: the check before any write.
pub fn verify_payload(r: &mut impl Read, m: &Manifest) -> Result<(), Error> {
    for e in m.boot.iter().chain([&m.root]) {
        copy_verified(r, e, |_, _| Ok(()))?;
    }
    Ok(())
}

pub fn sha256(d: &[u8]) -> [u8; 32] {
    digest::digest(&digest::SHA256, d).as_ref().try_into().expect("32 bytes")
}

/// The Ed25519 signature of `data` by `seed` (a 32-byte private seed).
pub fn sign(data: &[u8], seed: &[u8; 32]) -> Result<[u8; 64], Error> {
    let key = signature::Ed25519KeyPair::from_seed_unchecked(seed).map_err(|_| Error::Signature)?;
    Ok(key.sign(data).as_ref().try_into().expect("64 bytes"))
}

/// Builds an update file in memory, for the tests and the maintainer's release tool (`oneauto-release`), the only place
/// the private seed is used. `firmware` is the SHA-256 of the build's start4.elf and fixup4.dat.
/// shortcut: the whole file in memory (35-41 MB today); stream it if a root ever nears the 2 GiB slot.
pub fn pack(r: &Release, firmware: [[u8; 32]; 2], boot: &[(&str, &[u8])], root: &[u8], seed: &[u8; 32]) -> Result<Vec<u8>, Error> {
    let mut text = format!("{}board pi4\nfirmware {} {}\n", r.lines(), hex(&firmware[0]), hex(&firmware[1]));
    for (name, d) in boot {
        text += &format!("boot {} {} {name}\n", d.len(), hex(&sha256(d)));
    }
    text += &format!("root {} {}\n", root.len(), hex(&sha256(root)));
    parse_manifest(&text)?;
    if text.len() > MAX_MANIFEST as usize {
        return Err(Error::ManifestLen(text.len() as u32));
    }
    let mut out = MAGIC.to_vec();
    out.extend_from_slice(&(text.len() as u32).to_le_bytes());
    out.extend_from_slice(text.as_bytes());
    let sig = sign(&out, seed)?;
    out.extend_from_slice(&sig);
    for (_, d) in boot {
        out.extend_from_slice(d);
    }
    out.extend_from_slice(root);
    Ok(out)
}

/// The public key the image ships for `seed`.
pub fn public_key(seed: &[u8; 32]) -> [u8; 32] {
    use signature::KeyPair;
    let key = signature::Ed25519KeyPair::from_seed_unchecked(seed).expect("any 32 bytes are a seed");
    key.public_key().as_ref().try_into().expect("32 bytes")
}
