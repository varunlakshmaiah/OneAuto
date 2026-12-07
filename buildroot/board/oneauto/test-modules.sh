#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Tests oneauto-modules (R142, the one late-module loader and late starter) with stand-ins on PATH: modprobe, mount,
# umount, ionice, setpriv and sleep log their arguments (modprobe and ionice also whether module loading is locked or
# modules-ready made yet); sleep makes OneAuto's ui-up after the third poll; setpriv runs its command (the container
# lacks the oneauto user). The script's paths are rewritten to stand-ins: /proc too (uptime, modules_disabled, which the
# loader writes itself), /dev (p1), and /usr/sbin, whose oneauto-storage and oneauto-wireless log how they were started.
# The real loads, the lock and the helpers' runs are checked in QEMU (tools/qemu-smoke.sh). No Buildroot needed.
# shellcheck disable=SC2016,SC2015  # the stubs' $... expand when they run; A && B || fail
set -euo pipefail
cd "$(dirname "$0")/../../.."
board=buildroot/board/oneauto
script=$board/rootfs-overlay/usr/sbin/oneauto-modules
inittab=$board/rootfs-overlay/etc/inittab
list=$board/rootfs-overlay/etc/oneauto/modules
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
t=setup
fail() { echo "FAIL $t: $*" >&2; exit 1; }
[ -x "$script" ] || fail "$script missing or not executable"
grep -q '^#!/bin/sh' "$script" || fail "not a /bin/sh script"
paths='kmsg=/dev/kmsg run=/run dev=/dev etc=/etc proc=/proc data=/var/lib/oneauto list=/etc/oneauto/modules sbin=/usr/sbin wait=0.1 backstop=90'
[ "$(grep -cxF "$paths" "$script")" = 1 ] || fail "the script's paths line is not '$paths'"
# The poll is a read with a timeout on a FIFO; here it calls the sleep stand-in, which makes ui-up appear.
pause='pause() { read -r -t "$1" _ <&3 2>/dev/null; r=$?; if [ $r != 1 ] || [ ! -p "$run/oneauto-modules.wait" ]; then sleep "$1"; fi; }'
[ "$(grep -cxF "$pause" "$script")" = 1 ] || fail "the script's pause is not '$pause'"
# The backstop's sleep never ends here (the sleep stand-in fails on "never"); backstop_locks_the_car makes it fire.
sed -e "s|^$paths\$|kmsg=$tmp/kmsg run=$tmp/run dev=$tmp/dev etc=$tmp/etc proc=$tmp/proc data=$tmp/data list=$list sbin=$tmp/sbin wait=0 backstop=never|" \
  -e 's|^pause() .*|pause() { sleep "$1"; }|' "$script" >"$tmp/script"

mkdir "$tmp/bin" "$tmp/sbin"
locked="\$([ \"\$(cat $tmp/proc/sys/kernel/modules_disabled)\" = 1 ] && echo locked || echo open)"
ready="\$([ -e $tmp/run/oneauto-late/modules-ready ] && echo ready || echo not-ready)"
# modprobe: FAIL_MOD fails that module; HANG_MOD never returns from it.
cat >"$tmp/bin/modprobe" <<EOF
#!/bin/sh
echo "modprobe \$* $locked" >>$tmp/log
[ "\$1" != "\${HANG_MOD:-}" ] || exec /bin/sleep 30
[ "\$1" != "\${FAIL_MOD:-}" ]
EOF
printf '#!/bin/sh\necho "ionice $* %s %s" >>%s/log\n' "$ready" "$locked" "$tmp" >"$tmp/bin/ionice"
printf '#!/bin/sh\necho "oneauto-wireless $* %s %s" >>%s/log\n' "$ready" "$locked" "$tmp" >"$tmp/sbin/oneauto-wireless"
printf '#!/bin/sh\necho "oneauto-power $* %s %s" >>%s/log\n' "$ready" "$locked" "$tmp" >"$tmp/sbin/oneauto-power"
# oneauto-usb, which only the dev image has: boot makes it there.
printf '#!/bin/sh\necho "oneauto-usb $* %s %s" >>%s/log\n' "$ready" "$locked" "$tmp" >"$tmp/usb"
# setpriv --nnp chpst -u oneauto:oneauto CMD...: CMD. With SWAP_FIFO, oneauto swaps ui-up for a FIFO between the
# loader's check and its read.
cat >"$tmp/bin/setpriv" <<EOF
#!/bin/sh
echo "setpriv \$*" >>$tmp/log
shift 4
[ -z "\${SWAP_FIFO:-}" ] || { rm -f $tmp/run/oneauto/ui-up && mkfifo $tmp/run/oneauto/ui-up; }
exec "\$@"
EOF
# mount: p1 is the stand-in directory (FAIL_P1: refused); umount gives the mount point back.
cat >"$tmp/bin/mount" <<EOF
#!/bin/sh
echo "mount \$*" >>$tmp/log
[ -z "\${FAIL_P1:-}" ] || exit 1
rmdir "\$6" && ln -s $tmp/p1 "\$6"
EOF
printf '#!/bin/sh\necho "umount $*" >>%s/log; rm "$1" && mkdir "$1"\n' "$tmp" >"$tmp/bin/umount"
# OneAuto's ui-up ($tmp/go, or a FIFO with UI_UP_FIFO) shows up after the third sleep, never with NO_UI_UP. The
# backstop's "never" fails at once, unlogged; "fire" returns at once.
cat >"$tmp/bin/sleep" <<EOF
#!/bin/sh
case \$1 in never) exit 1 ;; fire) exit 0 ;; esac
echo "sleep \$*" >>$tmp/log
[ -z "\${NO_UI_UP:-}" ] && [ "\$(grep -c ^sleep $tmp/log)" = 3 ] || exit 0
mkdir -p $tmp/run/oneauto
if [ -n "\${UI_UP_FIFO:-}" ]; then mkfifo $tmp/run/oneauto/ui-up; else cp $tmp/go $tmp/run/oneauto/ui-up; fi
EOF
chmod +x "$tmp/bin/"* "$tmp/sbin/"*

# boot GO [dev] [P1 FILE...]: a boot whose ui-up says GO; dev marks the dev image (/etc/oneauto-dev) and has oneauto-usb;
# the files go on p1. The USB-C controller's DT node is "okay" (dtoverlay=dwc2) with DWC2.
boot() {
  rm -rf "${tmp:?}/run" "${tmp:?}/etc" "${tmp:?}/proc" "${tmp:?}/dev" "${tmp:?}/p1" "$tmp/log" "$tmp/kmsg" "$tmp/sbin/oneauto-usb"
  mkdir -p "$tmp/run" "$tmp/etc" "$tmp/proc/sys/kernel" "$tmp/proc/device-tree/soc/usb@7e980000" "$tmp/dev" "$tmp/p1" && : >"$tmp/log" && : >"$tmp/kmsg"
  echo '12.34 40.00' >"$tmp/proc/uptime" && echo 0 >"$tmp/proc/sys/kernel/modules_disabled" && : >"$tmp/dev/mmcblk0p1"
  if [ -n "${DWC2:-}" ]; then printf 'okay\0'; else printf 'disabled\0'; fi >"$tmp/proc/device-tree/soc/usb@7e980000/status"
  printf '%s\n' "$1" >"$tmp/go"
  [ "${2:-car}" = car ] || { echo 'OneAuto dev image (R103)' >"$tmp/etc/oneauto-dev" && cp "$tmp/usb" "$tmp/sbin/oneauto-usb" && chmod +x "$tmp/sbin/oneauto-usb"; }
  [ $# -le 2 ] || { shift 2; local f; for f; do echo made-up >"$tmp/p1/$f"; done; }
}
# run: the loader, then up to 5 s for the helpers it starts in the background.
run() {
  PATH="$tmp/bin:$PATH" sh "$tmp/script" >"$tmp/out" 2>&1 || fail "exited non-zero: $(cat "$tmp/out")"
  local i=0; while ! { grep -q '^ionice' "$tmp/log" && grep -q '^oneauto-wireless' "$tmp/log" && grep -q '^oneauto-power' "$tmp/log" && { [ ! -x "$tmp/sbin/oneauto-usb" ] || grep -q '^oneauto-usb' "$tmp/log"; }; } && [ $i -lt 50 ]; do /bin/sleep 0.1; i=$((i + 1)); done
}
# go GO [dev] [P1 FILE...]: boot, then run.
go() { boot "$@"; run; }
mods() { sed -n 's/^modprobe \(.*\) [a-z]*$/\1/p' "$tmp/log" | tr '\n' ' '; }
locked() { [ "$(cat "$tmp/proc/sys/kernel/modules_disabled")" = 1 ]; }
logged() { grep -qx "oneauto-modules: $1 12.34s" "$tmp/kmsg" || fail "no '$1' line: $(cat "$tmp/kmsg")"; }
launched() { [ "$(grep '^oneauto-wireless ' "$tmp/log")" = "oneauto-wireless $1 ready locked" ] || fail "the launcher: $(grep '^oneauto-wireless' "$tmp/log" || echo none)"; }
radios=$(grep -v '^[#!]' "$list" | tr '\n' ' ')
storage='exfat ntfs3 sd_mod uas usb-storage '
# docs/design/power-clock.md: the clock's and the backlight's, and the OBD-II adapters' USB serial drivers, whatever the
# wireless setting.
power='i2c-bcm2835 rtc-ds1307 pwm-bcm2835 '
obd='usbserial ftdi_sio ch341 cp210x pl2303 cdc-acm '
# drive: the sensor process's buses, after the OBD set.
sensors='i2c-dev wire w1-gpio w1_therm gpio-fan '
# 0.12: the reverse camera's capture, then CAN with the HAT's SPI host.
camera='uvcvideo usbtv em28xx em28xx_v4l saa7115 tuner stk1160 ' can='can can_raw can_dev spi_bcm2835 mcp251x '
late=$storage$power$obd$sensors$camera$can
# R153: local video's HEVC block, last, whatever the wireless setting: after the radios, so a failing HEVC driver
# can't hold them up.
hevc='rpi-hevc-dec '
wifi='cfg80211 brcmutil brcmfmac brcmfmac-cyw bcm2835-mmc '
# The dev Wi-Fi client's brcmfmac has no firmware supplicant (its joins timed out after 10 s); the AP's is M5's load.
fw='brcmfmac feature_disable=0x2000 '
mnt=$tmp/run/oneauto-late/p1

t=modules_loader_waits_for_ui_up_first # G1: nothing before the first frame, and the wait forks nothing
# The first lines that aren't a comment, a variable or a function are the wait's FIFO, then the wait for ui-up.
first=$(grep -vE '^[[:space:]]*(#|$)|^[a-z_]+=[^ ]*( [a-z_]+=[^ ]*)*$|^[a-z_]+\(\) ' "$script" | sed -n 1,2p | tr '\n' '|')
[ "$first" = 'mkfifo -m 0600 "$run/oneauto-modules.wait" 2>/dev/null && exec 3<>"$run/oneauto-modules.wait"|while [ $i -lt 300 ] && [ ! -e "$run/oneauto/ui-up" ]; do pause "$wait"; i=$((i + 1)); done|' ] ||
  fail "the first commands are not the wait for ui-up: $first"
go 'wireless=off country=GB'
[ "$(sed '/^\(modprobe\|setpriv\) /q' "$tmp/log" | grep -c '^sleep ')" = 3 ] || fail "did something before ui-up: $(cat "$tmp/log")"
logged ui-up
# The backstop, the only other thing in the background besides the two helpers, starts after the wait too.
b=$(grep -n 'sleep "$backstop"' "$script" | cut -d: -f1) w=$(grep -n 'pause "$wait"' "$script" | cut -d: -f1)
[ -n "$b" ] && [ "$b" -gt "$w" ] || fail "the backstop starts before the wait for ui-up"
echo "ok $t"

t=spidev_only_for_a_ring_that_is_on # vehicle parts: the default image loads no module for it
go 'wireless=off country=GB'
case " $(mods)" in *" spidev "*) fail "spidev loaded with no parts file: $(mods)" ;; esac
for parts in '0 0 0 0 0 0' '19 26 21 24 0 0' 'junk' '1 2 3 4 11 0'; do
  boot 'wireless=off country=GB'
  mkdir -p "$tmp/data" && echo "$parts" >"$tmp/data/parts"
  run
  case " $(mods)" in *" spidev "*) fail "spidev loaded for '$parts': $(mods)" ;; esac
done
boot 'wireless=off country=GB'
mkdir -p "$tmp/data" && echo '0 0 0 0 1 0' >"$tmp/data/parts"
run
case " $(mods)" in *" spidev "*) ;; *) fail "spidev not loaded for a ring that is on: $(mods)" ;; esac
logged 'ring module loaded'
grep -qxF "setpriv --nnp chpst -u oneauto:oneauto head -c 64 $tmp/data/parts" "$tmp/log" || fail "the parts file was not read as oneauto, 64 bytes"
locked || fail "module loading was left open"
rm -rf "$tmp/data"
echo "ok $t"

t=storage_modules_load_with_wireless_off
go 'wireless=off country=GB'
[ "$(mods)" = "$late$hevc" ] || fail "loaded: $(mods)"
logged 'storage modules loaded'
echo "ok $t"

t=power_modules_whatever_wireless_says # power-clock, then OBD's USB serial: after the storage set, before the radios
for img in car dev; do
  for g in 'wireless=off country=GB' 'wireless=on country=GB' ''; do
    go "$g" "$img"
    m=$(mods)
    [ "${m#"$late"}" != "$m" ] || fail "$img, '$g': not the storage set then the power set: $m"
  done
done
logged 'power and clock modules loaded'
logged 'sensor modules loaded'
echo "ok $t"

t=hevc_module_last_whatever_wireless_says # R153: rpi-hevc-dec by name, car and dev, wireless on or off, after the radios
for img in car dev; do
  for g in 'wireless=off country=GB' 'wireless=on country=GB' ''; do
    go "$g" "$img"
    m=$(mods)
    [ "${m%"$hevc"}" != "$m" ] || fail "$img, '$g': rpi-hevc-dec not last: $m"
  done
done
logged 'HEVC decoder module loaded'
# Its failure is logged, and nothing else changes: the lock, the helpers and the launcher all follow.
boot 'wireless=on country=IN'
FAIL_MOD=rpi-hevc-dec run
logged 'failed: modprobe rpi-hevc-dec'
locked || fail "a failed HEVC load left module loading open"
launched ap
echo "ok $t"

t=filesystems_before_usb_storage # R142: a disk never appears before its filesystem driver
go 'wireless=on country=IN'
m=$(mods)
[ "${m%%"$storage"*}" = '' ] || fail "the storage set is not first, in its order: $m"
echo "ok $t"

t=radio_modules_only_when_wireless_on # R111, R134: the list's own order, after the storage set; the AP's brcmfmac plain
[ "$(mods)" = "$late$radios$hevc" ] || fail "loaded: $(mods)"
logged 'radio modules loaded (wireless=on)'
go 'country=IN wireless=on'
[ "$(mods)" = "$late$radios$hevc" ] || fail "wireless=on not found later in ui-up: $(mods)"
for g in 'wireless=off country=IN' 'wireless=onx country=IN' 'nowireless=on' 'wireless=on wireless=off' ''; do
  go "$g"
  [ "$(mods)" = "$late$hevc" ] || fail "'$g' loaded: $(mods)"
done
[ "${radios#*"$wifi"}" != "$radios" ] || fail "the list's Wi-Fi modules are not '$wifi' in its order: $radios"
echo "ok $t"

t=dev_radio_has_one_owner # R127: wifi.txt keeps it for the client (its brcmfmac without FWSUP), unless oneauto-ap
# The dev image with wireless off: oneauto-wifi's modules, the client's brcmfmac; p1 isn't looked at.
go 'wireless=off country=GB' dev wifi.txt
[ "$(mods)" = "$late${wifi/brcmfmac /$fw}$hevc" ] || fail "dev, wireless off: $(mods)"
! grep -q '^mount ' "$tmp/log" || fail "p1 looked at with wireless off"
logged 'Wi-Fi modules loaded for oneauto-wifi (radio off)'
# wifi.txt and no oneauto-ap: the client's; the launcher is told.
go 'wireless=on country=GB' dev wifi.txt
[ "$(mods)" = "$late${wifi/brcmfmac /$fw}$hevc" ] || fail "dev's client: $(mods)"
grep -qx "mount -t vfat -o ro,nodev,nosuid,noexec,umask=077 $tmp/dev/mmcblk0p1 $mnt" "$tmp/log" || fail "p1's mount: $(grep mount "$tmp/log")"
grep -qx "umount $mnt" "$tmp/log" && [ ! -e "$mnt" ] || fail "p1 left mounted, or its mount point"
[ "$(cat "$tmp/p1/wifi.txt")" = made-up ] || fail "wifi.txt changed"
launched client
logged 'Wi-Fi modules loaded for oneauto-wifi (radio client)'
# oneauto-ap, with wifi.txt or without, and neither file: the AP's, as the car's.
for p1 in 'oneauto-ap wifi.txt' 'oneauto-ap' ''; do
  # shellcheck disable=SC2086  # the files, one word each
  go 'wireless=on country=GB' dev $p1
  [ "$(mods)" = "$late$radios$hevc" ] || fail "dev, p1 '$p1': $(mods)"
  launched ap
done
# p1 unreadable: tried 5 times, the mount point gone; neither owner (the client's modules, as with wireless off).
boot 'wireless=on country=GB' dev wifi.txt
FAIL_P1=1 run
[ "$(grep -c '^mount -t vfat' "$tmp/log")" = 5 ] || fail "p1 tried $(grep -c '^mount -t vfat' "$tmp/log") times"
[ ! -e "$mnt" ] || fail "p1's mount point left"
[ "$(mods)" = "$late${wifi/brcmfmac /$fw}$hevc" ] || fail "p1 unreadable: $(mods)"
launched p1
# The car never looks at p1.
go 'wireless=on country=GB' car wifi.txt
! grep -q '^mount ' "$tmp/log" || fail "the car looked at p1"
launched ap
echo "ok $t"

t=internet_on_loads_wifi_and_firewall # N-1: Wi-Fi internet: the Wi-Fi set (brcmfmac without FWSUP) and the firewall's; no USB adapters yet
nft=$(grep -E '^(nfnetlink|nf_|nft_)' "$list" | tr '\n' ' ')
go 'wireless=off country=GB internet=on'
[ "$(mods)" = "$late${wifi/brcmfmac /$fw}$nft$hevc" ] || fail "car, wireless off: $(mods)"
[ "$(cat "$tmp/run/oneauto-late/radio")" = off ] || fail "radio: $(cat "$tmp/run/oneauto-late/radio")"
[ "$(stat -c %a "$tmp/run/oneauto-late/radio")" = 644 ] || fail "the radio file is not 0644"
# M2 (security review 0.10.0): the boot's switch, for root's oneauto-power, which starts the network helper only with it on.
[ "$(cat "$tmp/run/oneauto-late/internet")" = on ] || fail "internet: $(cat "$tmp/run/oneauto-late/internet")"
[ "$(stat -c %a "$tmp/run/oneauto-late/internet")" = 644 ] || fail "the internet file is not 0644"
go 'wireless=on country=GB internet=on'
[ "$(mods)" = "$late${radios/brcmfmac /$fw}$hevc" ] || fail "car, wireless on: $(mods)"
[ "$(cat "$tmp/run/oneauto-late/radio")" = ap ] || fail "radio: $(cat "$tmp/run/oneauto-late/radio")"
go 'wireless=on country=GB internet=off'
[ "$(mods)" = "$late$radios$hevc" ] || fail "internet off loads nothing new: $(mods)"
[ "$(cat "$tmp/run/oneauto-late/internet")" = off ] || fail "internet off: $(cat "$tmp/run/oneauto-late/internet")"
go 'wireless=off country=GB'
[ "$(mods)" = "$late$hevc" ] || fail "neither: $(mods)"
[ "$(cat "$tmp/run/oneauto-late/internet")" = off ] || fail "no internet= is off: $(cat "$tmp/run/oneauto-late/internet")"
go 'wireless=off country=GB internet=yes'
[ "$(cat "$tmp/run/oneauto-late/internet")" = off ] || fail "anything but on is off"
go 'wireless=off country=GB internet=on' dev
[ "$(mods)" = "$late${wifi/brcmfmac /$fw}$nft$hevc" ] || fail "dev, wireless off: $(mods)"
echo "ok $t"

t=modules_locked_after_last_load # R111, R139: on every boot, both images, whatever ui-up says
for img in car dev; do
  for g in 'wireless=on country=IN' 'wireless=off country=IN' 'wireless=on country=xx' ''; do
    go "$g" "$img"
    ! grep -q '^modprobe .* locked$' "$tmp/log" || fail "$img, '$g': a module asked for after the lock: $(cat "$tmp/log")"
    locked || fail "$img, '$g': module loading left open: $(cat "$tmp/log")"
    logged 'module loading off'
  done
done
NO_UI_UP=1 go 'wireless=on country=IN'
locked || fail "no ui-up: module loading left open"
# A failed load is logged, and the rest and the lock still happen.
boot 'wireless=off country=IN'
FAIL_MOD=sd_mod run
logged 'failed: modprobe sd_mod'
[ "$(mods)" = "$late$hevc" ] && locked || fail "stopped at the failure: $(cat "$tmp/log")"
# Review M3 (M5): the lock is read back. A write that fails (here: a directory at modules_disabled) is logged.
boot 'wireless=off country=IN'
rm "$tmp/proc/sys/kernel/modules_disabled" && mkdir "$tmp/proc/sys/kernel/modules_disabled"
run
logged 'module loading NOT locked ()'
# M5's R144: the lock is the shell's own write, with no fork: the lock's line and the backstop's are the only writes,
# and nothing else names modules_disabled but the read-back. No sysctl, and no other script locks.
[ "$(grep -cxF 'echo 1 >"$proc/sys/kernel/modules_disabled"' "$script")" = 1 ] || fail "the loader does not write the lock itself"
bad=$(grep -vE '^[[:space:]]*#' "$script" | grep 'modules_disabled' |
  grep -vxF -e '[ "$img" = dev ] || { sleep "$backstop" && echo 1 >"$proc/sys/kernel/modules_disabled"; } </dev/null >/dev/null 2>&1 &' \
    -e 'echo 1 >"$proc/sys/kernel/modules_disabled"' -e 'read -r l <"$proc/sys/kernel/modules_disabled"' || true)
[ -z "$bad" ] || fail "the lock goes through another command, or is in more places than the lock and its backstop: $bad"
bad=$(grep -lE '^[^#]*(modules_disabled|modprobe )' $board/rootfs-overlay/usr/sbin/* $board/oneauto-wifi $board/oneauto-usb | grep -v oneauto-modules || true)
[ -z "$bad" ] || fail "another script loads modules or locks: $bad"
echo "ok $t"

t=backstop_locks_the_car # M5's R143: 90 s after the wait, the car is locked whatever the loader is stuck on
sed 's/ backstop=never$/ backstop=fire/' "$tmp/script" >"$tmp/script-fire"
for img in car dev; do
  boot 'wireless=on country=IN' "$img"
  HANG_MOD=exfat PATH="$tmp/bin:$PATH" timeout 3 sh "$tmp/script-fire" >"$tmp/out" 2>&1 </dev/null || true
  case $img in
    car) locked || fail "the backstop did not lock the car: $(cat "$tmp/log")" ;;
    dev) ! locked || fail "the backstop locked dev" ;;
  esac
done
pkill -f "$tmp/script-fire" 2>/dev/null || true
echo "ok $t"

t=ui_up_read_as_oneauto # M5's R143: oneauto's file, opened as oneauto, 64 bytes, within 2 s
go 'wireless=on country=IN'
grep -qx "setpriv --nnp chpst -u oneauto:oneauto head -c 64 $tmp/run/oneauto/ui-up" "$tmp/log" || fail "ui-up: $(grep -E 'head|setpriv' "$tmp/log")"
grep -qF 'go=$(timeout -s KILL 2 setpriv --nnp chpst -u oneauto:oneauto head -c 64 "$u" 2>/dev/null)' "$script" || fail "the read is not bounded"
! grep -E '^[^#]*<"?\$run/oneauto/' "$script" || fail "root opens a file in /run/oneauto"
echo "ok $t"

t=ui_up_never_blocks_the_loader # a FIFO at ui-up, or one swapped in after the check: wireless off, locked, helpers on
boot 'wireless=on country=IN'
UI_UP_FIFO=1 run
! grep -q '^setpriv ' "$tmp/log" || fail "a FIFO ui-up was read"
[ "$(mods)" = "$late$hevc" ] && locked || fail "a FIFO ui-up: $(cat "$tmp/log")"
launched off
boot 'wireless=on country=IN'
s=$SECONDS
SWAP_FIFO=1 run
[ $((SECONDS - s)) -le 6 ] || fail "the read of a swapped-in FIFO took $((SECONDS - s)) s"
[ "$(mods)" = "$late$hevc" ] && locked || fail "a swapped-in FIFO: $(cat "$tmp/log")"
# A link at ui-up, to a file saying wireless=on: not read.
boot 'wireless=on country=IN'
mkdir -p "$tmp/run/oneauto" && ln -s "$tmp/go" "$tmp/run/oneauto/ui-up"
NO_UI_UP=1 run
! grep -q '^setpriv ' "$tmp/log" || fail "a linked ui-up was read"
echo "ok $t"

t=modules_ready_after_lock
go 'wireless=on country=IN'
[ -f "$tmp/run/oneauto-late/modules-ready" ] || fail "no modules-ready"
[ "$(grep -n '^ionice ' "$tmp/log" | cut -d: -f1)" -gt "$(grep -n '^modprobe ' "$tmp/log" | tail -n 1 | cut -d: -f1)" ] || fail "a helper before the last load"
echo "ok $t"

t=late_state_root_owned # R142, the M4b rule: root's state never in /run/oneauto, which oneauto can write
[ "$(stat -c %a "$tmp/run/oneauto-late")" = 755 ] || fail "/run/oneauto-late is $(stat -c %a "$tmp/run/oneauto-late")"
[ "$(cd "$tmp/run/oneauto" && ls -A)" = ui-up ] || fail "wrote into /run/oneauto: $(ls -A "$tmp/run/oneauto")"
# Statically too: /run/oneauto is only tested and read as oneauto, and modules-ready only under oneauto-late.
! grep -E '(>|mkdir|touch|cp|mv|ln)[^|;]*\$run/oneauto/' "$script" || fail "the script writes under /run/oneauto"
grep -qF 'mkdir -m 0755 "$late"' "$script" || fail "/run/oneauto-late is not made 0755"
echo "ok $t"

t=usb_gadget_modules_with_dwc2 # USB drive mode and the dev image's USB-C link: their modules only with dtoverlay=dwc2
gadget='dwc2 libcomposite usb_f_mass_storage '
[ "$(grep -v '^#' $board/modules.dev | tr '\n' ' ')" = '!u_ether !usb_f_ncm ' ] || fail "modules.dev is not dev's gadget set, by name: $(cat $board/modules.dev)"
DWC2=1 go 'wireless=off country=GB' dev
[ "$(mods)" = "$late${wifi/brcmfmac /$fw}${gadget}u_ether usb_f_ncm $hevc" ] || fail "dev with dwc2: $(mods)"
logged 'USB gadget modules loaded (dtoverlay=dwc2)'
[ "$(grep '^oneauto-usb ' "$tmp/log")" = 'oneauto-usb  ready locked' ] || fail "oneauto-usb: $(grep '^oneauto-usb' "$tmp/log" || echo none)"
go 'wireless=off country=GB' dev
[ "$(mods)" = "$late${wifi/brcmfmac /$fw}$hevc" ] || fail "dev without dwc2: $(mods)"
grep -q '^oneauto-usb ' "$tmp/log" || fail "oneauto-usb not started without dwc2 (it says why itself)"
DWC2=1 go 'wireless=on country=GB'
[ "$(mods)" = "$late$radios$gadget$hevc" ] || fail "the car with dwc2 (USB drive mode) loaded: $(mods)"
go 'wireless=on country=GB'
[ "$(mods)" = "$late$radios$hevc" ] || fail "the car loaded: $(mods)"
! grep -q '^oneauto-usb ' "$tmp/log" || fail "the car started oneauto-usb"
echo "ok $t"

t=helpers_started_after_lock # R142, R146: the storage helper at idle I/O priority, the power helper, the launcher
grep -qx "ionice -c3 $tmp/sbin/oneauto-storage internal ready locked" "$tmp/log" || fail "the helper: $(grep ^ionice "$tmp/log")"
grep -qx 'ionice -c3 "$sbin/oneauto-storage" internal &' "$script" || fail "the helper is not started in the background"
grep -qx 'oneauto-power  ready locked' "$tmp/log" || fail "the power helper: $(grep ^oneauto-power "$tmp/log" || echo none)"
grep -qx '"$sbin/oneauto-power" &' "$script" || fail "the power helper is not started in the background"
launched ap
grep -qx '"$sbin/oneauto-wireless" "$radio" &' "$script" || fail "the launcher is not started in the background"
go 'wireless=off country=IN'
launched off
logged 'oneauto-wireless started (radio off)'
echo "ok $t"

t=no_ui_up_goes_on # a OneAuto that never draws: 30 s, then the drives anyway, radios off, locked
NO_UI_UP=1 go 'wireless=on country=IN'
[ "$(grep -c '^sleep 0$' "$tmp/log")" = 300 ] || fail "$(grep -c '^sleep' "$tmp/log") polls, not 300 of 100 ms"
logged 'no ui-up from OneAuto in 30 s; going on'
[ "$(mods)" = "$late$hevc" ] && locked && grep -q '^ionice ' "$tmp/log" || fail "$(cat "$tmp/log")"
launched off
grep -qx 'wait=0.1' <(grep -oE 'wait=[0-9.]+' "$script") || fail "the poll is not 100 ms"
echo "ok $t"

t=storage_modules_in_list_not_loaded_from_it # R134's list is the kernel's modules; "!" ones are loaded by name, or never
for m in exfat ntfs3 scsi_mod scsi_common sd_mod usb-storage uas $power $obd $sensors; do grep -qx "!$m" "$list" || fail "$list lacks !$m"; done
echo "ok $t"

t=inittab_modules_once # R142: once, as root, with no console; after the certificate import's line; the launcher not
[ "$(grep -c '^[^#].*oneauto-modules' "$inittab")" = 1 ] || fail "oneauto-modules is not in $inittab once"
n=$(grep -nx 'null::once:/usr/sbin/oneauto-modules' "$inittab" | cut -d: -f1)
c=$(grep -nx 'null::once:/usr/sbin/oneauto-import-cert' "$inittab" | cut -d: -f1)
r=$(grep -nx 'null::respawn:/usr/bin/oneauto-run' "$inittab" | cut -d: -f1)
[ -n "$n" ] && [ "$n" -gt "$c" ] && [ "$n" -lt "$r" ] || fail "not 'null::once:/usr/sbin/oneauto-modules' between the import and OneAuto"
! grep -qE '^[^#]*:(sysinit|wait|once|respawn):.*oneauto-(wireless|power|usb)' "$inittab" $board/inittab.dev || fail "init starts a helper the loader starts"
echo "ok $t"

t=busybox_has_what_the_loader_runs
for c in CONFIG_IONICE=y CONFIG_BB_SYSCTL=y CONFIG_MODPROBE=y CONFIG_TIMEOUT=y CONFIG_SETPRIV=y CONFIG_CHPST=y CONFIG_MKFIFO=y; do
  grep -qx "$c" $board/busybox.fragment || fail "busybox.fragment lacks $c"
done
echo "ok $t"

t=oneauto_wifi_loads_no_module # R142: one loader; dev's Wi-Fi waits for modules-ready instead
! grep -qE '^[^#]*modprobe' $board/oneauto-wifi || fail "oneauto-wifi still runs modprobe"
grep -qF 'oneauto-late/modules-ready' $board/oneauto-wifi || fail "oneauto-wifi does not wait for modules-ready"
echo "ok $t"
