#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Tests tools/boot-fast.sh (a boot partition directory and, with mtools, a FAT image file) and that tools/boot-eeprom-prepare.sh
# only prints.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }
bf="$here/boot-fast.sh"

# A card's p1 as post-image.sh leaves it: the one-sector config.txt naming slot a/, the slot's cmdline.txt and Image, and p1's Image.gz.
mkp1() {
  mkdir -p "$1/a"
  { printf '[all]\nos_prefix=a/\nkernel=Image\ndevice_tree=bcm2711-rpi-4-b.dtb\narm_64bit=1\n'; head -c 450 /dev/zero | tr '\0' '\n'; } | head -c 512 >"$1/config.txt"
  echo "root=PARTUUID=0ea0be4b-06 rootfstype=squashfs ro rootwait quiet loglevel=0" >"$1/a/cmdline.txt"
  echo kernel >"$1/a/Image"
  echo gz >"$1/Image.gz"
}

mkp1 "$tmp/p1"
cp -r "$tmp/p1" "$tmp/orig"
"$bf" apply "$tmp/p1" >"$tmp/out"
grep -qx 'kernel=Image.gz' "$tmp/p1/config.txt" || fail "config.txt not switched"
[ "$(wc -c <"$tmp/p1/config.txt")" = 512 ] || fail "the config sector is not 512 bytes"
grep -q 'rcupdate.rcu_expedited=1 rcupdate.rcu_normal_after_boot=1$' "$tmp/p1/a/cmdline.txt" || fail "cmdline lacks the words"
[ "$(wc -l <"$tmp/p1/a/cmdline.txt")" = 1 ] || fail "cmdline.txt is not one line"
[ -f "$tmp/p1/a/Image.gz" ] || fail "the slot has no Image.gz"
# Twice is the same as once.
"$bf" apply "$tmp/p1" >/dev/null
[ "$(grep -o 'rcu_expedited' "$tmp/p1/a/cmdline.txt" | wc -l)" = 1 ] || fail "applied twice repeats a word"
"$bf" revert "$tmp/p1" >/dev/null
cmp "$tmp/p1/config.txt" "$tmp/orig/config.txt" || fail "revert did not restore config.txt byte for byte"
cmp "$tmp/p1/a/cmdline.txt" "$tmp/orig/a/cmdline.txt" || fail "revert did not restore cmdline.txt"
echo "ok directory_apply_revert"

# --async-pcie adds its word, and revert with it takes it away.
"$bf" apply "$tmp/p1" --async-pcie >/dev/null
grep -q 'driver_async_probe=brcm-pcie' "$tmp/p1/a/cmdline.txt" || fail "no async word"
"$bf" revert "$tmp/p1" --async-pcie >/dev/null
cmp "$tmp/p1/a/cmdline.txt" "$tmp/orig/a/cmdline.txt" || fail "revert --async-pcie did not restore cmdline.txt"
echo "ok async_pcie"

# A revert without --async-pcie takes the word away too (the card was applied with it).
"$bf" apply "$tmp/p1" --async-pcie >/dev/null
"$bf" revert "$tmp/p1" >/dev/null
cmp "$tmp/p1/a/cmdline.txt" "$tmp/orig/a/cmdline.txt" || fail "revert left driver_async_probe on the card"
echo "ok revert_without_flag"

# A glob in the command line is kept as written, never expanded against the directory.
mkp1 "$tmp/glob"; echo "root=x * ro quiet" >"$tmp/glob/a/cmdline.txt"; touch "$tmp/glob/zzfile"
(cd "$tmp/glob" && "$bf" apply "$tmp/glob" >/dev/null)
grep -q '^root=x \* ro quiet rcupdate' "$tmp/glob/a/cmdline.txt" || fail "the * was expanded: $(cat "$tmp/glob/a/cmdline.txt")"
echo "ok no_glob"

# A default card has NO Image.gz anywhere (genimage.cfg ships none): the tool makes it from the slot's Image, or takes --gz.
mkp1 "$tmp/def"; rm "$tmp/def/Image.gz"
"$bf" apply "$tmp/def" >/dev/null
gzip -dc "$tmp/def/a/Image.gz" | cmp -s - "$tmp/def/a/Image" || fail "the made Image.gz is not the Image gzipped"
[ ! -e "$tmp/def/a/Image.gz.made" ] || fail "temporary file left"
mkp1 "$tmp/given"; rm "$tmp/given/Image.gz"; echo given-gz >"$tmp/given.gz"
"$bf" apply "$tmp/given" --gz "$tmp/given.gz" >/dev/null
cmp "$tmp/given.gz" "$tmp/given/a/Image.gz" || fail "--gz file not used"
echo "ok default_card_and_gz_option"

# Write order: when the copy of Image.gz fails or there is no room, config.txt and cmdline.txt are untouched (a card with
# kernel=Image.gz and no file would not boot).
mkp1 "$tmp/full"; mkdir "$tmp/fake"
printf '#!/bin/sh\nprintf "Filesystem 1024-blocks Used Available Capacity Mounted\\nx 10 10 0 100%% /\\n"\n' >"$tmp/fake/df"; chmod +x "$tmp/fake/df"
PATH="$tmp/fake:$PATH" "$bf" apply "$tmp/full" 2>"$tmp/err" && fail "applied to a full card"
grep -q 'no room' "$tmp/err" || fail "no message for a full card: $(cat "$tmp/err")"
{ cmp "$tmp/full/config.txt" "$tmp/orig/config.txt" && cmp "$tmp/full/a/cmdline.txt" "$tmp/orig/a/cmdline.txt"; } || fail "a full card was half-edited"
rm "$tmp/fake/df"; printf '#!/bin/sh\nexit 1\n' >"$tmp/fake/cp"; chmod +x "$tmp/fake/cp"
PATH="$tmp/fake:$PATH" "$bf" apply "$tmp/full" 2>"$tmp/err" && fail "applied though the copy failed"
{ cmp "$tmp/full/config.txt" "$tmp/orig/config.txt" && cmp "$tmp/full/a/cmdline.txt" "$tmp/orig/a/cmdline.txt"; } || fail "a failed copy left the card half-edited"
[ ! -e "$tmp/full/a/Image.gz.part" ] || fail "partial file left"
echo "ok write_order_and_full_card"

# Refusals: no Image.gz and no Image, a config with no kernel=Image line, a non-boot directory.
mkp1 "$tmp/bad"; rm "$tmp/bad/Image.gz" "$tmp/bad/a/Image"
"$bf" apply "$tmp/bad" 2>"$tmp/err" && fail "applied with no Image.gz"
grep -q 'no Image.gz' "$tmp/err" || fail "no message for the missing Image.gz"
mkdir "$tmp/empty"
"$bf" apply "$tmp/empty" 2>/dev/null && fail "applied to a directory with no config.txt"
echo "ok refusals"

# The default build files carry none of it.
root="$here/.."
! grep -q 'Image.gz\|rcupdate' "$root/buildroot/board/oneauto/config.txt" "$root/buildroot/board/oneauto/cmdline.txt" || fail "the default boot files carry the fast profile"
echo "ok default_unchanged"

# An image file, when mtools and mkfs.vfat are here.
if command -v mcopy >/dev/null && command -v mkfs.vfat >/dev/null && command -v sfdisk >/dev/null; then
  img="$tmp/card.img"
  truncate -s 40M "$img"
  echo 'start=2048, type=c' | sfdisk -q "$img"
  dd if=/dev/zero of="$tmp/p1.fat" bs=1M count=30 status=none
  mkfs.vfat -F 32 -n BOOT "$tmp/p1.fat" >/dev/null
  mcopy -i "$tmp/p1.fat" "$tmp/orig/config.txt" ::config.txt
  mcopy -i "$tmp/p1.fat" "$tmp/orig/Image.gz" ::Image.gz
  mmd -i "$tmp/p1.fat" ::a
  mcopy -i "$tmp/p1.fat" "$tmp/orig/a/cmdline.txt" ::a/cmdline.txt
  mcopy -i "$tmp/p1.fat" "$tmp/orig/a/Image" ::a/Image
  dd if="$tmp/p1.fat" of="$img" bs=512 seek=2048 conv=notrunc status=none
  "$bf" apply "$img" >/dev/null
  mcopy -i "$img@@$((2048 * 512))" ::config.txt "$tmp/cfg.out"
  grep -qx 'kernel=Image.gz' "$tmp/cfg.out" || fail "image: config.txt not switched"
  [ "$(wc -c <"$tmp/cfg.out")" = 512 ] || fail "image: the config sector changed size"
  mcopy -i "$img@@$((2048 * 512))" ::a/cmdline.txt "$tmp/cmd.out"
  grep -q 'rcu_expedited' "$tmp/cmd.out" || fail "image: cmdline lacks the words"
  mdir -i "$img@@$((2048 * 512))" ::a | grep -qi 'Image.gz\|IMAGE.GZ' || fail "image: slot has no Image.gz"
  "$bf" revert "$img" >/dev/null
  mcopy -i "$img@@$((2048 * 512))" ::config.txt "$tmp/cfg.out"
  cmp "$tmp/cfg.out" "$tmp/orig/config.txt" || fail "image: revert did not restore config.txt"
  echo "ok image_file"
  # A full FAT: the apply is refused before anything is written, and config.txt still says kernel=Image.
  img2="$tmp/full.img"
  cp "$img" "$img2"
  "$bf" revert "$img2" >/dev/null
  head -c 29000000 /dev/zero >"$tmp/filler"
  mcopy -i "$img2@@$((2048 * 512))" "$tmp/filler" ::filler
  mkp1 "$tmp/bigp1"; head -c 3000000 /dev/urandom >"$tmp/big.gz"
  "$bf" apply "$img2" --gz "$tmp/big.gz" 2>"$tmp/err" && fail "image: applied to a full FAT"
  grep -q 'no room' "$tmp/err" || fail "image: no message for the full FAT: $(cat "$tmp/err")"
  mcopy -i "$img2@@$((2048 * 512))" ::config.txt "$tmp/cfg.out"
  cmp "$tmp/cfg.out" "$tmp/orig/config.txt" || fail "image: a full FAT got a changed config.txt"
  echo "ok image_full_fat"
else
  echo "skip image_file (no mtools, mkfs.vfat or sfdisk)"
fi

# The EEPROM script prints and runs nothing: with rpi-eeprom commands that would fail the test first on PATH, it still succeeds.
mkdir "$tmp/bin"
for c in rpi-eeprom-config rpi-eeprom-update vcgencmd flashrom; do printf '#!/bin/sh\necho ran >&2; exit 99\n' >"$tmp/bin/$c"; chmod +x "$tmp/bin/$c"; done
out=$(PATH="$tmp/bin:$PATH" "$here/boot-eeprom-prepare.sh" 2>&1)
case $out in *ran*) fail "boot-eeprom-prepare.sh ran a command" ;; esac
case $out in *"rpi-eeprom-config"*"rpi-eeprom-update"*) ;; *) fail "the EEPROM steps are not printed" ;; esac
echo "ok eeprom_prints_only"
echo "all ok"
