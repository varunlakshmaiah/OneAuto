# ADR 0005: A Buildroot image with a read-only root

Status: accepted. Rulings: R55–R61, R57b.

## Context

Raspberry Pi OS boots in tens of seconds and writes to the card all the time; a car cuts power without warning.

## Decision

Build a minimal image with Buildroot (`buildroot/`): BusyBox init, no systemd, no initramfs. The root is mounted
read-only; `/run` and `/tmp` are size-capped tmpfs; settings, logs and caches live on a separate ext4 data partition
that is checked at boot (so the kernel command line omits `fastboot`). There is no overlayfs, because it would need an
initramfs.

## Consequences

The first picture appears about 1.3 s after the kernel starts, and a power cut cannot damage the root. The
firmware's own 3.3–3.5 s before the kernel cannot be reduced by software.
