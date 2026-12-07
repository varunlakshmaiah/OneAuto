#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Cross-builds oneauto and M6's storage helper (R145) against a Buildroot output (R74, research §5.4): rustup's Rust
# (Buildroot 2025.02's is 1.82, below Slint's MSRV), Buildroot's gcc as the linker and its pkg-config wrapper, which
# points at staging. Checks that each binary needs only the target's libraries, then installs them, stripped, into
# OUT/oneauto-overlay, the defconfig's second BR2_ROOTFS_OVERLAY: /usr/bin/oneauto, /usr/sbin/oneauto-storage and
# /usr/sbin/oneauto-obd (S-H2), /usr/sbin/oneauto-net (N-1, the network helper), /usr/sbin/oneauto-update (N-2, the update
# helper), /usr/sbin/oneauto-sensors (drive: the sensor process), /usr/sbin/oneauto-radio (f-radio: the radio process), /usr/sbin/oneauto-maps (g-mapproc: the map reader, package oneauto-mapread) /usr/sbin/oneauto-btaudio (M5: Bluetooth music's decoder), /usr/sbin/oneauto-mediad (local music's decoder) and /usr/sbin/oneauto-hdmi (the HDMI monitor's DDC/CI and CEC helper, package oneauto-screen) /usr/sbin/oneauto-speechd (offline spoken directions, package oneauto-speech) and /usr/sbin/oneauto-navd (offline route and place search, package oneauto-navd). tools/br.sh build runs it in the Buildroot container, between two makes.
# Usage: build-br-app.sh OUT   (/build/out-car or /build/out-dev)
set -euo pipefail
out=${1:?usage: build-br-app.sh OUT}
cross=$out/host/bin/aarch64-buildroot-linux-gnu-
fail() { echo "build-br-app.sh: $*" >&2; exit 1; }
[ -x "${cross}gcc" ] || fail "no ${cross}gcc: run Buildroot's make first"

export PKG_CONFIG=$out/host/bin/pkg-config PKG_CONFIG_ALLOW_CROSS=1
# On an arm64 host the container is aarch64 too. With the same host and target triple, Cargo links the build scripts
# and proc macros with this linker as well, against Buildroot's glibc, and runs them in the container: that works while
# the container's glibc (Trixie 2.41) is no older than Buildroot's (2.41). On an x86_64 host it is a true cross-build:
# the build scripts, proc macros and Slint's compiler are built with the host's cc and run natively, and only the
# target's code uses these. ring's C goes through the same gcc.
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=${cross}gcc
export CC_aarch64_unknown_linux_gnu=${cross}gcc AR_aarch64_unknown_linux_gnu=${cross}ar
# All in the volume: the repo is mounted read-only.
export CARGO_TARGET_DIR=$out/cargo/target CARGO_HOME=$out/cargo/home
cd "$(dirname "$0")/.."
# R103: oneauto --version names the commit; the dev launcher logs it for a binary tools/dev-push.sh pushed. O-18:
# Settings › System › About shows it, with the build's date (UTC; SOURCE_DATE_EPOCH's when set, as post-image.sh's).
ONEAUTO_DESCRIBE=$(git describe --tags --always --dirty 2>/dev/null || echo unknown)
ONEAUTO_BUILD_DATE=$(date -u -d "@${SOURCE_DATE_EPOCH:-$(date +%s)}" +%Y-%m-%d)
export ONEAUTO_DESCRIBE ONEAUTO_BUILD_DATE
# --locked: build exactly what Cargo.lock pins (and never write it).
# The package list is explicit on purpose: oneauto-mappack (the map pack tool, host only) is not in it and never goes
# into the image; tools/test-br-app.sh pins this exact line.
# Only the dev image (out-dev, also its -fastkernel/-fastboot/-gpu builds) also gets oneauto-sandbox-probe (what the QEMU smoke's oneauto-sandbox-check reads a
# helper's seccomp filters with); the car's line, files and size stay exactly as they were.
probe=; case ${out##*/} in out-dev*) probe=oneauto-sandbox-probe ;; esac
# shellcheck disable=SC2086  # $probe is empty or one package name
cargo build --locked --release --target aarch64-unknown-linux-gnu -p oneauto -p oneauto-storage -p oneauto-obd -p oneauto-net -p oneauto-update -p oneauto-sensors -p oneauto-can -p oneauto-mesh -p oneauto-radio -p oneauto-btaudio -p oneauto-mediad -p oneauto-mapread -p oneauto-screen -p oneauto-speech -p oneauto-navd ${probe:+-p $probe}
rel=$CARGO_TARGET_DIR/aarch64-unknown-linux-gnu/release

# binary_needs_only_target_libs (plan review focus 4): no RPATH into the host or staging, every NEEDED library is in
# the target rootfs, and no GLIBC_2.x version it needs is newer than the target glibc's newest. Sets libs and need.
t=$out/target
newest() { "${cross}readelf" -V "$1" | { grep -o 'GLIBC_2\.[0-9.]*[0-9]' || true; } | sort -uV | tail -1; }
have=$(newest "$t/lib/libc.so.6")
gate() {
  local bin=$1 dyn lib
  dyn=$("${cross}readelf" -d "$bin")
  ! grep -qE '\((RPATH|RUNPATH)\)' <<<"$dyn" || fail "$bin has an RPATH: $(grep -E 'RPATH|RUNPATH' <<<"$dyn")"
  libs=$(sed -n 's/.*(NEEDED).*\[\(.*\)\]$/\1/p' <<<"$dyn")
  while read -r lib; do
    [ -e "$t/lib/$lib" ] || [ -e "$t/usr/lib/$lib" ] || fail "$bin needs $lib, which is not in $t"
  done <<<"$libs"
  need=$(newest "$bin")
  if [ -z "$have" ] || [ "$(printf '%s\n' "$need" "$have" | sort -V | tail -1)" != "$have" ]; then
    fail "$bin needs $need; the target glibc has ${have:-no versions}"
  fi
}
# All are checked before any is installed. S-H2: oneauto-obd, the OBD broker.
gate "$rel/oneauto-storage"
gate "$rel/oneauto-obd"
gate "$rel/oneauto-net"
gate "$rel/oneauto-update"
gate "$rel/oneauto-sensors"
gate "$rel/oneauto-can"
gate "$rel/oneauto-mesh"
gate "$rel/oneauto-radio"
gate "$rel/oneauto-maps"
gate "$rel/oneauto-btaudio"
gate "$rel/oneauto-mediad"
gate "$rel/oneauto-hdmi"
gate "$rel/oneauto-speechd"
gate "$rel/oneauto-navd"
gate "$rel/oneauto"
[ -z "$probe" ] || gate "$rel/$probe"

for d in usr/bin/oneauto usr/sbin/oneauto-storage usr/sbin/oneauto-obd usr/sbin/oneauto-net usr/sbin/oneauto-update usr/sbin/oneauto-sensors usr/sbin/oneauto-can usr/sbin/oneauto-mesh usr/sbin/oneauto-radio usr/sbin/oneauto-maps usr/sbin/oneauto-btaudio usr/sbin/oneauto-mediad usr/sbin/oneauto-hdmi usr/sbin/oneauto-speechd usr/sbin/oneauto-navd; do
  install -D -m0755 -s --strip-program="${cross}strip" "$rel/${d##*/}" "$out/oneauto-overlay/$d"
done
[ -z "$probe" ] || install -D -m0755 -s --strip-program="${cross}strip" "$rel/$probe" "$out/oneauto-overlay/usr/sbin/$probe"
echo "build-br-app.sh: $out/oneauto-overlay/usr/bin/oneauto ($(wc -c <"$out/oneauto-overlay/usr/bin/oneauto") bytes;" \
  "needs ${libs//$'\n'/ } and $need), $out/oneauto-overlay/usr/sbin/oneauto-storage ($(wc -c <"$out/oneauto-overlay/usr/sbin/oneauto-storage") bytes)"
