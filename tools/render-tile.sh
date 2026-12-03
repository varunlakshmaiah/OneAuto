#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Renders one tile of a PMTiles file (vector, MVT) to a PNG with the map reader's own renderer, for a person to look at.
# Usage: tools/render-tile.sh FILE.pmtiles Z X Y [day|night] OUT.png      (FILE and OUT inside this checkout)
#        tools/render-tile.sh --fixture OUT.png                           (the built-in hand-made test tile)
# Runs in the Debian Trixie image like tools/ci.sh (cargo target volume oneauto-target, or $ONEAUTO_TARGET_VOLUME).
set -euo pipefail
cd "$(dirname "$0")/.."
image=${ONEAUTO_CI_IMAGE:-oneauto-build:trixie}
docker build -q -t "$image" -f tools/docker/Dockerfile.trixie tools/docker >/dev/null
# shellcheck disable=SC2086  # a word list
docker run --rm --name "oneauto-render-$$" ${ONEAUTO_DOCKER_ARGS:-} -v "$PWD":/src -v "${ONEAUTO_TARGET_VOLUME:-oneauto-target}":/target -v oneauto-cargo:/root/.cargo/registry \
  -e CARGO_TARGET_DIR=/target -w /src "$image" cargo run -q --release -p oneauto-mapread --example render-tile -- "$@"
