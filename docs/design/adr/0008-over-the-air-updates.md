# ADR 0008: Over-the-air updates with tryboot and signed bundles

Status: accepted. Rulings: D1–D11.

## Context

Units must update without a computer, and a bad update must never leave a car without a working head unit.

## Decision

Two root slots on the boot partition, switched with the firmware's `tryboot` flag. A bundle is signed with Ed25519
(a release key and an offline recovery key are both trusted). OneAuto downloads and shows the update; the root helper
`oneauto-update` re-verifies and writes. A new version runs on trial and is confirmed only after a first frame and
30 s of health; otherwise the firmware falls back. Car units never downgrade.

## Consequences

Updates come from GitHub Releases or a USB drive, with no token on the unit. Details: `docs/design/ota-design.md`.
