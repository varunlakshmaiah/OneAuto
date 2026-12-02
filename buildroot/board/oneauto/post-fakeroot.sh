#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Buildroot post-fakeroot script ($1 = the target copy being packed, as fake root): R89's baked head-unit certificate
# is root:oneauto (users.table's fixed gid 1001) 0640, so only OneAuto can read the key.
set -eu
for f in "$1/etc/oneauto/headunit.crt" "$1/etc/oneauto/headunit.key"; do
  if [ -f "$f" ]; then chown 0:1001 "$f" && chmod 0640 "$f"; fi
done
# No new setuid (M5's constraint): dbus's service-activation helper is installed setuid root (4750, dbus's permission
# table, applied just before this), and nothing is activated on our bus: oneauto-wireless starts bluetoothd itself.
rm -f "$1/usr/libexec/dbus-daemon-launch-helper"
# R141: nor BusyBox, which busybox.mk installs 4755 for su, passwd, ping and the like. Nothing needs it: in the car only
# root and OneAuto (no_new_privs) run anything; in dev root, whose key also logs in, runs them without it. As setuid
# it let the dev user su to root, whose password is empty. The dev user's su, passwd and ping now refuse.
if [ -f "$1/bin/busybox" ]; then chmod u-s,g-s "$1/bin/busybox"; fi
# N-1: the CA bundle alone in the image (oneauto-net's https.rs reads it); ca-certificates' per-certificate copies and
# links are the same certificates again. Here, not in post-build.sh: ca-certificates makes the bundle again from its
# copies at each target-finalize, in the target directory this copy came from.
if [ -d "$1/etc/ssl/certs" ]; then
  find "$1/etc/ssl/certs" -mindepth 1 ! -name ca-certificates.crt -exec rm -f {} +
  rm -rf "$1/usr/share/ca-certificates"
  [ -s "$1/etc/ssl/certs/ca-certificates.crt" ] || { echo "post-fakeroot.sh: no CA bundle (BR2_PACKAGE_CA_CERTIFICATES)" >&2; exit 1; }
fi
