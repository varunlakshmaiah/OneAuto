// SPDX-License-Identifier: GPL-3.0-or-later
//! The card's MBR (R146, R116): sector 0 as genimage.cfg writes it, and the one entry the helper changes.
//! Entries 1–3 are fixed; the extended partition's EBRs (p5's and p6's, at 68 and 200 MiB) are never read or
//! written here: the helper writes sector 0 only, and only entry 4.

/// genimage.cfg's `disk-signature`, bytes 440–443.
pub const DISK_SIGNATURE: u32 = 0x0ea0_be4b;

/// genimage.cfg's entries 1–3 (R116), every field fixed now that both root slots have their full size: p1 boot
/// (FAT32, 4–68 MiB), p2 the extended partition (68–2252 MiB: p5 data, p6 root A), p3 root B (2252–4300 MiB). A test
/// works them out from genimage.cfg.
pub const TABLE: [Entry; 3] = [
    Entry { boot: 0x80, kind: 0x0C, start: 8192, sectors: 131_072 },
    Entry { boot: 0, kind: 0x0F, start: 139_264, sectors: 4_472_832 },
    Entry { boot: 0, kind: 0x83, start: 4_612_096, sectors: 4_194_304 },
];

/// One partition entry, without its CHS bytes (with_entry recomputes them).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Entry {
    pub boot: u8,
    pub kind: u8,
    pub start: u32,
    pub sectors: u32,
}

const EMPTY: Entry = Entry { boot: 0, kind: 0, start: 0, sectors: 0 };

impl Entry {
    /// The 16 bytes as written to the card, with CHS as genimage computes it.
    pub fn bytes(&self) -> [u8; 16] {
        let end = if self.sectors == 0 { [0; 3] } else { chs(self.start.saturating_add(self.sectors - 1)) };
        let mut b = [0; 16];
        b[0] = self.boot;
        b[1..4].copy_from_slice(&chs(self.start));
        b[4] = self.kind;
        b[5..8].copy_from_slice(&end);
        b[8..12].copy_from_slice(&self.start.to_le_bytes());
        b[12..16].copy_from_slice(&self.sectors.to_le_bytes());
        b
    }
}

#[derive(Debug, PartialEq)]
pub enum MbrError {
    Length(usize),
    NoSignature,
}

impl std::fmt::Display for MbrError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            MbrError::Length(n) => write!(f, "sector 0 is {n} bytes, not 512"),
            MbrError::NoSignature => write!(f, "sector 0 has no 0x55AA"),
        }
    }
}

pub struct Mbr([u8; 512]);

/// Entry n's 16 bytes, n = 1..=4.
fn slot(n: usize) -> Option<std::ops::Range<usize>> {
    (1..=4).contains(&n).then(|| 446 + 16 * (n - 1)..446 + 16 * n)
}

/// CHS as genimage writes it (255 heads, 63 sectors), with the usual 1023/254/63 past CHS's reach.
fn chs(lba: u32) -> [u8; 3] {
    let c = lba / (63 * 255);
    if c > 1023 {
        return [0xFE, 0xFF, 0xFF];
    }
    let s = if lba > 0 { lba % 63 + 1 } else { 0 };
    [((lba / 63) % 255) as u8, (((c & 0x300) >> 2) | s) as u8, c as u8]
}

impl Mbr {
    pub fn parse(sector: &[u8]) -> Result<Mbr, MbrError> {
        let s: [u8; 512] = sector.try_into().map_err(|_| MbrError::Length(sector.len()))?;
        if s[510..] != [0x55, 0xAA] {
            return Err(MbrError::NoSignature);
        }
        Ok(Mbr(s))
    }

    /// Entry n = 1..=4; any other n reads as an empty entry.
    pub fn entry(&self, n: usize) -> Entry {
        let Some(r) = slot(n) else { return EMPTY };
        let b = &self.0[r];
        let u32_at = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
        Entry { boot: b[0], kind: b[4], start: u32_at(8), sectors: u32_at(12) }
    }

    /// Entry n's bytes as on the card, CHS included; zeros for any other n.
    pub fn raw_entry(&self, n: usize) -> [u8; 16] {
        let mut b = [0; 16];
        if let Some(r) = slot(n) {
            b.copy_from_slice(&self.0[r]);
        }
        b
    }

    /// This sector with entry n replaced and every other byte kept; unchanged for any other n.
    pub fn with_entry(&self, n: usize, e: Entry) -> [u8; 512] {
        let mut s = self.0;
        if let Some(r) = slot(n) {
            s[r].copy_from_slice(&e.bytes());
        }
        s
    }

    /// The signature and entries 1–3 exactly as genimage.cfg makes them (`TABLE`). An older image's table
    /// (p2 the squashfs, p3 data) is not this one: the helper leaves such a card alone.
    pub fn is_oneauto(&self) -> bool {
        self.0[440..444] == DISK_SIGNATURE.to_le_bytes() && [self.entry(1), self.entry(2), self.entry(3)] == TABLE
    }

    pub fn bytes(&self) -> &[u8; 512] {
        &self.0
    }
}
