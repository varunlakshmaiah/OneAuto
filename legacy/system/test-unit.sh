#!/usr/bin/env bash
# Checks the directives legacy/system/oneauto.service must keep (spec 7.1).
set -euo pipefail
# RestrictRealtime is deliberately absent: audio threads need SCHED_FIFO from M2 on.
unit="$(cd "$(dirname "$0")" && pwd)/oneauto.service"
fail() { echo "FAIL: $*" >&2; exit 1; }
section() { awk -v s="[$1]" '$0 == s {f = 1; next} /^\[/ {f = 0} f' "$unit"; }

section Unit | grep -qx 'StartLimitIntervalSec=0' || fail "[Unit] needs StartLimitIntervalSec=0 so crash loops never stop the service for good"
for d in 'User=oneauto' 'Restart=always' 'NoNewPrivileges=yes' 'ProtectSystem=strict' \
         'RestrictAddressFamilies=AF_UNIX AF_NETLINK' 'DevicePolicy=closed' \
         'ProtectKernelModules=yes' 'ProtectKernelLogs=yes' 'ProtectClock=yes' 'ProtectHostname=yes' \
         'RestrictNamespaces=yes' 'LockPersonality=yes' 'CapabilityBoundingSet=' 'SystemCallArchitectures=native' \
         'RuntimeDirectory=oneauto' \
         'DeviceAllow=char-drm rw' 'DeviceAllow=char-video4linux rw' 'DeviceAllow=char-dma_heap rw' \
         'Environment=GST_REGISTRY=/var/lib/oneauto/gst-registry.bin' \
         'Environment=XDG_CACHE_HOME=/run/oneauto/cache' 'MemoryMax=512M' \
         'PrivateTmp=disconnected' 'ReadWritePaths=-/var/lib/oneauto' \
         'DeviceAllow=char-alsa rw' \
         'DeviceAllow=char-input rw'; do
  section Service | grep -qxF "$d" || fail "[Service] is missing '$d'"
done
# S-M3: never the firmware mailbox (any property tag, OTP writes included)
! grep -q '^DeviceAllow=.*vcio' "$unit" || fail "the unit gives OneAuto /dev/vcio"
# R97: no fixed audio device; the audio_out setting picks the card (ONEAUTO_AUDIO_OUT is for debugging only)
! grep -q 'ONEAUTO_AUDIO_OUT' "$unit" || fail "the unit sets ONEAUTO_AUDIO_OUT; the audio_out setting picks the card (R97)"
# R60: early start on a read-only root
for d in 'DefaultDependencies=no' 'Conflicts=shutdown.target' 'Before=shutdown.target' \
         'After=systemd-journald.socket systemd-udevd.service var-lib-oneauto.mount local-fs-pre.target' \
         'Wants=systemd-udevd.service'; do
  section Unit | grep -qxF "$d" || fail "[Unit] is missing '$d'"
done
section Install | grep -qxF 'WantedBy=sysinit.target' || fail "[Install] needs WantedBy=sysinit.target"
# R60a: systemd.exec(5) "Implicit Dependencies": these add Requires=/After= on mounts, which would make the
# early start wait for local-fs.target. RuntimeDirectory= stays: /run has no mount unit.
grep -Eq '^(WorkingDirectory|StateDirectory|CacheDirectory|LogsDirectory|ConfigurationDirectory|RootDirectory|RootImage)=|^PrivateTmp=(yes|true)$' "$unit" &&
  fail "directive adds an implicit mount dependency (R60a)"
# unit_starts_without_data_partition: the mount is ordered after, never required
grep -Eq '^(Requires|BindsTo|Requisite|RequiresMountsFor)=.*(var-lib-oneauto|/var/lib/oneauto)' "$unit" &&
  fail "the data partition must not be a hard dependency"
# systemd-analyze verify, with the unit and a stub binary in a temp root
tmp="$(mktemp -d)"; trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/etc/systemd/system" "$tmp/usr/local/bin"
install -m 0644 "$unit" "$tmp/etc/systemd/system/oneauto.service"
printf '#!/bin/sh\n' >"$tmp/usr/local/bin/oneauto"; chmod 755 "$tmp/usr/local/bin/oneauto"
out="$(systemd-analyze verify --root="$tmp" --man=no --generators=no "$tmp/etc/systemd/system/oneauto.service" 2>&1)" ||
  fail "systemd-analyze verify: $out"
echo "$out" | grep -i 'oneauto.service' && fail "verify complained about oneauto.service"
rules="$(dirname "$unit")/70-oneauto-usb.rules"
grep -v '^#' "$rules" | grep -qF 'ATTR{bDeviceClass}!="09"' || fail "udev rule must not hand hubs to the oneauto group"
echo "unit checks passed"
