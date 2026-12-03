#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Tests oneauto-import-cert (R84, R84a) with stubs: mount puts a stand-in p1 directory at the mount point, chpst and
# setpriv log and run the rest as the caller, sync can be made to fail. The script's four paths are rewritten to the
# stand-ins. Ownership (oneauto, 1001) and real FAT are checked in QEMU (tools/qemu-smoke.sh dev). No Buildroot needed.
# shellcheck disable=SC2016  # the stubs' $... expand when they run
set -euo pipefail
cd "$(dirname "$0")/../../.."
script=buildroot/board/oneauto/rootfs-overlay/usr/sbin/oneauto-import-cert
inittab=buildroot/board/oneauto/rootfs-overlay/etc/inittab
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
t=setup
fail() { echo "FAIL $t: $*" >&2; exit 1; }
[ -x "$script" ] || fail "$script missing or not executable"
grep -q '^#!/bin/sh' "$script" || fail "not a /bin/sh script"
paths='mounts=/proc/mounts kmsg=/dev/kmsg data=/var/lib/oneauto mnt=/run/oneauto-boot'
[ "$(grep -cxF "$paths" "$script")" = 1 ] || fail "the script's paths line is not '$paths'"
sed "s|^$paths\$|mounts=$tmp/mounts kmsg=$tmp/kmsg data=$tmp/data mnt=$tmp/run/oneauto-boot|" "$script" >"$tmp/script"

mkdir "$tmp/bin" "$tmp/run"
# mount -t vfat -o OPTS DEV DIR: DIR becomes a link to $tmp/p1. mount -o remount,rw DIR: records what the data partition holds then.
cat >"$tmp/bin/mount" <<EOF
#!/bin/sh
echo "mount \$*" >>$tmp/log
case \$2 in
  remount,*) cat $tmp/data/headunit.crt $tmp/data/headunit.key >$tmp/at-remount 2>/dev/null; [ -z "\${RW_FAILS:-}" ] || { echo "read-only fs" >&2; exit 1; } ;;
  *) rmdir "\$6" && ln -s $tmp/p1 "\$6" ;;
esac
EOF
printf '#!/bin/sh\necho "umount $*" >>%s/log; rm "$1" && mkdir "$1"\n' "$tmp" >"$tmp/bin/umount"
printf '#!/bin/sh\necho "setpriv $*" >>%s/log; [ "$1" = --nnp ] && shift; exec "$@"\n' "$tmp" >"$tmp/bin/setpriv"
printf '#!/bin/sh\necho "chpst $*" >>%s/log; [ "$1" = -u ] && shift 2; exec "$@"\n' "$tmp" >"$tmp/bin/chpst"
printf '#!/bin/sh\necho sync >>%s/log; [ -z "${SYNC_FAILS:-}" ]\n' "$tmp" >"$tmp/bin/sync"
chmod +x "$tmp/bin/"*

# card [FILE...]: the data partition (p5, R116) mounted (unless NOP3=1, or DATA names another device) and holding an
# old pair, p1 holding FILEs.
card() {
  rm -rf "$tmp/p1" "$tmp/data" "$tmp/log" "$tmp/kmsg" "$tmp/at-remount" && mkdir "$tmp/p1" "$tmp/data"
  echo old-crt >"$tmp/data/headunit.crt"; echo old-key >"$tmp/data/headunit.key"
  local f; for f; do echo "new-${f#*.}" >"$tmp/p1/$f"; done
  if [ -n "${NOP3:-}" ]; then : >"$tmp/mounts"; else echo "${DATA:-/dev/mmcblk1p5} $tmp/data ext4 rw,nosuid,nodev,noexec 0 0" >"$tmp/mounts"; fi
  : >"$tmp/log"
}
run() { PATH="$tmp/bin:$PATH" sh "$tmp/script" >"$tmp/out" 2>&1 || fail "exited non-zero: $(cat "$tmp/out")"; }
logged() { [ "$(cat "$tmp/kmsg")" = "oneauto-import-cert: $1" ] || fail "logged '$(cat "$tmp/kmsg")', not '$1'"; }
untouched() {
  [ "$(cat "$tmp/data/headunit.crt" "$tmp/data/headunit.key")" = "$(printf 'old-crt\nold-key')" ] || fail "the data partition's pair changed"
  ! grep -q remount "$tmp/log" || fail "p1 was remounted read-write"
}
has_log() { grep -qxF -- "$1" "$tmp/log" || fail "no '$1' in: $(cat "$tmp/log")"; }
mnt=$tmp/run/oneauto-boot

t=usb_ssd_boot # docs/design/storage.md: the data partition is /dev/sda5, so p1 is /dev/sda1 (never a USB stick's)
DATA=/dev/sda5 card headunit.crt headunit.key
run
logged "imported headunit.crt and headunit.key into $tmp/data and deleted them from /dev/sda1"
has_log "mount -t vfat -o ro,nodev,nosuid,noexec,umask=077 /dev/sda1 $tmp/run/oneauto-boot"

t=imports_and_deletes # copied as oneauto, 0600, synced and renamed, and only then deleted from p1
card headunit.crt headunit.key
run
logged "imported headunit.crt and headunit.key into $tmp/data and deleted them from /dev/mmcblk1p1"
has_log "mount -t vfat -o ro,nodev,nosuid,noexec,umask=077 /dev/mmcblk1p1 $mnt"
grep -qE "^setpriv --nnp chpst -u oneauto:oneauto sh -c " "$tmp/log" || fail "not copied as oneauto: $(cat "$tmp/log")"
[ "$(cat "$tmp/data/headunit.crt" "$tmp/data/headunit.key")" = "$(printf 'new-crt\nnew-key')" ] || fail "the data partition lacks the new pair"
[ "$(stat -c %a "$tmp/data/headunit.crt") $(stat -c %a "$tmp/data/headunit.key")" = "600 600" ] || fail "not 0600"
[ -z "$(find "$tmp/data" -name '*.tmp')" ] || fail ".tmp files left on the data partition"
[ "$(cat "$tmp/at-remount")" = "$(printf 'new-crt\nnew-key')" ] || fail "p1 went read-write before the pair was on the data partition"
# sync before the rename (the files), after it (the directory), and after the deletion; then unmounted.
[ "$(grep -c '^sync$' "$tmp/log")" = 3 ] || fail "synced $(grep -c '^sync$' "$tmp/log") times, not 3"
has_log "mount -o remount,rw,nodev,nosuid,noexec $mnt"
[ "$(tail -n 1 "$tmp/log")" = "umount $mnt" ] || fail "p1 not unmounted last: $(cat "$tmp/log")"
[ -z "$(ls -A "$tmp/p1")" ] || fail "left on p1: $(ls -A "$tmp/p1")"
[ ! -e "$mnt" ] || fail "the mount point is left"
# Task 6a minor 6: the outcome, for OneAuto to log once (Diagnostics), written as oneauto.
[ "$(cat "$tmp/data/import-cert.txt")" = "$(cat "$tmp/kmsg")" ] || fail "the data partition's note: $(cat "$tmp/data/import-cert.txt" 2>&1)"
[ "$(stat -c %a "$tmp/data/import-cert.txt")" = 600 ] || fail "the note is not 0600"
[ "$(grep -c '^setpriv --nnp chpst -u oneauto:oneauto sh -c ' "$tmp/log")" = 2 ] || fail "not written as oneauto: $(cat "$tmp/log")"
echo "ok $t"

t=nothing_on_p1 # the usual boot: mount read-only, look, unmount
card
run
logged "no headunit.crt or headunit.key on /dev/mmcblk1p1"
untouched
[ "$(cat "$tmp/log")" = "$(printf 'mount -t vfat -o ro,nodev,nosuid,noexec,umask=077 /dev/mmcblk1p1 %s\numount %s' "$mnt" "$mnt")" ] ||
  fail "did more than mount and unmount: $(cat "$tmp/log")"
[ ! -e "$tmp/data/import-cert.txt" ] || fail "a note on a boot with nothing to import"
echo "ok $t"

t=oversized_file_is_refused # Task 6a minor 7: a wrong file must not fill the data partition
card headunit.crt headunit.key
head -c 65537 /dev/zero >"$tmp/p1/headunit.key"
run
logged "headunit.key on /dev/mmcblk1p1 is over 64 KiB: nothing imported"
untouched
[ "$(cat "$tmp/data/import-cert.txt")" = "oneauto-import-cert: headunit.key on /dev/mmcblk1p1 is over 64 KiB: nothing imported" ] ||
  fail "no note: $(cat "$tmp/data/import-cert.txt" 2>&1)"
for f in crt key; do [ -f "$tmp/p1/headunit.$f" ] || fail "headunit.$f deleted from p1"; done
head -c 65536 /dev/zero >"$tmp/p1/headunit.key"
run
grep -q '^oneauto-import-cert: imported ' "$tmp/kmsg" || fail "64 KiB exactly refused: $(cat "$tmp/kmsg")"
echo "ok $t"

t=one_file_touches_nothing
for f in headunit.crt headunit.key; do
  card "$f"
  run
  o=headunit.crt; [ "$f" = headunit.crt ] && o=headunit.key
  logged "only $f on /dev/mmcblk1p1, no $o: nothing imported"
  untouched
  [ -f "$tmp/p1/$f" ] || fail "$f deleted from p1"
done
echo "ok $t"

t=no_data_no_delete # a zeroed data partition: /var/lib/oneauto is the read-only squashfs, and p1 is never mounted;
# nor with something other than p5 there (the data partition before R116 was p3)
for d in none /dev/mmcblk1p3 /dev/mmcblk0p6 /dev/sda4 /dev/sda6; do
  if [ $d = none ]; then NOP3=1 card headunit.crt headunit.key; else DATA=$d card headunit.crt headunit.key; fi
  run
  logged "the data partition (p5) is not mounted at $tmp/data; nothing imported"
  [ ! -s "$tmp/log" ] || fail "$d: ran: $(cat "$tmp/log")"
  for f in crt key; do [ -f "$tmp/p1/headunit.$f" ] || fail "$d: headunit.$f deleted from p1"; done
done
echo "ok $t"

t=copy_failure_keeps_p1 # a failed sync: no .tmp left, the data partition's pair and p1 kept
card headunit.crt headunit.key
SYNC_FAILS=1 run
grep -q "^oneauto-import-cert: failed: copying to $tmp/data: .*; left on /dev/mmcblk1p1$" "$tmp/kmsg" || fail "logged $(cat "$tmp/kmsg")"
untouched
for f in crt key; do [ -f "$tmp/p1/headunit.$f" ] || fail "headunit.$f deleted from p1"; done
[ -z "$(find "$tmp/data" -name '*.tmp')" ] || fail ".tmp files left on the data partition"
[ "$(tail -n 1 "$tmp/log")" = "umount $mnt" ] || fail "p1 not unmounted"
echo "ok $t"

t=delete_failure_is_logged # the pair is on the data partition, but the key is still on p1: say so
card headunit.crt headunit.key
RW_FAILS=1 run
grep -q "^oneauto-import-cert: failed: imported into $tmp/data, but deleting from /dev/mmcblk1p1 failed: read-only fs$" "$tmp/kmsg" ||
  fail "logged $(cat "$tmp/kmsg")"
[ "$(tail -n 1 "$tmp/log")" = "umount $mnt" ] || fail "p1 not unmounted"
echo "ok $t"

t=inittab_runs_it_once_beside_oneauto # R84a: ::once:, never a sysinit OneAuto waits for
grep -qxF 'null::once:/usr/sbin/oneauto-import-cert' "$inittab" || fail "$inittab does not run it once"
! grep -E '^[^#]*:(sysinit|wait):.*oneauto-import-cert' "$inittab" || fail "OneAuto would wait for it"
echo "ok $t"
