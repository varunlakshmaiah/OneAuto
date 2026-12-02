#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# N-2 (docs/design/ota-design.md §10): over-the-air updates in QEMU, on the dev image (its root console drives the helper).
# QEMU can't run the Pi's firmware, so this script is its model: at each boot it reads p1's config.txt, or tryboot.txt
# while the one-shot flag is set, takes that os_prefix's kernel, DTB, overlays and cmdline.txt from p1, and gives the
# DT /chosen/bootloader/tryboot (1 or 0). The flag is set when the helper prints its tryboot restart (the reboot(2) it
# makes there is the one step not run for real) and is gone at the next boot, as the firmware clears it. Everything
# else is the image's own: the helper's checks and writes on p1, p3 and p6, the read-back, the trial's health, the
# confirm, the rollback, the record.
# Scenarios, in order: a tampered bundle refused before any write; A to B with a good bundle, with the power cut
# (QEMU killed) while slot B's boot files are written, while its root is written, once it is armed, and during its
# trial, each followed by a boot that still works; B to A, with the power cut as the confirm is written; a new version
# that never reports healthy rolls back by itself.
# The test key ([7; 32], tests/common) is added to copies of the root, never to a built image; bundles are packed and
# signed with it by oneauto-release. Consoles and cards are kept in /build/ota in the volume.
# Usage: tools/qemu-ota.sh   (after tools/br.sh build dev; ONEAUTO_BR_VOLUME names the volume, as for br.sh)
set -euo pipefail
image=oneauto-buildroot:trixie
if [ "${BR_INNER:-}" != 1 ]; then
  root="$(cd "$(dirname "$0")/.." && pwd)"
  docker build -q -t "$image" -f "$root/tools/docker/Dockerfile.buildroot" "$root/tools/docker" >/dev/null
  # As root in the container: unsquashfs and mksquashfs keep the root's owners only so.
  # shellcheck disable=SC2086  # ONEAUTO_DOCKER_ARGS and ONEAUTO_NICE are word lists (tools/ci.sh)
  exec docker run --rm --name "oneauto-qemu-ota-$$" --user 0 ${ONEAUTO_DOCKER_ARGS:-} -v "${ONEAUTO_BR_VOLUME:-oneauto-br}:/build" \
    -v "$root:/src/oneauto:ro" -e HOME=/home/builder -e RUSTUP_HOME=/home/builder/.rustup -e CARGO_HOME=/home/builder/.cargo \
    -e BR_INNER=1 "$image" ${ONEAUTO_NICE:-} bash /src/oneauto/tools/qemu-ota.sh "$@"
fi

out=/build/out-dev w=/build/ota
img=$out/images
t=setup qpid=
fail() { echo "FAIL $t: $*" >&2; exit 1; }
trap '[ -z "$qpid" ] || kill -9 "$qpid" 2>/dev/null' EXIT
{ [ -f "$img/sdcard.img" ] && [ -d "$img/slot" ]; } || fail "no $img/sdcard.img with slot/: run tools/br.sh build dev"
rm -rf "$w" && mkdir -p "$w"
export PATH=$out/host/bin:$out/host/sbin:$PATH

# The release tool, for this host.
(cd /src/oneauto && CARGO_TARGET_DIR=/build/ota-tool cargo build -q --locked --release -p oneauto-update --bin oneauto-release) ||
  fail "oneauto-release did not build"
tool=/build/ota-tool/release/oneauto-release
printf '07%.0s' $(seq 32) >"$w/seed"
pub=$("$tool" pubkey "$w/seed")

# Roots: the image's, with the test key added to its update-keys and a version of each test's own, 99.x, newer than
# any build's. v9's OneAuto is a
# stand-in that draws (writes ui-up) and then never reports healthy: the trial must roll back by itself.
unsquashfs -q -n -d "$w/tree" "$img/rootfs.squashfs" >/dev/null || fail "unsquashfs"
echo "$pub" >>"$w/tree/etc/oneauto/update-keys"
v1=$(sed -n 's/^version //p' "$w/tree/etc/oneauto/release")
root_as() { # NAME VERSION
  sed -i "s/^version .*/version $2/" "$w/tree/etc/oneauto/release"
  mksquashfs "$w/tree" "$w/$1.sqfs" -comp lz4 -noappend -quiet >/dev/null || fail "mksquashfs $1"
}
root_as v1 "$v1"
root_as v2 99.0.2
root_as v3 99.0.3
cp "$w/tree/usr/bin/oneauto" "$w/oneauto.real"
printf '#!/bin/sh\necho "wireless=off country=IN" >/run/oneauto/ui-up\nexec sleep 100000\n' >"$w/tree/usr/bin/oneauto"
root_as v9 99.0.9
cp "$w/oneauto.real" "$w/tree/usr/bin/oneauto"
# Bundles: the image's slot (its kernel, DTB, overlays and cmdline) and firmware, with each root.
for v in v2 v3 v9; do
  mkdir -p "$w/img-$v" && ln -s "$img/slot" "$img/rpi-firmware" "$w/img-$v/" && cp "$w/$v.sqfs" "$w/img-$v/rootfs.squashfs"
  unsquashfs -q -cat "$w/$v.sqfs" etc/oneauto/release >"$w/release-$v"
  "$tool" pack "$w/release-$v" "$w/img-$v" "$w/seed" "$w/$v.oaupd" >/dev/null || fail "pack $v"
done
# A byte of v2's root image changed: past the signature, so only its hash catches it.
cp "$w/v2.oaupd" "$w/bad.oaupd"
n=$(($(stat -c %s "$w/bad.oaupd") - 4096))
printf '\x5a' | dd of="$w/bad.oaupd" bs=1 seek="$n" conv=notrunc status=none

# Card a: the image on an 8 GiB card (QEMU's SD model wants a power of two), root A the v1 root.
cp "$img/sdcard.img" "$w/a.img" && truncate -s 8G "$w/a.img"
part() { sfdisk -d "$w/a.img" | sed -n "s|^$w/a.img$1 : start= *\([0-9]*\), size= *\([0-9]*\),.*|\1 \2|p"; }
read -r s1 _ < <(part 1)
read -r s5 n5 < <(part 5)
read -r s6 _ < <(part 6)
read -r s3 _ < <(part 3)
dd if="$w/v1.sqfs" of="$w/a.img" bs=1M seek=$((s6 / 2048)) conv=notrunc status=none
p1=$w/a.img@@$((s1 * 512))
mcopy -o -i "$p1" ::config.txt "$w/config.orig"
dtc=$out/build/linux-custom/scripts/dtc

# put NAME: the bundle as the data partition's download/update.oaupd (the card off, its data partition clean), alone:
# the partition is 128 MiB, a bundle ~41.
put() {
  dd if="$w/a.img" of="$w/p5.img" bs=512 skip="$s5" count="$n5" status=none
  printf 'rm download/update.oaupd\nmkdir download\nwrite %s download/update.oaupd\n' "$w/$1.oaupd" >"$w/debugfs.cmds"
  debugfs -w -f "$w/debugfs.cmds" "$w/p5.img" >/dev/null 2>&1
  debugfs -R 'stat download/update.oaupd' "$w/p5.img" 2>/dev/null | grep -q "Size: $(stat -c %s "$w/$1.oaupd")" || fail "$1 is not on the data partition"
  dd if="$w/p5.img" of="$w/a.img" bs=512 seek="$s5" conv=notrunc status=none
  con=$w/put-$1; fsck_data
}

# ---- the firmware's model, QEMU and its console ----------------------------------------------------------------
flag=0 slot=
# boot NAME: as the firmware would, with the flag as it is (and then cleared); QEMU on card a, its console in $con.
boot() {
  local f=config.txt
  [ "$flag" = 0 ] || f=tryboot.txt
  mcopy -o -i "$p1" "::$f" "$w/boot.txt" || fail "p1 has no $f"
  slot=$(sed -n 's/^os_prefix=//p' "$w/boot.txt")
  case $slot in a/ | b/) ;; *) fail "$f names no slot: $(head -c 60 "$w/boot.txt" | tr '\n' ' ')" ;; esac
  rm -f "$w/Image" "$w/k.dtb" "$w/cmdline.txt"
  # The firmware ignores a prefix whose kernel or DTB is missing, and p1's top has none: no boot at all.
  { mcopy -o -i "$p1" "::${slot}Image" "$w/Image" && mcopy -o -i "$p1" "::${slot}bcm2711-rpi-4-b.dtb" "$w/k.dtb" &&
    mcopy -o -i "$p1" "::${slot}cmdline.txt" "$w/cmdline.txt"; } || fail "$f's slot $slot lacks its kernel, DTB or cmdline.txt"
  # The overlays as tools/qemu-smoke.sh applies them (QEMU lacks the display and the watchdog), from the slot's own.
  local ovs=("$img/rpi-firmware/overlays/disable-bt.dtbo") o
  while read -r o; do
    mcopy -o -i "$p1" "::${slot}overlays/$o.dtbo" "$w/$o.dtbo" && ovs+=("$w/$o.dtbo")
  done < <(sed -n 's/^dtoverlay=\([^,]*\).*/\1/p' "$w/boot.txt" | grep -vx -e vc4-kms-v3d-pi4 -e disable-wifi -e oneauto-mmcnr -e dwc2)
  printf '/dts-v1/;\n/plugin/;\n&{/soc/watchdog@7e100000} { status = "disabled"; };\n&{/chosen} { bootloader { tryboot = <%s>; }; };\n' "$flag" >"$w/fw.dtso"
  "$dtc/dtc" -q -@ -I dts -O dtb -o "$w/fw.dtbo" "$w/fw.dtso"
  "$dtc/fdtoverlay" -i "$w/k.dtb" -o "$w/qemu.dtb" "${ovs[@]}" "$w/fw.dtbo"
  local append
  append="$(tr -d '\n' <"$w/cmdline.txt") earlycon=pl011,mmio32,0xfe201000 console=ttyAMA0,115200 loglevel=7 printk.time=1"
  con=$w/$1.log
  : >"$con"
  echo "boot $1: $f, slot $slot, tryboot $flag"
  flag=0
  rm -f "$w/in" && mkfifo "$w/in" && exec 3<>"$w/in"
  # QEMU itself, not under timeout: a power cut is kill -9 of this pid, and timeout can't pass a SIGKILL on, so its
  # QEMU would live on, a second machine writing the same card (the first run's corrupt data partition). The awaits
  # bound every wait.
  qemu-system-aarch64 -M raspi4b -nographic -no-reboot -kernel "$w/Image" -dtb "$w/qemu.dtb" \
    -drive "file=$w/a.img,if=sd,format=raw" -append "$append" <"$w/in" >"$con" 2>&1 &
  qpid=$!
}
stop() { kill -9 "$qpid" 2>/dev/null || true; wait "$qpid" 2>/dev/null || true; qpid=; exec 3>&-; fsck_data; }
# fsck_data: e2fsck on a copy of the data partition as the next mount will see it (its journal replayed on the copy);
# a filesystem error fails the run, naming the boot it followed.
fsck_data() {
  dd if="$w/a.img" of="$w/fsck.img" bs=512 skip="$s5" count="$n5" status=none
  local rc=0
  e2fsck -fy "$w/fsck.img" >"$w/fsck.log" 2>&1 || rc=$?
  # 0 or 1 with only the free counts fixed: ext4 doesn't journal those, so a power cut leaves them stale (benign).
  if [ $rc -ge 4 ] || grep -qE '^(Inode|Entry) |bitmap differences|Unattached|zero dtime|duplicate|multiply-claimed' "$w/fsck.log"; then
    fail "the data partition after ${con##*/}: e2fsck $rc: $(grep -vE '^(Pass|e2fsck|/build)' "$w/fsck.log" | head -n 8 | tr '\n' '|')"
  fi
}
errs() { ! grep -aE -- 'Kernel panic|Oops|Internal error|EXT4-fs error' "$con" || fail "an error on the console ($con)"; }
# await SECONDS ERE: until the console matches; fails at once on an error or if QEMU is gone.
await() {
  local end=$((SECONDS + $1))
  until grep -aqE -- "$2" "$con"; do
    errs
    kill -0 "$qpid" 2>/dev/null || fail "QEMU exited before '$2' ($con)"
    [ $SECONDS -lt $end ] || fail "no '$2' within $1 s ($con)"
    sleep 0.3
  done
}
# up NAME [VERSION]: a boot until the helper is ready in the slot the firmware chose, then root's shell.
up() {
  boot "$1"
  await 240 "oneauto-update: ready: ${2:-[^ ]+} dev in slot $slot"
  await 60 'login:'
  printf 'root\n' >&3
  await 30 $'(^|\r)# '
}
# as_root CMDS [SECONDS]: run in the root shell, the output between markers the echoed line doesn't contain.
as_root() {
  local m=$RANDOM$RANDOM
  printf 'echo "M-""BEGIN:%s:"; %s; echo "M-""END:%s:"\n' "$m" "$1" "$m" >&3
  await "${2:-120}" "^M-END:$m:"
  sed -n "/^M-BEGIN:$m:/,/^M-END:$m:/p" "$con" | tr -d '\r' | grep -v '^M-'
}
# cut ERE: the power goes the moment the console shows it.
cut() { await 300 "$1"; stop; echo "  power cut at: $1"; }
# restart: the helper's restart; the firmware's flag is set if it asked for tryboot.
restart() {
  printf 'oneauto-update restart\n' >&3
  await 120 'reboot: Restarting system|Reboot failed|System halted'
  if grep -aq 'oneauto-update: restarting into the trial (tryboot)' "$con"; then flag=1; fi
  stop
}
halt() { printf 'poweroff\n' >&3; await 90 'reboot: Power down|System halted'; stop; }
inst() { as_root 'oneauto-update install /var/lib/oneauto/download/update.oaupd' 1500; }
status() { as_root 'cat /run/oneauto-update/status'; }
sector() { mcopy -o -i "$p1" "::$1" - | sed -n 's/^os_prefix=//p'; }

# ---- the scenarios ---------------------------------------------------------------------------------------------
t=tampered_refused_before_any_write
put bad
up t1 "$v1"
o=$(inst || true)
grep -q 'state failed root: contents don.t match the manifest' <<<"$o" || fail "the tampered bundle: $o"
halt
cmp -s "$w/config.orig" <(mcopy -o -i "$p1" ::tryboot.txt -) || fail "tryboot.txt was written"
! mdir -i "$p1" ::b >/dev/null 2>&1 || fail "slot b/ was written on p1"
[ "$(dd if="$w/a.img" bs=1M skip=$((s3 / 2048)) count=4 status=none | tr -d '\0' | wc -c)" = 0 ] || fail "root B (p3) was written"
echo "ok $t"

t=a_to_b_with_power_cuts
put v2
up t2 "$v1"; printf 'oneauto-update install /var/lib/oneauto/download/update.oaupd\n' >&3
cut "writing slot b/'s boot files on p1"
up t3 "$v1"; [ "$slot" = a/ ] || fail "after the cut in b/'s boot files: slot $slot"
printf 'oneauto-update install /var/lib/oneauto/download/update.oaupd\n' >&3
cut "writing slot b/'s root partition"
up t4 "$v1"; [ "$slot" = a/ ] || fail "after the cut in b/'s root: slot $slot"
inst | grep -q 'state ready 99.0.2' || fail "not armed"
stop; echo "  power cut once armed"
{ [ "$(sector tryboot.txt)" = b/ ] && [ "$(sector config.txt)" = a/ ]; } || fail "armed: tryboot.txt $(sector tryboot.txt), config.txt $(sector config.txt)"
up t5 "$v1"; [ "$slot" = a/ ] || fail "after the cut once armed: slot $slot"
inst | grep -q 'state ready 99.0.2' || fail "not armed again"
restart; [ "$flag" = 1 ] || fail "no tryboot restart ($con)"
boot t6; [ "$slot" = b/ ] || fail "the trial booted $slot"
cut "oneauto-update: slot b/ is on trial"
up t7 "$v1"; [ "$slot" = a/ ] || fail "after the cut in the trial: slot $slot"
status | grep -q '^last rolled-back B 99.0.2 .*before it had run properly' || fail "the record after the cut trial: $(status)"
inst | grep -q 'state ready 99.0.2' || fail "not armed a third time"
restart; [ "$flag" = 1 ] || fail "no tryboot restart"
boot t8; [ "$slot" = b/ ] || fail "the trial booted $slot"
await 300 'oneauto-update: updated: 99.0.2 confirmed in slot b/'
await 60 'login:'; printf 'root\n' >&3; await 30 $'(^|\r)# '
halt
[ "$(sector config.txt)" = b/ ] || fail "config.txt names $(sector config.txt) after the confirm"
up t9 99.0.2; [ "$slot" = b/ ] || fail "after the confirm: slot $slot"
o=$(status)
{ grep -q "^last updated B 99.0.2 $v1" <<<"$o" && grep -q '^slot B' <<<"$o"; } || fail "the record after the update: $o"
halt
echo "ok $t: cuts in the boot files, the root, once armed and in the trial each booted A; then B confirmed and boots"

t=b_to_a_cut_at_the_confirm
put v3
up t10 99.0.2
inst | grep -q 'state ready 99.0.3' || fail "B to A not armed"
[ "$(sector tryboot.txt)" = a/ ] || fail "tryboot.txt names $(sector tryboot.txt)"
restart; [ "$flag" = 1 ] || fail "no tryboot restart"
boot t11; [ "$slot" = a/ ] || fail "the trial booted $slot"
cut 'oneauto-update: confirming slot a/'
up t12; landed=$slot
case $slot in
  a/) status | grep -q '^last updated A 99.0.3' || fail "the confirm landed, the record: $(status)" ;;
  b/) # The confirm didn't land: B still runs, the trial counts as rolled back; once more to the end.
    inst | grep -q 'state ready 99.0.3' || fail "not armed again"
    restart; boot t12b; await 300 'oneauto-update: updated: 99.0.3 confirmed in slot a/'
    await 60 'login:'; printf 'root\n' >&3; await 30 $'(^|\r)# ' ;;
esac
halt
[ "$(sector config.txt)" = a/ ] || fail "config.txt names $(sector config.txt)"
echo "ok $t: the cut at the confirm booted $landed, a whole slot; A runs 99.0.3"

t=never_healthy_rolls_back
put v9
up t13 99.0.3
inst | grep -q 'state ready 99.0.9' || fail "v9 not armed"
restart; [ "$flag" = 1 ] || fail "no tryboot restart"
boot t14; [ "$slot" = b/ ] || fail "the trial booted $slot"
await 300 "oneauto-update: rolling back: it didn't report healthy"
await 120 'reboot: Restarting system|Reboot failed|System halted'
! grep -aq 'restarting into the trial' "$con" || fail "the rollback asked for tryboot"
stop
up t15 99.0.3; [ "$slot" = a/ ] || fail "after the rollback: slot $slot"
o=$(status)
{ grep -q "^last rolled-back B 99.0.9 99.0.3 [01] it didn't report healthy" <<<"$o" && grep -q '^notice 1' <<<"$o"; } ||
  fail "the record after the rollback: $o"
halt
[ "$(sector config.txt)" = a/ ] || fail "config.txt names $(sector config.txt) after the rollback"
echo "ok $t: the trial of 99.0.9 rolled back by itself; A boots 99.0.3 and says why"
echo "qemu-ota: all passed"
