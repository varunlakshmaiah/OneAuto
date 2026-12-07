// SPDX-License-Identifier: GPL-3.0-or-later
//! The boot disk's partition names (docs/design/storage.md). The image's layout is one partition table, by partition number
//! (p1 boot, p2 extended, p3 root B, p4 media, p5 data, p6 root A) and root by PARTUUID, so the same image boots from the
//! SD card (`/dev/mmcblk0p5`) or from a USB SSD (`/dev/sda5`): only the names differ. The kernel puts a `p` between a disk
//! name that ends in a digit and the number, and nothing after letters. oneauto-storage's `part_name` is the same rule.

/// `disk` is a name the image boots from: `/dev/mmcblkN`, or `/dev/sdX` or `/dev/sdXX`.
pub fn valid_disk(disk: &str) -> bool {
    let Some(name) = disk.strip_prefix("/dev/") else { return false };
    let mmc = name.strip_prefix("mmcblk").is_some_and(|d| !d.is_empty() && d.bytes().all(|c| c.is_ascii_digit()));
    let sd = name.strip_prefix("sd").is_some_and(|d| (1..=2).contains(&d.len()) && d.bytes().all(|c| c.is_ascii_lowercase()));
    mmc || sd
}

/// Partition `n` of `disk` ("/dev/mmcblk0" and 6 are "/dev/mmcblk0p6", "/dev/sda" and 6 are "/dev/sda6").
pub fn part_name(disk: &str, n: u32) -> String {
    if disk.ends_with(|c: char| c.is_ascii_digit()) { format!("{disk}p{n}") } else { format!("{disk}{n}") }
}

/// The disk and the partition number of a partition device, if the disk is one the image boots from.
pub fn split_part(dev: &str) -> Option<(&str, u32)> {
    let digits = dev.bytes().rev().take_while(u8::is_ascii_digit).count();
    let (head, num) = dev.split_at(dev.len() - digits);
    let n: u32 = num.parse().ok().filter(|_| digits <= 2)?;
    // "mmcblk0p5": the p belongs to the digit before it; "sda5" has none.
    let disk = match head.strip_suffix('p') {
        Some(d) if d.ends_with(|c: char| c.is_ascii_digit()) => d,
        _ => head,
    };
    (valid_disk(disk) && part_name(disk, n) == dev).then_some((disk, n))
}

/// The disk holding the data partition: the source of the mount at /var/lib/oneauto in a mounts file, if it is that
/// disk's p5.
pub fn boot_disk(mounts: &str) -> Option<String> {
    let src = mounts.lines().find_map(|l| {
        let mut f = l.split_whitespace();
        let (src, at) = (f.next()?, f.next()?);
        (at == "/var/lib/oneauto").then_some(src)
    })?;
    split_part(src).filter(|&(_, n)| n == 5).map(|(d, _)| d.to_string())
}

/// The device number ("8:6") of the root filesystem in a mountinfo file.
pub fn root_majmin(mountinfo: &str) -> Option<&str> {
    mountinfo.lines().find_map(|l| {
        let f: Vec<&str> = l.split_whitespace().collect();
        (f.get(4) == Some(&"/")).then(|| f.get(2).copied()).flatten()
    })
}

/// The disk's name ("sda", "mmcblk0") from a partition's resolved sysfs path ("/sys/devices/.../block/sda/sda6").
pub fn disk_of_sysfs(path: &str) -> Option<String> {
    let mut parts = path.rsplit('/');
    let (_part, disk) = (parts.next()?, parts.next()?);
    (valid_disk(&format!("/dev/{disk}"))).then(|| disk.to_string())
}

/// Where the boot disk is, in words for the Devices page: "SD card" or "USB drive" (`sd*`, the SSD or stick on a USB 3 port).
pub fn booted_from(disk: &str) -> &'static str {
    if disk.starts_with("/dev/sd") || disk.starts_with("sd") { "USB" } else { "SD" }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_follow_the_kernels_rule() {
        for (d, n, want) in [("/dev/mmcblk0", 6, "/dev/mmcblk0p6"), ("/dev/mmcblk1", 3, "/dev/mmcblk1p3"), ("/dev/sda", 6, "/dev/sda6"), ("/dev/sdb", 3, "/dev/sdb3"), ("/dev/sdaa", 5, "/dev/sdaa5")] {
            assert_eq!(part_name(d, n), want);
            assert_eq!(split_part(want), Some((d, n)), "{want}");
        }
    }

    #[test]
    fn only_the_boot_disks_split() {
        for bad in ["", "/dev/sda", "/dev/mmcblk0", "/dev/sda123", "/dev/sdaaa1", "/dev/nvme0n1p5", "/dev/loop5", "/dev/mmcblkp5", "mmcblk0p5", "/dev/mmcblk0p", "/dev/sd5", "/dev/root"] {
            assert_eq!(split_part(bad), None, "{bad:?}");
        }
    }

    /// The sda5 line of fstab can mount a stick's p5 when the card's didn't: the running root's disk is what must agree.
    #[test]
    fn the_running_roots_disk_comes_from_mountinfo_and_sysfs() {
        let info = "22 1 8:6 / / ro,relatime shared:1 - squashfs /dev/root ro\n30 22 0:5 / /dev rw - devtmpfs devtmpfs rw\n";
        assert_eq!(root_majmin(info), Some("8:6"));
        assert_eq!(root_majmin("30 22 0:5 / /dev rw - x y z\n"), None);
        assert_eq!(disk_of_sysfs("/sys/devices/platform/scb/fd500000.pcie/usb1/1-1/host0/target0:0:0/0:0:0:0/block/sda/sda6").as_deref(), Some("sda"));
        assert_eq!(disk_of_sysfs("/sys/devices/platform/emmc2bus/fe340000.mmc/mmc_host/mmc0/mmc0:aaaa/block/mmcblk0/mmcblk0p6").as_deref(), Some("mmcblk0"));
        assert_eq!(disk_of_sysfs("/sys/devices/virtual/block/loop0"), None);
    }

    #[test]
    fn the_data_partition_names_the_disk() {
        let at = |d: &str| format!("/dev/root / squashfs ro 0 0\n{d} /var/lib/oneauto ext4 rw 0 0\n");
        assert_eq!(boot_disk(&at("/dev/mmcblk0p5")).as_deref(), Some("/dev/mmcblk0"));
        assert_eq!(boot_disk(&at("/dev/sda5")).as_deref(), Some("/dev/sda"));
        assert_eq!(boot_disk(&at("/dev/sda4")), None);
        assert_eq!(boot_disk("/dev/root / squashfs ro 0 0\n"), None);
        assert_eq!((booted_from("/dev/sda"), booted_from("/dev/mmcblk0")), ("USB", "SD"));
    }
}
