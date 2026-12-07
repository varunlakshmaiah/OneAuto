#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# The desktop UI simulator, PNG-frame mode: every screen with the render tests' demo data (navigation, dashcam, climate,
# camera, media, settings, styled subtitles ...) drawn by the Pi's software renderer, in the build image, and opened on
# the Mac. There is no live window: the image's UI has no desktop windowing backend and nothing here adds one.
# Usage: tools/sim.sh [all|cores|settings|update]   (default all; see docs/user/simulator.md)
set -euo pipefail
cd "$(dirname "$0")/.."
what=${1:-all}
case $what in
  all) exec tools/ui-preview.sh ;;
  cores) tests=render_cores_to_png bin=render ;;
  settings) tests=render_settings_to_png bin=render ;;
  update) tests=render_update_to_png bin=render ;;
    *) echo "usage: tools/sim.sh [all|cores|settings|update]" >&2; exit 2 ;;
esac
image=oneauto-build:trixie
mkdir -p target-renders
docker run --rm -v "$PWD":/src -v "${ONEAUTO_TARGET_VOLUME:-oneauto-target}":/target -v oneauto-cargo:/root/.cargo/registry \
  -e CARGO_TARGET_DIR=/target -e CARGO_PROFILE_DEV_DEBUG=line-tables-only -e CARGO_PROFILE_TEST_DEBUG=line-tables-only -e CARGO_BUILD_JOBS=4 \
  -e ONEAUTO_RENDER_DIR=/src/target-renders -w /src "$image" cargo test -p oneauto --test "$bin" -- --ignored "$tests"
[ "$(uname)" != Darwin ] || open target-renders
