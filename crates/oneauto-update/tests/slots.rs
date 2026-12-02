// SPDX-License-Identifier: GPL-3.0-or-later
//! Slots, the one-sector config.txt and tryboot.txt, the cmdline, and the slot states read from the card.

use oneauto_update::Error;
use oneauto_update::slots::{Facts, SECTOR, Slot, SlotState, boot_sector, booted, cmdline, sector_slot, slot_config};

const BOARD: &str = include_str!("../../../buildroot/board/oneauto/config.txt");

#[test]
fn the_boards_config_fits_one_sector_with_the_slot_lines() {
    let c = slot_config(BOARD).unwrap();
    assert_eq!((c.kernel.as_str(), c.device_tree.as_str()), ("Image", "bcm2711-rpi-4-b.dtb"));
    let s = boot_sector(Slot::B, &c).unwrap();
    assert_eq!(s.len(), SECTOR);
    let t = std::str::from_utf8(&s).unwrap();
    assert!(t.starts_with("[all]\nos_prefix=b/\narm_64bit=1\n"), "{t}");
    assert!(!t.contains("start_file"), "the firmware pair is shared at p1's top level (D2)");
    assert_eq!(c.overlays, ["vc4-kms-v3d-pi4", "oneauto-mmcnr", "w1-gpio"]);
    assert!(!t.contains('#'), "comments are left out");
    assert!(t.contains("[pi4]\nover_voltage=6\n"));
    let used = t.trim_end_matches('\n').len() + 1;
    println!("config.txt sector: {used} of {SECTOR} bytes used, {} free", SECTOR - used);
    assert_eq!(sector_slot(&s), Some(Slot::B));
    assert_eq!(sector_slot(&boot_sector(Slot::A, &c).unwrap()), Some(Slot::A));
}

#[test]
fn the_slot_config_cannot_move_the_boot_out_of_its_slot() {
    let ok = "kernel=Image.gz\ndevice_tree=bcm2711-rpi-4-b.dtb\n";
    assert!(slot_config(ok).is_ok());
    for line in [
        "os_prefix=b/",
        "start_file=start4x.elf",
        "fixup_file=fixup4x.dat",
        "include extra.txt",
        "cmdline=other.txt",
        "overlay_prefix=o/",
        "start_x=1",
        "start_debug=1",
        "initramfs pad.bin followkernel",
        "kernel=/Image",
        "dtoverlay=../x",
        &format!("dtparam={}", "x".repeat(98)),
    ] {
        assert!(slot_config(&format!("{ok}{line}\n")).is_err(), "{line:?} accepted");
    }
    assert!(slot_config("device_tree=bcm2711-rpi-4-b.dtb\n").is_err(), "no kernel=");
    assert!(slot_config("kernel=Image\n").is_err(), "no device_tree=");
    assert!(slot_config("kernel=Image\ndevice_tree=x.dtb\n\u{1}\n").is_err());
    let big = format!("{ok}{}", "dtparam=spi=on\n".repeat(40));
    assert_eq!(boot_sector(Slot::A, &slot_config(&big).unwrap()), Err(Error::Config("config.txt is over one sector")));
}

#[test]
fn a_sector_that_names_no_slot_or_two_is_none() {
    assert_eq!(sector_slot(&[b'\n'; SECTOR]), None);
    assert_eq!(sector_slot(b"os_prefix=c/\n"), None);
    assert_eq!(sector_slot(b"os_prefix=a/\nos_prefix=b/\n"), None);
    assert_eq!(sector_slot(&[0xff; SECTOR]), None);
}

#[test]
fn cmdline_puts_the_slots_root_first() {
    assert_eq!(
        cmdline(Slot::A, "rootfstype=squashfs ro rootwait quiet loglevel=0\n").unwrap(),
        "root=PARTUUID=0ea0be4b-06 rootfstype=squashfs ro rootwait quiet loglevel=0\n"
    );
    assert!(cmdline(Slot::B, "quiet").unwrap().starts_with("root=PARTUUID=0ea0be4b-03 "));
    for bad in ["root=/dev/sda1 quiet", "quiet\nmore", &"x".repeat(1025), "quiet\t", ""] {
        assert!(cmdline(Slot::A, bad).is_err(), "{bad:?}");
    }
}

#[test]
fn the_booted_slot_comes_from_root_on_the_cmdline() {
    let c = "coherent_pool=1M 8250.nr_uarts=0 root=PARTUUID=0ea0be4b-03 rootfstype=squashfs ro rootwait quiet\n";
    assert_eq!(booted(c), Some(Slot::B));
    assert_eq!(booted("root=PARTUUID=0ea0be4b-06 ro"), Some(Slot::A));
    // R116: -02 is the extended partition and -05 the data partition now; neither is a slot.
    for other in ["02", "05", "04", "01"] {
        assert_eq!(booted(&format!("root=PARTUUID=0ea0be4b-{other} ro")), None, "{other}");
    }
    assert_eq!(booted("root=/dev/mmcblk0p6"), None);
    assert_eq!(booted(""), None);
}

#[test]
fn slot_states_from_what_the_card_says() {
    use Slot::{A, B};
    use SlotState::{Confirmed, Inactive, Trial};
    let f = |committed, booted, tryboot| Facts { committed, booted, tryboot };
    // A normal boot: A is the default; B may be written.
    let n = f(A, A, false);
    assert_eq!((n.state(A), n.state(B), n.trial(), n.writable()), (Confirmed, Inactive, None, Some(B)));
    // B's trial boot: nothing may be written until it is confirmed or undone.
    let t = f(A, B, true);
    assert_eq!((t.state(A), t.state(B), t.trial(), t.writable()), (Confirmed, Trial, Some(B), None));
    // After the commit B is the default, and A, the old system, is the one to write next.
    let c = f(B, B, true);
    assert_eq!((c.state(A), c.state(B), c.trial(), c.writable()), (Inactive, Confirmed, None, Some(A)));
    // config.txt names a slot that didn't boot, without the flag: something else changed the card. Hands off.
    let odd = f(A, B, false);
    assert_eq!((odd.trial(), odd.writable()), (None, None));
}

#[test]
fn facts_read_from_config_cmdline_and_the_device_tree_flag() {
    let cfg = boot_sector(Slot::A, &slot_config(BOARD).unwrap()).unwrap();
    let cmd = "root=PARTUUID=0ea0be4b-03 ro";
    assert_eq!(Facts::read(&cfg, cmd, &[0, 0, 0, 1]), Ok(Facts { committed: Slot::A, booted: Slot::B, tryboot: true }));
    assert!(!Facts::read(&cfg, cmd, &[0, 0, 0, 0]).unwrap().tryboot);
    // No property: a bootloader from before tryboot (2021-03-18), on which no update is safe.
    assert!(matches!(Facts::read(&cfg, cmd, &[]), Err(Error::Config(w)) if w.contains("too old")));
    assert!(Facts::read(&cfg, cmd, &[0, 0, 0, 2]).is_err());
    assert!(Facts::read(&[b'\n'; SECTOR], cmd, &[0; 4]).is_err());
    assert!(Facts::read(&cfg, "root=/dev/sda", &[0; 4]).is_err());
}
