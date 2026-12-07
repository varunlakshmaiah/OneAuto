#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Buildroot post-image script: $1 = images dir, $2 = "dev" in the dev image (BR2_ROOTFS_POST_SCRIPT_ARGS).
# Writes cmdline.txt (the dev image adds the serial console), slot A's directory and the boot sectors (N-2), and the
# bootloader update, then sdcard.img (genimage.cfg, R72, R116).
set -eu
board=$(dirname "$0")
console=
# 0.19.0: espeak-ng, libcamera, dream and AIS-catcher need libstdc++.so.6 (the speech helper dlopens espeak-ng, so no NEEDED
# entry names it). The 0.18.0 image shipped without it and spoke nothing: a target that has lost it fails the build.
if [ -n "${TARGET_DIR:-}" ] && [ -e "$TARGET_DIR/usr/lib/libespeak-ng.so.1" ] && ! [ -e "$TARGET_DIR/usr/lib/libstdc++.so.6" ]; then
  echo "post-image.sh: the target has espeak-ng and no libstdc++.so.6" >&2
  exit 1
fi
# config.txt from the board on every run: rpi-firmware installs it only when that package is rebuilt, so an edit would
# never reach an existing output (M5 found the car card still turning both radios off).
cp "$board/config.txt" "$1/rpi-firmware/config.txt"
# docs/user/dashcam.md: a build made with ONEAUTO_CSI_OVERLAY=imx219, imx477 or imx708 has that camera sensor's overlay on, so
# its card needs no edit of p1; unset, the camera lines stay owner options (commented out) and nothing about a camera costs boot time.
case "${ONEAUTO_CSI_OVERLAY:-}" in
  "") ;;
  imx219|imx477|imx708) sed -i "s/^#dtoverlay=$ONEAUTO_CSI_OVERLAY\$/dtoverlay=$ONEAUTO_CSI_OVERLAY/" "$1/rpi-firmware/config.txt" ;;
  *) echo "post-image.sh: ONEAUTO_CSI_OVERLAY must be imx219, imx477 or imx708" >&2; exit 1 ;;
esac
# R136: the board's overlay for p1, compiled with the kernel's dtc (Buildroot installs it as host dtc).
"$HOST_DIR/bin/dtc" -@ -q -I dts -O dtb -o "$1/rpi-firmware/overlays/oneauto-mmcnr.dtbo" "$board/oneauto-mmcnr.dtso"
# R127: Bluetooth has the PL011, so dev's console is the mini UART (ttyS0), which needs enable_uart=1, under [all]
# whatever section config.txt ends in; and the USB-C port in device mode, whose overlay p1 then needs too (config-dev.txt).
if [ "${2:-}" = dev ]; then
  console=' console=ttyS0,115200'
  grep -v '^#' "$board/config-dev.txt" >>"$1/rpi-firmware/config.txt"
fi
echo "$(cat "$board/cmdline.txt")$console" >"$1/cmdline.txt"
# OPT IN (docs/design/boot-6s.md section 4), never set in the default build: ONEAUTO_FAST_BOOT=1 boots the gzipped kernel (the firmware
# gunzips it: 0.14 s faster measured, and the slot and the update bundle carry 7 MB, not 16) and expedites RCU until boot ends.
if [ "${ONEAUTO_FAST_BOOT:-0}" = 1 ]; then
  sed -i 's/^kernel=Image$/kernel=Image.gz/' "$1/rpi-firmware/config.txt"
  grep -qx 'kernel=Image.gz' "$1/rpi-firmware/config.txt" || { echo "post-image.sh: no kernel=Image line to make Image.gz" >&2; exit 1; }
  echo "$(cat "$1/cmdline.txt") rcupdate.rcu_expedited=1 rcupdate.rcu_normal_after_boot=1" >"$1/cmdline.txt"
fi
# The firmware reads at most 511 bytes of the command line: a build that outgrows it fails here, not on the card.
[ "$(wc -c <"$1/cmdline.txt")" -le 511 ] || { echo "post-image.sh: cmdline.txt is $(wc -c <"$1/cmdline.txt") bytes; the firmware stops at 511" >&2; exit 1; }
# m4c F2: the same kernel gzipped, beside the raw Image, which config.txt's kernel= keeps booting. kernel=Image.gz
# makes the firmware gunzip it (a smaller SD read against the VPU's gunzip): the maintainer times both (docs/dev/buildroot.md).
gzip -9 -n -c "$1/Image" >"$1/Image.gz"

# N-2 (docs/design/ota-design.md §3): slot A's directory on p1, a/, and the one-sector config.txt and tryboot.txt that name it.
# The slot holds the kernel and DTB config.txt names, overlays/README (the slot's overlays are its own) and every
# overlay config.txt names, commented out or not, as an owner option (docs/design/power-clock.md); and its cmdline.txt.
# tools/release-ota.sh packs this same directory into an update. The firmware pair stays at p1's top level (D2).
cfg=$1/rpi-firmware/config.txt slot=$1/slot
rm -rf "$slot" && mkdir -p "$slot/overlays"
for k in kernel device_tree; do
  f=$(sed -n "s/^$k=//p" "$cfg")
  cp "$1/$f" "$slot/$f" || { echo "post-image.sh: config.txt's $k=$f is not in $1" >&2; exit 1; }
done
: >"$slot/overlays/README"
sed -nE 's/^#?dtoverlay=([^,]+).*/\1/p' "$cfg" | sort -u | while read -r o; do
  cp "$1/rpi-firmware/overlays/$o.dtbo" "$slot/overlays/" || { echo "post-image.sh: no overlay $o.dtbo" >&2; exit 1; }
done
cp "$1/cmdline.txt" "$cfg" "$slot/"
# slots::boot_sector's sector: [all], the slot's os_prefix, the build's lines without comments or blank lines, then
# newlines to 512 bytes. A config that outgrows it fails the build (the updater rewrites exactly one sector).
text=$(printf '[all]\nos_prefix=a/\n'; sed 's/[[:space:]]*$//' "$cfg" | grep -v -e '^$' -e '^#')
n=$(printf '%s\n' "$text" | wc -c)
[ "$n" -le 512 ] || { echo "post-image.sh: config.txt makes a $n-byte boot sector; it must fit 512" >&2; exit 1; }
{ printf '%s\n' "$text"; head -c $((512 - n)) /dev/zero | tr '\0' '\n'; } >"$1/boot-sector.txt"
# genimage.cfg with the slot's files where its marker line is.
gcfg=$1/genimage.cfg
(cd "$slot" && find . -type f | sed 's|^\./||' | sort) | awk -v cfg="$board/genimage.cfg" '
  { files[n++] = $0 }
  END { while ((getline l <cfg) > 0) { if (l ~ /^\t\t# the slot.s files/) { m++; for (i = 0; i < n; i++) printf "\t\tfile a/%s { image = \"slot/%s\" }\n", files[i], files[i] } else print l } exit m != 1 }' >"$gcfg" ||
  { echo "post-image.sh: genimage.cfg has no slot marker line" >&2; exit 1; }

# R83: R59's EEPROM settings, applied by the bootloader on the first boot. The Pi 4's ROM runs recovery.bin, which
# flashes pieeprom.upd (checked against pieeprom.sig), renames itself RECOVERY.000 and reboots. The config is the
# release image's own, less R59's keys, then R59's under [all], as legacy/image/m4-tune.sh merges them; the timestamp and
# the .sig are what rpi-eeprom-update writes (prepareImage, rpi-eeprom-digest -c 2711). DISABLE_HDMI=1 (m4c F1): the
# bootloader never drives HDMI either, so the monitor's first signal is vc4's modeset; a failed boot shows on the LED.
e=$1/rpi-eeprom py=$HOST_DIR/bin/python3
want='BOOT_ORDER=0xf1 NET_INSTALL_ENABLED=0 NET_INSTALL_AT_POWER_ON=0 ENABLE_SELF_UPDATE=0 FREEZE_VERSION=1 DISABLE_HDMI=1'
"$py" "$e/rpi-eeprom-config" --out "$e/default.conf" "$e/pieeprom.bin"
{
  grep -vE '^(BOOT_ORDER|NET_INSTALL_ENABLED|NET_INSTALL_AT_POWER_ON|ENABLE_SELF_UPDATE|FREEZE_VERSION|DISABLE_HDMI)=' "$e/default.conf"
  echo '[all]'
  # shellcheck disable=SC2086  # one line per setting
  printf '%s\n' $want
} >"$e/boot.conf"
# A fixed default, so p1 and sdcard.img are the same on every build: 2026-10-30 00:00 UTC, the pinned image's date
# (package/rpi-eeprom). The bootloader only records it.
ts=${SOURCE_DATE_EPOCH:-1793318400}
"$py" "$e/rpi-eeprom-config" --config "$e/boot.conf" --timestamp "$ts" --out "$e/pieeprom.upd" "$e/pieeprom.bin"
SOURCE_DATE_EPOCH=$ts sh "$e/rpi-eeprom-digest" -c 2711 -i "$e/pieeprom.upd" -o "$e/pieeprom.sig"
"$py" "$e/rpi-eeprom-config" --out "$e/readback.conf" "$e/pieeprom.upd"
for k in $want; do
  grep -qx "$k" "$e/readback.conf" || { echo "post-image.sh: pieeprom.upd lacks $k" >&2; exit 1; }
done

exec support/scripts/genimage.sh -c "$gcfg"
