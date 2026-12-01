# ADR 0006: Two images: dev and car

Status: accepted. Rulings: R56, R56a.

## Context

Development needs SSH, a shell and debugging tools; a unit in a car should expose nothing.

## Decision

Every release builds two images from the same tree. The car image has no network login, no shell and no serial
console login. The dev image adds SSH (key only), a root shell on the serial console, NTP and triage tools. Updates
never cross between the two kinds.

## Consequences

The attack surface in the car stays small; bench work uses the dev image and `tools/dev-push.sh`.
