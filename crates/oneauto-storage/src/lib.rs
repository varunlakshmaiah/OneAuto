// SPDX-License-Identifier: GPL-3.0-or-later
//! OneAuto's storage helper (R145): the root-run program that makes, adopts, formats and mounts the
//! card's media partition p4 (R146, at 4300 MiB since R116), and mounts USB drives read-only (R147), except the one drive the owner paired for the dashcam (labelled OneAutoCam, its volume id recorded), read-write. The pure parts (mbr,
//! sniff, plan, policy) are tested to exhaustion; run.rs is the two commands over the Disk and Sys
//! seams, and sys.rs the real system calls.
pub mod mbr;
pub mod plan;
pub mod policy;
pub mod run;
pub mod sniff;
#[cfg(target_os = "linux")]
pub mod sys;

pub use mbr::{DISK_SIGNATURE, Entry, Mbr, MbrError, TABLE};
pub use plan::{ALIGN, AREA, KEPT_DATA, KEPT_EXFAT, MIN_CARD, P4_MIN, P4_START, P4_TAIL, Plan, TYPE_EXFAT, TYPE_PENDING, blank, p4_sectors, pending, plan};
pub use policy::{DASHCAM_CANDIDATE, DASHCAM_DIR, DASHCAM_LABEL, DASHCAM_MOUNT, DASHCAM_PAIRED, INTERNAL, MEDIA, ONEAUTO_GID, ONEAUTO_UID, USB_FILESYSTEMS, dashcam_options, mount_options, mount_point, note_for, usb_allowed, usb_note, valid_dev, part_name, disk_of_link};
pub use run::{Disk, Sys, hotplug, internal};
pub use sniff::{Fs, exfat_adoptable, exfat_signature, label_is, sniff};
