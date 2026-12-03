// SPDX-License-Identifier: GPL-3.0-or-later
//! The storage helper's pure parts (R143, R144, R146): the MBR, superblock sniffing, the p4 plan and
//! the mount policy. Nothing here touches a disk.
use oneauto_storage::*;

mod common;
use common::{image_s0, old_image_s0, rnd};

const MIB: u64 = 2048; // sectors

fn image() -> Mbr {
    Mbr::parse(&image_s0()).unwrap()
}

fn with4(e: Entry) -> Mbr {
    Mbr::parse(&image().with_entry(4, e)).unwrap()
}

fn pending(card: u64) -> Entry {
    Entry { boot: 0, kind: TYPE_PENDING, start: P4_START, sectors: p4_sectors(card).unwrap() }
}

const CARD_16GB: u64 = 31_116_288; // a SanDisk 16 GB card's sectors
const CARD_8GIB: u64 = 8192 * MIB; // QEMU's card a (tools/qemu-smoke.sh)
const CARD_4GB: u64 = 7_744_512; // a "4 GB" card: 3.69 GiB, below the layout's 4365 MiB

// ---- superblock builders (the fields each sniffer reads, by the specs) ----

fn exfat_checksum(r: &[u8]) -> u32 {
    let mut sum = 0u32;
    for (i, &b) in r[..11 * 512].iter().enumerate() {
        if i != 106 && i != 107 && i != 112 {
            sum = sum.rotate_right(1).wrapping_add(b.into());
        }
    }
    sum
}

/// A 12-sector exFAT main boot region of `len` sectors with a valid checksum.
fn exfat_region(len: u64, serial: u32) -> Vec<u8> {
    let mut r = vec![0u8; 12 * 512];
    r[..3].copy_from_slice(&[0xEB, 0x76, 0x90]);
    r[3..11].copy_from_slice(b"EXFAT   ");
    r[64..72].copy_from_slice(&524_288u64.to_le_bytes());
    r[72..80].copy_from_slice(&len.to_le_bytes());
    r[100..104].copy_from_slice(&serial.to_le_bytes());
    r[104..106].copy_from_slice(&[0, 1]);
    r[106] = 2; // VolumeFlags and PercentInUse change at run time: not in the checksum
    r[108] = 9;
    r[109] = 8;
    r[110] = 1;
    r[112] = 37;
    r[510..512].copy_from_slice(&[0x55, 0xAA]);
    let sum = exfat_checksum(&r);
    for c in r[11 * 512..].chunks_mut(4) {
        c.copy_from_slice(&sum.to_le_bytes());
    }
    r
}

fn fat(fat32: bool, serial: u32) -> Vec<u8> {
    let mut b = vec![0u8; 64 * 1024];
    b[..3].copy_from_slice(&[0xEB, 0x58, 0x90]);
    b[3..11].copy_from_slice(b"mkfs.fat");
    b[11..13].copy_from_slice(&512u16.to_le_bytes());
    b[13] = 8;
    b[14..16].copy_from_slice(&32u16.to_le_bytes());
    b[16] = 2;
    b[21] = 0xF8;
    if fat32 {
        b[32..36].copy_from_slice(&1_000_000u32.to_le_bytes());
        b[66] = 0x29;
        b[67..71].copy_from_slice(&serial.to_le_bytes());
        b[71..82].copy_from_slice(b"NO NAME    ");
        b[82..90].copy_from_slice(b"FAT32   ");
    } else {
        b[19..21].copy_from_slice(&60_000u16.to_le_bytes());
        b[22..24].copy_from_slice(&64u16.to_le_bytes());
        b[38] = 0x29;
        b[39..43].copy_from_slice(&serial.to_le_bytes());
        b[43..54].copy_from_slice(b"NO NAME    ");
        b[54..62].copy_from_slice(b"FAT16   ");
    }
    b[510..512].copy_from_slice(&[0x55, 0xAA]);
    b
}

fn ext4(uuid: [u8; 16]) -> Vec<u8> {
    let mut b = vec![0u8; 64 * 1024];
    let sb = 1024;
    b[sb..sb + 4].copy_from_slice(&8192u32.to_le_bytes()); // s_inodes_count
    b[sb + 4..sb + 8].copy_from_slice(&32768u32.to_le_bytes()); // s_blocks_count_lo
    b[sb + 24..sb + 28].copy_from_slice(&2u32.to_le_bytes()); // 4 KiB blocks
    b[sb + 32..sb + 36].copy_from_slice(&32768u32.to_le_bytes()); // s_blocks_per_group
    b[sb + 56..sb + 58].copy_from_slice(&0xEF53u16.to_le_bytes());
    b[sb + 104..sb + 120].copy_from_slice(&uuid);
    b[sb + 120..sb + 136].copy_from_slice(b"../../etc/passwd");
    b
}

fn ntfs(serial: u64) -> Vec<u8> {
    let mut b = vec![0u8; 64 * 1024];
    b[..3].copy_from_slice(&[0xEB, 0x52, 0x90]);
    b[3..11].copy_from_slice(b"NTFS    ");
    b[72..80].copy_from_slice(&serial.to_le_bytes());
    b[510..512].copy_from_slice(&[0x55, 0xAA]);
    b
}

fn hfsplus(id: u64) -> Vec<u8> {
    let mut b = vec![0u8; 64 * 1024];
    b[1024..1026].copy_from_slice(b"H+");
    b[1026..1028].copy_from_slice(&4u16.to_be_bytes());
    b[1024 + 40..1024 + 44].copy_from_slice(&4096u32.to_be_bytes());
    b[1024 + 104..1024 + 112].copy_from_slice(&id.to_be_bytes());
    b
}

fn apfs(uuid: [u8; 16]) -> Vec<u8> {
    let mut b = vec![0u8; 64 * 1024];
    b[32..36].copy_from_slice(b"NXSB");
    b[72..88].copy_from_slice(&uuid);
    b
}

// ---- the MBR ----

#[test]
fn parses_the_images_table() {
    let m = image();
    assert!(m.is_oneauto());
    assert_eq!(m.entry(1), Entry { boot: 0x80, kind: 0x0C, start: 8192, sectors: 131_072 });
    assert_eq!(m.entry(2), Entry { boot: 0, kind: 0x0F, start: 139_264, sectors: 4_472_832 });
    assert_eq!(m.entry(3), Entry { boot: 0, kind: 0x83, start: 4_612_096, sectors: 4_194_304 });
    assert_eq!([m.entry(1), m.entry(2), m.entry(3)], TABLE);
    assert_eq!(m.entry(4), Entry { boot: 0, kind: 0, start: 0, sectors: 0 });
    assert_eq!(m.raw_entry(4), [0; 16]);
    assert_eq!(m.bytes(), &image_s0());
    assert_eq!(Mbr::parse(&image_s0()[..511]).err(), Some(MbrError::Length(511)));
    let mut s = image_s0();
    s[511] = 0;
    assert_eq!(Mbr::parse(&s).err(), Some(MbrError::NoSignature));
    // n outside 1..=4: an empty entry, never a panic or another slot
    assert_eq!(m.entry(0), Entry { boot: 0, kind: 0, start: 0, sectors: 0 });
    assert_eq!(m.entry(5), Entry { boot: 0, kind: 0, start: 0, sectors: 0 });
    assert_eq!(&m.with_entry(5, pending(CARD_16GB)), m.bytes());
}

#[test]
fn the_old_layout_is_foreign() {
    // 0.6.0 to 0.9.0-pre1 (p2 the squashfs, p3 data at 192 MiB): a card still holding that table was never flashed
    // with this image, so the helper touches nothing on it, whatever lies at 4300 MiB.
    let old = Mbr::parse(&old_image_s0()).unwrap();
    assert!(!old.is_oneauto());
    for card in [CARD_16GB, CARD_8GIB] {
        assert_eq!(plan(&old, card, &exfat_region(1, 1)), Plan::Foreign);
        let with_p4 = Mbr::parse(&old.with_entry(4, Entry { boot: 0, kind: 0x07, start: 524_288, sectors: 1 << 20 })).unwrap();
        assert_eq!(plan(&with_p4, card, &[]), Plan::Foreign);
    }
}

/// The image's table with entry `n`'s field at byte `off` (0 boot, 4 type, 8 start, 12 length) set.
fn edit(n: usize, off: usize, v: &[u8]) -> Mbr {
    let mut s = image_s0();
    let at = 446 + 16 * (n - 1) + off;
    s[at..at + v.len()].copy_from_slice(v);
    Mbr::parse(&s).unwrap()
}

#[test]
fn is_oneauto_rejects_any_other_table() {
    // Every field of entries 1–3 is fixed now that both root slots have their full size (R116).
    for (n, off, v, what) in [
        (1, 8, u32::to_le_bytes(2048).to_vec(), "p1 moved"),
        (1, 12, u32::to_le_bytes(65_536).to_vec(), "p1 of 0.5.0's 32 MiB"),
        (1, 0, vec![0], "p1 not bootable"),
        (1, 4, vec![0x0B], "p1's type"),
        (2, 8, u32::to_le_bytes(139_264 + 8192).to_vec(), "the extended partition moved"),
        (2, 12, u32::to_le_bytes(4_472_832 - 8192).to_vec(), "the extended partition shrunk"),
        (2, 4, vec![0x05], "a CHS extended partition"),
        (2, 4, vec![0x83], "p2 a primary"),
        (2, 4, vec![0xEE], "a GPT's protective entry"),
        (2, 0, vec![0x80], "p2 bootable"),
        (3, 8, u32::to_le_bytes(4_612_096 + 8192).to_vec(), "root B moved"),
        (3, 12, u32::to_le_bytes(4_194_304 + 8192).to_vec(), "root B grown into p4"),
        (3, 12, u32::to_le_bytes(0).to_vec(), "root B empty"),
        (3, 12, u32::MAX.to_le_bytes().to_vec(), "root B's end overflows"),
        (3, 4, vec![0x0C], "root B's type"),
        (3, 0, vec![0x80], "root B bootable"),
    ] {
        assert!(!edit(n, off, &v).is_oneauto(), "{what}");
    }
    let mut s = image_s0();
    s[440] ^= 1;
    assert!(!Mbr::parse(&s).unwrap().is_oneauto(), "a changed signature");
    // A p4 elsewhere: the table is OneAuto's, but the plan leaves it alone.
    let m = with4(Entry { boot: 0, kind: 0x07, start: P4_START + ALIGN, sectors: 131_072 });
    assert!(m.is_oneauto());
    assert!(matches!(plan(&m, CARD_16GB, &[]), Plan::LeaveAlone(_)));
    // The old media start (256 MiB, inside root A now) is never ours.
    let m = with4(Entry { boot: 0, kind: 0x07, start: 524_288, sectors: 1 << 20 });
    assert!(matches!(plan(&m, CARD_16GB, &exfat_region(1, 1)), Plan::LeaveAlone(_)));
}

#[test]
fn entries_1_to_3_byte_identical() {
    let old = image_s0();
    let mut r = rnd(0x5eed);
    let mut es = vec![pending(CARD_16GB), Entry { boot: 0xFF, kind: 0xFF, start: u32::MAX, sectors: u32::MAX }];
    es.extend((0..1000).map(|_| Entry { boot: r() as u8, kind: r() as u8, start: r() as u32, sectors: r() as u32 }));
    for e in es {
        let new = image().with_entry(4, e);
        assert_eq!(new[..494], old[..494]);
        assert_eq!(new[510..], old[510..]);
        assert_eq!(Mbr::parse(&new).unwrap().entry(4), e);
        assert!(Mbr::parse(&new).unwrap().is_oneauto());
    }
}

#[test]
fn chs_written_as_genimage_writes_it() {
    // with_entry recomputes the CHS bytes: for p1–p3 they come out as genimage wrote them.
    let m = image();
    for n in 1..=3 {
        assert_eq!(m.with_entry(n, m.entry(n)), *m.bytes(), "entry {n}");
    }
    // Past CHS's reach (1023/254/63), the end is the usual 0xFE 0xFF 0xFF.
    let raw = with4(pending(CARD_16GB)).raw_entry(4);
    assert_eq!(raw[1..4], [0x2C, 0x89, 0x24]); // 8806400: head 44, sector 9, cylinder 548
    assert_eq!(raw[5..8], [0xFE, 0xFF, 0xFF]);
}

// ---- the p4 plan ----

#[test]
fn p4_size_rounded_down_to_4mib() {
    // The card's last MiB is never p4's: Raspberry Pi Imager zeroes it before it writes an image.
    assert_eq!(P4_TAIL, 2048);
    assert_eq!(p4_sectors(CARD_16GB), Some(22_306_816)); // 10.637 GiB
    assert_eq!(p4_sectors(31_129_600), Some(22_315_008)); // the maintainer's card: 10,896 MiB of its 15,200
    assert_eq!(p4_sectors(CARD_8GIB), Some(7_962_624));
    assert_eq!(p4_sectors(CARD_8GIB + P4_TAIL), Some(7_970_816));
    assert_eq!(p4_sectors(CARD_8GIB + P4_TAIL - 1), Some(7_962_624));
    for card in [CARD_16GB, CARD_8GIB, 10_000_001, 62_333_952, 123_456_789] {
        let s = p4_sectors(card).unwrap();
        assert_eq!(s % ALIGN, 0);
        assert!(P4_START as u64 + s as u64 + P4_TAIL <= card);
        assert!(P4_START as u64 + s as u64 + P4_TAIL + ALIGN as u64 > card);
    }
}

#[test]
fn never_writes_past_2tib() {
    let tib3 = 3 << 31; // 3 TiB in sectors
    for card in [tib3, u32::MAX as u64, u32::MAX as u64 + 1, u64::MAX] {
        let s = p4_sectors(card).unwrap();
        assert!(s <= u32::MAX - P4_START);
        assert_eq!(s % ALIGN, 0);
        assert!(P4_START as u64 + s as u64 <= 1 << 32); // the last sector is addressable in 32 bits
        match plan(&image(), card, &vec![0; AREA]) {
            Plan::Create { kind, sectors } => assert_eq!((kind, sectors), (TYPE_PENDING, s)),
            p => panic!("{p:?}"),
        }
    }
}

#[test]
fn no_room_below_4365mib() {
    // The fixed partitions end at 4300 MiB, media needs 64 MiB and the last MiB is Imager's: a "4 GB" card is too
    // small for the layout.
    for card in [0, 1, 1024, 256 * MIB, 2252 * MIB, CARD_4GB, P4_START as u64 - 1, P4_START as u64, 4300 * MIB + 1, 4364 * MIB, 4365 * MIB - 1] {
        assert_eq!(p4_sectors(card), None, "{card}");
        assert_eq!(plan(&image(), card, &exfat_region(1, 1)), Plan::NoRoom, "{card}");
    }
    assert_eq!(MIN_CARD, 4365 * MIB);
    assert_eq!(p4_sectors(MIN_CARD), Some(P4_MIN));
    // A pending p4 on a card too small for it is not ours: never formatted.
    let m = with4(Entry { boot: 0, kind: TYPE_PENDING, start: P4_START, sectors: P4_MIN });
    assert!(matches!(plan(&m, 4364 * MIB, &[]), Plan::LeaveAlone(_)));
}

/// B-H5: only an area that is provably empty is formatted: its first MiB all zeros, or all ones (an erased card).
/// Anything else stays as it is, with the Media screen's note, until the maintainer says to format it.
#[test]
fn creates_pending_only_on_a_blank_area() {
    let want = Plan::Create { kind: TYPE_PENDING, sectors: 22_306_816 };
    assert_eq!(plan(&image(), CARD_16GB, &vec![0; AREA]), want);
    assert_eq!(plan(&image(), CARD_16GB, &vec![0xFF; AREA]), want, "an erased card");
    assert_eq!(plan(&image(), CARD_16GB, &vec![0; 2 * AREA]), want, "more read is fine");
    let mut junk = vec![0u8; AREA];
    let mut r = rnd(7);
    junk.iter_mut().for_each(|b| *b = r() as u8);
    assert_eq!(plan(&image(), CARD_16GB, &junk), Plan::Keep(KEPT_DATA), "an old card's data");
    for at in [0, 511, 12 * 512, AREA - 1] {
        let mut a = vec![0u8; AREA];
        a[at] = 1;
        assert_eq!(plan(&image(), CARD_16GB, &a), Plan::Keep(KEPT_DATA), "one byte at {at}");
    }
    let mut a = vec![0xFFu8; AREA];
    a[AREA / 2] = 0;
    assert_eq!(plan(&image(), CARD_16GB, &a), Plan::Keep(KEPT_DATA), "ones and a zero");
    for short in [&[][..], &[0; 12 * 512][..], &vec![0; AREA - 1][..]] {
        assert_eq!(plan(&image(), CARD_16GB, short), Plan::Keep(KEPT_DATA), "{} bytes are no proof", short.len());
    }
    assert!(blank(&vec![0; AREA]) && !blank(&vec![0; AREA - 1]));
}

/// B-H5: a re-flash leaves entry 4 empty over the maintainer's exFAT. One that fails the strict adoption test (a damaged
/// main boot region, 4 KiB sectors, a length from another sizing rule) is the maintainer's music still: never formatted.
#[test]
fn a_reflash_never_formats_an_exfat_it_cannot_adopt() {
    let sectors = p4_sectors(CARD_16GB).unwrap() as u64;
    let with = |r: Vec<u8>| {
        let mut a = r;
        a.resize(AREA, 0x5A); // the exFAT's own data after its boot regions
        a
    };
    let keep = Plan::Keep(KEPT_EXFAT);
    assert_eq!(plan(&image(), CARD_16GB, &with(exfat_region(sectors + 8192, 1))), keep, "4 MiB too long");
    let mut bad = exfat_region(sectors, 1);
    bad[300] ^= 1;
    assert_eq!(plan(&image(), CARD_16GB, &with(bad)), keep, "a bad checksum");
    let mut k4 = exfat_region(sectors / 8, 1);
    k4[108] = 12;
    assert_eq!(plan(&image(), CARD_16GB, &with(k4)), keep, "4 KiB sectors");
    // The main boot region gone, its backup (sectors 12 to 23) whole.
    let mut backup = vec![0u8; 12 * 512];
    backup.extend(exfat_region(sectors, 1));
    assert_eq!(plan(&image(), CARD_16GB, &with(backup)), keep, "only the backup boot region");
    let mut backup4k = vec![0u8; 12 * 4096];
    let mut r = exfat_region(sectors / 8, 1);
    r[108] = 12;
    backup4k.extend(r);
    assert_eq!(plan(&image(), CARD_16GB, &with(backup4k)), keep, "the backup of a 4 KiB-sector exFAT");
    // A valid one is still adopted, whatever follows it.
    assert_eq!(plan(&image(), CARD_16GB, &with(exfat_region(sectors, 1))), Plan::Create { kind: TYPE_EXFAT, sectors: sectors as u32 });
}

#[test]
fn adopts_valid_exfat_after_reflash() {
    let sectors = p4_sectors(CARD_16GB).unwrap();
    for len in [1, sectors as u64 / 2, sectors as u64] {
        let area = exfat_region(len, 0x1234_abcd);
        assert!(exfat_adoptable(&area, sectors as u64));
        assert_eq!(plan(&image(), CARD_16GB, &area), Plan::Create { kind: TYPE_EXFAT, sectors });
    }
    // The run-time fields are not in the checksum.
    let mut area = exfat_region(sectors as u64, 1);
    area[106] ^= 0xFF;
    area[107] ^= 0xFF;
    area[112] = 99;
    assert!(exfat_adoptable(&area, sectors as u64));
    // More than 12 sectors read is fine.
    let mut big = exfat_region(9, 9);
    big.resize(64 * 1024, 0xEE);
    assert!(exfat_adoptable(&big, 9));
}

#[test]
fn does_not_adopt_bad_checksum() {
    let base = exfat_region(1000, 5);
    for i in [0, 3, 72, 100, 108, 200, 509, 512, 4000, 11 * 512 - 1, 11 * 512, 12 * 512 - 1] {
        let mut a = base.clone();
        a[i] ^= 0x40;
        assert!(!exfat_adoptable(&a, 1000), "byte {i}");
        assert_eq!(plan(&image(), CARD_16GB, &a), Plan::Keep(if i == 3 { KEPT_DATA } else { KEPT_EXFAT }), "byte {i}");
    }
    assert!(!exfat_adoptable(&base[..12 * 512 - 1], 1000), "short");
    let mut a = exfat_region(1000, 5);
    a[108] = 12; // 4 KiB sectors: its boot region isn't the 12 sectors read
    let sum = exfat_checksum(&a);
    a[11 * 512..].chunks_mut(4).for_each(|c| c.copy_from_slice(&sum.to_le_bytes()));
    assert!(!exfat_adoptable(&a, 1000));
    assert!(!exfat_adoptable(&exfat_region(0, 5), 1000), "length 0");
}

#[test]
fn does_not_adopt_longer_than_card() {
    let sectors = p4_sectors(CARD_16GB).unwrap();
    let area = exfat_region(sectors as u64 + 1, 3);
    assert!(!exfat_adoptable(&area, sectors as u64));
    assert!(!exfat_adoptable(&exfat_region(u64::MAX, 3), sectors as u64));
    assert_eq!(plan(&image(), CARD_16GB, &area), Plan::Keep(KEPT_EXFAT));
}

#[test]
fn other_filesystem_at_p4_start_is_never_formatted() {
    // Not in R146's table: an owner who reformatted p4 on the Mac, then reflashed. The entry comes
    // back with the filesystem's type, and nothing is formatted.
    let sectors = p4_sectors(CARD_16GB).unwrap();
    for (area, kind) in [(fat(true, 1), 0x0C), (fat(false, 1), 0x0C), (ext4([1; 16]), 0x83), (ntfs(1), 0x07), (hfsplus(1), 0xAF), (apfs([1; 16]), 0xAF)] {
        assert_eq!(plan(&image(), CARD_16GB, &area[..12 * 512]), Plan::Create { kind, sectors });
    }
}

#[test]
fn formats_only_type_da() {
    for card in [CARD_16GB, CARD_8GIB, MIN_CARD, 3 << 31] {
        assert_eq!(plan(&with4(pending(card)), card, &exfat_region(1, 1)), Plan::Format, "{card}");
    }
    // A pending entry that isn't byte for byte the one this helper writes for this card is not ours.
    let p = pending(CARD_16GB);
    for e in [
        Entry { sectors: p.sectors - ALIGN, ..p },
        Entry { sectors: p.sectors + ALIGN, ..p },
        Entry { boot: 0x80, ..p },
        Entry { start: P4_START + ALIGN, ..p },
    ] {
        assert!(matches!(plan(&with4(e), CARD_16GB, &[]), Plan::LeaveAlone(_)), "{e:?}");
    }
    let mut s = image().with_entry(4, p);
    s[494 + 3] ^= 1; // a CHS byte
    assert!(matches!(plan(&Mbr::parse(&s).unwrap(), CARD_16GB, &[]), Plan::LeaveAlone(_)));
    // The same pending entry on a bigger card (dd'd across) is not this card's.
    assert!(matches!(plan(&with4(pending(CARD_8GIB)), CARD_16GB, &[]), Plan::LeaveAlone(_)));
}

#[test]
fn mounts_any_other_type_without_format() {
    let p = pending(CARD_16GB);
    for kind in (0u8..=255).filter(|&k| k != TYPE_PENDING) {
        for sectors in [1, p.sectors, u32::MAX] {
            let m = with4(Entry { boot: 0, kind, start: P4_START, sectors });
            assert_eq!(plan(&m, CARD_16GB, &[]), Plan::Mount, "type {kind:#x}");
            assert_eq!(plan(&m, CARD_8GIB, &exfat_region(1, 1)), Plan::Mount);
        }
    }
    for kind in [0x07, 0x0B, 0x0C, 0x83] {
        assert_eq!(plan(&with4(Entry { boot: 0x80, kind, start: P4_START, sectors: 99 }), 0, &[]), Plan::Mount);
    }
}

#[test]
fn p4_elsewhere_left_alone() {
    for e in [
        Entry { boot: 0, kind: 0x07, start: 0, sectors: 0 },
        Entry { boot: 0, kind: TYPE_PENDING, start: 0, sectors: 0 },
        Entry { boot: 0, kind: TYPE_PENDING, start: P4_START, sectors: 0 },
        Entry { boot: 0x80, kind: 0, start: 0, sectors: 0 },
        Entry { boot: 0, kind: 0x05, start: 600_000, sectors: 1_000_000 },
        Entry { boot: 0, kind: 0x07, start: 1, sectors: 1 },
        Entry { boot: 0, kind: TYPE_PENDING, start: P4_START - ALIGN, sectors: 524_288 },
    ] {
        assert!(matches!(plan(&with4(e), CARD_16GB, &[]), Plan::LeaveAlone(_)), "{e:?}");
    }
    let mut s = image_s0();
    s[495] = 1; // a stray CHS byte: entry 4 isn't empty
    assert!(matches!(plan(&Mbr::parse(&s).unwrap(), CARD_16GB, &[]), Plan::LeaveAlone(_)));
}

#[test]
fn foreign_table_untouched() {
    let mut tables = vec![[0u8; 512]];
    tables[0][510..].copy_from_slice(&[0x55, 0xAA]);
    let mut gpt = tables[0];
    gpt[446..462].copy_from_slice(&[0, 0, 2, 0, 0xEE, 0xFF, 0xFF, 0xFF, 1, 0, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF]);
    tables.push(gpt);
    let mut pios = image_s0(); // a Pi OS card: its own signature
    pios[440..444].copy_from_slice(&0x1234_5678u32.to_le_bytes());
    tables.push(pios);
    tables.push(edit(3, 8, &u32::to_le_bytes(1_056_768)).bytes().to_owned());
    tables.push(old_image_s0());
    for t in tables {
        assert_eq!(plan(&Mbr::parse(&t).unwrap(), CARD_16GB, &exfat_region(1, 1)), Plan::Foreign);
    }
}

#[test]
fn plan_random_tables_format_only_their_pending_p4() {
    // Random entry 4s on the image's table, random cards, random areas: Format only for the exact
    // pending entry, Create only into an empty slot, and a foreign table is always Foreign.
    let mut r = rnd(0xdead_beef);
    let base = image();
    for i in 0..20_000 {
        let card = match r() % 4 {
            0 => r() % (1 << 24),
            1 => P4_START as u64 + r() % (1 << 20),
            2 => r(),
            _ => CARD_16GB,
        };
        let e = match r() % 4 {
            0 => Entry { boot: 0, kind: 0, start: 0, sectors: 0 },
            1 => p4_sectors(card).map_or(Entry { boot: 0, kind: TYPE_PENDING, start: P4_START, sectors: r() as u32 }, |_| pending(card)),
            2 => Entry { boot: r() as u8 & 0x80, kind: [TYPE_PENDING, 7, 0][(r() % 3) as usize], start: P4_START, sectors: r() as u32 },
            _ => Entry { boot: r() as u8, kind: r() as u8, start: r() as u32, sectors: r() as u32 },
        };
        let mut s = base.with_entry(4, e);
        if i % 5 == 0 {
            let at = (r() % 512) as usize;
            s[at] = r() as u8;
        }
        let Ok(m) = Mbr::parse(&s) else { continue };
        let area: Vec<u8> = if r().is_multiple_of(2) { exfat_region(r() % (1 << 26), r() as u32) } else { (0..12 * 512).map(|_| r() as u8).collect() };
        let p = plan(&m, card, &area);
        if !m.is_oneauto() {
            assert_eq!(p, Plan::Foreign);
        }
        match p {
            Plan::Format => assert_eq!(m.raw_entry(4), with4(pending(card)).raw_entry(4)),
            Plan::Create { kind, sectors } => {
                assert_eq!(m.raw_entry(4), [0; 16]);
                assert_eq!(Some(sectors), p4_sectors(card));
                assert!(kind != TYPE_PENDING || blank(&area), "formatted only when blank");
            }
            Plan::Mount => assert!(m.entry(4).start == P4_START && m.entry(4).kind != TYPE_PENDING),
            _ => {}
        }
    }
}

/// `key = <n>M` in the block that starts with `head` (up to its closing brace at `end`), in MiB.
fn cfg_mib(cfg: &str, head: &str, end: &str, key: &str) -> u64 {
    let block = &cfg[cfg.find(head).unwrap_or_else(|| panic!("genimage.cfg has no {head:?}"))..];
    let block = &block[..block.find(end).unwrap()];
    let v = block.lines().find_map(|l| l.trim().strip_prefix(key)).unwrap_or_else(|| panic!("{head:?} has no {key:?}"));
    v.trim().strip_suffix('M').unwrap().parse().unwrap()
}

#[test]
fn constants_match_genimage_cfg() {
    // R116: the table and the media start are worked out here from genimage.cfg's sizes, the way genimage places
    // them (each partition on `align`, a logical one after its EBR's `align` gap), so the image, this helper and
    // tools/qemu-smoke.sh (which reads p3's end from the image) share one layout.
    let cfg = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../buildroot/board/oneauto/genimage.cfg")).unwrap();
    for want in ["disk-signature = 0x0ea0be4b", "partition-type = 0xC", "extended-partition = 2", "forced-primary = \"true\""] {
        assert!(cfg.contains(want), "genimage.cfg lost {want:?}: update mbr.rs and plan.rs with it");
    }
    let align = cfg_mib(&cfg, "hdimage {", "\n\t}", "align =");
    let boot = cfg_mib(&cfg, "image boot.vfat {", "\n}", "size =");
    let data = cfg_mib(&cfg, "image data.ext4 {", "\n}", "size =");
    let root_a = cfg_mib(&cfg, "partition rootfs {", "\n\t}", "size =");
    let root_b = cfg_mib(&cfg, "partition rootfs_b {", "\n\t}", "size =");
    let (p1, ext) = (align, align + boot);
    let data_at = ext + align;
    let a_at = data_at + data + align;
    let b_at = a_at + root_a;
    let sectors = |mib: u64| (mib * MIB) as u32;
    assert_eq!(
        TABLE,
        [
            Entry { boot: 0x80, kind: 0x0C, start: sectors(p1), sectors: sectors(boot) },
            Entry { boot: 0, kind: 0x0F, start: sectors(ext), sectors: sectors(b_at - ext) },
            Entry { boot: 0, kind: 0x83, start: sectors(b_at), sectors: sectors(root_b) },
        ]
    );
    assert_eq!(P4_START, sectors(b_at + root_b));
    assert_eq!(P4_START as u64 / MIB, 4300);
    assert_eq!(DISK_SIGNATURE, 0x0ea0_be4b);
    assert_eq!(ALIGN as u64 * 512, align << 20);
    assert_eq!(P4_MIN as u64 * 512, 64 << 20);
}

// ---- sniffing ----

#[test]
fn sniff_exfat_vfat16_vfat32_ext4_ntfs_hfsplus() {
    let id = |s: &str| Some(s.to_string());
    assert_eq!(sniff(&exfat_region(1, 0x1234_ABCD)), (Fs::Exfat, id("1234-abcd")));
    assert_eq!(sniff(&fat(false, 0xDEAD_0001)), (Fs::Vfat, id("dead-0001")));
    assert_eq!(sniff(&fat(true, 0x0000_BEEF)), (Fs::Vfat, id("0000-beef")));
    let uuid = [0x9e, 0xcb, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 0xa, 0xb, 0xc, 0xd];
    assert_eq!(sniff(&ext4(uuid)), (Fs::Ext4, id("9ecb0001-0203-0405-0607-08090a0b0c0d")));
    assert_eq!(sniff(&ntfs(0x0123_4567_89AB_CDEF)), (Fs::Ntfs, id("0123456789abcdef")));
    assert_eq!(sniff(&hfsplus(0xFEDC_BA98_7654_3210)), (Fs::Hfsplus, id("fedcba9876543210")));
    assert_eq!(sniff(&apfs(uuid)), (Fs::Apfs, id("9ecb0001-0203-0405-0607-08090a0b0c0d")));
    let mut hx = hfsplus(1);
    hx[1024..1028].copy_from_slice(&[b'H', b'X', 0, 5]);
    assert_eq!(sniff(&hx).0, Fs::Hfsplus);
    // An MBR is not a filesystem: a disk with a partition table sniffs Unknown.
    assert_eq!(sniff(&image_s0()), (Fs::Unknown, None));
    assert_eq!(sniff(&[]), (Fs::Unknown, None));
    assert_eq!(sniff(&[0; 65536]), (Fs::Unknown, None));
    // A FAT boot sector needs its BPB, not just the words.
    let mut f = fat(true, 1);
    f[11..13].copy_from_slice(&500u16.to_le_bytes());
    assert_eq!(sniff(&f).0, Fs::Unknown);
    let mut f = fat(false, 1);
    f[13] = 3;
    assert_eq!(sniff(&f).0, Fs::Unknown);
    let mut f = fat(false, 1);
    f[510] = 0;
    assert_eq!(sniff(&f).0, Fs::Unknown);
    // No serial (FAT16 without the extended signature): no id, so the mount point is usb-<dev>.
    let mut f = fat(false, 1);
    f[38] = 0;
    assert_eq!(sniff(&f), (Fs::Vfat, None));
    let mut e = ext4(uuid);
    e[1024 + 24] = 40; // a block size of 2^50
    assert_eq!(sniff(&e).0, Fs::Unknown);
    // Truncated heads: whatever fits, never a panic.
    for n in [0, 3, 11, 100, 511, 512, 1024, 1081, 1100, 1143] {
        let _ = sniff(&ext4(uuid)[..n]);
        let _ = sniff(&fat(true, 1)[..n]);
    }
    assert_eq!(sniff(&ext4(uuid)[..1100]).0, Fs::Unknown);
}

#[test]
fn sniff_id_is_hex_only() {
    // Labels and every byte the id isn't read from are hostile: the id is only hex digits and '-'.
    let mut r = rnd(42);
    for _ in 0..300 {
        let mut heads = vec![exfat_region(1, r() as u32), fat(true, r() as u32), fat(false, r() as u32), ext4([r() as u8; 16]), ntfs(r()), hfsplus(r()), apfs([r() as u8; 16])];
        for h in &mut heads {
            for b in h.iter_mut().filter(|b| **b == 0) {
                *b = b"/.. $;\n\0"[(r() % 8) as usize];
            }
            if let (_, Some(id)) = sniff(h) {
                assert!(!id.is_empty() && id.len() <= 36 && id.bytes().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase() || c == b'-'), "{id:?}");
            }
        }
    }
}

#[test]
fn sniff_random_bytes_never_panic() {
    let mut r = rnd(0x9e37_79b9_7f4a_7c15);
    for i in 0..10_000 {
        let n = match i % 4 {
            0 => (r() % 2048) as usize,
            1 => 512,
            _ => 64 * 1024,
        };
        let mut b: Vec<u8> = (0..n).map(|_| r() as u8).collect();
        // Plant the magic words often, so the parsers past them run on random fields.
        match (r() % 8, n) {
            (0, n) if n >= 11 => b[3..11].copy_from_slice(b"EXFAT   "),
            (1, n) if n >= 90 => b[82..87].copy_from_slice(b"FAT32"),
            (2, n) if n >= 62 => b[54..57].copy_from_slice(b"FAT"),
            (3, n) if n >= 1082 => b[1080..1082].copy_from_slice(&[0x53, 0xEF]),
            (4, n) if n >= 1026 => b[1024..1026].copy_from_slice(b"H+"),
            (5, n) if n >= 36 => b[32..36].copy_from_slice(b"NXSB"),
            (6, n) if n >= 11 => b[3..11].copy_from_slice(b"NTFS    "),
            _ => {}
        }
        if n >= 512 && r().is_multiple_of(2) {
            b[510] = 0x55;
            b[511] = 0xAA;
        }
        let (_, id) = sniff(&b);
        assert!(id.is_none_or(|id| id.len() <= 36));
        let _ = exfat_adoptable(&b, r());
    }
}

#[test]
fn mbr_random_bytes_never_panic() {
    let mut r = rnd(0x0ea0_be4b);
    for i in 0..10_000 {
        let n = if i % 10 == 0 { (r() % 1024) as usize } else { 512 };
        let mut b: Vec<u8> = (0..n).map(|_| r() as u8).collect();
        if n == 512 {
            b[510..].copy_from_slice(&[0x55, 0xAA]);
            if i % 3 == 0 {
                b[440..].copy_from_slice(&image_s0()[440..]);
                b[446 + 48 + (r() % 16) as usize] = r() as u8;
            }
        }
        let Ok(m) = Mbr::parse(&b) else { continue };
        for k in 0..6 {
            let _ = m.entry(k);
            let _ = m.raw_entry(k);
            let _ = m.with_entry(k, Entry { boot: r() as u8, kind: r() as u8, start: r() as u32, sectors: r() as u32 });
        }
        let _ = m.is_oneauto();
        let _ = plan(&m, r() >> (r() % 64), &b);
    }
}

// ---- the mount policy ----

#[test]
fn mount_options_always_ro_nodev_nosuid_noexec() {
    // The flags (MS_RDONLY, NODEV, NOSUID, NOEXEC, NOATIME) are sys.rs's one constant; the data
    // string may never undo them, and carries each filesystem's ownership.
    let weakening = ["rw", "dev", "suid", "exec", "atime", "strictatime", "remount", "bind", "loop", "uid=1001", "umask=0"];
    let all = [Fs::Exfat, Fs::Vfat, Fs::Ext4, Fs::Ntfs, Fs::Hfsplus, Fs::Apfs, Fs::Unknown];
    for fs in all {
        if let Some((_, data)) = mount_options(fs) {
            for o in data.split(',') {
                assert!(!weakening.contains(&o), "{fs:?}: {o}");
            }
        }
    }
    let ex = mount_options(Fs::Exfat).unwrap();
    assert_eq!(ex, ("exfat", "uid=1012,gid=1001,fmask=0137,dmask=0027,iocharset=utf8".to_string()));
    assert_eq!(mount_options(Fs::Vfat).unwrap(), ("vfat", "uid=1012,gid=1001,fmask=0137,dmask=0027,utf8,shortname=mixed".to_string()));
    assert_eq!(mount_options(Fs::Ext4).unwrap(), ("ext4", "noload".to_string()));
    assert_eq!(mount_options(Fs::Ntfs).unwrap(), ("ntfs3", "uid=1012,gid=1001,fmask=0137,dmask=0027,iocharset=utf8".to_string()));
    assert_eq!(all.iter().filter(|&&f| mount_options(f).is_some()).count(), 4);
}

/// S-H1: the setting's words, comments and unknown words skipped; nothing usable is exFAT and FAT only.
#[test]
fn usb_filesystems_setting() {
    let all = [Fs::Exfat, Fs::Vfat, Fs::Ntfs, Fs::Ext4, Fs::Hfsplus, Fs::Apfs, Fs::Unknown];
    let on = |conf: &str| all.into_iter().filter(|&fs| usb_allowed(fs, conf)).collect::<Vec<_>>();
    assert_eq!(on("exfat vfat ntfs ext4\n"), [Fs::Exfat, Fs::Vfat, Fs::Ntfs, Fs::Ext4]);
    assert_eq!(on("# the car: FAT and exFAT\nexfat\nvfat # FAT32\n"), [Fs::Exfat, Fs::Vfat]);
    assert_eq!(on("ntfs\n"), [Fs::Ntfs]);
    for none in ["", "\n# nothing\n", "hfsplus apfs zfs", "EXFAT NTFS"] {
        assert_eq!(on(none), [Fs::Exfat, Fs::Vfat], "{none:?}");
    }
    let image = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../buildroot/board/oneauto/rootfs-overlay/etc/oneauto/usb-filesystems")).unwrap();
    assert_eq!(on(&image), [Fs::Exfat, Fs::Vfat, Fs::Ntfs, Fs::Ext4], "the image's default is today's (the maintainer kept NTFS)");
}

#[test]
fn hfsplus_apfs_not_mounted_with_note() {
    for (fs, name) in [(Fs::Hfsplus, "Mac OS Extended"), (Fs::Apfs, "APFS")] {
        assert_eq!(mount_options(fs), None);
        let n = note_for(fs).unwrap();
        assert!(n.starts_with(name) && n.ends_with("isn't supported. Format it as exFAT on your Mac."), "{n}");
    }
    assert_eq!(note_for(Fs::Apfs), Some("APFS isn't supported. Format it as exFAT on your Mac."));
    // R164: NTFS mounts read-only, so it has no note.
    for fs in [Fs::Exfat, Fs::Vfat, Fs::Ext4, Fs::Ntfs, Fs::Unknown] {
        assert_eq!(note_for(fs), None);
    }
}

#[test]
fn valid_dev_table() {
    for ok in ["sda", "sdz", "sdaa", "sdzz", "sda1", "sda15", "sdab99", "mmcblk0p4", "mmcblk1p4"] {
        assert!(valid_dev(ok), "{ok}");
    }
    for bad in [
        "", "sd", "sda123", "sdaaa", "sdA", "sd1", "../sda", "sda;x", "sda/..", "sda ", " sda", "sda\n", "sda\0", "mmcblk0p1",
        "mmcblk0p3", "mmcblk0", "mmcblk10p4", "mmcblk0p44", "hda", "nvme0n1", "dm-0", "loop0", "sdé", "sda1\u{0}",
    ] {
        assert!(!valid_dev(bad), "{bad:?}");
    }
}

#[test]
fn mount_point_table() {
    assert_eq!(mount_point(Some("1234-abcd"), "sdb1"), "/run/media/usb-1234-abcd");
    assert_eq!(mount_point(Some("9ecb0001-0203-0405-0607-08090a0b0c0d"), "sdb1"), "/run/media/usb-9ecb0001-0203-0405-0607-08090a0b0c0d");
    for bad in ["", "../x", "ABCD-1234", "a/b", "1234 abcd", "0123456789abcdef0123456789abcdef01234", "-", "--"] {
        assert_eq!(mount_point(Some(bad), "sdb1"), "/run/media/usb-sdb1", "{bad:?}");
    }
    assert_eq!(mount_point(None, "sdc"), "/run/media/usb-sdc");
    assert_eq!(INTERNAL, "/run/media/internal");
}

/// docs/design/storage.md: slot and partition discovery by the kernel's naming rule, on the card and on a USB SSD.
#[test]
fn boot_disk_naming_on_the_card_and_on_a_usb_ssd() {
    use oneauto_storage::run::card_of;
    let at = |dev: &str| format!("/dev/root / squashfs ro 0 0\n{dev} /var/lib/oneauto ext4 rw 0 0\n");
    for (dev, disk) in [("/dev/mmcblk0p5", "mmcblk0"), ("/dev/mmcblk1p5", "mmcblk1"), ("/dev/sda5", "sda"), ("/dev/sdb5", "sdb"), ("/dev/sdab5", "sdab")] {
        assert_eq!(card_of(&at(dev)).as_deref(), Some(disk), "{dev}");
    }
    for dev in ["/dev/mmcblk0p4", "/dev/mmcblk0p6", "/dev/sda4", "/dev/sda", "/dev/sda15", "/dev/mmcblk0", "/dev/nvme0n1p5", "/dev/sdap5", "mmcblk0p5", "/dev/mmcblkp5", "/dev/sd5", "/dev/loop5"] {
        assert_eq!(card_of(&at(dev)), None, "{dev}");
    }
    assert_eq!(card_of("/dev/root / squashfs ro 0 0\n"), None);
    // p after a digit, none after letters.
    for (disk, n, want) in [("mmcblk0", 4, "mmcblk0p4"), ("mmcblk1", 6, "mmcblk1p6"), ("sda", 4, "sda4"), ("sdb", 1, "sdb1"), ("sdaa", 3, "sdaa3")] {
        assert_eq!(part_name(disk, n).as_deref(), Some(want));
    }
    assert!(valid_dev(&part_name("sda", 4).unwrap()) && valid_dev(&part_name("mmcblk1", 4).unwrap()));
    for bad in ["", "mmcblk", "sd", "sdaaa", "sda1", "mmcblk0p1", "nvme0n1", "../sda", "SDA"] {
        assert_eq!(part_name(bad, 4), None, "{bad:?}");
    }
    // The disk "/" is on, from sysfs's link for its device number.
    for (link, disk) in [
        ("../../devices/platform/soc/fe340000.mmc/mmc_host/mmc0/mmc0:0001/block/mmcblk0/mmcblk0p6", Some("mmcblk0")),
        ("../../devices/platform/scb/fd500000.pcie/pci0000:00/0000:00:00.0/0000:01:00.0/usb1/1-1/1-1.1/1-1.1:1.0/host0/target0:0:0/0:0:0:0/block/sda/sda6", Some("sda")),
        ("../../devices/virtual/block/loop0", None),
        ("../../devices/x/block/sdaaa/sdaaa6", None),
    ] {
        assert_eq!(disk_of_link(link).as_deref(), disk, "{link}");
    }
}
