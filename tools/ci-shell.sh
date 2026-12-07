#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Runs every shell suite, then shellcheck on every script, in the Trixie image (ruling R11).
# Usage: tools/ci-shell.sh
set -euo pipefail
cd "$(dirname "$0")/.."
image=${ONEAUTO_CI_IMAGE:-oneauto-build:trixie} # as tools/ci.sh: a parallel checkout names its own
docker build -q -t "$image" -f tools/docker/Dockerfile.trixie tools/docker >/dev/null
# shellcheck disable=SC2086  # ONEAUTO_DOCKER_ARGS and ONEAUTO_NICE are word lists (tools/ci.sh)
docker run --rm --name "oneauto-ci-shell-$$" ${ONEAUTO_DOCKER_ARGS:-} -v "$PWD":/src -w /src "$image" ${ONEAUTO_NICE:-} bash -c '
fail=0
run() { if "$@" >/tmp/out 2>&1; then echo "PASS $*"; else cat /tmp/out; echo "FAIL $*"; fail=1; fi; }
# test-ci-shell.sh is the host-side meta-test of this script; running it here would recurse.
for t in legacy/*/test-*.sh tools/test-*.sh buildroot/board/*/test-*.sh; do
  [ "$t" = tools/test-ci-shell.sh ] && continue
  run bash "$t"
done
run bash tools/boot-report.sh --self-test
run bash tools/add-spdx.sh --check
run shellcheck $(find legacy tools buildroot -name "*.sh") buildroot/board/oneauto/rootfs-overlay/usr/bin/oneauto-run \
  buildroot/board/oneauto/rootfs-overlay/usr/sbin/oneauto-import-cert buildroot/board/oneauto/rootfs-overlay/usr/sbin/oneauto-logcopy \
  buildroot/board/oneauto/rootfs-overlay/usr/sbin/oneauto-dev-perms buildroot/board/oneauto/rootfs-overlay/usr/sbin/oneauto-wireless \
  buildroot/board/oneauto/rootfs-overlay/usr/sbin/oneauto-dirs buildroot/board/oneauto/rootfs-overlay/usr/sbin/oneauto-modules \
  buildroot/board/oneauto/rootfs-overlay/usr/sbin/oneauto-power buildroot/board/oneauto/rootfs-overlay/usr/sbin/oneauto-usbperm buildroot/board/oneauto/rootfs-overlay/usr/sbin/oneauto-ttyperm \
  buildroot/board/oneauto/rootfs-overlay/usr/sbin/oneauto-canup buildroot/board/oneauto/rootfs-overlay/usr/sbin/oneauto-storage-mode \
  buildroot/board/oneauto/oneauto-wifi buildroot/board/oneauto/oneauto-usb buildroot/board/oneauto/oneauto-sandbox-check buildroot/board/oneauto/oneauto-ap-test buildroot/board/oneauto/oneauto-run.dev
[ "$fail" = 0 ] && echo "ci-shell: all passed" || { echo "ci-shell: FAILURES"; exit 1; }
'
