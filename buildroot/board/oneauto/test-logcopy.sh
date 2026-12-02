#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Tests oneauto-logcopy (the FAT debug log) with stubs: mount puts a stand-in p1 directory at the mount point, chpst
# and setpriv log and run the rest as the caller, dmesg prints a few kernel lines, sleep ends the loop. The script's
# paths are rewritten to stand-ins. Real FAT and the 10 s copies are checked in QEMU (tools/qemu-smoke.sh). No
# Buildroot needed.
# shellcheck disable=SC2016,SC2015,SC2012  # the stubs' $... expand when they run; A && B || fail; ls of known names
set -euo pipefail
cd "$(dirname "$0")/../../.."
script=buildroot/board/oneauto/rootfs-overlay/usr/sbin/oneauto-logcopy
inittab=buildroot/board/oneauto/rootfs-overlay/etc/inittab
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
t=setup
fail() { echo "FAIL $t: $*" >&2; exit 1; }
[ -x "$script" ] || fail "$script missing or not executable"
grep -q '^#!/bin/sh' "$script" || fail "not a /bin/sh script"
paths='kmsg=/dev/kmsg run=/run data=/var/lib/oneauto dev=/dev'
[ "$(grep -cxF "$paths" "$script")" = 1 ] || fail "the script's paths line is not '$paths'"
sed "s|^$paths\$|kmsg=$tmp/kmsg run=$tmp/run data=$tmp/data dev=$tmp/dev|" "$script" >"$tmp/script"

mkdir "$tmp/bin"
cat >"$tmp/bin/mount" <<EOF
#!/bin/sh
echo "mount \$*" >>$tmp/log
[ -z "\${MOUNT_FAILS:-}" ] || { echo "device busy" >&2; exit 1; }
rmdir "\$6" && ln -s $tmp/p1 "\$6"
EOF
printf '#!/bin/sh\necho "umount $*" >>%s/log; rm "$1" && mkdir "$1"\n' "$tmp" >"$tmp/bin/umount"
printf '#!/bin/sh\necho "setpriv $*" >>%s/log; [ "$1" = --nnp ] && shift; exec "$@"\n' "$tmp" >"$tmp/bin/setpriv"
printf '#!/bin/sh\necho "chpst $*" >>%s/log; [ "$1" = -u ] && shift 2; exec "$@"\n' "$tmp" >"$tmp/bin/chpst"
printf '#!/bin/sh\necho sync >>%s/log\n' "$tmp" >"$tmp/bin/sync"
printf '#!/bin/sh\necho "sleep $*" >>%s/log; exit 1\n' "$tmp" >"$tmp/bin/sleep"
printf '#!/bin/sh\nprintf "[    0.90] Run /sbin/init as init process\\n[    1.60] EXT4-fs (mmcblk1p5): mounted filesystem\\n[    2.00] other\\n"\n' >"$tmp/bin/dmesg"
chmod +x "$tmp/bin/"*

# card [BOOT...]: a p1 with numbered ONEAUTO-LOG boot directories, a data partition log, no flag yet.
card() {
  rm -rf "${tmp:?}/p1" "$tmp/data" "$tmp/run" "${tmp:?}/dev" "$tmp/log" "$tmp/kmsg" && mkdir -p "$tmp/p1" "$tmp/data" "$tmp/run" "$tmp/dev"
  : >"$tmp/dev/mmcblk1p1"
  local b; for b; do mkdir -p "$tmp/p1/ONEAUTO-LOG/$b"; done
  printf '[x INFO  oneauto] old\n' >"$tmp/data/oneauto.log.1"
  printf '[x INFO  oneauto] oneauto started 2.90s after boot\n[x DEBUG oneauto::display] detail\n' >"$tmp/data/oneauto.log"
  : >"$tmp/log" && : >"$tmp/kmsg"
}
run() { PATH="$tmp/bin:$PATH" sh "$tmp/script" "$@" >"$tmp/out" 2>&1 || fail "exited non-zero: $(cat "$tmp/out")"; }
mnt=$tmp/run/oneauto-logcopy
has_log() { grep -qxF -- "$1" "$tmp/log" || fail "no '$1' in: $(cat "$tmp/log")"; }

t=check_without_flag_only_looks # the usual boot: one read-only mount, nothing else
card 1
run check
[ "$(cat "$tmp/log")" = "$(printf 'mount -t vfat -o ro,nodev,nosuid,noexec,umask=077 %s %s\numount %s' "$tmp/dev/mmcblk1p1" "$mnt" "$mnt")" ] ||
  fail "did more than mount and unmount: $(cat "$tmp/log")"
[ ! -e "$tmp/run/oneauto-debug" ] || fail "the switch is on without the flag"
[ ! -e "$mnt" ] && [ ! -s "$tmp/kmsg" ] || fail "left a mount point or logged: $(cat "$tmp/kmsg")"
[ "$(ls "$tmp/p1")" = ONEAUTO-LOG ] || fail "p1 changed"
echo "ok $t"

t=check_without_card_or_mount # no p1, or a refused mount: OneAuto starts as usual
card; rm "$tmp/dev/mmcblk1p1"
run check
[ ! -s "$tmp/log" ] || fail "mounted without p1: $(cat "$tmp/log")"
card; : >"$tmp/p1/oneauto-debug"
MOUNT_FAILS=1 run check
[ ! -e "$tmp/run/oneauto-debug" ] && [ ! -e "$mnt" ] || fail "on after a failed mount"
echo "ok $t"

t=check_with_flag_numbers_the_boot # the next boot number after the highest, and the loop starts
card 2 9 10 notes; : >"$tmp/p1/oneauto-debug"
run check
[ "$(cat "$tmp/run/oneauto-debug")" = 11 ] || fail "boot number $(cat "$tmp/run/oneauto-debug"), not 11"
grep -qx "oneauto-logcopy: on: copying the logs to ONEAUTO-LOG/11 on $tmp/dev/mmcblk1p1 every 10 s" "$tmp/kmsg" || fail "logged $(cat "$tmp/kmsg")"
for _ in 1 2 3 4 5 6 7 8 9 10; do grep -q '^sleep 10$' "$tmp/log" && break; /bin/sleep 0.1; done
has_log 'sleep 10'
card; : >"$tmp/p1/oneauto-debug"
run check
[ "$(cat "$tmp/run/oneauto-debug")" = 1 ] || fail "the first boot is not 1"
echo "ok $t"

t=check_format_media_flag # B-H5: the maintainer's oneauto-format-media on p1 leaves root's word in /run for the storage helper
card 1; : >"$tmp/p1/oneauto-format-media"
run check
[ -f "$tmp/run/oneauto-format-media" ] || fail "no /run/oneauto-format-media: $(ls "$tmp/run")"
grep -q "^oneauto-logcopy: oneauto-format-media on $tmp/dev/mmcblk1p1" "$tmp/kmsg" || fail "logged $(cat "$tmp/kmsg")"
[ ! -e "$tmp/run/oneauto-debug" ] || fail "the debug switch is on"
[ "$(LC_ALL=C ls "$tmp/p1" | tr '\n' ' ')" = "ONEAUTO-LOG oneauto-format-media " ] || fail "p1 changed: $(ls "$tmp/p1")"
card 1
run check
[ ! -e "$tmp/run/oneauto-format-media" ] || fail "the word without the file"
echo "ok $t"

t=copy_without_flag_does_nothing # the shutdown line on a boot without the flag
card 1
run copy
[ ! -s "$tmp/log" ] || fail "ran: $(cat "$tmp/log")"
echo "ok $t"

t=copy_writes_the_boot_directory
card 3; echo 4 >"$tmp/run/oneauto-debug"
printf 'gst line\n' >"$tmp/run/oneauto-gst.log"; printf 'last run\n' >"$tmp/run/oneauto-gst.prev.log"
run copy
d=$tmp/p1/ONEAUTO-LOG/4
[ "$(ls "$d" | tr '\n' ' ')" = "boot.txt dmesg.txt gst.log gst.prev.log oneauto.log uptime.txt " ] || fail "$d holds: $(ls "$d")"
[ "$(cat "$d/oneauto.log")" = "$(cat "$tmp/data/oneauto.log.1" "$tmp/data/oneauto.log")" ] || fail "oneauto.log: $(cat "$d/oneauto.log")"
[ "$(cat "$d/gst.log") $(cat "$d/gst.prev.log")" = "gst line last run" ] || fail "the GStreamer logs"
grep -q 'Run /sbin/init' "$d/dmesg.txt" && grep -qE '^[0-9.]+ [0-9.]+$' "$d/uptime.txt" || fail "dmesg.txt or uptime.txt"
[ "$(cat "$d/boot.txt")" = "$(printf '[    0.90] Run /sbin/init as init process\n[    1.60] EXT4-fs (mmcblk1p5): mounted filesystem\n[x INFO  oneauto] oneauto started 2.90s after boot')" ] ||
  fail "boot.txt: $(cat "$d/boot.txt")"
# Root reads the data partition and GStreamer's log only through oneauto; p1 is read-write only for the copy, synced, then unmounted.
[ "$(grep -c '^setpriv --nnp chpst -u oneauto:oneauto ' "$tmp/log")" = 4 ] || fail "not read as oneauto: $(cat "$tmp/log")"
grep -q "^setpriv --nnp chpst -u oneauto:oneauto cat $tmp/data/oneauto.log$" "$tmp/log" || fail "the data partition's log not read as oneauto"
[ "$(grep -E '^(mount|umount|sync)' "$tmp/log")" = "$(printf 'mount -t vfat -o rw,nodev,nosuid,noexec,umask=077 %s %s\nsync\numount %s' "$tmp/dev/mmcblk1p1" "$mnt" "$mnt")" ] ||
  fail "mounts: $(cat "$tmp/log")"
[ -d "$tmp/p1/ONEAUTO-LOG/3" ] || fail "an earlier boot went"
[ ! -e "$tmp/run/oneauto-logcopy.d" ] || fail "the staging directory is left"
# The next copy replaces this boot's files.
printf 'gst line 2\n' >>"$tmp/run/oneauto-gst.log"
run copy
[ "$(tail -n 1 "$d/gst.log")" = "gst line 2" ] || fail "the second copy did not replace gst.log"
echo "ok $t"

t=copy_never_waits_on_a_planted_file # S-M4: a FIFO or a link planted on the data partition neither hangs the copy nor is read
card 1; echo 2 >"$tmp/run/oneauto-debug"
rm "$tmp/data/oneauto.log.1"; mkfifo "$tmp/data/oneauto.log.1"
mkfifo "$tmp/fifo"; mv "$tmp/data/oneauto.log" "$tmp/real.log"; ln -s "$tmp/fifo" "$tmp/data/oneauto.log"
s0=$SECONDS
PATH="$tmp/bin:$PATH" timeout 30 sh "$tmp/script" copy >"$tmp/out" 2>&1 </dev/null || fail "the copy hung or failed: $(cat "$tmp/out")"
[ $((SECONDS - s0)) -lt 10 ] || fail "the copy took $((SECONDS - s0)) s"
[ -f "$tmp/p1/ONEAUTO-LOG/2/oneauto.log" ] && [ ! -s "$tmp/p1/ONEAUTO-LOG/2/oneauto.log" ] || fail "oneauto.log: $(ls -l "$tmp/p1/ONEAUTO-LOG/2")"
! grep -q "cat $tmp/data/oneauto.log" "$tmp/log" || fail "a planted file was read: $(cat "$tmp/log")"
grep -qF 'timeout -s KILL 5 setpriv --nnp chpst -u oneauto:oneauto cat "$f" </dev/null' "$script" || fail "the reads are not bounded"
echo "ok $t"

t=copy_rotates_a_full_gstreamer_log # past 2 MiB: copied whole as gst.1.log, then cut, so tmpfs holds no more
card; echo 1 >"$tmp/run/oneauto-debug"
head -c 3000000 /dev/zero | tr '\0' g >"$tmp/run/oneauto-gst.log"
run copy
d=$tmp/p1/ONEAUTO-LOG/1
[ "$(stat -c %s "$d/gst.1.log")" = $((2048 * 1024)) ] && [ ! -e "$d/gst.log" ] || fail "gst.1.log $(stat -c %s "$d/gst.1.log" 2>&1); $(ls "$d")"
[ ! -s "$tmp/run/oneauto-gst.log" ] || fail "the GStreamer log was not cut"
grep -q "^setpriv --nnp chpst -u oneauto:oneauto sh -c .* sh $tmp/run/oneauto-gst.log$" "$tmp/log" || fail "not cut as oneauto"
# GStreamer writes on at its old offset: the hole before its new lines is not copied.
printf 'after the cut\n' | dd of="$tmp/run/oneauto-gst.log" bs=1 seek=3000000 conv=notrunc status=none
run copy
[ "$(cat "$d/gst.log")" = "after the cut" ] || fail "gst.log after a cut: $(head -c 100 "$d/gst.log" | od -c | head -n 2)"
[ -f "$d/gst.1.log" ] || fail "gst.1.log went"
echo "ok $t"

t=copy_keeps_the_log_under_20mb # the oldest boots go; this boot's never
card 1 2 3; echo 4 >"$tmp/run/oneauto-debug"
for b in 1 2 3; do head -c $((12 * 1024 * 1024)) /dev/zero >"$tmp/p1/ONEAUTO-LOG/$b/big"; done
run copy
[ "$(ls "$tmp/p1/ONEAUTO-LOG" | tr '\n' ' ')" = "3 4 " ] || fail "ONEAUTO-LOG holds: $(ls "$tmp/p1/ONEAUTO-LOG")"
card 1; echo 1 >"$tmp/run/oneauto-debug"
head -c $((24 * 1024 * 1024)) /dev/zero >"$tmp/p1/ONEAUTO-LOG/1/big"
run copy
[ -d "$tmp/p1/ONEAUTO-LOG/1" ] || fail "this boot's directory was deleted"
echo "ok $t"

t=copy_after_a_killed_copy # a mount refused: logged, p1 untouched; a copy killed mid-way is unmounted first
card; echo 1 >"$tmp/run/oneauto-debug"
MOUNT_FAILS=1 run copy
grep -qx "oneauto-logcopy: failed: mounting $tmp/dev/mmcblk1p1: device busy" "$tmp/kmsg" || fail "logged $(cat "$tmp/kmsg")"
[ ! -e "$tmp/p1/ONEAUTO-LOG" ] || fail "wrote p1"
grep -qF '! grep -q " $mnt " /proc/mounts || umount "$mnt"' "$script" || fail "a copy does not unmount a killed one's p1"
echo "ok $t"

t=inittab_checks_before_oneauto_and_copies_at_shutdown
l() { grep -nxF -- "$1" "$inittab" | cut -d: -f1; }
c=$(l '::sysinit:/usr/sbin/oneauto-logcopy check') m=$(l '::sysinit:/bin/mount -a') o=$(l 'null::respawn:/usr/bin/oneauto-run')
[ -n "$c" ] && [ "$m" -lt "$c" ] && [ "$c" -lt "$o" ] || fail "the check is not after mount -a and before OneAuto"
k=$(l '::shutdown:/usr/bin/killall -q oneauto-run oneauto oneauto-logcopy oneauto-wireless bluetoothd hostapd udhcpd dbus-daemon') s=$(l "::shutdown:/bin/sh -c 'timeout -s KILL 60 /usr/sbin/oneauto-logcopy copy </dev/null'")
u=$(l '::shutdown:/bin/umount -a -r')
[ -n "$k" ] && [ -n "$s" ] && [ "$k" -lt "$s" ] && [ "$s" -lt "$u" ] || fail "the shutdown copy is not after the kill and before the unmount"
# killall matches the 15-character process name.
n=${script##*/}
[ ${#n} -le 15 ] || fail "the name is over 15 characters"
echo "ok $t"
