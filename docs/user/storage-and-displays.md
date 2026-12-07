# Storage, SSD boot, DSI displays and audio boards

Software complete where stated, simulated, untested on hardware. Design and what is missing: `docs/design/storage.md`.

## Booting from a USB SSD (software ready; EEPROM step is yours)

1. Flash the same OneAuto image to the SSD (Raspberry Pi Imager). Nothing in the image changes.
2. The Pi 4 must be told to try USB: set `BOOT_ORDER=0xf14` in its bootloader with `rpi-eeprom-config` from a Pi OS card.
   The OneAuto image never changes the EEPROM; do it once, by hand, and keep the SD card as the fallback (`f14` tries SD first).
3. Boot. The data partition, p1 and the updater find the disk from the data partition's mount, so `sda` works like `mmcblk0`.
   The SSD's partitions are never offered as a USB drive.

## DSI touch displays, I2S audio boards, USB-C device mode

Settings > Vehicle > Devices, last rows of the list: **Hardware options**. It shows where the unit booted from (SD card or USB
drive) and the root slot, and lets you choose a display type, an audio board and the USB-C mode. Each choice is written to
`/var/lib/oneauto/boot-options`, the update helper puts it in the boot sector, and it **takes effect after a restart** (the page
offers Restart now). Any two of the three fit; a third is refused with a note. Choosing USB-C as a USB device means the unit
cannot use USB-C as a host (no drive or adapter there). An audio board becomes the default output when its card is present, and
its own volume control is set to 0 dB (OneAuto's volume is software).

## USB drive mode

Devices > **USB drive mode**. Needs USB-C as a USB device (above, one restart). Then Start: music, video and the map stop, the
partition for maps and music appears as a drive on the computer on the USB-C cable, copy files, then **Eject** on the computer
(or Stop on the unit). The unit checks the disk read-only, takes it back and rescans media and maps by itself. Refused while an
update is being installed or something still holds the media. Wiring: the USB-C port is also the power input; use it on the bench
with the computer as the only supply, or a data-only cable, never in the car with the supply on.

## Second screen

Devices > **Second screen and rotation**: a second HDMI monitor on the Pi's other HDMI port, off by default. Modes: mirror of the
main screen, instrument cluster (Drive gauges), navigation only, media, camera (a note only). Own night, brightness and rotation
(0/90/180/270). Touch is the main screen's only. The main screen cannot be rotated in software (see the design note).

## Not available yet

Camera picture on the second screen; rotating the main screen. Nothing here has run on hardware.
