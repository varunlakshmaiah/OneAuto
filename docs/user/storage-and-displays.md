# Storage, SSD boot, DSI displays and audio boards

Software complete where stated, simulated, untested on hardware. Design and what is missing: `docs/design/storage.md`.

## Booting from a USB SSD (software ready; EEPROM step is yours)

1. Flash the same OneAuto image to the SSD (Raspberry Pi Imager). Nothing in the image changes.
2. The Pi 4 must be told to try USB: set `BOOT_ORDER=0xf14` in its bootloader with `rpi-eeprom-config` from a Pi OS card.
   The OneAuto image never changes the EEPROM; do it once, by hand, and keep the SD card as the fallback (`f14` tries SD first).
3. Boot. The data partition, p1 and the updater find the disk from the data partition's mount, so `sda` works like `mmcblk0`.
   The SSD's partitions are never offered as a USB drive.

## DSI touch displays, I2S audio boards, USB-C device mode

The choices live in `/var/lib/oneauto/boot-options` (`display=ID audio=ID usb=on|off|default`); the update helper writes them into
the boot sector on a `bootopts` request and they apply at the next start. **There is no Settings row for them yet.** Ids are in
`crates/oneauto-update/src/bootopts.rs`. Any two of display, board and USB-C mode fit the boot sector; all three do not.
Touch from a DSI panel is an ordinary input device; calibrate it in Devices > Display and touch.

## Not available yet

USB drive mode (copy maps and music from a laptop), a second screen, and the audio board's output selection and 0 dB mixer call.
Wiring note for the future USB drive mode: the USB-C port is also the power input; use it on the bench, or a data-only cable.
