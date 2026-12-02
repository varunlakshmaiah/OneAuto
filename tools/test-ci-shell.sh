#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Host-side check of tools/ci-shell.sh: it must run the shell suites and shellcheck in the container and pass.
# Not run by ci-shell itself (it would recurse); run it directly: bash tools/test-ci-shell.sh
set -euo pipefail
cd "$(dirname "$0")/.."
[ -f tools/ci-shell.sh ] || { echo "FAIL: tools/ci-shell.sh missing"; exit 1; }
out=$(bash tools/ci-shell.sh 2>&1) || { echo "$out"; echo "FAIL: ci-shell.sh exited non-zero"; exit 1; }
for want in "PASS bash legacy/system/test-unit.sh" "PASS bash legacy/image/test-prepare-bootfs.sh" "PASS bash tools/boot-report.sh --self-test" \
  "PASS bash buildroot/board/oneauto/test-rootfs.sh" "PASS shellcheck"; do
  grep -qF "$want" <<<"$out" || { echo "$out"; echo "FAIL: missing '$want'"; exit 1; }
done
echo "test-ci-shell: ok"
