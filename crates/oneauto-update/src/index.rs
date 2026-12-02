// SPDX-License-Identifier: GPL-3.0-or-later
//! The signed index (docs/design/ota-design.md §6): one small text file at a fixed HTTPS URL that names the newest release,
//! its bundle's size, SHA-256 and URL, and what's new. Signed by the same keys as the bundle; the signature is checked
//! before anything else is read. OneAuto parses it (unprivileged); the root helper never sees it.
//!
//! ```text
//! oneauto-index 1
//! version 0.10.0 / build … / kind car / from 0.9.0
//! size 36741120
//! sha256 <hex>
//! url https://github.com/…/releases/download/v0.10.0/oneauto-0.10.0-car.oaupd
//! note <what's new, one line each, 0 to 24>
//! sig <Ed25519 over every byte before this line, 128 hex digits>
//! ```

use crate::Error;
use crate::format::{Release, hex, hex32, sign, signed_by};
use crate::slots::ROOT_SLOT_BYTES;

/// The whole file at most: the fetch stops past it.
pub const MAX_INDEX: u64 = 8 * 1024;
pub const MAX_NOTES: usize = 24;
pub const MAX_NOTE: usize = 160;
const MAX_URL: usize = 512;
/// A bundle at most: the slot's root, 20 MiB of boot files and the header.
pub const MAX_BUNDLE: u64 = ROOT_SLOT_BYTES + (21 << 20);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Index {
    pub release: Release,
    /// The bundle's length and SHA-256, checked once the download is whole.
    pub size: u64,
    pub sha256: [u8; 32],
    pub url: String,
    /// Plain text, never interpreted.
    pub notes: Vec<String>,
}

fn url_ok(u: &str) -> bool {
    u.len() <= MAX_URL && (u.starts_with("https://") || u.starts_with("http://")) && u.bytes().all(|b| b.is_ascii_graphic())
}

fn note_ok(n: &str) -> bool {
    n.chars().count() <= MAX_NOTE && !n.chars().any(char::is_control)
}

/// The index in `bytes`, if signed by one of `keys` and well formed.
pub fn parse(bytes: &[u8], keys: &[[u8; 32]]) -> Result<Index, Error> {
    let bad = |line, why| Err(Error::Manifest { line, why });
    if bytes.len() as u64 > MAX_INDEX {
        return bad(0, "index too big");
    }
    // The last line is the signature, over every byte before it.
    let body = bytes.strip_suffix(b"\n").ok_or(Error::Truncated)?;
    let at = body.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
    let sig = body[at..].strip_prefix(b"sig ").filter(|s| s.len() == 128).ok_or(Error::Signature)?;
    let sig = std::str::from_utf8(sig).ok().and_then(|s| Some([hex32(&s[..64])?, hex32(&s[64..])?].concat())).ok_or(Error::Signature)?;
    if !signed_by(&bytes[..at], &sig, keys) {
        return Err(Error::Signature);
    }
    let text = std::str::from_utf8(&bytes[..at]).map_err(|_| Error::Manifest { line: 0, why: "not UTF-8" })?;
    let lines: Vec<&str> = text.strip_suffix('\n').unwrap_or(text).split('\n').collect();
    if lines.len() < 8 || lines.len() > 8 + MAX_NOTES {
        return bad(0, "wrong number of lines");
    }
    if lines[0] != "oneauto-index 1" {
        return bad(1, "not a OneAuto index, format 1");
    }
    let release = Release::parse(&lines[1..5], 2)?;
    let Some(size) = lines[5].strip_prefix("size ").filter(|s| s.bytes().all(|b| b.is_ascii_digit())).and_then(|s| s.parse().ok())
    else {
        return bad(6, "expected size <bytes>");
    };
    if size == 0 || size > MAX_BUNDLE {
        return bad(6, "size out of range");
    }
    let Some(sha256) = lines[6].strip_prefix("sha256 ").and_then(hex32) else { return bad(7, "expected sha256 <hex>") };
    let Some(url) = lines[7].strip_prefix("url ").filter(|u| url_ok(u)) else { return bad(8, "expected url https://…") };
    let mut notes = Vec::new();
    for (n, l) in lines.iter().enumerate().skip(8) {
        match l.strip_prefix("note ").or((*l == "note").then_some("")) {
            Some(t) if note_ok(t) => notes.push(t.to_string()),
            _ => return bad(n + 1, "expected note <text>, at most 160 characters"),
        }
    }
    Ok(Index { release, size, sha256, url: url.into(), notes })
}

/// The signed file for `i`, checked by `parse` first: for the release tool and the tests.
pub fn make(i: &Index, seed: &[u8; 32]) -> Result<Vec<u8>, Error> {
    let mut text = format!("oneauto-index 1\n{}size {}\nsha256 {}\nurl {}\n", i.release.lines(), i.size, hex(&i.sha256), i.url);
    for n in &i.notes {
        text += &format!("note {n}\n");
    }
    let mut out = text.into_bytes();
    let sig = sign(&out, seed)?;
    out.extend_from_slice(format!("sig {}\n", hex(&sig)).as_bytes());
    let key = crate::format::public_key(seed);
    parse(&out, &[key])?;
    Ok(out)
}
