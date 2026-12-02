#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# R103: the dev image's live loop, run on the Mac. Builds OneAuto (or the kernel) in the Buildroot container and puts
# it on a running dev image over SSH as root, with no re-flash (docs/user/install.md §7). A pushed OneAuto lives in
# /run/oneauto-dev, a tmpfs, so a reboot goes back to the image's own. A boot file's old copy goes to the Mac
# (dist/dev-push/p1-backup/), never to p1, and that file is the only one ever written on p1.
# Usage: tools/dev-push.sh PI_IP              build OneAuto, push it, restart it, print its first log lines
#        tools/dev-push.sh PI_IP --restart-only | --revert (drop the pushed OneAuto and scripts) | --logs (follow the log)
#        tools/dev-push.sh PI_IP --kernel | --config-txt FILE | --cmdline FILE [--reboot]   write p1, reboot to apply
#                                                             (--kernel: ONEAUTO_KERNEL_DIR=DIR pushes DIR's Image and
#                                                             Image.gz, built elsewhere, instead of building here)
#        tools/dev-push.sh PI_IP --boot-times                 this boot's pre-kernel, init, OneAuto and first-frame times
#        tools/dev-push.sh PI_IP --ab-config FILE [--boots N] those times over N boots (5) with FILE as config.txt, then
#                                                             the old config.txt back (it applies at the next boot)
#        tools/dev-push.sh PI_IP --script NAME                the repo's copy of one of the image's scripts
#                                                             (buildroot/board/oneauto/dev-scripts) in place of the
#                                                             image's, until a reboot
#        tools/dev-push.sh PI_IP --clean-p1                   remove what older dev-push runs left on p1, by name
#        tools/dev-push.sh PI_IP --image DIR [--boot]         a dev build's root filesystem (DIR is its images/: its
#                                                             rootfs.squashfs) over the running one, read back, then a
#                                                             reboot into it; --boot puts its boot files on p1 too, once
#                                                             the root reads back (B-M4: the old ones until then)
# ONEAUTO_SSH_KEY overrides ~/.ssh/oneauto_dev.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
usage() {
  echo "usage: tools/dev-push.sh PI_IP [--restart-only | --revert | --logs | --kernel | --config-txt FILE | --cmdline FILE] [--reboot]" >&2
  echo "       tools/dev-push.sh PI_IP --boot-times | --ab-config FILE [--boots N] | --script NAME | --clean-p1" >&2
  echo "       tools/dev-push.sh PI_IP --image DIR [--boot]" >&2
  exit 2
}
fail() { echo "dev-push: $*" >&2; exit 1; }

[ $# -ge 1 ] || usage
ip=$1; shift
# Not an option, so ssh never reads it as one; no "/", as it names the Mac's backup directory.
case $ip in '' | -* | */* | *[[:space:]@]*) usage ;; esac
mode=push file='' reboot='' boots='' name='' dir='' boot=''
while [ $# -gt 0 ]; do
  case $1 in
    --image) { [ "$mode" = push ] && [ $# -ge 2 ]; } || usage; mode=image dir=$2; shift ;;
    --boot) boot=1 ;;
    --restart-only | --revert | --logs | --kernel | --boot-times | --clean-p1) [ "$mode" = push ] || usage; mode=${1#--} ;;
    --config-txt | --cmdline | --ab-config) { [ "$mode" = push ] && [ $# -ge 2 ]; } || usage; mode=${1#--} file=$2; shift ;;
    --script) { [ "$mode" = push ] && [ $# -ge 2 ]; } || usage; mode=script name=$2; shift ;;
    --reboot) reboot=1 ;;
    --boots) [ $# -ge 2 ] || usage; boots=$2; shift ;;
    *) usage ;;
  esac
  shift
done
case $mode in kernel | config-txt | cmdline) ;; *) [ -z "$reboot" ] || usage ;; esac
[ "$mode" = image ] || [ -z "$boot" ] || usage
# --kernel with ONEAUTO_KERNEL_DIR: that directory's Image and Image.gz (built on the build server), not a build here.
kdir=${ONEAUTO_KERNEL_DIR:-}
if [ "$mode" = kernel ] && [ -n "$kdir" ]; then
  for f in Image Image.gz; do [ -s "$kdir/$f" ] || fail "no $kdir/$f"; done
fi
case $mode:$boots in ab-config:) boots=5 ;; ab-config:*[!0123456789]* | ab-config:0*) usage ;; ab-config:* | *:) ;; *) usage ;; esac
if [ -n "$file" ]; then
  { [ -f "$file" ] && [ -s "$file" ]; } || fail "$file is not a file with something in it"
  # A bad cmdline.txt means no boot until the card is fixed on the Mac: one line (the firmware reads no more), with root=.
  if [ "$mode" = cmdline ]; then
    [ "$(wc -l <"$file")" -le 1 ] || fail "$file has more than one line; cmdline.txt is one"
    grep -q 'root=' "$file" || fail "$file has no root=, so the kernel would not find the root filesystem"
  fi
fi
# --image: the build's squashfs, and with --boot the boot files genimage put on p1 (its genimage-dev.cfg in DIR, else the
# board's genimage.cfg), less the firmware (start4.elf, fixup4.dat: pinned, and a cut write of them stops every boot) and
# R83's one-time EEPROM files (recovery.bin would flash the bootloader again). cmdline.txt keeps the card's own root=.
# Only those names are written on p1: never wifi.txt, oneauto-debug, oneauto-ap, ONEAUTO-LOG or anything else there.
if [ "$mode" = image ]; then
  [ -d "$dir" ] || fail "$dir is not a directory (a build's images/)"
  sq=$dir/rootfs.squashfs
  [ -s "$sq" ] || fail "no $sq"
  [ "$(head -c 4 "$sq")" = hsqs ] || fail "$sq is not a squashfs"
  bootfiles=()
  if [ -n "$boot" ]; then
    cfg=$dir/genimage-dev.cfg; [ -f "$cfg" ] || cfg=$root/buildroot/board/oneauto/genimage.cfg
    while read -r n f; do
      case $n in start4.elf | fixup4.dat | recovery.bin | pieeprom.upd | pieeprom.sig | cmdline.txt) continue ;; esac
      case $n/$f in *..* | /*) fail "$cfg names $n from $f, outside p1 or $dir" ;; esac
      [ -s "$dir/$f" ] || fail "no $dir/$f (genimage's $n)"
      bootfiles+=("$n" "$dir/$f")
    done < <(sed -nE 's/^[[:space:]]*file ([^ ]+) \{ image = "([^"]+)" \}.*/\1 \2/p' "$cfg")
    [ ${#bootfiles[@]} -gt 0 ] || fail "$cfg names no boot files"
    { [ "$(wc -l <"$dir/cmdline.txt")" -le 1 ] && grep -q 'root=' "$dir/cmdline.txt"; } 2>/dev/null ||
      fail "$dir/cmdline.txt is not one line with root="
  fi
fi
# --script: only a script the image has, by its name in dev-scripts (post-build.sh gives each the hook), from the repo.
if [ "$mode" = script ]; then
  inst='' src=''
  while read -r i s; do [ "${i##*/}" != "$name" ] || { inst=$i src=$root/$s; }; done < <(grep -v '^#' "$root/buildroot/board/oneauto/dev-scripts")
  [ -n "$inst" ] || fail "$name is not one of the image's scripts in buildroot/board/oneauto/dev-scripts"
  [ -f "$src" ] || fail "$src is missing"
fi

# The Pi's host key lives on the data partition (inittab.dev), so accept-new takes it once and then holds it until the card is
# flashed again; a known_hosts of its own keeps the bench Pi out of ~/.ssh/known_hosts.
key=${ONEAUTO_SSH_KEY:-$HOME/.ssh/oneauto_dev}
known=$HOME/.ssh/oneauto_known_hosts
opts=(-i "$key" -o IdentitiesOnly=yes -o BatchMode=yes -o ConnectTimeout=10 -o StrictHostKeyChecking=accept-new
  -o "UserKnownHostsFile=$known")
# shellcheck disable=SC2029  # the commands are meant to expand on the Pi
pi() { ssh "${opts[@]}" "root@$ip" "$@"; }
# pi_retry CMD: pi, again while the connection fails (255, as on a Wi-Fi that drops), up to 6 times 5 s apart, with
# stdin from $retry_in and stdout to $retry_out if set (each try reads and writes them from the start). Only for
# commands safe to run twice.
pi_retry() {
  local i rc
  for i in 1 2 3 4 5 6; do
    rc=0
    if [ -n "${retry_out:-}" ]; then pi "$@" <"${retry_in:-/dev/null}" >"$retry_out" || rc=$?; else pi "$@" <"${retry_in:-/dev/null}" || rc=$?; fi
    [ "$rc" = 255 ] || return "$rc"
    [ "$i" = 6 ] || sleep 5
  done
  return 255
}

# These run on the Pi, as root, in BusyBox sh.
restart='killall -q oneauto || true'
# The kernel-log line saying which binary runs, then OneAuto's log from its last start (it flushes once a second).
# shellcheck disable=SC2016
show='sleep 3; dmesg | grep "oneauto-run: running" | tail -n 1
tail -n 300 /var/lib/oneauto/oneauto.log | awk "/oneauto started/ { n = 0 } { l[n++] = \$0 } END { for (i = 0; i < n && i < 25; i++) print l[i] }"'
# stdin to $d/$name, checked against $size, and renamed into place whole. /run is root's, and so is $d: oneauto can't
# put a binary there.
# shellcheck disable=SC2016
receive='set -e; mkdir -p -m 0755 "$d" "$(dirname "$d/$name")"; cat >"$d/$name.new"
[ "$(wc -c <"$d/$name.new")" -eq "$size" ] || { rm -f "$d/$name.new"; echo "dev-push: $name arrived short" >&2; exit 1; }
chmod 0755 "$d/$name.new" && mv -f "$d/$name.new" "$d/$name"'
# p1, as oneauto-wifi finds it, mounted at $m with $mo (ro or rw), retried as oneauto-logcopy may have it for a moment.
# A mount an interrupted run left goes first. Every exit, a signal too, unmounts it and drops the files staged in $d
# (/run). crc FILE: its POSIX cksum and size, as the Mac's crc() prints them.
# shellcheck disable=SC2016
p1_at='set -eu; m=/run/oneauto-dev/p1 d=/run/oneauto-dev/p1.new p1=
for x in /dev/mmcblk[0-9]p1; do [ -e "$x" ] && { p1=$x; break; }; done
[ -n "$p1" ] || { echo "dev-push: no boot partition" >&2; exit 1; }
mkdir -p -m 0700 "$m"
! mountpoint -q "$m" || umount "$m"
trap "cd /; umount \"\$m\" 2>/dev/null; rm -rf \"\$d\"" EXIT
trap "exit 1" HUP INT TERM PIPE
i=0; until mount -t vfat -o "$mo,nodev,nosuid,noexec,umask=077" "$p1" "$m"; do i=$((i + 1)); [ $i -lt 5 ] || exit 1; sleep 1; done
# N-2: on the OTA layout (docs/design/ota-design.md §3) p1'"'"'s files are the updater'"'"'s: a whole config.txt there would name no slot.
[ "$mo" = ro ] || [ ! -e "$m/tryboot.txt" ] || { echo "dev-push: $p1 has the OTA layout: its boot files are the updater'"'"'s; install a dev bundle with oneauto-update instead (tools/release-ota.sh)" >&2; exit 4; }
crc() { set -- $(cksum <"$1"); echo "$1 $2"; }
'
# p1's $name on stdout, read-only; exit 3 if p1 has none.
# shellcheck disable=SC2016
p1_get='mo=ro; '$p1_at'[ -f "$m/$name" ] || exit 3
cat "$m/$name"'
# $d/$name over p1's $name, in place: the only file it writes there. Only while p1's is still the copy the Mac kept
# ($was: its crc, or none), the staged one is whole ($want), and it fits: in place, FAT frees the old file's clusters,
# then takes the new one's, each with up to a cluster (32 KiB at most) of slack. Run again after a dropped connection,
# it finds the new one there and says so.
# shellcheck disable=SC2016
p1_put='mo=rw; '$p1_at'cur=none; [ ! -f "$m/$name" ] || cur=$(crc "$m/$name")
[ "$cur" != "$want" ] || { echo "dev-push: $name on $p1 already is that file"; exit 0; }
[ "$cur" = "$was" ] || { echo "dev-push: $name on $p1 changed since the Mac saved it; nothing written" >&2; exit 1; }
{ [ -f "$d/$name" ] && [ "$(crc "$d/$name")" = "$want" ]; } || { echo "dev-push: $name did not arrive whole; nothing written" >&2; exit 1; }
new=${want#* } old=0; [ "$cur" = none ] || old=${cur#* }
free=$(df -Pk "$m" | awk "NR == 2 { print \$4 * 1024 }")
[ $((free + old)) -ge $((new + 65536)) ] ||
  { echo "dev-push: $name ($new bytes) does not fit on $p1 ($free bytes free); nothing written. Try --clean-p1" >&2; exit 1; }
cat "$d/$name" >"$m/$name"; sync
[ "$(crc "$m/$name")" = "$want" ] || { echo "dev-push: $name on $p1 does not read back as sent" >&2; exit 1; }
echo "dev-push: wrote $name on $p1"'
# What older dev-push runs left on p1, by name, never a pattern: the .bak and .new copies of the files they wrote. And
# the m5 session's stray .off directory (2026-11-28): a command built in double quotes ran "mv /run/x/ /run/x/.off" with
# p1 at /run/x, and BusyBox mv copied p1 into its own .off until p1 was full. It goes only if each file in it has a
# twin at the same path on p1, so nothing in it is the maintainer's alone. wifi.txt is never named.
leftovers='config.txt.bak cmdline.txt.bak Image.bak Image.gz.bak config.txt.new cmdline.txt.new Image.new Image.gz.new'
# shellcheck disable=SC2016
p1_clean='mo=rw; '$p1_at'for f in $names; do [ ! -f "$m/$f" ] || { rm -f "$m/$f"; echo "dev-push: removed $f"; }; done
if [ -d "$m/.off" ]; then
  odd=$(cd "$m/.off" && find . -type f | while IFS= read -r x; do [ -f "$m/$x" ] || echo "${x#./}"; done)
  if [ -z "$odd" ]; then rm -rf "$m/.off"; echo "dev-push: removed .off, a copy of files that are on p1"
  else echo "dev-push: left .off: it holds files p1 does not have: $(echo "$odd" | head -n 5 | tr "\n" " ")" >&2; left=1; fi
fi
sync; echo "dev-push: $(df -Pk "$m" | awk "NR == 2 { print \$4 }") KiB free on $p1"; [ -z "${left:-}" ] || exit 4'
# The boot-trace marker (inittab.dev: the SoC's 1 MHz ST_CLO and the uptime), /sbin/init's start, and OneAuto's log.
# shellcheck disable=SC2016
marks='dmesg | grep -E "Run /sbin/init|boot-trace: st_clo"
grep -E "oneauto started|first frame on screen" /var/lib/oneauto/oneauto.log 2>/dev/null | tail -n 20'
boot_id='cat /proc/sys/kernel/random/boot_id'
# --image, on the Pi. root_dev: the running root's partition and its size in bytes, from /'s major:minor in mountinfo
# (the field after the "-" is the filesystem) and sysfs; only a squashfs on a partition of the card.
# shellcheck disable=SC2016
root_dev='set -eu; mm=$(awk "{ t = \"\"; for (i = 7; i < NF; i++) if (\$i == \"-\") { t = \$(i + 1); break } } \$5 == \"/\" && t == \"squashfs\" { print \$3 }" /proc/self/mountinfo)
[ -n "$mm" ] || { echo "dev-push: / is not a squashfs" >&2; exit 1; }
dev=$(basename "$(readlink "/sys/dev/block/$mm")")
case $dev in mmcblk[0-9]p[0-9]*) ;; *) echo "dev-push: / is on ${dev:-nothing}, not a partition of the card" >&2; exit 1 ;; esac
echo "$dev $(($(cat "/sys/dev/block/$mm/size") * 512))"'
# stage (with $size): a tmpfs of its own, as big as the squashfs and 16 MiB, with private copies of busybox, its loader
# and libraries. Once the root partition is being written nothing may run from it, so the write, the read-back and the
# reboot run from these. A run after one whose write failed keeps the copies it made before the root was touched.
# shellcheck disable=SC2016
stage='set -eu; d=/run/oneauto-dev/image o="exec,nosuid,nodev,mode=0700,size=$(((size + ${extra:-0}) / 1048576 + 16))m"
mkdir -p -m 0700 "$d"
if mountpoint -q "$d" && [ -x "$d/busybox" ] && [ -e "$d/ld" ]; then
  rm -rf "$d/root.sqfs" "$d/go.sh" "$d/status" "$d/p1" "$d/boot.list"; mount -o "remount,$o" "$d"; exit 0
fi
! mountpoint -q "$d" || umount "$d"
mount -t tmpfs -o "$o" tmpfs "$d"
cp /bin/busybox "$d/busybox"; cp -L /lib/ld-linux-aarch64.so.1 "$d/ld"
for l in /lib/libc.so* /lib/libm.so* /lib/libresolv.so*; do [ ! -e "$l" ] || cp -L "$l" "$d/"; done'
# go DEV SIZE SHA256 (run detached, from the tmpfs): the squashfs onto DEV, synced, the caches dropped, DEV's first SIZE
# bytes read back and hashed; on a match a sysrq reboot (init's shutdown lines would run from the half-replaced root).
# A mismatch writes once more, then gives up and stays up. Its lines go to the tmpfs's status file.
# B-M4: with --boot, $d/boot.list names the boot files staged in $d/p1, each "NAME|WAS|WANT" (crc and size: what p1 had
# when the Mac saved it, or none, and the new one's). Before the root is touched, p1 is mounted and each is checked
# (p1's still the saved one or already the new one, the staged one whole): any doubt and nothing is written. Once the
# root reads back, each goes over p1's in place and is read back, and only then the reboot: the old kernel and device
# tree stay until the new set is whole, and a dropped connection can't stop it halfway.
# shellcheck disable=SC2016
go='d=/run/oneauto-dev/image; B="$d/ld --library-path $d $d/busybox" m=/run/oneauto-dev/p1 p1=
exec >"$d/status" 2>&1
crc() { set -- $($B cksum <"$1"); echo "$1 $2"; }
if [ -s "$d/boot.list" ]; then
  for x in /dev/mmcblk[0-9]p1; do [ -e "$x" ] && { p1=$x; break; }; done
  $B mkdir -p "$m"
  { [ -n "$p1" ] && $B mount -t vfat -o rw,nodev,nosuid,noexec,umask=077 "$p1" "$m"; } || { echo "P1 CHECK FAILED: the boot partition did not mount"; echo FAILED; exit 1; }
  bad=
  [ ! -e "$m/tryboot.txt" ] || { echo "P1 CHECK FAILED: $p1 has the OTA layout: its boot files are the updater'"'"'s; install a dev bundle with oneauto-update instead (tools/release-ota.sh)"; bad=1; }
  while IFS="|" read -r name was want; do
    cur=none; [ ! -f "$m/$name" ] || cur=$(crc "$m/$name")
    [ "$cur" = "$want" ] || [ "$cur" = "$was" ] || { echo "P1 CHECK FAILED: $name on $p1 changed since the Mac saved it"; bad=1; }
    { [ -f "$d/p1/$name" ] && [ "$(crc "$d/p1/$name")" = "$want" ]; } || { echo "P1 CHECK FAILED: $name did not arrive whole"; bad=1; }
  done <"$d/boot.list"
  [ -z "$bad" ] || { $B umount "$m"; echo FAILED; exit 1; }
fi
for try in 1 2; do
  $B dd if="$d/root.sqfs" of="$1" bs=1M conv=fsync 2>/dev/null || { echo "write $try failed"; continue; }
  $B sync; echo 3 >/proc/sys/vm/drop_caches
  got=$($B head -c "$2" "$1" | $B sha256sum | $B cut -d" " -f1)
  if [ "$got" = "$3" ]; then
    echo VERIFIED; $B sync
    if [ -n "$p1" ]; then
      while IFS="|" read -r name was want; do
        [ "$(crc "$m/$name" 2>/dev/null)" != "$want" ] || continue
        if $B cat "$d/p1/$name" >"$m/$name" && $B sync && [ "$(crc "$m/$name")" = "$want" ]; then echo "p1: wrote $name"; else
          echo "P1 WRITE FAILED: $name"; $B umount "$m"; echo FAILED; exit 1
        fi
      done <"$d/boot.list"
      $B umount "$m"
    fi
    echo s >/proc/sysrq-trigger; $B sleep 1; echo u >/proc/sysrq-trigger; $B sleep 1; echo b >/proc/sysrq-trigger
    exit 0
  fi
  echo "write $try read back $got"
done
[ -z "$p1" ] || $B umount "$m"
echo FAILED'

# boot_secs: those lines as "PRE INIT STARTED FRAME" seconds ("-" if missing). PRE is the time before the kernel, ST_CLO
# less the uptime then, as tools/boot-trace.sh works it out; the rest are on the kernel's clock, OneAuto's last start
# and its first frame after it.
boot_secs() {
  awk '
    function f(v) { return v == "" ? "-" : sprintf("%.2f", v) }
    /Run \/sbin\/init/ && match($0, /^\[ *[0-9]+\.[0-9]+\]/) { init = substr($0, 2, RLENGTH - 2) + 0 }
    match($0, /boot-trace: st_clo 0x[0-9a-fA-F]+ uptime [0-9.]+/) {
      split(substr($0, RSTART, RLENGTH), m, " "); h = tolower(substr(m[3], 3)); st = 0
      for (i = 1; i <= length(h); i++) st = st * 16 + index("0123456789abcdef", substr(h, i, 1)) - 1
      pre = st / 1e6 - m[5]; while (pre < 0) pre += 4294.967296   # ST_CLO is 32 bits of microseconds
    }
    match($0, /oneauto started [0-9.]+s/) { started = substr($0, RSTART + 16, RLENGTH - 17) + 0; frame = "" }
    match($0, /first frame on screen [0-9.]+s/) && frame == "" { frame = substr($0, RSTART + 22, RLENGTH - 23) + 0 }
    END { print f(pre), f(init), f(started), f(frame) }'
}
# say: "PRE INIT STARTED FRAME" rows, in words.
say() {
  awk '{ printf "pre-kernel %s s, then /sbin/init %s s, oneauto started %s s, first frame %s s", $1, $2, $3, $4
    if ($1 != "-" && $4 != "-") printf " (power-on to first frame %.2f s)", $1 + $4
    print "" }'
}
# medians: of each column of those rows, leaving out the "-"s.
medians() {
  awk '{ for (c = 1; c <= 4; c++) if ($c != "-") v[c, ++n[c]] = $c + 0 }
    END {
      for (c = 1; c <= 4; c++) {
        k = n[c] + 0
        for (i = 2; i <= k; i++) for (j = i; j > 1 && v[c, j - 1] > v[c, j]; j--) { t = v[c, j]; v[c, j] = v[c, j - 1]; v[c, j - 1] = t }
        m = k == 0 ? "-" : sprintf("%.2f", k % 2 ? v[c, (k + 1) / 2] : (v[c, k / 2] + v[c, k / 2 + 1]) / 2)
        printf "%s%s", m, (c < 4 ? " " : "\n")
      }
    }'
}
# wait_boot OLD_ID: until the Pi answers from a boot other than OLD_ID's (its boot_id), for about 5 minutes.
wait_boot() {
  local i id
  for i in $(seq 60); do
    sleep 5
    id=$(pi "$boot_id" </dev/null 2>/dev/null) || id=
    if [ -n "$id" ] && [ "$id" != "$1" ]; then return 0; fi
    # The old boot still answering 30 s on means the reboot never reached it (its connection dropped): again.
    if [ "$id" = "$1" ] && [ $((i % 6)) = 0 ]; then pi reboot </dev/null || true; fi
  done
  fail "no SSH from a new boot after $((i * 5)) s"
}

# send FILE NAME DIR: FILE to DIR/NAME on the Pi, over the SSH connection (no scp: the Mac's is SFTP, and dropbear
# has no SFTP server). It lands whole or not at all, so a dropped connection sends it again.
send() { retry_in=$1 pi_retry "d=$3 name=$2 size=$(wc -c <"$1" | tr -d ' '); $receive"; }
# sha256 <FILE: its SHA-256, on the Mac (shasum) or Linux (sha256sum).
sha256() { if command -v sha256sum >/dev/null; then sha256sum; else shasum -a 256; fi | cut -d' ' -f1; }
# crc FILE: its POSIX cksum and size, as p1_at's crc prints them on the Pi.
# shellcheck disable=SC2046  # cksum's two words
crc() { set -- $(cksum <"$1"); echo "$1 $2"; }
# fetch NAME: p1's NAME into $bak, on the Mac, before anything is written to p1; was is then its crc, or none if p1 has
# no NAME. Only NAME is read: never wifi.txt or any other file.
fetch() {
  local rc=0
  mkdir -p "$(dirname "$bak/$1")"
  retry_out=$bak/$1.part pi_retry "name=$1; $p1_get" || rc=$?
  case $rc in
    0) mv -f "$bak/$1.part" "$bak/$1"; was=$(crc "$bak/$1") ;;
    3) rm -f "$bak/$1.part"; was=none ;;
    *) rm -f "$bak/$1.part"; fail "could not read $1 from p1 (exit $rc): nothing written" ;;
  esac
}
# put FILE NAME WAS: FILE as p1's NAME, which has crc WAS (or none) now; non-zero if it isn't written.
put() { send "$1" "$2" /run/oneauto-dev/p1.new && pi_retry "name=$2 was='$3' want='$(crc "$1")'; $p1_put"; }
# write_p1 FILE NAME: p1's NAME to the Mac, then FILE in its place.
write_p1() {
  fetch "$2"
  put "$1" "$2" "$was" || fail "$2 was not put on p1 whole (see above); the old one is on the Mac, in $bak"
}
# put_back: --ab-config's old config.txt on p1 again, or how to put it back by hand.
put_back() {
  restore=
  if put "$bak/config.txt" config.txt "$cand"; then echo "dev-push: config.txt is the old one again"; return 0; fi
  echo "dev-push: config.txt on p1 may still be $file. The old one is $bak/config.txt: run tools/dev-push.sh $ip" \
    "--config-txt $bak/config.txt, or copy it onto the card's boot partition on the Mac" >&2
  return 1
}
# Every way out, Ctrl-C too: the old config.txt back once --ab-config has a candidate on p1, no empty backup directory.
restore='' bak=''
on_exit() {
  local rc=$?
  [ -z "$restore" ] || put_back || rc=1
  [ -z "$bak" ] || rmdir "$bak" 2>/dev/null || true
  exit "$rc"
}
trap on_exit EXIT
trap 'exit 130' INT TERM HUP

# A car image has no SSH at all; this keeps the pushes off anything else at that address.
rc=0; pi 'test -e /etc/oneauto-dev' </dev/null || rc=$?
case $rc in
  0) ;;
  255) fail "no SSH to root@$ip with $key. A card flashed again has a new host key: ssh-keygen -f $known -R $ip" ;;
  *) fail "$ip is not a OneAuto dev image (no /etc/oneauto-dev): nothing pushed" ;;
esac
# The old boot files, on the Mac: one directory per run.
case $mode in
  kernel | config-txt | cmdline | ab-config | clean-p1 | image)
    mkdir -p "$root/dist/dev-push/p1-backup"
    bak=$(mktemp -d "$root/dist/dev-push/p1-backup/$ip-$(date +%Y%m%d-%H%M%S)-XXXX")
    ;;
esac

case $mode in
  push)
    "$root/tools/br.sh" app dev
    send "$root/dist/dev-push/oneauto" oneauto /run/oneauto-dev
    pi "$restart; $show" </dev/null
    ;;
  restart-only) pi "$restart; $show" </dev/null ;;
  revert) pi "rm -f /run/oneauto-dev/oneauto; rm -rf /run/oneauto-dev/scripts; $restart; $show" </dev/null ;;
  logs) ssh -t "${opts[@]}" "root@$ip" 'dmesg | tail -n 40; echo; tail -n 40 -f /var/lib/oneauto/oneauto.log' ;;
  kernel | config-txt | cmdline)
    case $mode in
      kernel)
        [ -n "$kdir" ] || { "$root/tools/br.sh" kernel dev; kdir=$root/dist/dev-push; }
        for f in Image Image.gz; do write_p1 "$kdir/$f" "$f"; done
        ;;
      config-txt) write_p1 "$file" config.txt ;;
      cmdline) write_p1 "$file" cmdline.txt ;;
    esac
    [ -z "$(ls -A "$bak")" ] ||
      echo "dev-push: the old ones are on the Mac, in $bak: if the new ones don't boot, copy them onto the card's boot partition"
    if [ -n "$reboot" ]; then
      pi reboot </dev/null || true
      echo "dev-push: rebooting $ip"
    else
      echo "dev-push: reboot to apply (or run again with --reboot)"
    fi
    ;;
  boot-times) pi "$marks" </dev/null | boot_secs | say ;;
  ab-config)
    fetch config.txt
    [ "$was" != none ] || fail "p1 has no config.txt"
    cand=$(crc "$file") restore=1
    put "$file" config.txt "$was" || fail "the candidate config.txt was not written"
    rows=
    for n in $(seq "$boots"); do
      old=$(pi_retry "$boot_id")
      pi reboot </dev/null || true
      wait_boot "$old"
      # SSH comes back once the network is up, long after the first frame; a few more looks if it isn't logged yet.
      for _ in 1 2 3 4 5; do row=$(pi_retry "$marks" | boot_secs); [ "${row##* }" = - ] || break; sleep 2; done
      echo "dev-push: boot $n of $boots: $(say <<<"$row")"
      rows=$rows$row$'\n'
    done
    put_back || exit 1
    echo "dev-push: median of $boots boots with $file: $(printf '%s' "$rows" | medians | say)"
    echo "dev-push: reboot to boot the old config.txt again"
    ;;
  script)
    pi "grep -qF /run/oneauto-dev/scripts/$name $inst" </dev/null ||
      fail "$inst on the Pi has no --script hook (a dev image from before it): flash a newer dev image"
    send "$src" "$name" /run/oneauto-dev/scripts
    echo "dev-push: $inst runs the pushed $name from its next start, until a reboot (--revert drops it)"
    ;;
  clean-p1)
    for f in $leftovers; do
      case $f in *.bak) fetch "$f"; [ "$was" = none ] || echo "dev-push: $f saved on the Mac, in $bak" ;; esac
    done
    rc=0; pi_retry "names='$leftovers'; $p1_clean" || rc=$?
    [ "$rc" = 0 ] || fail "p1 is not all clean (exit $rc)"
    ;;
  image)
    lost="connection lost; nothing was written. The Pi still runs its old system: check the network (its address may have changed) and run again"
    out=$(pi_retry "$root_dev") || { [ $? != 255 ] || fail "$lost"; fail "could not find the running root partition: $out"; }
    read -r rdev rbytes <<<"$out"
    size=$(wc -c <"$sq" | tr -d ' ') want=$(sha256 <"$sq")
    echo "dev-push: / is $rdev ($rbytes B); rootfs.squashfs is $size B"
    [ "$size" -le "$rbytes" ] || fail "rootfs.squashfs is $size B, $((size - rbytes)) B more than $rdev's $rbytes B: nothing" \
      "written. A card flashed before 0.9.0-pre2 has a root partition only as big as its own squashfs: flash a" \
      "0.9.0-pre2 image once, for its 2 GiB slots"
    # seam(updates): the partition written. Today the running root, the one slot anything boots (R116 made both slots,
    # docs/design/updates-design.md §13). Once the tryboot selection lands, this is the INACTIVE slot (the data partition when / is p6, p6
    # when it is the data partition), nothing runs from the tmpfs, and instead of a sysrq reboot the new slot is armed in tryboot.txt.
    target=$rdev
    if [ -n "$boot" ]; then
      names='cmdline.txt' need=0
      for ((i = 0; i < ${#bootfiles[@]}; i += 2)); do
        names="$names ${bootfiles[i]}" need=$((need + $(wc -c <"${bootfiles[i + 1]}") + 32768))
      done
      need=$((need + $(wc -c <"$dir/cmdline.txt") + 32768 + 65536))
      # shellcheck disable=SC2016  # expanded on the Pi
      room='mo=ro; '$p1_at'free=$(df -Pk "$m" | awk "NR == 2 { print \$4 * 1024 }") old=0
for f in $names; do [ ! -f "$m/$f" ] || old=$((old + $(wc -c <"$m/$f"))); done; echo "$free $old"'
      out=$(pi_retry "names='$names'; $room") || { [ $? != 255 ] || fail "$lost"; fail "could not read p1's free space: $out"; }
      read -r free old <<<"$out"
      [ $((free + old)) -ge "$need" ] || fail "p1 has $((free >> 10)) KiB free and $((old >> 10)) KiB in the files these" \
        "replace; the boot files need $((need >> 10)) KiB: nothing written. Try --clean-p1"
    fi
    extra=0
    [ -z "$boot" ] || extra=$need
    rc=0; out=$(pi_retry "size=$size extra=$extra; $stage" 2>&1) || rc=$?
    [ "$rc" != 255 ] || fail "$lost"
    [ "$rc" = 0 ] || fail "could not stage the write on the Pi: $out"
    rc=0; send "$sq" root.sqfs /run/oneauto-dev/image || rc=$?
    [ "$rc" != 255 ] || fail "$lost"
    [ "$rc" = 0 ] || fail "rootfs.squashfs did not reach the Pi whole; nothing was written"
    rc=0; got=$(pi_retry 'sha256sum /run/oneauto-dev/image/root.sqfs' </dev/null) || rc=$?
    [ "$rc" != 255 ] || fail "$lost"
    [ "${got%% *}" = "$want" ] || fail "the upload arrived damaged (sha256 ${got%% *} on the Pi, $want here); nothing was written"
    if [ -n "$boot" ]; then
      # B-M4: each old boot file to the Mac, and the new one staged on the Pi beside the squashfs; go writes them on p1
      # once the root reads back. Nothing here writes p1. The card's own root= is kept: an older card's is another partition.
      fetch cmdline.txt
      [ "$was" != none ] || fail "p1 has no cmdline.txt; nothing was written"
      cardroot=$(tr ' ' '\n' <"$bak/cmdline.txt" | grep -m 1 '^root=') || fail "p1's cmdline.txt has no root=; nothing was written"
      case $cardroot in *[!A-Za-z0-9=/._:-]*) fail "p1's cmdline.txt has an odd $cardroot; nothing was written" ;; esac
      tr -d '\n' <"$dir/cmdline.txt" | sed "s|root=[^ ]*|$cardroot|" >"$bak/.cmdline.new" && echo >>"$bak/.cmdline.new"
      staged=("cmdline.txt" "$bak/.cmdline.new" "${bootfiles[@]}") list=
      for ((i = 0; i < ${#staged[@]}; i += 2)); do
        [ "${staged[i]}" = cmdline.txt ] || fetch "${staged[i]}"
        list="$list${staged[i]}|$was|$(crc "${staged[i + 1]}")"$'\n'
        rc=0; send "${staged[i + 1]}" "${staged[i]}" /run/oneauto-dev/image/p1 || rc=$?
        [ "$rc" != 255 ] || fail "$lost"
        [ "$rc" = 0 ] || fail "${staged[i]} did not reach the Pi whole; nothing was written"
      done
      printf '%s' "$list" >"$bak/.boot.list"
      rc=0; send "$bak/.boot.list" boot.list /run/oneauto-dev/image || rc=$?
      rm -f "$bak/.cmdline.new" "$bak/.boot.list"
      [ "$rc" != 255 ] || fail "$lost"
      [ "$rc" = 0 ] || fail "the boot files' list did not reach the Pi whole; nothing was written"
    fi
    old=$(pi_retry "$boot_id") || fail "$lost"
    # The write runs on the Pi by itself, so a dropped connection can't stop it halfway.
    pi "d=/run/oneauto-dev/image; cat >\"\$d/go.sh\" <<'GO'
$go
GO
\$d/ld --library-path \$d \$d/busybox setsid \$d/ld --library-path \$d \$d/busybox sh \$d/go.sh /dev/$target $size $want </dev/null >/dev/null 2>&1 &" </dev/null ||
      fail "the connection dropped as the write was being started, so it may be running on the Pi. Wait 5 minutes: if" \
        "the Pi comes back on the new system it worked; if it still runs the old one, run again"
    if [ -n "$boot" ]; then
      echo "dev-push: writing $target on the Pi, then the boot files on p1 once it reads back right; then it reboots"
    else
      echo "dev-push: writing $target on the Pi; it reboots once the write reads back right"
    fi
    # Up to 5 minutes for a new boot. The old one answering means the write is still going, or it failed: its status says.
    for i in $(seq 60); do
      sleep 5
      id=$(pi "$boot_id" </dev/null 2>/dev/null) || id=
      [ -z "$id" ] || [ "$id" = "$old" ] || break
      if [ -n "$id" ] && st=$(pi 'cat /run/oneauto-dev/image/status' </dev/null 2>/dev/null) && [ "${st##*$'\n'}" = FAILED ]; then
        case $st in
          *"P1 CHECK FAILED: "*)
            fail "$(sed -n 's/^P1 CHECK FAILED: //p' <<<"$st" | head -n 1); nothing was written. The Pi still runs its old system: run again" ;;
          *"P1 WRITE FAILED: "*)
            fail "the root partition is written and reads back, but $(sed -n 's/^P1 WRITE FAILED: //p' <<<"$st") was not written on p1," \
              "so p1 holds some of the new boot files (the old ones are on the Mac, in $bak). Don't reboot: run again" ;;
        esac
        fail "the root partition did not read back as written, twice ($(tr '\n' ' ' <<<"$st")); the Pi did not reboot." \
          "$target is not a whole system now: run --image again before the Pi reboots, or re-flash the card"
      fi
      [ "$i" != 60 ] || fail "no SSH from a new boot after $((i * 5)) s. If the Pi doesn't come back on a power cycle, its" \
        "root partition is not a whole system: re-flash the card"
    done
    out=$(pi_retry "$root_dev") || fail "the new boot answers, but its root partition could not be read: $out"
    read -r ndev _ <<<"$out"
    rc=0; got=$(pi_retry "head -c $size /dev/$ndev | sha256sum" </dev/null) || rc=$?
    # B-M4: a dropped connection is said as one, not as a root that reads back wrong.
    [ "$rc" != 255 ] || fail "the new boot answers, but the connection dropped before its root partition was read back" \
      "(the write read back right before the reboot): run --image again to check, or ssh in"
    if [ "$ndev" != "$target" ] || [ "${got%% *}" != "$want" ]; then
      fail "the new boot runs from $ndev, which does not read back as rootfs.squashfs (sha256 ${got%% *})"
    fi
    echo "dev-push: the new boot runs rootfs.squashfs: its root partition reads back the same"
    [ -z "$boot" ] || echo "dev-push: the root partition and the boot files are written; the old boot files are on the Mac, in $bak"
    pi 'oneauto --version' </dev/null || true
    ;;
esac
