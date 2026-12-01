# ADR 0002: Docker is the canonical test environment

Status: accepted. Rulings: R11.

## Context

The program links GStreamer, ALSA and libdrm, which a macOS development machine does not have.

## Decision

All tests run in a Debian Trixie container (`tools/docker/Dockerfile.trixie`) through `tools/ci.sh` and
`tools/ci-shell.sh`, native to the host (arm64 or x86_64). Images build in a second container
(`tools/docker/Dockerfile.buildroot`) through `tools/br.sh`.

## Consequences

The same commands work on a laptop, a build server and GitHub Actions. Crates without system dependencies still
build and test with a plain `cargo test`.
