#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# The UI without the Pi, for design work: every screen of crates/oneauto/ui/app.slint drawn by the software renderer
# the Pi uses, with the same fonts and tests/render.rs's sample data, as PNGs in target-renders/ (800x480 and
# 1920x1080; the README's gallery among them: *-shot-*, radio-*, map, emergency, camera), then opened on the Mac.
# The oneauto crate needs GStreamer, so this runs only those tests in the build image, with ci.sh's cargo settings
# and target volume, so a change rebuilds only the crate. Nothing is installed.
# Usage: tools/ui-preview.sh    (ONEAUTO_TARGET_VOLUME as for tools/ci.sh)
set -euo pipefail
cd "$(dirname "$0")/.."
image=oneauto-build:trixie
docker build -q -t "$image" -f tools/docker/Dockerfile.trixie tools/docker >/dev/null
# Last run's PNGs go, so a renamed screen's old one doesn't linger.
mkdir -p target-renders && rm -f target-renders/*.png
docker run --rm -v "$PWD":/src -v "${ONEAUTO_TARGET_VOLUME:-oneauto-target}":/target -v oneauto-cargo:/root/.cargo/registry \
  -e CARGO_TARGET_DIR=/target -e CARGO_PROFILE_DEV_DEBUG=line-tables-only -e CARGO_PROFILE_TEST_DEBUG=line-tables-only -e CARGO_BUILD_JOBS=6 \
  -e ONEAUTO_RENDER_DIR=/src/target-renders -w /src "$image" \
  sh -c 'cargo test -p oneauto --test render -- --ignored render_ && ONEAUTO_NAV_CORES=main cargo test -p oneauto --test map -- --ignored render_map_navigation'
# The navigation screens (search, route preview, guidance, arrival; Main core, Amber) are in target-renders/WxH/nav/.
ls target-renders/*.png
ls target-renders/*/nav/*.png 2>/dev/null || true
[ "$(uname)" != Darwin ] || open target-renders/*.png
