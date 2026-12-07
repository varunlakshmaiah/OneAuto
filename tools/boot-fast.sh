#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# The opt-in fast-boot profile (docs/design/boot-6s.md section 4), applied to a built card OFFLINE. Never run by a build, never
# part of the default image; nothing here touches the bootloader (tools/boot-eeprom-prepare.sh only prints).
# Usage:
#   tools/boot-fast.sh print [--async-pcie]       # the profile's lines
#   tools/boot-fast.sh apply  P1 [--async-pcie] [--gz FILE]  # P1: the card's boot partition mounted as a directory, or sdcard.img itself
#   tools/boot-fast.sh revert P1 [--async-pcie]   # back to kernel=Image and the command line without the profile's words
# The gzipped kernel comes from --gz FILE (the images dir's Image.gz), else from the slot or p1's top level, else it is made
# with gzip -9 from the slot's Image (a default card carries only the Image). Written in an order that never leaves the card
# unbootable: Image.gz first (checked, space checked before), cmdline.txt next, config.txt last.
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
  local f=$1 op=$2 w line out="" x skip parts; shift 2
  [ "$(wc -l <"$f")" -le 1 ] || die "$f has more than one line"
  line=$(tr -d '\n' <"$f")
  read -ra parts <<<"$line" # split, never globbed
  for x in "${parts[@]}"; do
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

# gz_for DIR SLOT: the path of the gzipped kernel to install (made in DIR's temp area when only the Image exists).
gz_for() {
  local d=$1 slot=$2
  if [ -n "$gz" ]; then [ -f "$gz" ] || die "$gz: no such file"; echo "$gz"
  elif [ -f "$slot/Image.gz" ]; then echo "$slot/Image.gz"
  elif [ -f "$d/Image.gz" ]; then echo "$d/Image.gz"
  elif [ -f "$slot/Image" ]; then gzip -9 -n -c "$slot/Image" >"$slot/Image.gz.made" && echo "$slot/Image.gz.made"
  else die "no Image.gz (--gz FILE, the slot, or p1) and no $slot/Image to make one from"; fi
}

# free_kb DIR: the free space of the filesystem holding DIR, in KiB.
free_kb() { df -Pk "$1" | awk 'NR == 2 { print $4 }'; }

# edit DIR apply|revert: the work on a boot partition directory. In order: Image.gz, cmdline.txt, config.txt.
edit() {
  local d=$1 mode=$2 slot src need
  [ -f "$d/config.txt" ] || die "no $d/config.txt: not a boot partition"
  slot=$(slot_of "$d")
  [ -f "$slot/cmdline.txt" ] || die "no cmdline.txt in the slot $slot"
  if [ "$mode" = apply ]; then
    src=$(gz_for "$d" "$slot")
    if ! cmp -s "$src" "$slot/Image.gz"; then
      need=$(( ($(wc -c <"$src") + 1023) / 1024 ))
      [ "$(free_kb "$slot")" -ge "$need" ] || die "no room in $slot for Image.gz ($need KiB needed)"
      if ! { cp "$src" "$slot/Image.gz.part" && cmp -s "$src" "$slot/Image.gz.part"; }; then
        rm -f "$slot/Image.gz.part"; die "copying Image.gz to $slot failed; the card is as it was"
      fi
      mv "$slot/Image.gz.part" "$slot/Image.gz"
    fi
    rm -f "$slot/Image.gz.made"
    # shellcheck disable=SC2086  # the profile's words
    word_edit "$slot/cmdline.txt" add $words
    kernel_line "$d/config.txt" Image Image.gz # last: only now does the firmware look for the file
  else
    kernel_line "$d/config.txt" Image.gz Image
    # always both of the profile's optional words: a revert without --async-pcie must not leave it
    # shellcheck disable=SC2086
    word_edit "$slot/cmdline.txt" del $words driver_async_probe=brcm-pcie
  fi
  echo "boot-fast: $mode: $(grep -x 'kernel=.*' "$d/config.txt"); $slot/cmdline.txt: $(cat "$slot/cmdline.txt")"
}

[ $# -ge 1 ] || die "usage: boot-fast.sh print | apply P1 [--async-pcie] | revert P1"
cmd=$1; shift
gz=
if [ $# -ge 2 ] && [ "${*: -2:1}" = --gz ]; then
  gz=${*: -1}
  set -- "${@:1:$#-2}"
fi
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
    # Image.gz first (space checked, read back), cmdline.txt, config.txt last: a failure leaves a card that still boots.
    if [ "$cmd" = apply ]; then
      need=$(wc -c <"$slot/Image.gz")
      free=$(mdir -i "$part" :: | awk '/bytes free/ { gsub(/[^0-9]/, "", $(NF-2)); print $(NF-2) }')
      [ "${free:-0}" -ge "$need" ] || die "$1: no room for Image.gz ($need bytes needed, ${free:-0} free)"
      mcopy -o -i "$part" "$slot/Image.gz" "::${rel}Image.gz"
      mcopy -o -i "$part" "::${rel}Image.gz" "$tmp/readback"
      cmp -s "$tmp/readback" "$slot/Image.gz" || die "$1: Image.gz did not read back; cmdline.txt and config.txt left as they were"
    fi
    mcopy -o -i "$part" "$slot/cmdline.txt" "::${rel}cmdline.txt"
    mcopy -o -i "$part" "$tmp/p1/config.txt" ::config.txt
    echo "boot-fast: $cmd: $1 done" ;;
  *) die "unknown command $cmd" ;;
esac
