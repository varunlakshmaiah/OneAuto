#!/usr/bin/env bash
# OneAuto first-boot finaliser (M4; rulings R56-R59, R61): turns a freshly set-up Pi OS Lite into a fast-booting
# system with a read-only root and a small ext4 data partition (p3) at /var/lib/oneauto.
# cloud-init runs it from the boot partition (legacy/image/prepare-bootfs.sh copies it there):
#   bootcmd: m4-tune.sh --early  puts p3's entry in the last 256 MiB of the card and grows p2 up to it (R58: the
#            seed removes the image's ' resize', so the initramfs no longer grows p2 to the whole card). On a
#            later boot it finishes a run that was interrupted.
#   runcmd:  m4-tune.sh          the steps below, last; it reboots when it changed anything.
# Each step leaves a marker in /var/lib/oneauto-tune, so a re-run skips finished steps. Until the cmdline step
# the system stays a normal read-write Pi OS; that step switches the root to read-only.
# Usage: m4-tune.sh [--root DIR] [--disk DEV] [--dry-run] [--early | --to-car]
#   --disk: the disk holding p1 (boot) and p2 (root); found from the root mount when not given.
#   --to-car: makes a finished, deployed dev card a car card (R56a): writes the car profile, redoes only the
#            services step, and reboots read-only. Run on the Pi: sudo bash OneAuto/legacy/image/m4-tune.sh --to-car
#   --dry-run: a fake root and a disk image file (tests); no kernel partition updates, EEPROM writes or reboot.
# Log: /var/log/oneauto-tune.log (kept in /var/lib/oneauto-tune/log, since /var/log becomes a tmpfs) and the journal.
set -euo pipefail
shopt -s inherit_errexit

steps=(services eeprom data fstab journald machine-id tmpfs-links cmdline cloud-init)
MiB=2048 # in 512-byte sectors

# partdev DISK N: the kernel's (and sfdisk's) name for partition N of DISK.
partdev() { case "$1" in *[0-9]) echo "${1}p$2" ;; *) echo "$1$2" ;; esac; }

die() { echo "m4-tune: $*" >&2; exit 2; }

log() {
  printf '%s %s\n' "$(date -u +%FT%TZ)" "$*" >> "$logf"
  echo "oneauto-tune: $*"
  logger -t oneauto-tune -- "$*" 2>/dev/null || true
}

# kernel CMD...: runs CMD only on the real system; its output goes to the log.
kernel() { if [ "$dry" = 0 ]; then "$@" >> "$logf" 2>&1; fi; }

# part N: "start size" of partition N, in sectors; nothing when it is absent.
part() { sfdisk -d "$disk" | awk -v d="$(partdev "$disk" "$1") :" 'index($0, d) == 1 { gsub(/[=,]/, " "); print $4, $6 }'; }

# put FILE: replaces FILE with stdin by a rename, so a power cut leaves the old or the new file, never half of one.
put() { cat > "$1.new"; sync "$1.new"; mv -f "$1.new" "$1"; sync "$(dirname "$1")"; }

# p3 goes at the end of the card: 256 MiB, or what is free after p2 down to 64 MiB (R57).
reserve_p3() {
  local s2 z2 total free avail size
  [ -z "$(part 3)" ] || return 0
  read -r s2 z2 < <(part 2)
  total="$(sfdisk -l "$disk" | awk '/^Disk / && !n++ {print $(NF - 1)}')"
  free=$(((s2 + z2 + MiB - 1) / MiB * MiB))
  avail=$(((total - free) / MiB * MiB))
  size=$((avail < 256 * MiB ? avail : 256 * MiB))
  if [ "$size" -lt $((64 * MiB)) ]; then
    log "data: no room for the data partition: $((avail > 0 ? avail / MiB : 0)) MiB free after p2, 64 MiB needed; the root stays read-write"
    return 1
  fi
  echo "start=$((free + avail - size)), size=$size, type=83" | sfdisk -q --append --no-reread --no-tell-kernel "$disk"
  sync "$disk" # sfdisk skips its own fsync with --no-tell-kernel
  [ -b "$(partdev "$disk" 3)" ] || kernel partx --add --nr 3 "$disk"
  log "data: p3 reserved: $((size / MiB)) MiB at the end of the card"
}

# p2 grows into the gap before p3 (sfdisk's "+" stops at the next partition), then its filesystem, online.
grow_p2() {
  local s2 z2 s3 z3
  read -r s2 z2 < <(part 2)
  read -r s3 z3 < <(part 3) || return 0
  if [ $((s3 - s2 - z2)) -ge "$MiB" ]; then
    echo ', +' | sfdisk -q -N 2 --no-reread --no-tell-kernel "$disk"
    sync "$disk" # the bigger p2 must be on the card before its filesystem grows past the old end
    log "early: p2 grown to $(((s3 - s2) / MiB)) MiB"
  fi
  kernel partx --update --nr 2 "$disk"
  kernel resize2fs "$(partdev "$disk" 2)"
}

# R57. Until the last step p1 and p2 keep Pi OS's options, so an interrupted run still boots read-write.
# R57a: p3's device timeout counts from the start of the boot, so it is 10 s: a slow coldplug on a healthy card
# must not leave p3 unmounted (OneAuto on its defaults) for the whole boot. It only costs time when p3 is absent.
write_fstab() {
  local id boot='defaults 0 2' root='defaults,noatime 0 1'
  if [ "${1:-}" = final ]; then boot='ro,noauto,nofail 0 0' root='ro,noatime 0 0'; fi
  id="$(sfdisk --disk-id "$disk")"; id="${id#0x}"
  {
    cat <<EOF
proc                  /proc             proc   defaults 0 0
PARTUUID=$id-01  /boot/firmware    vfat   $boot
PARTUUID=$id-02  /                 ext4   $root
PARTUUID=$id-03  /var/lib/oneauto  ext4   rw,noatime,nodev,nosuid,noexec,errors=remount-ro,nofail,x-systemd.device-timeout=10s 0 2
tmpfs                 /var/log          tmpfs  mode=0755,size=16m 0 0
tmpfs                 /var/tmp          tmpfs  mode=1777,size=16m 0 0
tmpfs                 /var/lib/systemd  tmpfs  mode=0755,size=4m 0 0
EOF
    [ "$profile" = car ] || echo 'tmpfs                 /var/lib/NetworkManager  tmpfs  mode=0700,size=4m 0 0'
  } | put "$ROOT/etc/fstab"
}

# Research section 3.2, per profile (R56). dev keeps avahi: legacy/tools/deploy.sh reaches the Pi as oneauto.local.
step_services() {
  local off=(NetworkManager-wait-online.service apt-daily.timer apt-daily-upgrade.timer man-db.timer
    e2scrub_all.timer e2scrub_reap.service fstrim.timer dpkg-db-backup.timer logrotate.timer
    rpi-eeprom-update.service keyboard-setup.service console-setup.service raspi-config.service
    userconfig.service rpi-resize.service sshswitch.service udisks2.service cron.service polkit.service
    bluetooth.service hciuart.service)
  local mask=(systemd-zram-setup@zram0.service dev-zram0.swap)
  if [ "$profile" = car ]; then
    off+=(avahi-daemon.service avahi-daemon.socket)
    mask+=(NetworkManager.service wpa_supplicant.service ssh.service ssh.socket bluetooth.service
      hciuart.service bthelper@.service systemd-timesyncd.service)
  fi
  # A unit the image lacks is reported and skipped; systemctl still exits 0.
  {
    systemctl --root="$ROOT" -q disable "${off[@]}" "${mask[@]}"
    systemctl --root="$ROOT" -q --global disable rpi-connect.service rpi-connect-wayvnc.service
    systemctl --root="$ROOT" -q mask "${mask[@]}"
  } >> "$logf" 2>&1
}

# R59. Never fatal: an old bootloader or a missing rpi-eeprom-config only costs boot time.
step_eeprom() {
  local cur new="$state/eeprom.conf" before="$ROOT/var/lib/oneauto/eeprom-before.conf" k have=1
  local want=(BOOT_ORDER=0xf1 NET_INSTALL_ENABLED=0 NET_INSTALL_AT_POWER_ON=0 ENABLE_SELF_UPDATE=0 FREEZE_VERSION=1)
  if ! cur="$(rpi-eeprom-config 2>> "$logf")"; then
    log "eeprom: reading the bootloader config failed (rpi-eeprom-config missing or unsupported); not fatal"
    return 3
  fi
  mkdir -p "$ROOT/var/lib/oneauto"
  [ -s "$before" ] || printf '%s\n' "$cur" | put "$before" # the data step copies it onto p3
  # Already R59's values (a re-flashed card, a re-run): no EEPROM write.
  for k in "${want[@]}"; do grep -qx "$k" <<< "$cur" || have=0; done
  if [ "$have" = 1 ]; then log "eeprom: already set"; return 0; fi
  {
    grep -vE '^(BOOT_ORDER|NET_INSTALL_ENABLED|NET_INSTALL_AT_POWER_ON|ENABLE_SELF_UPDATE|FREEZE_VERSION)=' <<< "$cur" || true
    printf '[all]\n'; printf '%s\n' "${want[@]}"
  } > "$new"
  if [ "$dry" = 1 ]; then log "eeprom: --dry-run, not applying $new"; return 0; fi
  if ! rpi-eeprom-config --apply "$new" >> "$logf" 2>&1; then
    log "eeprom: rpi-eeprom-config --apply failed; not fatal"
    return 3
  fi
  log "eeprom: applied at the next boot; revert with: sudo rpi-eeprom-config --apply /var/lib/oneauto/eeprom-before.conf"
}

# p3 starts with what /var/lib/oneauto holds on the root (the EEPROM backup), all owned by oneauto. No cache directory:
# fontconfig's cache is on the tmpfs (/run/oneauto/cache, R111), never on p3.
step_data() {
  local owner s3 z3 p3
  if awk '$1 !~ /^#/ && $2 == "/var/lib/oneauto" {f = 1} END {exit !f}' "$ROOT/etc/fstab"; then
    log "data: /var/lib/oneauto is already in fstab; p3 is in use, so it is not formatted"
    return 0
  fi
  owner="$(awk -F: '$1 == "oneauto" {print $3}' "$ROOT/etc/passwd"):$(awk -F: '$1 == "oneauto" {print $3}' "$ROOT/etc/group")"
  [[ "$owner" == [0-9]*:[0-9]* ]] || { log "data: no oneauto user and group in /etc/passwd and /etc/group"; return 1; }
  # Without p3, OneAuto keeps its settings here on the read-write root; with it, mkfs -d copies this onto p3.
  mkdir -p "$ROOT/var/lib/oneauto"
  chown -R "$owner" "$ROOT/var/lib/oneauto"
  reserve_p3
  grow_p2 # again here: bootcmd's --early may not have run, or its partx or resize2fs may have failed
  read -r s3 z3 < <(part 3)
  p3="$(partdev "$disk" 3)"
  if [ "$dry" = 0 ]; then
    [ -b "$p3" ] || partx --add --nr 3 "$disk"
    udevadm settle
  fi
  mkfs.ext4 -q -F -L oneauto-data -d "$ROOT/var/lib/oneauto" \
    -E "root_owner=$owner,lazy_itable_init=0,lazy_journal_init=0" "$p3" "$((z3 / 2))k"
  log "data: p3 formatted: ext4 oneauto-data, $((z3 / MiB)) MiB"
}

step_fstab() {
  [ -e "$state/data.done" ] || { log "fstab: skipped, no data partition"; return 3; }
  write_fstab
  mkdir -p "$ROOT/etc/tmpfiles.d"
  echo 'L /var/log/oneauto-tune.log - - - - /var/lib/oneauto-tune/log' | put "$ROOT/etc/tmpfiles.d/oneauto-tune.conf"
}

step_journald() {
  mkdir -p "$ROOT/etc/systemd/journald.conf.d"
  printf '[Journal]\nStorage=volatile\n' | put "$ROOT/etc/systemd/journald.conf.d/oneauto.conf"
}

step_machine_id() {
  local f="$ROOT/etc/machine-id"
  # On the first boot systemd may still have its id mounted over the image's "uninitialized": write it down.
  if mountpoint -q "$f"; then systemd-machine-id-setup --root="$ROOT" --commit; fi
  if ! grep -qxE '[0-9a-f]{32}' "$f"; then
    : > "$f"
    systemd-machine-id-setup --root="$ROOT" >> "$logf" 2>&1
  fi
  grep -qxE '[0-9a-f]{32}' "$f"
}

step_tmpfs_links() {
  [ "$profile" = dev ] || return 0
  ln -sfn /run/NetworkManager/resolv.conf "$ROOT/etc/resolv.conf.new"
  mv -fT "$ROOT/etc/resolv.conf.new" "$ROOT/etc/resolv.conf"
}

# The switch to read-only. The cmdline goes first: cut off before the fstab, the next boot is still read-write.
step_cmdline() {
  local t
  [ -e "$state/fstab.done" ] || { log "cmdline: skipped, no data partition; the root stays read-write"; return 3; }
  for t in machine-id tmpfs-links; do # what a read-only root can no longer do for itself
    [ -e "$state/$t.done" ] || { log "cmdline: skipped, $t is not done; the root stays read-write"; return 3; }
  done
  local f="$ROOT/boot/firmware/cmdline.txt" c="$ROOT/boot/firmware/config.txt" old=() keep=()
  read -r -a old < "$f" || true
  for t in "${old[@]}"; do
    case "$t" in
      console=serial* | console=ttyAMA* | console=ttyS* | splash | plymouth.* | fastboot | ro | rw | quiet | \
        loglevel=* | logo.nologo | vt.global_cursor_default=* | cloud-init=* | resize | fsck.repair=*) ;;
      *) keep+=("$t") ;;
    esac
  done
  case " ${keep[*]} " in *" root="*) ;; *) log "cmdline: no root= in $f, left alone"; return 1 ;; esac
  # R61: no fastboot; systemd-fsck would read it as fsck.mode=skip and skip p3's check too.
  # R63: fsck.repair=yes, so a power pull that damages p3 gets it repaired, not left unmounted.
  echo "${keep[*]} fsck.repair=yes logo.nologo vt.global_cursor_default=0 ro quiet loglevel=0 cloud-init=disabled" | put "$f"
  if grep -q '^auto_initramfs=' "$c"; then
    sed 's/^auto_initramfs=.*/auto_initramfs=0/' "$c"
  else
    cat "$c"; printf '[all]\nauto_initramfs=0\n'
  fi | put "$c"
  write_fstab final
  log "cmdline: the root is read-only from the next boot"
}

step_cloud_init() { mkdir -p "$ROOT/etc/cloud"; touch "$ROOT/etc/cloud/cloud-init.disabled"; }

main() {
  export LC_ALL=C # sfdisk's and blkid's output is parsed
  ROOT=/ disk="" dry=0 early=0 to_car=0
  while [ "$#" -gt 0 ]; do
    case "$1" in
      --root) ROOT="${2:?--root needs a directory}"; shift 2 ;;
      --disk) disk="${2:?--disk needs a device}"; shift 2 ;;
      --dry-run) dry=1; shift ;;
      --early) early=1; shift ;;
      --to-car) to_car=1; shift ;;
      *) die "usage: m4-tune.sh [--root DIR] [--disk DEV] [--dry-run] [--early | --to-car]" ;;
    esac
  done
  if [ "$dry" = 1 ]; then
    [ "$(cd "$ROOT" && pwd -P)" != / ] || die "--dry-run needs a fake --root, not /"
    [ -f "$disk" ] || die "--dry-run needs --disk IMAGE-FILE"
  elif [ -z "$disk" ]; then
    [ "$ROOT" = / ] || die "--disk is needed with --root"
    local mm; mm="$(findmnt -no MAJ:MIN /)"
    [ "$(cat "/sys/dev/block/$mm/partition" 2> /dev/null)" = 2 ] || die "the root is not partition 2 of its disk"
    disk="/dev/$(basename "$(readlink -f "/sys/dev/block/$mm/..")")"
  fi
  state="$ROOT/var/lib/oneauto-tune" logf="$ROOT/var/lib/oneauto-tune/log"
  if [ "$to_car" = 1 ]; then
    # A car card has no SSH, so without OneAuto it could only be re-flashed.
    [ -x "$ROOT/usr/local/bin/oneauto" ] || die "--to-car: OneAuto is not installed; run legacy/tools/deploy.sh first"
    if [ "$dry" = 0 ]; then
      mount -o remount,rw / # a finished card's root is read-only; nothing below touches /boot/firmware
      # Any exit before the reboot (set -e, die, a failed step) puts the root back to read-only.
      trap 'log "to-car: failed; root returned to read-only" || true; sync; mount -o remount,ro / || echo "m4-tune: / stays read-write until the next boot" >&2' EXIT
    fi
    mkdir -p "$ROOT/etc/oneauto" "$state"
    echo car | put "$ROOT/etc/oneauto/profile"
    rm -f "$state/services.done"
    steps=(services)
  fi
  mkdir -p "$state" "$ROOT/var/log"
  ln -sfn /var/lib/oneauto-tune/log "$ROOT/var/log/oneauto-tune.log"
  profile="$(cat "$ROOT/etc/oneauto/profile" 2> /dev/null || echo dev)"
  case "$profile" in dev | car) ;; *) die "unknown profile '$profile' in /etc/oneauto/profile (dev or car)" ;; esac

  # --early on a boot before the tune started: only make room for p3. Never fails the boot; a missing p3 is
  # reported by the data step. A run that was cut off (it started, or cloud-init's runcmd did) is finished.
  if [ "$early" = 1 ] && [ ! -e "$state/started" ] && [ ! -e "$ROOT/var/lib/cloud/instance/sem/config_scripts_user" ]; then
    set +e; (set -e; reserve_p3; grow_p2); rc=$?; set -e
    [ "$rc" = 0 ] || log "early: could not make room for p3 (exit $rc)"
    exit 0
  fi

  touch "$state/started"
  log "start: profile $profile, disk $disk$([ "$dry" = 0 ] || echo ', dry run')$([ "$to_car" = 0 ] || echo ', --to-car')"
  local s rc changed=0 failed=0
  for s in "${steps[@]}"; do
    if [ -e "$state/$s.done" ]; then
      log "$s: already done"
    else
      # A subshell, not an if: set -e must stay in force inside the step.
      set +e; (set -e; "step_${s//-/_}"); rc=$?; set -e
      case "$rc" in
        0) touch "$state/$s.done"; log "$s: done"; changed=1 ;;
        3) ;; # not done and not an error; the step said why
        *) log "$s: failed (exit $rc)"; failed=1 ;;
      esac
    fi
    if [ "${ONEAUTO_TUNE_STOP_AFTER:-}" = "$s" ]; then log "stopped after $s (ONEAUTO_TUNE_STOP_AFTER)"; exit 0; fi
  done
  [ "$failed" = 0 ] || log "finished with errors (see above)"
  if [ "$changed" = 0 ]; then
    [ "$failed" = 1 ] || log "nothing to do"
  elif [ "$dry" = 1 ]; then
    log "reboot: skipped (--dry-run)"
  else
    log "rebooting"
  fi
  # --to-car made the root read-write; on success it goes back here, before the reboot (a failure: the trap).
  if [ "$to_car" = 1 ] && [ "$dry" = 0 ] && [ "$failed" = 0 ]; then
    trap - EXIT
    sync; mount -o remount,ro / || echo "m4-tune: / stays read-write until the next boot" >&2
  fi
  if [ "$changed" = 1 ] && [ "$dry" = 0 ]; then systemctl reboot; fi
  exit "$failed"
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then main "$@"; fi
