#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Bootloader (EEPROM) boot-time experiments for the Pi 4 (docs/design/boot-6s.md section 5). This script ONLY PRINTS the steps: it
# writes no file, flashes nothing and runs no rpi-eeprom command. The owner runs the printed lines by hand, one change at a
# time, and the first one saves the current settings so any step can be undone.
# Usage: tools/boot-eeprom-prepare.sh [measure|candidates|restore]   (default: all three)
set -euo pipefail
what=${1:-all}

measure() {
  cat <<'EOF'
## 1. Measure where the 4.08 s before start4.elf go (a 3.3 V USB-serial adapter on GPIO 14/15, GND shared)
On the Pi (dev image or Pi OS), save what the card carries now, then add the bootloader's UART log:
  sudo rpi-eeprom-config > /root/eeprom-before.conf        # keep a copy off the card too
  sudo rpi-eeprom-config --out /root/pieeprom-uart.bin --config /root/eeprom-uart.conf /lib/firmware/raspberrypi/bootloader-2711/default/pieeprom-*.bin
    # /root/eeprom-uart.conf = eeprom-before.conf plus the line  BOOT_UART=1
  sudo rpi-eeprom-update -d -f /root/pieeprom-uart.bin      # applied at the next reboot (recovery runs once)
  # config.txt: add  uart_2ndstage=1  (start4.elf logs its stages too). Power-cycle with a terminal at 115200 8N1.
  # The log carries a time stamp at each stage: BootROM, SD init, recovery.bin, start4.elf load, config.txt, kernel load.
EOF
}

candidates() {
  cat <<'EOF'
## 2. Settings to try, one at a time (each: edit the conf, rebuild pieeprom, flash, time 8 cold boots with tools/dev-push.sh --ab-config)
The image already carries BOOT_ORDER=0xf1 NET_INSTALL_ENABLED=0 NET_INSTALL_AT_POWER_ON=0 ENABLE_SELF_UPDATE=0 FREEZE_VERSION=1
DISABLE_HDMI=1 (post-image.sh, R83). Left to try, with the expected gain from docs/research/boot-time-levers.md:
  SD_BOOT_MAX_RETRIES=0    est. 0     (the default; set only if rpi-eeprom-config shows another value)
  USB_MSD_PWR_OFF_TIME=0   est. 0     (SD boot never starts xHCI; only try it if the UART log shows a wait)
  BOOT_UART=0              est. 0     (the default; UART logging costs time only when it is on)
  a newer bootloader      unknown    (the 4.08 s is the bootloader's own; read the release notes of each 2711 release, FREEZE_VERSION
                                      is on so the card never updates itself: flash a newer pieeprom by hand, time it, keep or revert)
No key found so far shortens the pre-start4 stage; only the UART log in step 1 can say which part is the SD init and which
the bootloader's wait. Do not touch SDRAM_BANKLOW or the PCIe keys for boot time.
EOF
}

restore() {
  cat <<'EOF'
## 3. Undo
  sudo rpi-eeprom-config --out /root/pieeprom-before.bin --config /root/eeprom-before.conf /lib/firmware/raspberrypi/bootloader-2711/default/pieeprom-*.bin
  sudo rpi-eeprom-update -d -f /root/pieeprom-before.bin
Or write Raspberry Pi Imager's "Bootloader (Pi 4 family) > SD Card Boot" to a spare card and boot it once (docs/dev/buildroot.md
lists the recovery). Nothing is applied by this script; a wrong EEPROM can stop the Pi booting, and a card holding recovery.bin and
pieeprom.upd is the way back.
EOF
}

case $what in
  measure) measure ;;
  candidates) candidates ;;
  restore) restore ;;
  all) measure; echo; candidates; echo; restore ;;
  *) echo "usage: boot-eeprom-prepare.sh [measure|candidates|restore]" >&2; exit 2 ;;
esac
