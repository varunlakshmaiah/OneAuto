#!/usr/bin/env bash
# Tests legacy/image/m4-tune.sh on a fake root plus a disk image file; no privileges needed (Docker, tools/ci-shell.sh).
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
tune="$here/m4-tune.sh"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }
id=0012abcd

# new_disk IMG SIZE [P2SIZE]: p1 FAT 64 MiB, p2 ext4 256 MiB (or "+", the rest of the disk); the free space follows p2.
new_disk() {
  rm -f "$1" "${1}3"
  truncate -s "$2" "$1"
  printf 'label: dos\nlabel-id: 0x%s\nstart=2048, size=64MiB, type=c, bootable\nsize=%s, type=83, bootable\n' "$id" "${3:-256MiB}" | sfdisk -q "$1"
}

# pins IMG: p1's line whole and p2's without its size; a repartition that changes them destroys the system.
pins() { sfdisk -d "$1" | awk -v a="${1}1 :" -v b="${1}2 :" 'index($0, a) == 1 {print} index($0, b) == 1 {sub(/size= *[0-9]+/, "size=*"); print}'; }

# new_root DIR PROFILE: a Pi OS Lite root as the first boot leaves it, with the seed's profile and fake units.
new_root() {
  local r="$1" u
  rm -rf "$r"
  mkdir -p "$r/etc/oneauto" "$r/boot/firmware" "$r/var/log" "$r/usr/lib/systemd/system" "$r/usr/lib/systemd/user"
  # The primary group differs from the oneauto group, so the test sees which one the data step uses.
  printf 'root:x:0:0:root:/root:/bin/bash\noneauto:x:999:65534:OneAuto service:/nonexistent:/usr/sbin/nologin\n' > "$r/etc/passwd"
  printf 'root:x:0:\nnogroup:x:65534:\noneauto:x:996:\n' > "$r/etc/group"
  printf 'proc /proc proc defaults 0 0\nPARTUUID=%s-01 /boot/firmware vfat defaults 0 2\nPARTUUID=%s-02 / ext4 defaults,noatime 0 1\n' "$id" "$id" > "$r/etc/fstab"
  printf 'console=serial0,115200 console=tty1 root=PARTUUID=%s-02 rootfstype=ext4 fsck.repair=yes rootwait quiet loglevel=3 splash plymouth.ignore-serial-consoles fastboot resize\n' "$id" > "$r/boot/firmware/cmdline.txt"
  printf 'dtoverlay=vc4-kms-v3d\nauto_initramfs=1\n# --- OneAuto ---\n[pi4]\narm_freq=2000\n[all]\n' > "$r/boot/firmware/config.txt"
  echo uninitialized > "$r/etc/machine-id"
  echo "$2" > "$r/etc/oneauto/profile"
  for u in ssh NetworkManager wpa_supplicant avahi-daemon cron systemd-timesyncd NetworkManager-wait-online; do
    printf '[Service]\nExecStart=/bin/true\n[Install]\nWantedBy=multi-user.target\n' > "$r/usr/lib/systemd/system/$u.service"
  done
  printf '[Service]\nExecStart=/bin/true\n[Install]\nWantedBy=default.target\n' > "$r/usr/lib/systemd/user/rpi-connect.service"
  systemctl --root="$r" -q enable ssh NetworkManager wpa_supplicant avahi-daemon cron systemd-timesyncd NetworkManager-wait-online 2>/dev/null
  systemctl --root="$r" -q --global enable rpi-connect 2>/dev/null
}

# A fake rpi-eeprom-config: prints a Pi 4 default config (or the file $EEPROM_CUR), records its arguments; exits $EEPROM_RC.
mkdir -p "$tmp/bin"
cat > "$tmp/bin/rpi-eeprom-config" <<'EOF'
#!/bin/sh
echo "rpi-eeprom-config $*" >> "${EEPROM_ARGS:-/dev/null}"
[ "${EEPROM_RC:-0}" = 0 ] || exit "$EEPROM_RC"
if [ "$#" = 0 ]; then
  if [ -n "${EEPROM_CUR:-}" ]; then cat "$EEPROM_CUR"; else printf '[all]\nBOOT_UART=0\nWAKE_ON_GPIO=1\nBOOT_ORDER=0xf41\nNET_INSTALL_AT_POWER_ON=1\n'; fi
fi
exit 0
EOF
chmod 755 "$tmp/bin/rpi-eeprom-config"

# run ROOT IMG [args]: a dry run; the exit status is kept in $rc and the output in $tmp/out.
run() {
  local r="$1" img="$2"; shift 2
  rc=0
  PATH="$tmp/bin:$PATH" bash "$tune" --root "$r" --disk "$img" --dry-run "$@" > "$tmp/out" 2>&1 || rc=$?
}
log_of() { cat "$1/var/lib/oneauto-tune/log"; }
squash() { awk '{$1 = $1} 1' "$@"; }
part() { sfdisk -d "$1" | awk -v d="$1$2 :" 'index($0, d) == 1 { gsub(/[=,]/, " "); print $4, $6 }'; }

# R57, restated independently of the script.
expected_fstab() {
  cat <<EOF
proc /proc proc defaults 0 0
PARTUUID=$id-01 /boot/firmware vfat ro,noauto,nofail 0 0
PARTUUID=$id-02 / ext4 ro,noatime 0 0
PARTUUID=$id-03 /var/lib/oneauto ext4 rw,noatime,nodev,nosuid,noexec,errors=remount-ro,nofail,x-systemd.device-timeout=10s 0 2
tmpfs /var/log tmpfs mode=0755,size=16m 0 0
tmpfs /var/tmp tmpfs mode=1777,size=16m 0 0
tmpfs /var/lib/systemd tmpfs mode=0755,size=4m 0 0
EOF
  [ "$1" = car ] || echo "tmpfs /var/lib/NetworkManager tmpfs mode=0700,size=4m 0 0"
}

# Everything a run leaves behind that a second run must not change.
snapshot() {
  sfdisk -d "$2"
  cat "$1/etc/fstab" "$1/boot/firmware/cmdline.txt" "$1/boot/firmware/config.txt" "$1/etc/machine-id"
  (cd "$1" && find etc var -type l -printf '%p -> %l\n' | sort && ls var/lib/oneauto-tune)
  blkid -o value -s UUID "${2}3"
}

partdev_names() {
  # shellcheck source=/dev/null
  (source "$tune"
   [ "$(partdev /dev/mmcblk0 3)" = /dev/mmcblk0p3 ] || fail "partdev mmcblk0: $(partdev /dev/mmcblk0 3)"
   [ "$(partdev /dev/sda 3)" = /dev/sda3 ] || fail "partdev sda: $(partdev /dev/sda 3)"
   [ "$(partdev /dev/nvme0n1 2)" = /dev/nvme0n1p2 ] || fail "partdev nvme0n1"
   [ "$(partdev /dev/loop0 3)" = /dev/loop0p3 ] || fail "partdev loop0"
   [ "$(partdev /x/disk.img 3)" = /x/disk.img3 ] || fail "partdev disk.img")
  # The names match the ones sfdisk gives an image's partitions.
  new_disk "$tmp/pd.img" 512M
  sfdisk -d "$tmp/pd.img" | grep -q "^$tmp/pd.img2 :" || fail "sfdisk names image partitions differently"
}

tune_creates_p3_and_fstab() {
  local r="$tmp/r1" img="$tmp/d1.img"
  new_root "$r" dev; new_disk "$img" 512M
  mkdir -p "$r/var/lib/oneauto"; : > "$r/var/lib/oneauto/eeprom-before.conf" # left empty by a cut write
  EEPROM_ARGS="$tmp/eeprom-args" run "$r" "$img"
  [ "$rc" = 0 ] || { cat "$tmp/out"; fail "dry run exited $rc"; }
  read -r start size < <(part "$img" 3) || fail "no p3 after the dry run: $(sfdisk -d "$img")"
  if [ "$size" -lt $((64 * 2048)) ] || [ "$size" -gt $((256 * 2048)) ]; then fail "p3 is $((size / 2048)) MiB, not 64 to 256"; fi
  [ $((start + size)) -le $((512 * 2048)) ] || fail "p3 runs past the disk"
  diff <(squash "$r/etc/fstab") <(expected_fstab dev) || fail "fstab does not match R57"
  blkid "${img}3" | grep -q 'LABEL="oneauto-data"' || fail "p3 has no ext4 labelled oneauto-data: $(blkid "${img}3")"
  blkid -o value -s TYPE "${img}3" | grep -qx ext4 || fail "p3 is not ext4"
  [ "$(dumpe2fs -h "${img}3" 2>/dev/null | awk -F: '/^Block count/ {print $2 + 0}')" -gt 0 ] || fail "dumpe2fs cannot read p3"
  ! debugfs -R 'stat /cache' "${img}3" 2>/dev/null | grep -q 'Inode:' || fail "p3 has a cache directory (fontconfig's is on the tmpfs, R111)"
  debugfs -R 'stat /' "${img}3" 2>/dev/null | grep -q 'User: *999 *Group: *996' || fail "/var/lib/oneauto is not oneauto:oneauto on p3"
  # R59: the old config lands on p3; the new one sets the five keys; a dry run never applies it.
  debugfs -R 'cat /eeprom-before.conf' "${img}3" 2>/dev/null | grep -qx 'BOOT_ORDER=0xf41' || fail "eeprom-before.conf missing from p3"
  for k in BOOT_ORDER=0xf1 NET_INSTALL_ENABLED=0 NET_INSTALL_AT_POWER_ON=0 ENABLE_SELF_UPDATE=0 FREEZE_VERSION=1; do
    grep -qx "$k" "$r/var/lib/oneauto-tune/eeprom.conf" || fail "new EEPROM config lacks $k"
  done
  [ "$(grep -c '^BOOT_ORDER=' "$r/var/lib/oneauto-tune/eeprom.conf")" = 1 ] || fail "BOOT_ORDER set twice"
  ! grep -q -- '--apply' "$tmp/eeprom-args" || fail "a dry run applied the EEPROM config"
  grep -qx 'Storage=volatile' "$r/etc/systemd/journald.conf.d/oneauto.conf" || fail "journald is not volatile"
  grep -qxE '[0-9a-f]{32}' "$r/etc/machine-id" || fail "machine-id is not a real id: $(cat "$r/etc/machine-id")"
  [ "$(readlink "$r/etc/resolv.conf")" = /run/NetworkManager/resolv.conf ] || fail "dev resolv.conf does not point into /run"
  [ -e "$r/etc/cloud/cloud-init.disabled" ] || fail "cloud-init not disabled"
  [ "$(readlink "$r/var/log/oneauto-tune.log")" = /var/lib/oneauto-tune/log ] || fail "/var/log/oneauto-tune.log does not reach the kept log"
  grep -qx 'L /var/log/oneauto-tune.log - - - - /var/lib/oneauto-tune/log' "$r/etc/tmpfiles.d/oneauto-tune.conf" || fail "the log link is not recreated on the tmpfs /var/log"
  for s in services eeprom data fstab journald machine-id tmpfs-links cmdline cloud-init; do
    log_of "$r" | grep -q "$s: done" || fail "log lacks '$s: done'"
  done
  grep -q 'reboot: skipped (--dry-run)' "$tmp/out" || fail "dry run did not skip the reboot"
}

tune_is_idempotent_and_resumes() {
  local r="$tmp/r2" img="$tmp/d2.img" before
  new_root "$r" dev; new_disk "$img" 512M
  run "$r" "$img"; [ "$rc" = 0 ] || fail "first run exited $rc"
  before="$(snapshot "$r" "$img")"
  run "$r" "$img"; [ "$rc" = 0 ] || fail "second run exited $rc"
  [ "$(snapshot "$r" "$img")" = "$before" ] || { diff <(echo "$before") <(snapshot "$r" "$img"); fail "second run changed the state"; }
  [ "$(sfdisk -d "$img" | grep -c 'start=')" = 3 ] || fail "second run added a partition"
  ! grep -q 'reboot:' "$tmp/out" || fail "a run with nothing to do reboots"
  # Killed after the data step: nothing read-only yet; the re-run finishes the rest.
  local r3="$tmp/r3" img3="$tmp/d3.img"
  new_root "$r3" dev; new_disk "$img3" 512M
  ONEAUTO_TUNE_STOP_AFTER=data run "$r3" "$img3"; [ "$rc" = 0 ] || fail "stopped run exited $rc"
  part "$img3" 3 | grep -q . || fail "p3 missing after the data step"
  [ ! -e "$r3/var/lib/oneauto-tune/fstab.done" ] || fail "the run went past the data step"
  grep -q ' / ext4 defaults,noatime 0 1$' "$r3/etc/fstab" || fail "root changed before the last step"
  ! grep -qw ro "$r3/boot/firmware/cmdline.txt" || fail "cmdline went ro before the last step"
  run "$r3" "$img3"; [ "$rc" = 0 ] || fail "resumed run exited $rc"
  diff <(squash "$r3/etc/fstab") <(expected_fstab dev) || fail "resumed run: fstab"
  cmp -s "$r3/boot/firmware/cmdline.txt" "$r/boot/firmware/cmdline.txt" || fail "resumed run: cmdline differs"
  log_of "$r3" | grep -q 'data: already done' || fail "resumed run redid the data step"
  [ "$(sfdisk -d "$img3" | grep -c 'start=')" = 3 ] || fail "resumed run added a partition"
  # The boot after an interrupted run resumes it from cloud-init's bootcmd (--early).
  local r4="$tmp/r4" img4="$tmp/d4.img"
  new_root "$r4" dev; new_disk "$img4" 512M
  ONEAUTO_TUNE_STOP_AFTER=fstab run "$r4" "$img4"
  # Cut off after the fstab step: the data partition and the tmpfs mounts are in, p1 and p2 are still Pi OS's.
  grep -q "^PARTUUID=$id-02 .* / .* defaults,noatime 0 1\$" "$r4/etc/fstab" || fail "root not read-write after the fstab step"
  grep -q "^PARTUUID=$id-01 .* /boot/firmware .* defaults 0 2\$" "$r4/etc/fstab" || fail "boot partition not mounted after the fstab step"
  grep -q " /var/lib/oneauto " "$r4/etc/fstab" || fail "no data partition after the fstab step"
  run "$r4" "$img4" --early; [ "$rc" = 0 ] || fail "--early resume exited $rc"
  [ -e "$r4/var/lib/oneauto-tune/cmdline.done" ] || fail "--early did not resume an interrupted run"
  # Cut off in runcmd before m4-tune.sh started: cloud-init never reruns runcmd, so --early runs the tune.
  new_root "$r4" car; new_disk "$img4" 512M
  mkdir -p "$r4/var/lib/cloud/instance/sem"; touch "$r4/var/lib/cloud/instance/sem/config_scripts_user"
  run "$r4" "$img4" --early; [ "$rc" = 0 ] || fail "--early after runcmd exited $rc"
  [ -e "$r4/var/lib/oneauto-tune/cmdline.done" ] || fail "--early did not run the tune that runcmd never reached"
}

fstab_data_partition_is_nofail_with_timeout() {
  local r="$tmp/r1"   # left by tune_creates_p3_and_fstab
  [ "$(awk '$2 == "/var/lib/oneauto"' "$r/etc/fstab" | wc -l)" = 1 ] || fail "/var/lib/oneauto must be in fstab once"
  awk '$2 == "/var/lib/oneauto" { exit !($1 == "PARTUUID='"$id"'-03" && $3 == "ext4" && $6 == 2) }' "$r/etc/fstab" || fail "data line: device, type or passno"
  local opts; opts=",$(awk '$2 == "/var/lib/oneauto" {print $4}' "$r/etc/fstab"),"
  for o in nofail x-systemd.device-timeout=10s errors=remount-ro noexec; do
    [[ "$opts" == *",$o,"* ]] || fail "data partition lacks $o"
  done
  awk '$2 == "/" { exit !($6 == 0) }' "$r/etc/fstab" || fail "root must have passno 0 (never checked)"
}

# assert_units ROOT PROFILE: the unit links the services step leaves for PROFILE (R56).
assert_units() {
  local r="$1" p="$2" s="$1/etc/systemd/system" u
  [ "$(readlink "$s/dev-zram0.swap")" = /dev/null ] || fail "$p: zram swap not masked"
  [ ! -e "$s/multi-user.target.wants/cron.service" ] || fail "$p: cron still enabled"
  [ ! -e "$s/multi-user.target.wants/NetworkManager-wait-online.service" ] || fail "$p: wait-online still enabled"
  [ ! -e "$r/etc/systemd/user/default.target.wants/rpi-connect.service" ] || fail "$p: rpi-connect still enabled"
  if [ "$p" = dev ]; then
    for u in ssh NetworkManager wpa_supplicant avahi-daemon systemd-timesyncd; do
      [ -L "$s/multi-user.target.wants/$u.service" ] || fail "dev: $u was disabled"
      [ ! -L "$s/$u.service" ] || fail "dev: $u is masked"
    done
  else
    for u in ssh NetworkManager wpa_supplicant bluetooth systemd-timesyncd; do
      [ "$(readlink "$s/$u.service")" = /dev/null ] || fail "car: $u not masked"
      [ ! -e "$s/multi-user.target.wants/$u.service" ] || fail "car: $u still wanted"
    done
    [ ! -e "$s/multi-user.target.wants/avahi-daemon.service" ] || fail "car: avahi still enabled"
  fi
}

services_per_profile() {
  local p r
  for p in dev car; do
    r="$tmp/s-$p"; new_root "$r" "$p"; new_disk "$tmp/s-$p.img" 512M
    run "$r" "$tmp/s-$p.img"; [ "$rc" = 0 ] || fail "$p run exited $rc"
    assert_units "$r" "$p"
    if [ "$p" = car ]; then
      [ ! -e "$r/etc/resolv.conf" ] || fail "car: resolv.conf linked without a network"
      diff <(squash "$r/etc/fstab") <(expected_fstab car) || fail "car fstab"
    fi
  done
}

# Fakes for --to-car as the maintainer runs it on the Pi (no --dry-run): mount and systemctl reboot are recorded, not done.
mkdir -p "$tmp/carbin"
# shellcheck disable=SC2016  # the fakes are written literally
# mount also keeps the root's state (rw or ro) in $CALLS.state; LN_FAIL and SYSTEMCTL_FAIL make ln and systemctl fail.
printf '#!/bin/sh\necho "mount $*" >> "$CALLS"\ncase "$*" in *remount,rw*) echo rw > "$CALLS.state" ;; *remount,ro*) echo ro > "$CALLS.state" ;; esac\n' > "$tmp/carbin/mount"
# shellcheck disable=SC2016  # the fakes are written literally
printf '#!/bin/sh\n[ "$1" = reboot ] && { echo "systemctl reboot" >> "$CALLS"; exit 0; }\n[ -z "${SYSTEMCTL_FAIL:-}" ] || exit 1\nexec %s "$@"\n' "$(command -v systemctl)" > "$tmp/carbin/systemctl"
# shellcheck disable=SC2016  # the fakes are written literally
printf '#!/bin/sh\n[ -z "${LN_FAIL:-}" ] || exit 1\nexec %s "$@"\n' "$(command -v ln)" > "$tmp/carbin/ln"
chmod 755 "$tmp/carbin/mount" "$tmp/carbin/systemctl" "$tmp/carbin/ln"
to_car() {
  rc=0; : > "$tmp/calls"; rm -f "$tmp/calls.state"
  CALLS="$tmp/calls" PATH="$tmp/carbin:$tmp/bin:$PATH" bash "$tune" --root "$1" --disk "$2" --to-car > "$tmp/out" 2>&1 || rc=$?
}
# rest_of ROOT IMG: everything --to-car must leave alone, which is all but the unit links, the profile and the log.
rest_of() {
  sfdisk -d "$2"; blkid -o value -s UUID "${2}3"
  (cd "$1" && find . \( -path ./etc/systemd/system -o -path ./etc/systemd/user -o -path ./etc/oneauto/profile -o -path ./var/lib/oneauto-tune/log \) -prune \
    -o -type f -exec md5sum {} + -o -printf '%y %p %l\n' | sort)
}

# R56a: car is a conversion of a finished, deployed dev card; only the services step is redone, for car.
to_car_masks_network_and_ssh() {
  local r="$tmp/c" img="$tmp/c.img" before
  new_root "$r" dev; new_disk "$img" 512M
  run "$r" "$img"; [ "$rc" = 0 ] || fail "dev tune exited $rc"
  assert_units "$r" dev
  # Not deployed yet: refused before it touches anything, as a car card could never get OneAuto.
  to_car "$r" "$img"
  { [ "$rc" != 0 ] && grep -q 'legacy/tools/deploy.sh' "$tmp/out"; } || fail "--to-car ran without OneAuto installed: $(cat "$tmp/out")"
  { [ ! -s "$tmp/calls" ] && [ "$(cat "$r/etc/oneauto/profile")" = dev ]; } || fail "a refused --to-car changed the card: $(cat "$tmp/calls")"
  mkdir -p "$r/usr/local/bin"; printf '#!/bin/sh\n' > "$r/usr/local/bin/oneauto"; chmod 755 "$r/usr/local/bin/oneauto"
  before="$(rest_of "$r" "$img")"
  to_car "$r" "$img"; [ "$rc" = 0 ] || { cat "$tmp/out"; fail "--to-car exited $rc"; }
  [ "$(cat "$r/etc/oneauto/profile")" = car ] || fail "--to-car did not write the car profile"
  assert_units "$r" car
  [ "$(rest_of "$r" "$img")" = "$before" ] || { diff <(echo "$before") <(rest_of "$r" "$img"); fail "--to-car changed more than the units and the profile"; }
  [ "$(cat "$tmp/calls")" = "$(printf 'mount -o remount,rw /\nmount -o remount,ro /\nsystemctl reboot')" ] || fail "--to-car is not: remount rw, remount ro, reboot: $(cat "$tmp/calls")"
  log_of "$r" | tail -n 4 | grep -q 'services: done' || fail "--to-car did not redo the services step: $(log_of "$r" | tail -n 4)"
}

to_car_is_idempotent() {
  local r="$tmp/c" img="$tmp/c.img" before   # converted by to_car_masks_network_and_ssh
  state() { rest_of "$r" "$img"; (cd "$r" && find etc/systemd -printf '%y %p %l\n' | sort); cat "$r/etc/oneauto/profile"; }
  before="$(state)"
  to_car "$r" "$img"; [ "$rc" = 0 ] || { cat "$tmp/out"; fail "a second --to-car exited $rc"; }
  [ "$(state)" = "$before" ] || { diff <(echo "$before") <(state); fail "a second --to-car changed the card"; }
  assert_units "$r" car
  [ "$(cat "$tmp/calls")" = "$(printf 'mount -o remount,rw /\nmount -o remount,ro /\nsystemctl reboot')" ] || fail "a second --to-car: $(cat "$tmp/calls")"
}

eeprom_failure_is_not_fatal() {
  local r="$tmp/e" img="$tmp/e.img"
  new_root "$r" dev; new_disk "$img" 512M
  EEPROM_RC=1 run "$r" "$img"
  [ "$rc" = 0 ] || { cat "$tmp/out"; fail "an EEPROM failure failed the run ($rc)"; }
  log_of "$r" | grep -q 'eeprom: .*failed' || fail "EEPROM failure not logged"
  [ -e "$r/var/lib/oneauto-tune/cmdline.done" ] || fail "the run stopped at the EEPROM failure"
  # Without the tool at all, the same.
  new_root "$r" dev; new_disk "$img" 512M
  rc=0; PATH=/usr/sbin:/usr/bin:/sbin:/bin bash "$tune" --root "$r" --disk "$img" --dry-run > "$tmp/out" 2>&1 || rc=$?
  [ "$rc" = 0 ] || fail "a missing rpi-eeprom-config failed the run ($rc)"
  log_of "$r" | grep -q 'eeprom: .*failed' || fail "missing rpi-eeprom-config not logged"
}

# R76: a --to-car that fails after the rw remount, by set -e or in its step, leaves the root ro and does not reboot.
to_car_failure_restores_ro() {
  local r="$tmp/c" img="$tmp/c.img" how   # the deployed card of to_car_is_idempotent
  for how in LN_FAIL SYSTEMCTL_FAIL; do
    if [ "$how" = LN_FAIL ]; then LN_FAIL=1 to_car "$r" "$img"; else SYSTEMCTL_FAIL=1 to_car "$r" "$img"; fi
    [ "$rc" != 0 ] || fail "to_car_failure_restores_ro ($how): exited 0"
    [ "$(cat "$tmp/calls.state" 2>/dev/null)" = ro ] || fail "to_car_failure_restores_ro ($how): the root is left $(cat "$tmp/calls.state" 2>/dev/null): $(cat "$tmp/calls")"
    ! grep -q reboot "$tmp/calls" || fail "to_car_failure_restores_ro ($how): rebooted after a failure"
    log_of "$r" | tail -n 1 | grep -q 'to-car: failed; root returned to read-only' || fail "to_car_failure_restores_ro ($how): last log line: $(log_of "$r" | tail -n 1)"
  done
  log_of "$r" | tail -n 4 | grep -q 'services: failed' || fail "to_car_failure_restores_ro: the failed step is not logged"
  ! log_of "$r" | tail -n 4 | grep -q 'nothing to do' || fail "to_car_failure_restores_ro: 'nothing to do' after a failed step"
}

# M3: a bootloader that already holds R59's values (a re-flashed card, a re-run) is not written again.
eeprom_already_set_skips_apply() {
  local r="$tmp/m" set="$tmp/eeprom-set.conf"
  new_root "$r" dev
  printf '[all]\nBOOT_UART=0\nBOOT_ORDER=0xf1\nNET_INSTALL_ENABLED=0\nNET_INSTALL_AT_POWER_ON=0\nENABLE_SELF_UPDATE=0\nFREEZE_VERSION=1\n' > "$set"
  # eeprom_step CUR: the step as on the Pi (not a dry run), the bootloader holding the file CUR (or the default).
  eeprom_step() {
    : > "$tmp/eeprom-args"; rc=0
    (export PATH="$tmp/bin:$PATH" EEPROM_ARGS="$tmp/eeprom-args" EEPROM_CUR="$1"
     # shellcheck source=/dev/null
     source "$tune"
     # shellcheck disable=SC2034  # read by the sourced step_eeprom
     ROOT="$r" dry=0 state="$r/var/lib/oneauto-tune" logf="$r/var/lib/oneauto-tune/log"
     mkdir -p "$state"; step_eeprom) > /dev/null 2>&1 || rc=$?
  }
  eeprom_step "$set"; [ "$rc" = 0 ] || fail "eeprom_already_set_skips_apply: the step exited $rc"
  ! grep -q -- '--apply' "$tmp/eeprom-args" || fail "eeprom_already_set_skips_apply: applied a config that is already set"
  log_of "$r" | grep -qx '.* eeprom: already set' || fail "eeprom_already_set_skips_apply: no 'eeprom: already set': $(log_of "$r")"
  [ -s "$r/var/lib/oneauto/eeprom-before.conf" ] || fail "eeprom_already_set_skips_apply: no backup"
  eeprom_step ""; [ "$rc" = 0 ] || fail "eeprom_already_set_skips_apply: the default config exited $rc"
  grep -qx -- "rpi-eeprom-config --apply $r/var/lib/oneauto-tune/eeprom.conf" "$tmp/eeprom-args" || fail "eeprom_already_set_skips_apply: the default config was not applied: $(cat "$tmp/eeprom-args")"
}

cmdline_final_is_ro_quiet() {
  local c; c="$(cat "$tmp/r1/boot/firmware/cmdline.txt")"
  [ "$(wc -l < "$tmp/r1/boot/firmware/cmdline.txt")" = 1 ] || fail "cmdline.txt is not one line"
  [[ " $c " == *" ro quiet loglevel=0 cloud-init=disabled "* ]] || fail "cmdline lacks 'ro quiet loglevel=0 cloud-init=disabled': $c"
  for t in fastboot splash console=serial0,115200 rw resize loglevel=3 plymouth.ignore-serial-consoles; do
    [[ " $c " != *" $t "* ]] || fail "cmdline still has $t: $c"
  done
  for t in "root=PARTUUID=$id-02" console=tty1 rootfstype=ext4 rootwait; do
    [[ " $c " == *" $t "* ]] || fail "cmdline lost $t: $c"
  done
  [ "$(grep -o 'quiet' <<<"$c" | wc -l)" = 1 ] || fail "quiet twice: $c"
  # R63: systemd-fsck repairs p3 after a bad power pull instead of leaving it unmounted.
  [ "$(grep -o 'fsck.repair=[a-z]*' <<<"$c")" = fsck.repair=yes ] || fail "cmdline needs fsck.repair=yes once: $c"
  grep -qx 'auto_initramfs=0' "$tmp/r1/boot/firmware/config.txt" || fail "config.txt lacks auto_initramfs=0"
  ! grep -q 'auto_initramfs=1' "$tmp/r1/boot/firmware/config.txt" || fail "config.txt still loads the initramfs"
  grep -qx 'arm_freq=2000' "$tmp/r1/boot/firmware/config.txt" || fail "config.txt lost its other lines"
}

no_room_for_p3_is_reported() {
  local r="$tmp/n" img="$tmp/n.img" fstab cmdline
  new_root "$r" dev; new_disk "$img" 512M +
  fstab="$(cat "$r/etc/fstab")"; cmdline="$(cat "$r/boot/firmware/cmdline.txt")"
  run "$r" "$img"
  [ "$rc" != 0 ] || fail "no room for p3 was not reported in the exit status"
  log_of "$r" | grep -q 'data: no room for the data partition' || fail "no clear error: $(log_of "$r")"
  ! part "$img" 3 | grep -q . || fail "a p3 appeared"
  [ "$(cat "$r/etc/fstab")" = "$fstab" ] || fail "fstab changed without a data partition"
  [ "$(cat "$r/boot/firmware/cmdline.txt")" = "$cmdline" ] || fail "cmdline changed without a data partition"
  log_of "$r" | grep -q 'fstab: skipped' || fail "fstab step not reported as skipped"
  log_of "$r" | grep -q 'cmdline: skipped' || fail "cmdline step not reported as skipped"
  # The rest of the tune still applies to the read-write system.
  [ -e "$r/var/lib/oneauto-tune/services.done" ] || fail "services skipped"
  [ -e "$r/etc/cloud/cloud-init.disabled" ] || fail "cloud-init left enabled"
  # OneAuto keeps its settings on the read-write root instead.
  [ "$(stat -c %u:%g "$r/var/lib/oneauto")" = 999:996 ] || fail "/var/lib/oneauto on the root is not oneauto:oneauto"
}

early_reserves_p3_and_grows_p2() {
  local r="$tmp/y" img="$tmp/y.img" s2 z2 s3 z3 total=$((1024 * 2048))
  new_root "$r" dev; new_disk "$img" 1G
  local pinned; pinned="$(pins "$img")"
  run "$r" "$img" --early; [ "$rc" = 0 ] || { cat "$tmp/out"; fail "--early exited $rc"; }
  [ "$(pins "$img")" = "$pinned" ] || { diff <(echo "$pinned") <(pins "$img"); fail "--early changed p1 or p2's start, type or flags"; }
  read -r s3 z3 < <(part "$img" 3) || fail "--early reserved no p3"
  read -r s2 z2 < <(part "$img" 2)
  [ "$z3" = $((256 * 2048)) ] || fail "p3 is $((z3 / 2048)) MiB, not 256"
  [ $((s3 + z3)) = "$total" ] || fail "p3 is not at the end of the card"
  [ $((s2 + z2)) = "$s3" ] || fail "p2 does not grow up to p3 (p2 ends $((s2 + z2)), p3 starts $s3)"
  [ $((s3 % 2048)) = 0 ] || fail "p3 is not 1 MiB aligned"
  [ ! -e "${img}3" ] || fail "--early formatted p3"
  [ ! -e "$r/var/lib/oneauto-tune/services.done" ] || fail "--early ran the tune on a fresh boot"
  local before; before="$(sfdisk -d "$img")"
  run "$r" "$img" --early
  [ "$(sfdisk -d "$img")" = "$before" ] || fail "a second --early changed the partition table"
  # The full run then formats the reserved p3 as it is.
  run "$r" "$img"; [ "$rc" = 0 ] || fail "run after --early exited $rc"
  [ "$(part "$img" 3)" = "$s3 $z3" ] || fail "the full run moved p3"
  blkid "${img}3" | grep -q 'LABEL="oneauto-data"' || fail "the reserved p3 was not formatted"
  [ "$(pins "$img")" = "$pinned" ] || fail "the full run changed p1 or p2's start, type or flags"
}

# Without --early (bootcmd could not run it), the full run still grows p2 up to p3.
full_run_grows_p2() {
  local r="$tmp/g" img="$tmp/g.img" s2 z2 s3 z3 pinned
  new_root "$r" dev; new_disk "$img" 1G
  pinned="$(pins "$img")"
  run "$r" "$img"; [ "$rc" = 0 ] || { cat "$tmp/out"; fail "full run exited $rc"; }
  read -r s3 z3 < <(part "$img" 3) || fail "no p3"
  read -r s2 z2 < <(part "$img" 2)
  [ $((s3 + z3)) = $((1024 * 2048)) ] || fail "p3 is not at the end of the card"
  [ "$z3" = $((256 * 2048)) ] || fail "p3 is not 256 MiB"
  [ $((s2 + z2)) = "$s3" ] || fail "the full run left p2 at $((z2 / 2048)) MiB, short of p3"
  [ "$(pins "$img")" = "$pinned" ] || { diff <(echo "$pinned") <(pins "$img"); fail "the full run changed p1 or p2's start, type or flags"; }
}

# A finished root whose markers are gone: the re-run must not format the p3 that fstab mounts.
rerun_without_markers_keeps_p3() {
  local r="$tmp/k" img="$tmp/k.img" uuid
  new_root "$r" dev; new_disk "$img" 512M
  run "$r" "$img"; [ "$rc" = 0 ] || fail "first run exited $rc"
  uuid="$(blkid -o value -s UUID "${img}3")"
  rm -rf "$r/var/lib/oneauto-tune"
  run "$r" "$img"; [ "$rc" = 0 ] || fail "re-run without markers exited $rc"
  [ "$(blkid -o value -s UUID "${img}3")" = "$uuid" ] || fail "the re-run formatted p3 again"
  diff <(squash "$r/etc/fstab") <(expected_fstab dev) || fail "re-run without markers: fstab"
}

# The read-only switch waits for the steps a read-only root needs done first.
ro_switch_waits_for_machine_id() {
  local r="$tmp/w" img="$tmp/w.img"
  new_root "$r" dev; new_disk "$img" 512M
  rm "$r/etc/machine-id"; mkdir "$r/etc/machine-id" # makes the machine-id step fail
  run "$r" "$img"
  [ "$rc" != 0 ] || fail "a failed machine-id step was not reported"
  log_of "$r" | grep -q 'cmdline: skipped' || fail "the ro switch did not wait for machine-id"
  grep -q ' / .* defaults,noatime 0 1$' "$r/etc/fstab" || fail "root went read-only without a machine id"
  ! grep -qw ro "$r/boot/firmware/cmdline.txt" || fail "cmdline went ro without a machine id"
}

dry_run_refuses_real_targets() {
  rc=0; bash "$tune" --dry-run --root / --disk "$tmp/d1.img" > "$tmp/out" 2>&1 || rc=$?
  [ "$rc" != 0 ] || fail "--dry-run ran against the live root"
  rc=0; bash "$tune" --dry-run --root "$tmp/r1" --disk /dev/null > "$tmp/out" 2>&1 || rc=$?
  [ "$rc" != 0 ] || fail "--dry-run ran against a device"
  echo phone > "$tmp/r1/etc/oneauto/profile"
  rc=0; bash "$tune" --dry-run --root "$tmp/r1" --disk "$tmp/d1.img" > "$tmp/out" 2>&1 || rc=$?
  if [ "$rc" = 0 ] || ! grep -q 'unknown profile' "$tmp/out"; then fail "an unknown profile was accepted"; fi
}

# The whole first boot, as one chain: prepare-bootfs.sh on the boot partition, then --early, then the full run.
m4_end_to_end_dry_run() {
  local r="$tmp/e" img="$tmp/e.img" b="$tmp/e-boot" pinned c s
  new_root "$r" dev; new_disk "$img" 1G
  pinned="$(pins "$img")"
  # A stock Pi OS Lite boot partition (resize and the serial console included), with this card's PARTUUID.
  rm -rf "$b"; mkdir -p "$b"
  printf 'console=serial0,115200 console=tty1 root=PARTUUID=%s-02 rootfstype=ext4 fsck.repair=yes rootwait resize quiet splash plymouth.ignore-serial-consoles fastboot\n' "$id" > "$b/cmdline.txt"
  printf 'dtoverlay=vc4-kms-v3d\nauto_initramfs=1\n[all]\n' > "$b/config.txt"
  echo 'ssh-ed25519 AAAAFake test@mac' > "$tmp/e.pub"
  SSH_PUBKEY_FILE="$tmp/e.pub" bash "$here/prepare-bootfs.sh" --profile dev "$b" > /dev/null
  grep -qx '      dev' "$b/user-data" || fail "user-data does not seed the dev profile"
  # The card's boot partition is the fake root's /boot/firmware.
  cp "$b/cmdline.txt" "$b/config.txt" "$r/boot/firmware/"
  run "$r" "$img" --early; [ "$rc" = 0 ] || { cat "$tmp/out"; fail "--early exited $rc"; }
  run "$r" "$img"; [ "$rc" = 0 ] || { cat "$tmp/out"; fail "full run exited $rc"; }
  diff <(squash "$r/etc/fstab") <(expected_fstab dev) || fail "e2e: fstab"
  c="$(cat "$r/boot/firmware/cmdline.txt")"
  for t in ro quiet loglevel=0 fsck.repair=yes cloud-init=disabled "root=PARTUUID=$id-02"; do
    [[ " $c " == *" $t "* ]] || fail "e2e: cmdline lacks $t: $c"
  done
  for t in fastboot resize splash rw console=serial0,115200 loglevel=3 plymouth.ignore-serial-consoles; do
    [[ " $c " != *" $t "* ]] || fail "e2e: cmdline still has $t: $c"
  done
  grep -qx 'auto_initramfs=0' "$r/boot/firmware/config.txt" || fail "e2e: auto_initramfs=0 missing"
  ! grep -q 'auto_initramfs=1' "$r/boot/firmware/config.txt" || fail "e2e: auto_initramfs=1 left"
  s="$r/etc/systemd/system"
  for u in ssh NetworkManager wpa_supplicant avahi-daemon systemd-timesyncd; do
    [ -L "$s/multi-user.target.wants/$u.service" ] || fail "e2e: dev profile lost $u"
    [ ! -L "$s/$u.service" ] || fail "e2e: $u masked in dev"
  done
  [ ! -e "$s/multi-user.target.wants/cron.service" ] || fail "e2e: cron still enabled"
  read -r s3 z3 < <(part "$img" 3) || fail "e2e: no p3"
  [ $((s3 + z3)) = $((1024 * 2048)) ] || fail "e2e: p3 not at the end of the card"
  [ "$(pins "$img")" = "$pinned" ] || fail "e2e: p1 or p2's start changed"
  blkid "${img}3" | grep -q 'LABEL="oneauto-data"' || fail "e2e: p3 not formatted"
}

partdev_names
tune_creates_p3_and_fstab
tune_is_idempotent_and_resumes
fstab_data_partition_is_nofail_with_timeout
services_per_profile
to_car_masks_network_and_ssh
to_car_is_idempotent
to_car_failure_restores_ro
eeprom_failure_is_not_fatal
eeprom_already_set_skips_apply
cmdline_final_is_ro_quiet
no_room_for_p3_is_reported
early_reserves_p3_and_grows_p2
full_run_grows_p2
rerun_without_markers_keeps_p3
ro_switch_waits_for_machine_id
dry_run_refuses_real_targets
m4_end_to_end_dry_run
echo "m4-tune checks passed"
