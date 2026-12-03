// SPDX-License-Identifier: GPL-3.0-or-later
//! Superblock sniffing (R143, R146). The head of a partition is untrusted: every read is bounds
//! checked, and a volume id is made only from numeric fields, so no label byte reaches a path.

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Fs {
    Exfat,
    Vfat,
    Ext4,
    Ntfs,
    Hfsplus,
    Apfs,
    Unknown,
}

impl Fs {
    /// The name the maintainer knows it by, for the log.
    pub fn name(self) -> &'static str {
        match self {
            Fs::Exfat => "exFAT",
            Fs::Vfat => "FAT",
            Fs::Ext4 => "ext4",
            Fs::Ntfs => "NTFS",
            Fs::Hfsplus => "Mac OS Extended",
            Fs::Apfs => "APFS",
            Fs::Unknown => "no filesystem OneAuto knows",
        }
    }
}

fn at<const N: usize>(b: &[u8], off: usize) -> Option<[u8; N]> {
    b.get(off..off + N)?.try_into().ok()
}
fn le16(b: &[u8], off: usize) -> Option<u16> {
    at(b, off).map(u16::from_le_bytes)
}
fn le32(b: &[u8], off: usize) -> Option<u32> {
    at(b, off).map(u32::from_le_bytes)
}
fn le64(b: &[u8], off: usize) -> Option<u64> {
    at(b, off).map(u64::from_le_bytes)
}
fn is(b: &[u8], off: usize, s: &[u8]) -> bool {
    b.get(off..off + s.len()) == Some(s)
}
fn serial(v: u32) -> String {
    format!("{:04x}-{:04x}", v >> 16, v & 0xffff)
}
fn uuid(u: [u8; 16]) -> String {
    let h: String = u.iter().map(|b| format!("{b:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
}

/// The filesystem in `head` (a partition's first 64 KiB, or less) and its volume id: the serial or
/// UUID in lower-case hex and '-'.
pub fn sniff(head: &[u8]) -> (Fs, Option<String>) {
    let b = head;
    if is(b, 3, b"EXFAT   ") {
        return (Fs::Exfat, le32(b, 100).map(serial));
    }
    if is(b, 3, b"NTFS    ") {
        return (Fs::Ntfs, le64(b, 72).map(|v| format!("{v:016x}")));
    }
    if is(b, 32, b"NXSB") {
        return (Fs::Apfs, at(b, 72).map(uuid));
    }
    if let Some(fs) = fat(b) {
        return fs;
    }
    // ext2/3/4: the superblock at 1024, with a block size up to 64 KiB.
    if le16(b, 1080) == Some(0xEF53)
        && le32(b, 1048).is_some_and(|l| l <= 6)
        && le32(b, 1024).is_some_and(|n| n > 0)
        && le32(b, 1056).is_some_and(|n| n > 0)
        && let Some(u) = at(b, 1128)
    {
        return (Fs::Ext4, Some(uuid(u)));
    }
    // HFS+ ("H+", version 4) and HFSX ("HX", 5); the volume id is finderInfo[6..7].
    let sig = (at::<2>(b, 1024), at::<2>(b, 1026).map(u16::from_be_bytes));
    if (sig == (Some(*b"H+"), Some(4)) || sig == (Some(*b"HX"), Some(5)))
        && at(b, 1064).map(u32::from_be_bytes).is_some_and(|s| s >= 512 && s.is_power_of_two())
    {
        return (Fs::Hfsplus, at(b, 1128).map(u64::from_be_bytes).map(|v| format!("{v:016x}")));
    }
    (Fs::Unknown, None)
}

/// Whether the volume's label is `want`, ignoring case and the padding. Only a yes or no leaves this function: a label
/// is a drive's own text and never reaches a path or a log. FAT keeps it in the boot sector, ext4 in the superblock;
/// the other filesystems say no (exFAT's label is a directory entry far from the head, and is not read).
pub fn label_is(head: &[u8], fs: Fs, want: &str) -> bool {
    let field = match fs {
        Fs::Vfat => fat(head).and_then(|_| head.get(if le16(head, 22) == Some(0) { 71..82 } else { 43..54 })),
        Fs::Ext4 => head.get(1144..1160),
        _ => None,
    };
    field.is_some_and(|f| {
        let end = f.iter().position(|&c| c == 0).unwrap_or(f.len());
        let text = &f[..end];
        let text = &text[..text.iter().rposition(|&c| c != b' ').map_or(0, |i| i + 1)];
        text.eq_ignore_ascii_case(want.as_bytes())
    })
}

/// FAT12/16/32: a boot sector with a sane BPB and its type word (an MBR has neither).
fn fat(b: &[u8]) -> Option<(Fs, Option<String>)> {
    let bps = le16(b, 11)?;
    let spc = *b.get(13)?;
    let ok = is(b, 510, &[0x55, 0xAA])
        && matches!(bps, 512 | 1024 | 2048 | 4096)
        && spc.is_power_of_two()
        && le16(b, 14)? > 0
        && matches!(b[16], 1 | 2)
        && (b[21] == 0xF0 || b[21] >= 0xF8);
    if !ok {
        return None;
    }
    // FAT32 has no 16-bit FAT size; FAT12/16 keep the extended BPB at 36, FAT32 at 64.
    let (sig, id, word, want): (_, _, _, &[u8]) =
        if le16(b, 22)? == 0 { (66, 67, 82, b"FAT32") } else { (38, 39, 54, b"FAT") };
    if !is(b, word, want) {
        return None;
    }
    let id = matches!(b.get(sig), Some(0x28 | 0x29)).then(|| le32(b, id).map(serial)).flatten();
    Some((Fs::Vfat, id))
}

/// An exFAT boot sector's name at the area's start, or its backup's (sector 12) for any sector size: something
/// that is, or was, an exFAT (B-H5).
pub fn exfat_signature(area: &[u8]) -> bool {
    [0, 12 * 512, 12 * 1024, 12 * 2048, 12 * 4096].iter().any(|&off| is(area, off + 3, b"EXFAT   "))
}

/// R146's adoption test: `region` starts with a 512-byte-sector exFAT main boot region (12 sectors)
/// whose checksum holds (exFAT spec §3.4) and whose VolumeLength fits in `max_sectors`.
pub fn exfat_adoptable(region: &[u8], max_sectors: u64) -> bool {
    let Some(r) = region.get(..12 * 512) else { return false };
    let len = le64(r, 72).unwrap_or(0);
    if !is(r, 3, b"EXFAT   ") || !is(r, 510, &[0x55, 0xAA]) || r[108] != 9 || len == 0 || len > max_sectors {
        return false;
    }
    let mut sum = 0u32;
    for (i, &b) in r[..11 * 512].iter().enumerate() {
        // VolumeFlags and PercentInUse change at run time, so they are left out.
        if i != 106 && i != 107 && i != 112 {
            sum = sum.rotate_right(1).wrapping_add(b.into());
        }
    }
    r[11 * 512..].chunks(4).all(|c| c == sum.to_le_bytes())
}
