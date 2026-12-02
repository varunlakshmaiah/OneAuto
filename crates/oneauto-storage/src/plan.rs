// SPDX-License-Identifier: GPL-3.0-or-later
//! What the helper does with the card's p4 (R146, R116), from sector 0, the card's size and the first MiB at
//! P4_START. The rules that matter: only a pending entry this helper wrote is ever formatted, and it writes one only
//! over an area that is provably empty (B-H5), or when the maintainer says so.
use crate::{Entry, Fs, Mbr, TABLE, exfat_adoptable, exfat_signature, sniff};

/// R116: root B's end, 4300 MiB in sectors, the first 4 MiB boundary after the fixed partitions; fixed so a reflash
/// finds the same place. The media of 0.8 to 0.9.0-pre1 started at 256 MiB, inside root A now: never read.
pub const P4_START: u32 = TABLE[2].start + TABLE[2].sectors;
/// 64 MiB.
pub const P4_MIN: u32 = 131_072;
/// The card's last MiB, never p4's: Raspberry Pi Imager zeroes the first and the last MiB of a card before it writes
/// an image (downloadthread.cpp), and a re-flash must keep the media whole.
pub const P4_TAIL: u64 = 2048;
/// The smallest card the layout fits, 4365 MiB: an 8 GB card (a "4 GB" one has about 3.7 GiB).
pub const MIN_CARD: u64 = P4_START as u64 + P4_MIN as u64 + P4_TAIL;
/// 4 MiB.
pub const ALIGN: u32 = 8_192;
/// "Being formatted": written only by this helper, only into a table that had no p4.
pub const TYPE_PENDING: u8 = 0xDA;
pub const TYPE_EXFAT: u8 = 0x07;
/// B-H5: what is read at P4_START to tell an empty area from someone's data: a MiB holds every boot region and
/// superblock the sniffers know (exFAT's backup boot region at 4 KiB sectors ends at 96 KiB).
pub const AREA: usize = 1 << 20;
/// The Media screen's notes for an area kept as it is (B-H5).
pub const KEPT_EXFAT: &str = "The music partition couldn't be read. It was not changed. To erase it and start afresh, put an empty file named oneauto-format-media on the card's boot partition from a computer, then restart.";
pub const KEPT_DATA: &str = "The card's music area holds data OneAuto doesn't know. It was not changed. To erase it and start afresh, put an empty file named oneauto-format-media on the card's boot partition from a computer, then restart.";

#[derive(Debug, PartialEq)]
pub enum Plan {
    /// Not OneAuto's table: touch nothing.
    Foreign,
    NoRoom,
    /// Write entry 4 (into an empty slot) with this type; only TYPE_PENDING is then formatted.
    Create { kind: u8, sectors: u32 },
    /// Entry 4 is the pending entry this helper writes for this card: a format was cut short.
    Format,
    /// p4 at P4_START of any other type: mount whatever it holds, never format.
    Mount,
    LeaveAlone(&'static str),
    /// Entry 4 is empty over something that is neither adoptable nor provably empty: nothing is written, formatted or
    /// mounted without the maintainer's word (B-H5). The Media screen's note.
    Keep(&'static str),
}

/// The area is provably empty: `AREA` bytes read, all zeros, or all ones (an erased card).
pub fn blank(area: &[u8]) -> bool {
    area.len() >= AREA && (area.iter().all(|&b| b == 0) || area.iter().all(|&b| b == 0xFF))
}

/// p4's length on a card of `card` sectors: to the card's end less its last MiB (P4_TAIL), rounded down
/// to 4 MiB, ending inside MBR's 2 TiB; None below 64 MiB.
pub fn p4_sectors(card: u64) -> Option<u32> {
    let max = (u32::MAX - P4_START) / ALIGN * ALIGN;
    let s = card.saturating_sub(P4_START as u64 + P4_TAIL).min(max as u64) as u32 / ALIGN * ALIGN;
    (s >= P4_MIN).then_some(s)
}

/// The entry this helper writes before it formats, for a card of `card` sectors.
pub fn pending(card: u64) -> Option<Entry> {
    p4_sectors(card).map(|sectors| Entry { boot: 0, kind: TYPE_PENDING, start: P4_START, sectors })
}

pub fn plan(mbr: &Mbr, card_sectors: u64, area: &[u8]) -> Plan {
    if !mbr.is_oneauto() {
        return Plan::Foreign;
    }
    let e = mbr.entry(4);
    if mbr.raw_entry(4) == [0; 16] {
        let Some(sectors) = p4_sectors(card_sectors) else { return Plan::NoRoom };
        let kind = if exfat_adoptable(area, sectors.into()) {
            TYPE_EXFAT
        } else {
            // Beyond R146's table: a filesystem the maintainer made there (on the Mac, then reflashed) gets
            // its entry back and is never formatted.
            match sniff(area).0 {
                Fs::Vfat => 0x0C,
                Fs::Ext4 => 0x83,
                Fs::Ntfs => 0x07,
                Fs::Hfsplus | Fs::Apfs => 0xAF,
                // B-H5: an empty entry 4 is a re-flash (our own cut-short format leaves 0xDA), so an exFAT that
                // fails the strict test is the maintainer's music, and anything else may be someone's data.
                Fs::Exfat | Fs::Unknown if exfat_signature(area) => return Plan::Keep(KEPT_EXFAT),
                Fs::Exfat | Fs::Unknown if blank(area) => TYPE_PENDING,
                Fs::Exfat | Fs::Unknown => return Plan::Keep(KEPT_DATA),
            }
        };
        return Plan::Create { kind, sectors };
    }
    if e.start != P4_START || e.sectors == 0 {
        return Plan::LeaveAlone("a p4 that isn't at 4300 MiB");
    }
    if e.kind != TYPE_PENDING {
        return Plan::Mount;
    }
    // Byte for byte, CHS included, the entry this helper writes for this card: anything else typed
    // 0xDA was made by someone else.
    match pending(card_sectors) {
        Some(p) if mbr.raw_entry(4) == p.bytes() => Plan::Format,
        _ => Plan::LeaveAlone("a 0xDA p4 this helper didn't write for this card"),
    }
}
