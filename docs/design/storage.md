# Storage, boot disk and hardware boot options (0.19)

Status: the boot-disk naming, the SSD boot path and the boot-options generator are software complete and tested with
fakes; nothing has run on hardware. USB drive mode, the second screen and the audio-board runtime are designed here and
**not built** (see the end).

## One image, two boot disks

The image has one partition table (p1 boot, p2 extended, p3 root B, p4 media, p5 data, p6 root A) and boots root by
`PARTUUID=0ea0be4b-06` or `-03`, so it runs unchanged from an SD card (`/dev/mmcblk0p5`) or from a USB SSD
(`/dev/sda5`): flash the same image to the SSD. Only device names differ, and the kernel's rule is one rule: a `p` between
a disk name that ends in a digit and the partition number, nothing after letters.

Every place that built a name from `mmcblk` now derives it from **the disk that holds the data partition** (the mount at
`/var/lib/oneauto`), never from "the first block device":

- `oneauto-update/src/disk.rs` (`part_name`, `split_part`, `boot_disk`): the update helper's p1 and root partitions.
- `oneauto-storage` (`part_name`, `card_of`, `disk_of_link`): p4 on the boot disk; hotplug ignores the boot disk (found from
  sysfs's link for `/`) so the SSD's partitions are never mounted as a USB drive under `/run/media/usb-*`.
- Root scripts: the shell function `bootp N` (same text in oneauto-canup, -modules, -power, -logcopy and oneauto-wifi;
  `test-bootdisk.sh` checks they agree). With the data partition mounted on `sdX5` it answers `sdXN` or nothing, never
  another disk; without that mount it answers the card's `mmcblk[0-9]pN` as before. oneauto-import-cert takes `sdX5`.
- `fstab` has a third data line, `/dev/sda5`; mdev, boot-trace and logcopy's log filter know `sdX5`.

Not changed: `tools/dev-push.sh`, `qemu-smoke.sh` and their tests are the SD card's (dev workflow, QEMU); a dev image on an SSD
needs dev-push taught the same rule.

**EEPROM.** The Pi 4 boots USB only when the bootloader's `BOOT_ORDER` lists it. The image sets `BOOT_ORDER=0xf1` (SD only)
in its own EEPROM config and the default image never touches it. `tools/ssd-boot-prepare.sh`
print the `rpi-eeprom-config` steps for `BOOT_ORDER=0xf14` (SD, then USB) without applying anything. Honest limits:
a USB SSD adds boot time (USB enumeration; measure it), and the OTA update writes the root partition through the same
`sdX` names but has never run on one.

## Hardware boot options (display type, I2S audio board, USB-C device mode)

config.txt is one 512-byte sector per slot, rewritten in place (slots.rs), so it cannot be edited as text. `bootopts.rs` is
the one generator: `apply_sector(sector, options)` removes the lines the options own and appends the chosen
`dtoverlay=` lines, refuses a result over one sector, and gives the sector back unchanged for the default. The root update
helper takes a `bootopts` request (FIFO, like `install`), reads OneAuto's `boot-options` file on the data partition (only ids
from the tables count; 256 bytes), and rewrites config.txt's and tryboot.txt's sector; after an install it applies the same to
the trial's sector, so a choice survives an OTA. It refuses while an update is written or on trial. Changes apply at the next
start (overlays are read by the firmware).

Budget: the image's body is 438 bytes of a 512-byte sector. A board replaces the jack's `dtparam=audio=on`, and the KMS
no-op `disable_overscan=1` is dropped when needed; then **any two** of {DSI panel, I2S board, USB-C device mode} fit and all
three do not (said, not truncated). The overlays are shipped commented-out in config.txt (like the other owner options), so
post-image.sh puts their files in the slot. config.txt is also kept under the signed format's 4096-byte limit for that file.

Tables: `DISPLAYS` (official 7-inch Touch Display `vc4-kms-dsi-7inch`, Touch Display 2 7/5 inch `vc4-kms-dsi-ili9881-*`,
Waveshare 7 inch `vc4-kms-dsi-waveshare-panel,7_0_inch`), `BOARDS` (HiFiBerry DAC, DAC+, DAC+ADC, Amp; IQaudIO DAC, DAC+;
JustBoom; Audio Injector; Allo Boss; generic I2S DAC), with each board's ALSA card words and the mixer control to put at 0 dB
(OneAuto's volume is software on the samples; a board's hardware gain on top would clip, pcm512x's Digital reaches +24 dB).
Overlay names are from the public Raspberry Pi firmware README, **unverified against the pinned firmware**: post-image.sh fails
the build if one is missing, which is the check.

## USB drive mode (designed, not built)

The Pi 4's USB-C port is also its power input and the only OTG port. It can be a USB device (`dtoverlay=dwc2,dr_mode=peripheral`,
configfs `mass_storage` on p4), but a laptop's VBUS then feeds the Pi's 5 V rail in parallel with the car supply. Honest wiring:
use it on the bench with the laptop as the only supply, or a data-only cable (VBUS cut). Needs: car kernel gadget options
(`USB_GADGET`, `USB_CONFIGFS`, mass storage; the car kernel has none today and `test-br-config.sh` asserts that), the three
modules in the late-module list, a root helper on a power request byte (`z`, free at the time of writing) that unmounts
`/run/media/internal` (refusing while anything holds it, while recording or while an update writes), exposes p4 read-write, and
on eject or unplug runs a read-only `fsck.exfat -n`, remounts and asks the library to rescan.

## Not done

Second HDMI/DSI output, the Devices-page rows for all of this (the options file has no writer yet), the ALSA card kind and 0 dB
call in `audio/out.rs` (the table and `is_board_card`/`unity_control` are done and tested), USB drive mode.
