// SPDX-License-Identifier: GPL-3.0-or-later
//! The `search.oas` file layout, version 1. Everything little-endian, offsets in bytes.
//!
//! ```text
//! header (48 bytes + 24 per section)
//!   0  magic          "OASEARCH"
//!   8  version        u32 = 1
//!   12 flags          u32 = 0 (must be 0)
//!   16 bbox           i32 x4: west, south, east, north, degrees * 1e7
//!   32 entry_count    u64
//!   40 section_count  u32 (at most 16)
//!   44 reserved       u32 = 0
//!   48 section table: per section { id u32, reserved u32, offset u64 (from file start), len u64 }
//! sections (all six required, once each, inside the file)
//!   1 STRINGS   u16 length + UTF-8 bytes, back to back. Offset 0 holds the empty string; NONE (0xFFFFFFFF) = no string.
//!   2 ENTRIES   24 bytes each, sorted by (kind code, cell): name u32, alias u32, detail u32 (offsets into STRINGS),
//!               lat i32, lon i32 (degrees * 1e7), kind u8, 3 bytes zero. `alias` is the other names, space-joined.
//!   3 KINDS     per kind code (KINDS in kinds.rs) { first entry u32, count u32 }: the slices of ENTRIES
//!   4 TOKENS    16 bytes each, sorted by token bytes: str_off u32 (into TOKSTR), post_off u32 (into POSTINGS),
//!               post_count u32, str_len u16 (at most 48), reserved u16
//!   5 TOKSTR    the normalised token strings (text.rs), back to back, no separators
//!   6 POSTINGS  per token: post_count entry ids, ascending, as LEB128 varints of the gaps (the first absolute)
//! ```
//!
//! A *cell* is a 0.02 degree square, `key = (lat_cell << 16) | lon_cell`; entries of one kind are sorted by key, so a
//! rectangle of cells is a few binary searches. A query reads: the header, a handful of token records (binary search),
//! a few postings, and the entries it ranks: never the whole file. Offsets are u32, so STRINGS, TOKSTR and POSTINGS
//! are each below 4 GiB (the builder refuses more).

use std::fs::File;
use std::os::unix::fs::FileExt;

pub const MAGIC: &[u8; 8] = b"OASEARCH";
pub const VERSION: u32 = 1;
pub const HEADER_FIXED: usize = 48;
pub const SECTION_REC: usize = 24;
pub const MAX_SECTIONS: u32 = 16;
pub const NONE: u32 = u32::MAX;
pub const ENTRY_SIZE: u64 = 24;
pub const TOKEN_SIZE: u64 = 16;
pub const KIND_REC: u64 = 8;
/// Longest stored string (names are cut here by the builder); the reader never reads more than this plus the prefix.
pub const MAX_STRING: usize = 1024;
/// Cell size in 1e-7 degrees (0.02 degrees).
pub const CELL: i64 = 200_000;

pub const SEC_STRINGS: u32 = 1;
pub const SEC_ENTRIES: u32 = 2;
pub const SEC_KINDS: u32 = 3;
pub const SEC_TOKENS: u32 = 4;
pub const SEC_TOKSTR: u32 = 5;
pub const SEC_POSTINGS: u32 = 6;
pub const SECTION_IDS: [u32; 6] = [SEC_STRINGS, SEC_ENTRIES, SEC_KINDS, SEC_TOKENS, SEC_TOKSTR, SEC_POSTINGS];

pub fn to_fp(deg: f64) -> i32 {
    (deg * 1e7).round().clamp(i32::MIN as f64, i32::MAX as f64) as i32
}

pub fn from_fp(v: i32) -> f64 {
    v as f64 / 1e7
}

/// The cell key of a fixed-point position.
pub fn cell_key(lat: i32, lon: i32) -> u32 {
    let (cy, cx) = cell_of(lat, lon);
    (cy << 16) | cx
}

pub fn cell_of(lat: i32, lon: i32) -> (u32, u32) {
    let cy = ((lat as i64 + 900_000_000) / CELL).clamp(0, 65_535) as u32;
    let cx = ((lon as i64 + 1_800_000_000) / CELL).clamp(0, 65_535) as u32;
    (cy, cx)
}

/// Where the bytes are: a file (positioned reads, no mapping) or memory (tests, small packs).
pub enum Source {
    File(File),
    Mem(Vec<u8>),
}

#[allow(clippy::len_without_is_empty)]
impl Source {
    pub fn len(&self) -> std::io::Result<u64> {
        Ok(match self {
            Source::File(f) => f.metadata()?.len(),
            Source::Mem(m) => m.len() as u64,
        })
    }

    /// Fills `buf` from `off`; false on any shortfall or error (a hostile or truncated file never panics).
    pub fn read_at(&self, off: u64, buf: &mut [u8]) -> bool {
        match self {
            Source::File(f) => f.read_exact_at(buf, off).is_ok(),
            Source::Mem(m) => usize::try_from(off)
                .ok()
                .and_then(|o| m.get(o..o.checked_add(buf.len())?))
                .map(|s| buf.copy_from_slice(s))
                .is_some(),
        }
    }
}

pub fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}

pub fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

pub fn i32_at(b: &[u8], o: usize) -> i32 {
    u32_at(b, o) as i32
}

pub fn u64_at(b: &[u8], o: usize) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[o..o + 8]);
    u64::from_le_bytes(a)
}

pub fn put_varint(out: &mut Vec<u8>, mut v: u32) {
    while v >= 0x80 {
        out.push((v as u8 & 0x7F) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// Reads one varint at `*pos`; `None` on a truncated or over-long one.
pub fn get_varint(b: &[u8], pos: &mut usize) -> Option<u32> {
    let mut v = 0u64;
    for shift in (0..35).step_by(7) {
        let byte = *b.get(*pos)?;
        *pos += 1;
        v |= ((byte & 0x7F) as u64) << shift;
        if byte & 0x80 == 0 {
            return u32::try_from(v).ok();
        }
    }
    None
}
