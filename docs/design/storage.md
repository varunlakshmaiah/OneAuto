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

### A new option is tried first, never written to the committed sector

A wrong display overlay (a DSI panel that is not attached) or board can leave a unit with no picture that only editing
the SD card fixes, so the helper never writes a new option into config.txt's sector directly. It writes the options
into tryboot.txt's sector (`bootopts::prepare`), the Hardware options page offers "Restart now to try it" (a `restart`
request: `0 tryboot`), and the boot is an options trial (tryboot flag with the committed slot booted,
`Facts::options_trial`) judged by the update trial's health rule: first frame up, OneAuto healthy (its audio device
opened). Only then `commit_options` copies the sector to config.txt. A display change also needs "Keep" on the screen
within 15 s (the display-mode prompt); no Keep, a dark screen, or a failed health check and the helper puts tryboot.txt
back to config.txt's, remembers the options as failed (`update-state/bootopts-failed`, not tried again by themselves)
and restarts into the committed sector; the page says why and puts the file back. Root's `/run/oneauto-update/options`
carries the state (`idle|ready|trial`, the committed options `now`, the reason). Requests `keep` and `revert` answer the
prompt. An install carries the options into its own trial sector and fails (not armed) if they do not fit. Options
chosen while the helper is busy are tried when it is idle again (also at start-up). Simulated by power_cut.rs.

## USB drive mode (software complete, simulated)

Kernel: the car now has the gadget core built in and `dwc2` (peripheral only), `libcomposite` and `usb_f_mass_storage` as
modules (test-br-config's old "no gadget" assertion was changed on purpose). Module loading is locked after boot, so they
cannot load "on demand" at runtime: `oneauto-modules` loads them after the first frame **only when config.txt put the port in
device mode** (the USB-C boot option, `dtoverlay=dwc2,dr_mode=peripheral`); a default boot loads none. Hence the restart.

Root action: `oneauto-storage-mode` (started by oneauto-power's request byte `z`, ended by `l`; state in
`/run/oneauto-late/storage-mode`). OneAuto stops the player first (UiAction::Hw StorageStart sends Stop). Root refuses without
device mode or while an update installs/trials, stops the map/music helpers (they restart on use), unmounts p4 (busy: says so),
builds a configfs gadget with p4's block device as one removable read-write LUN, waits for Eject, cable removal, a stop or 10
minutes with nobody, takes the gadget down (unbind; no rmmod, loading is locked), runs `fsck.exfat -n` (read only, never
repairs), and re-mounts through `oneauto-storage internal`; the media and map lists rescan on the mount change they already
watch. Tested with a fake configfs/sysfs tree (test-storage-mode.sh) and test-power.sh; the QEMU smoke harness cannot do it
(no dwc2 controller in the machine model), so it is untested against a real gadget.

## Hardware pages (Devices)

`ui/hardware.rs` + `hardware.rs`: Hardware options (booted from, root slot, display, board, USB-C), USB drive mode with
warnings and a status screen, second screen. Placed on the Devices page (after the device kinds) instead of a new Settings
group so the Settings row tables and indices stay put; deviation from "Settings > Storage".

## Audio board at runtime

`audio/out.rs`: `Kind::Board` (a card `is_board_card` knows, never a USB or HDMI card), first in `auto`, opened on `hw:` with the
usual plughw fallback; on open its mixer control from the table (`unity_control`, board id from boot-options) is set to 0 dB.
The DSP stage and the software volume run on whatever device opened, so they apply to the board unchanged. Not run on a board.

## Second screen

One process, two outputs: the display thread owns the main KMS display; `SecondOutput` (kms.rs) takes another connected
connector, a free CRTC and a free plane on a dup of the same DRM file (same master) and commits synchronously without flip
events, from its own thread (`display/second.rs`) with its own Slint window (`ui/second.slint`, same core and colours; the
globals are per window) at 10 Hz. The display thread feeds it text from the UI's models and, for the mirror, the last frame
(scaled in software; the video plane is not mirrored). Rotation and dim are applied to the pixels. It starts only after the
first frame, when the mode is not Off and sysfs shows a second connected connector; unplugging ends it and it retries every
5 s. Chosen because a second Slint window on its own thread and a plain buffer scan-out costs the main thread nothing and
needs no change to its plane layout. Not done: the camera picture (needs a second video plane or software conversion), hotplug
events (polled), a plane/CRTC check on a real Pi 4 (HVS limits unknown). Tested: connector choice with a fake sysfs, rotate/dim/
mirror maths, headless renders of every view in all five cores.

## Rotating the main screen: not offered

Slint's software renderer could rotate the UI, but the video, camera and cursor planes are placed by the hardware in
screen coordinates and every touch region and the calibration would need mirroring; unverifiable without the panel. A panel
mounted upside down uses its own flip. The second screen is rotated (software, its own picture only).

## Not done

Camera picture on the second screen, main-screen rotation, any run on hardware.
