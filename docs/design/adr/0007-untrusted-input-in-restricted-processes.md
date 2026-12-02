# ADR 0007: Untrusted input is parsed in restricted processes

Status: accepted. Rulings: R144, R145, R148, R160.

## Context

USB drives, map files, Bluetooth audio and radio signals are hostile input, parsed partly by large C libraries.

## Decision

Parsers of outside data run as their own users with no new privileges, resource limits and seccomp filters:
`oneauto-storage` mounts drives (always `ro,nodev,nosuid,noexec`), `oneauto-maps` reads PMTiles, `oneauto-btaudio`
decodes Bluetooth music, and the radio's decoders run as `radio`. Root's helpers take single-byte requests and
re-verify everything they are given. Never follow links or open special files while walking a drive.

## Consequences

Local music and video files, and opt-in mSBC call audio, are still decoded in OneAuto's process; the inventory and the
plan to move local files are in `docs/security/decoder-isolation.md`.

A bug in a decoder does not give access to the UI, the network or the car's bus. The security reviews in
`docs/security/` check these boundaries.
