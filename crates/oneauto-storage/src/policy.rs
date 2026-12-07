// SPDX-License-Identifier: GPL-3.0-or-later
//! What gets mounted, how, and where (R143, R144, R147).
use crate::Fs;

pub const MEDIA: &str = "/run/media";
pub const INTERNAL: &str = "/run/media/internal";
/// oneauto's fixed gid (users.table): the group that may read the media.
pub const ONEAUTO_GID: u32 = 1001;
/// g-mapproc: the map reader's fixed uid (users.table), the volumes' owner, so the restricted reader can open map
/// files. The mounts are read-only (sys.rs), so owning the files lets it read and nothing else; oneauto reads as the
/// group. ext4 keeps the drive's own modes.
const MAPS_UID: u32 = 1012;

/// (fstype, data) for mount(2); None = not mounted (R143). The data carries only each filesystem's
/// own options: the flags (read-only, nodev, nosuid, noexec, noatime) are sys.rs's one constant,
/// because mount(2) hands the data to the filesystem, which refuses VFS words like "nodev".
pub fn mount_options(fs: Fs) -> Option<(&'static str, String)> {
    let own = format!("uid={MAPS_UID},gid={ONEAUTO_GID},fmask=0137,dmask=0027");
    match fs {
        Fs::Exfat => Some(("exfat", format!("{own},iocharset=utf8"))),
        // R164: the maintainer's drives include NTFS. ntfs3 takes exFAT's options; "utf8" is its built-in conversion.
        Fs::Ntfs => Some(("ntfs3", format!("{own},iocharset=utf8"))),
        Fs::Vfat => Some(("vfat", format!("{own},utf8,shortname=mixed"))),
        // No journal replay on someone else's disk; the drive's own file modes.
        Fs::Ext4 => Some(("ext4", "noload".into())),
        Fs::Hfsplus | Fs::Apfs | Fs::Unknown => None,
    }
}

/// The dashcam's drive: the one USB drive mounted read-write, only when its label is this AND its volume id is the one the
/// owner paired on the Dashcam page ("Use this drive": a stranger's stick labelled the same is only read; FAT or ext4; the dashcam
/// writes its clips there, docs/design/cameras.md). Mounted at a fixed place, not under usb-*: OneAuto's own readers
/// (the media sources, the update scan, the map packs) skip the name "dashcam" explicitly (media::sources, update::drives),
/// and only the Dashcam page plays its clips.
pub const DASHCAM_LABEL: &str = "OneAutoCam";
pub const DASHCAM_MOUNT: &str = "/run/media/dashcam";
/// Root's state: the volume id (FAT serial `xxxx-xxxx`, ext4 UUID; hex and '-') of the one paired drive, one line. In the
/// data partition's root-only wireless state directory (oneauto-dirs binds it here): only root writes it, oneauto
/// cannot rename or replace it. A tmpfs directory when the data partition is unusable: pairing then lasts until power-off.
pub const DASHCAM_PAIRED: &str = "/run/oneauto-wireless/state/dashcam-drive";
/// Root's note of the labelled drive that is plugged in and not paired, one line `<dev> <FAT|ext4> <id> <bytes>`, which the
/// Dashcam page reads (oneauto_dashcam::store::CANDIDATE is the same path) to offer "Use this drive".
pub const DASHCAM_CANDIDATE: &str = "/run/oneauto-late/dashcam-candidate";
/// The folder on it that holds the clips, made owned by oneauto.
pub const DASHCAM_DIR: &str = "OneAutoCam";
/// oneauto's fixed uid (users.table; its gid is `ONEAUTO_GID`).
pub const ONEAUTO_UID: u32 = 1001;

/// (fstype, data) for the dashcam's drive, read-write. FAT is owned by oneauto and flushed early (`flush`); ext4 replays
/// its journal (a drive cut from power in a car needs it; the label says it is the owner's own) and commits every
/// second. exFAT and NTFS have no journal worth the name here and are not offered.
pub fn dashcam_options(fs: Fs) -> Option<(&'static str, String)> {
    match fs {
        Fs::Vfat => Some(("vfat", format!("uid={ONEAUTO_UID},gid={ONEAUTO_GID},fmask=0117,dmask=0007,utf8,shortname=mixed,flush"))),
        Fs::Ext4 => Some(("ext4", "commit=1,errors=remount-ro".into())),
        _ => None,
    }
}

/// S-H1: the one setting, root's in the squashfs: the filesystems mounted from USB drives, as words (exfat, vfat,
/// ntfs, ext4; `#` starts a comment). The maintainer kept NTFS (an accepted risk: the kernel parses a drive's filesystem as
/// root, from any USB device, docs/dev/buildroot.md), so the image lists all four, as before; FAT and exFAT only is
/// one line. A setting with none of the words reads FAT and exFAT only, never more.
pub const USB_FILESYSTEMS: &str = "/etc/oneauto/usb-filesystems";
const USB_WORDS: [(Fs, &str); 4] = [(Fs::Exfat, "exfat"), (Fs::Vfat, "vfat"), (Fs::Ntfs, "ntfs"), (Fs::Ext4, "ext4")];

/// Whether the setting `conf` lets a USB drive with `fs` be mounted.
pub fn usb_allowed(fs: Fs, conf: &str) -> bool {
    let words: Vec<&str> = conf.lines().flat_map(|l| l.split('#').next().unwrap_or("").split_whitespace()).collect();
    let on = |w: &str| words.contains(&w);
    let any = USB_WORDS.iter().any(|(_, w)| on(w));
    USB_WORDS.iter().any(|&(f, w)| f == fs && if any { on(w) } else { matches!(f, Fs::Exfat | Fs::Vfat) })
}

/// The Media screen's note for a USB drive the setting leaves out.
pub fn usb_note(fs: Fs, conf: &str) -> String {
    let names: Vec<&str> = USB_WORDS.iter().filter(|&&(f, _)| usb_allowed(f, conf)).map(|&(f, _)| f.name()).collect();
    let list = match names.split_last() {
        Some((last, [])) => last.to_string(),
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
        None => String::new(),
    };
    format!("{} drives aren't read here (this image reads {list}). Format it as exFAT.", fs.name())
}

/// The screen's note for a drive OneAuto recognises but doesn't read.
pub fn note_for(fs: Fs) -> Option<&'static str> {
    match fs {
        Fs::Hfsplus => Some("Mac OS Extended isn't supported. Format it as exFAT on your Mac."),
        Fs::Apfs => Some("APFS isn't supported. Format it as exFAT on your Mac."),
        _ => None,
    }
}

/// `^sd[a-z]{1,2}[0-9]{0,2}$` (USB, R147), or `^mmcblk[0-9]p4$`: the card's p4 (mmcblk0 on the Pi,
/// mmcblk1 in QEMU). A USB SSD the unit boots from has its p4 too (`sda4`): that is `valid_dev` as any `sd` name.
pub fn valid_dev(name: &str) -> bool {
    let b = name.as_bytes();
    if let Some(n) = name.strip_prefix("mmcblk") {
        return n.len() == 3 && n.as_bytes()[0].is_ascii_digit() && &n[1..] == "p4";
    }
    let letters = b.iter().skip(2).take_while(|c| c.is_ascii_lowercase()).count();
    let digits = b.len().saturating_sub(2 + letters);
    b.starts_with(b"sd") && (1..=2).contains(&letters) && digits <= 2 && b[2 + letters..].iter().all(u8::is_ascii_digit)
}

/// The boot disk's partition `n` (docs/design/storage.md): the kernel adds a `p` between a disk name that ends in a
/// digit and the number (`mmcblk0p4`), and none after letters (`sda4`). `None` for a disk that is not one the image
/// boots from: `mmcblkN`, `sdX` or `sdXX`. (oneauto-update's `disk::part_name` is the same rule.)
pub fn part_name(disk: &str, n: u32) -> Option<String> {
    let mmc = disk.strip_prefix("mmcblk").is_some_and(|d| !d.is_empty() && d.bytes().all(|c| c.is_ascii_digit()));
    let sd = disk.strip_prefix("sd").is_some_and(|d| (1..=2).contains(&d.len()) && d.bytes().all(|c| c.is_ascii_lowercase()));
    (mmc || sd).then(|| if mmc { format!("{disk}p{n}") } else { format!("{disk}{n}") })
}

/// The disk of a block device's sysfs link (`../../devices/.../block/sda/sda6`, or `.../block/mmcblk0/mmcblk0p6`):
/// the name after `block/`, if it is a disk the image boots from.
pub fn disk_of_link(link: &str) -> Option<String> {
    let rest = link.split("/block/").nth(1)?;
    let disk = rest.split('/').next()?;
    part_name(disk, 1).map(|_| disk.to_string())
}

/// Where a USB volume mounts: its id (hex and '-', at most 36) if it has one, else the device name.
pub fn mount_point(id: Option<&str>, dev: &str) -> String {
    match id {
        Some(id)
            if id.len() <= 36
                && id.bytes().any(|c| c.is_ascii_hexdigit())
                && id.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f' | b'-')) =>
        {
            format!("{MEDIA}/usb-{id}")
        }
        _ => format!("{MEDIA}/usb-{dev}"),
    }
}
