#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Runs the workspace tests in the Debian Trixie image (ruling R11: Docker is the canonical test environment), native to
# the host: arm64 on the Mac, amd64 on the x86_64 server (docs/dev/buildroot.md).
# First the M6 audio fixtures (tools/make-media-fixtures.sh) into /target/media-fixtures, made again only when the
# script changes (its sha256 beside them); ONEAUTO_MEDIA_FIXTURES tells tests/media_audio.rs where they are.
# Then cargo check --release -p oneauto: the binary's own feature set, which no test build has (Task 4's log std).
# Then clippy -D warnings on the M5 crates (oneauto-mediad without --all-targets: its tests depend on oneauto), M6's oneauto-storage, oneauto-obd, oneauto-update and the shared oneauto-data
# (R130), and on oneauto's M6 media module (its #![deny(clippy::all)]); the older code was never linted. Then clippy -D
# warnings on the DSP crate, and its CPU cost per stream at 48 and 192 kHz in release, printed for this host's CPU.
# Usage: tools/ci.sh [cargo test args...]   e.g. tools/ci.sh -p oneauto --test decode
# ONEAUTO_RENDER_DIR is passed through when set: tests/render.rs writes its PNGs there (a path under /src).
# ONEAUTO_DOCKER_ARGS adds docker run flags and ONEAUTO_NICE prefixes the container's command, here and in ci-shell.sh,
# br.sh and qemu-smoke.sh: empty on the Mac, the CPU cap and "nice -n 19" on the server (/srv/oneauto/env.sh). Each
# container is named oneauto-*, unique per run, as the server's owner requires. ONEAUTO_TARGET_VOLUME names the cargo
# target volume (default oneauto-target), so parallel checkouts on one server don't share build state.
set -euo pipefail
cd "$(dirname "$0")/.."
image=${ONEAUTO_CI_IMAGE:-oneauto-build:trixie} # a parallel checkout with its own Dockerfile names its own
# Cached: a no-op unless the Dockerfile changed.
docker build -q -t "$image" -f tools/docker/Dockerfile.trixie tools/docker >/dev/null
# Line-table debug info and 6 link jobs: full debug info made parallel ld runs exceed the 8 GB Docker VM (OOM kills).
# shellcheck disable=SC2086  # both are word lists
docker run --rm --name "oneauto-ci-$$" ${ONEAUTO_DOCKER_ARGS:-} -v "$PWD":/src -v "${ONEAUTO_TARGET_VOLUME:-oneauto-target}":/target -v oneauto-cargo:/root/.cargo/registry \
  -e CARGO_TARGET_DIR=/target -e CARGO_PROFILE_DEV_DEBUG=line-tables-only -e CARGO_PROFILE_TEST_DEBUG=line-tables-only -e CARGO_BUILD_JOBS=6 -e ONEAUTO_RENDER_DIR \
  -e ONEAUTO_MEDIA_FIXTURES=/target/media-fixtures -w /src "$image" ${ONEAUTO_NICE:-} sh -c '
  f=/target/media-fixtures; sum=$(sha256sum tools/make-media-fixtures.sh)
  if [ "$(cat $f/.sha256 2>/dev/null)" != "$sum" ]; then rm -rf $f && bash tools/make-media-fixtures.sh $f >/dev/null && echo "$sum" >$f/.sha256; fi &&
  cargo test --workspace "$@" && cargo check --release -p oneauto && cargo clippy -p aa-wireless -p oneauto-btmusic -p oneauto-storage -p oneauto-obd -p oneauto-data -p oneauto-update -p oneauto-net -p oneauto-sensors -p oneauto-can -p oneauto-mesh -p oneauto-maps -p oneauto-mapread -p oneauto-radio -p oneauto-btaudio -p oneauto-screen -p oneauto-search -p oneauto-mappack -p oneauto-speech -p oneauto-guidance -p oneauto-navd -p oneauto-ctl -p oneauto-camera -p oneauto-dashcam --all-targets -- -D warnings && cargo clippy -p oneauto-mediad -- -D warnings && cargo clippy -p oneauto --lib &&
  cargo clippy -p oneauto-dsp --all-targets -- -D warnings && cargo test --release -p oneauto-dsp --test cost -- --ignored --nocapture' sh "$@"
