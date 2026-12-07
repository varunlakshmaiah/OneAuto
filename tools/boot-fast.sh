#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# The opt-in fast-boot profile (docs/design/boot-6s.md section 4), applied to a built card OFFLINE. Never run by a build, never
# part of the default image; nothing here touches the bootloader (tools/boot-eeprom-prepare.sh only prints).
# Usage:
#   tools/boot-fast.sh print [--async-pcie]       # the profile's lines
#   tools/boot-fast.sh apply  P1 [--async-pcie]   # P1: the card's boot partition mounted as a directory, or sdcard.img itself
#   tools/boot-fast.sh revert P1 [--async-pcie]   # back to kernel=Image and the command line without the profile's words
# The profile: the config sector says kernel=Image.gz (the firmware gunzips it: 0.14 s faster measured, docs/dev/boot-times.md)
# and the slot gets p1's Image.gz; the slot's cmdline.txt gains rcupdate.rcu_expedited=1 rcupdate.rcu_normal_after_boot=1
# (est. 0.02-0.1 s). --async-pcie adds driver_async_probe=brcm-pcie (est. 0-0.2 s, untried: time it with
# tools/dev-push.sh --ab-config first). The one-sector config.txt keeps its size (post-image.sh packs it to 512 bytes).
# An image file needs mtools (mcopy). A card flashed from an image built with ONEAUTO_FAST_BOOT=1 already has all of this.
set -euo pipefail
words="rcupdate.rcu_expedited=1 rcupdate.rcu_normal_after_boot=1"
die() { echo "boot-fast: $*" >&2; exit 1; }

# word_edit FILE add|del WORD...: the one-line FILE with the words removed, and added at its end for add.
word_edit() {
  local f=$1 op=$2 w line out="" x skip; shift 2
  [ "$(wc -l <"$f")" -le 1 ] || die "$f has more than one line"
  line=$(tr -d '\n' <"$f")
  for x in $line; do
    skip=
    for w in "$@"; do [ "$x" != "$w" ] || skip=1; done
    [ -n "$skip" ] || out="$out $x"
  done
  [ "$op" = del ] || for w in "$@"; do out="$out $w"; done
  [ ${#out} -le 480 ] || die "$f would be over 480 bytes (the firmware stops at 511)"
  echo "${out# }" >"$f.new" && mv "$f.new" "$f"
}

# kernel_line FILE OLD NEW: the kernel= line changed, the file's size kept (a sector's trailing newlines are its padding).
kernel_line() {
  local f=$1 size text
  grep -qx "kernel=$3" "$f" && return 0 # already done
  grep -qx "kernel=$2" "$f" || die "$f has no kernel=$2 line"
  size=$(wc -c <"$f")
  text=$(sed "s/^kernel=$2\$/kernel=$3/" "$f") # the shell drops the trailing newlines
  [ $((${#text} + 1)) -le "$size" ] || [ "$size" -gt 512 ] || die "$f has no room for kernel=$3 in its $size bytes"
  { printf '%s\n' "$text"; [ "$size" -gt 512 ] || head -c $((size - ${#text} - 1)) /dev/zero | tr '\0' '\n'; } >"$f.new" && mv "$f.new" "$f"
}

# slot_of DIR: the directory holding the slot's cmdline.txt, from config.txt's os_prefix (p1 itself when it has none).
slot_of() {
  local prefix
  prefix=$(sed -n 's/^os_prefix=//p' "$1/config.txt" | head -n 1)
  prefix=${prefix%/}
  echo "$1${prefix:+/$prefix}"
}

# edit DIR apply|revert: the work on a boot partition directory.
edit() {
  local d=$1 mode=$2 slot
  [ -f "$d/config.txt" ] || die "no $d/config.txt: not a boot partition"
  slot=$(slot_of "$d")
  [ -f "$slot/cmdline.txt" ] || die "no cmdline.txt in the slot $slot"
  if [ "$mode" = apply ]; then
    if [ ! -f "$slot/Image.gz" ]; then
      [ -f "$d/Image.gz" ] || die "no Image.gz in $slot or $d: this build has none (post-image.sh makes it)"
      cp "$d/Image.gz" "$slot/Image.gz"
    fi
    kernel_line "$d/config.txt" Image Image.gz
    # shellcheck disable=SC2086  # the profile's words
    word_edit "$slot/cmdline.txt" add $words
  else
    kernel_line "$d/config.txt" Image.gz Image
    # shellcheck disable=SC2086
    word_edit "$slot/cmdline.txt" del $words
  fi
  echo "boot-fast: $mode: $(grep -x 'kernel=.*' "$d/config.txt"); $slot/cmdline.txt: $(cat "$slot/cmdline.txt")"
}

[ $# -ge 1 ] || die "usage: boot-fast.sh print | apply P1 [--async-pcie] | revert P1"
cmd=$1; shift
if [ $# -gt 0 ] && [ "${!#}" = --async-pcie ]; then
  words="$words driver_async_probe=brcm-pcie"
  set -- "${@:1:$#-1}"
fi
case $cmd in
  print)
    echo "config.txt (the slot's sector): kernel=Image.gz   # was kernel=Image; the slot also needs Image.gz"
    echo "cmdline.txt, appended: $words"
    echo "tools/boot-eeprom-prepare.sh prints the bootloader side; nothing here writes it." ;;
  apply | revert)
    [ $# -eq 1 ] || die "usage: boot-fast.sh $cmd P1 [--async-pcie]"
    if [ -d "$1" ]; then edit "$1" "$cmd"; exit 0; fi
    [ -f "$1" ] || die "$1 is neither a directory nor an image file"
    command -v mcopy >/dev/null || die "an image file needs mtools (mcopy)"
    # p1's first sector from the MBR's first partition entry (little-endian LBA at byte 454).
    lba=$(od -An -t u4 -j 454 -N 4 "$1" | tr -d ' ')
    [ "$lba" -gt 0 ] || die "$1 has no MBR partition 1"
    part="$1@@$((lba * 512))"
    tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
    mkdir "$tmp/p1"
    mcopy -s -n -i "$part" :: "$tmp/p1"
    edit "$tmp/p1" "$cmd" >/dev/null
    slot=$(slot_of "$tmp/p1"); rel=${slot#"$tmp/p1"}; rel=${rel#/}; rel=${rel:+$rel/}
    mcopy -o -i "$part" "$tmp/p1/config.txt" ::config.txt
    mcopy -o -i "$part" "$slot/cmdline.txt" "::${rel}cmdline.txt"
    [ "$cmd" = revert ] || mcopy -o -i "$part" "$slot/Image.gz" "::${rel}Image.gz"
    echo "boot-fast: $cmd: $1 done" ;;
  *) die "unknown command $cmd" ;;
esac
