#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Prints how to make a Pi 4 boot the OneAuto image from a USB SSD (docs/design/storage.md). Applies nothing: it only
# prints. The EEPROM change is yours, run on a Pi OS card, once; the OneAuto image never touches the EEPROM.
cat <<'EOF'
OneAuto from a USB SSD (Pi 4):
 1. Flash the same OneAuto image to the SSD with Raspberry Pi Imager.
 2. On a Raspberry Pi OS card in the Pi, read the bootloader config and change one line:
      sudo rpi-eeprom-config > boot.conf
      # in boot.conf set:   BOOT_ORDER=0xf14      (0x4 = USB, tried after the SD card 0x1; f = repeat)
      sudo rpi-eeprom-config --apply boot.conf    # writes the EEPROM: this is the step this script does NOT do
      sudo reboot
 3. Power off, remove the Pi OS card (or leave the OneAuto card in as the fallback), plug the SSD into a blue USB 3 port, power on.
 4. Check on the dev image:  mount | grep ' /var/lib/oneauto '   -> /dev/sda5
Undo: put BOOT_ORDER=0xf1 back the same way. The SSD needs its own power if it draws more than the Pi's USB port gives.
EOF
