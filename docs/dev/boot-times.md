# Boot times (G1)

Targets: power on → OneAuto UI **≤ 12 s** on Raspberry Pi OS Lite (a pass/fail gate from M4) and **≤ 6 s** on Buildroot (M4b). Splash out of the Pi in **≤ 3 s**.
Milestones before M4 only record the numbers, and none may be more than 1 s slower than the previous milestone.

How to measure: reboot, film power on → `oneauto started` (phone camera, time goes in notes), then run `tools/boot-report.sh` on the Pi and paste the row below. From M1 on, film to the splash on the monitor instead, and add the journal's `first frame on screen` time (G1's splash measure) to the notes: `journalctl -b -u oneauto -o cat | grep -m1 'first frame on screen'`. Steps: the hardware test plan item 7.

R55 columns: the Pi 4 firmware alone takes about 3.3-3.5 s to reach `start4.elf` (`docs/research/boot-and-buildroot.md` §1), so "splash out of the Pi ≤ 3 s" can't be met in software. We record **power-on → first commit** (the G1 number, filmed; the script's column is an estimate, firmware time from `vclog --msg` plus the journal value, and the camera is the truth) and **kernel → first commit** (the part OneAuto controls; target ≤ 2.5 s in phase 1, ≤ 1.0 s in phase 2). See ruling R55 in the m4 plan.

| date | git rev | kernel s | userspace s | oneauto started s | power-on → first commit s (est.) | kernel → first commit s | notes |
|---|---|---|---|---|---|---|---|
| 2026-11-28 | 0.5.0 car images (Buildroot, M4b) | n/a | n/a | 2.80 | ≈ 13 (by eye) | 3.03 | M4b's first hardware data point, on the maintainer's Pi 4. Diagnostics on the first 0.5.0 car image (Task 4/5 build): `boot: start 2.80s frame 3.03s phone 6.73s`. Power-on to "Connect your phone" about 13 s by eye, on the `c021da6` car image (not filmed; may include the one-time EEPROM-update reboot). Against G1's ≤ 6 s and phase 2's kernel → first commit ≤ 1.0 s, both fail; boot tuning is a separate track. Item 30 has the filmed procedure. |

## Before the kernel, on the maintainer's Pi 4 (2026-11-28, dev image `68b28d2` + the Wi-Fi fix)

Measured with `tools/dev-push.sh <ip> --ab-config FILE --boots 3` (warm reboots; "pre-kernel" is ST_CLO less the
uptime at the `boot-trace:` marker). The unchanged config over 8 boots: **median 6.63 s, range 6.61–6.68 s**. One
change each, against the 3-boot baseline run:

| change | median s | range s | vs baseline | verdict |
|---|---|---|---|---|
| none (the baseline run) | 6.62 | 6.61–6.65 | — | the noise is about ±0.04 s |
| `initramfs pad.bin followkernel`, 16 MiB of zeros | 8.06 | 8.04–8.07 | +1.44 | the firmware reads the SD at **11.6 MB/s: 86 ms per MB** |
| `kernel=Image.gz` (7.1 MB) | 6.48 | 6.47–6.48 | **−0.14** | load 0.59 s + gunzip 0.63 s, against 1.37 s for the 16.4 MB `Image` |
| no `over_voltage`/`arm_freq`/`gpu_freq` | 6.67 | 6.67–6.67 | +0.05 | keep the overclock (and init is 0.04 s later) |
| no `enable_uart=1` | 6.65 | 6.64–6.69 | 0 | no cost |
| `hdmi_ignore_cec_init=1` | 6.64 | 6.61–6.65 | 0 | no cost |
| `dtparam=audio=off` | 6.62 | 6.61–6.65 | 0 | no cost |
| `pieeprom.upd`, `.sig`, `recovery.000` renamed | 6.65 | 6.61–6.65 | 0 | not read at boot |
| `gpu_mem=64` | 6.60 | 6.60–6.61 | −0.02 | noise |
| `ignore_lcd=1` | 6.61 | 6.61–6.61 | −0.01 | noise |

Where the 6.62 s go, from start4's own log (the `chosen/log` buffer at 0x3ff80000, read with `devmem`; its times are
ST_CLO, the marker's clock):

| stage | s |
|---|---|
| reset → start4's first line (BootROM, EEPROM bootloader with SDRAM init, `start4.elf` load) | 4.08 |
| start4: the SD card again at 400 kHz, then 50 MHz | 0.15 |
| start4: `config.txt`, EDID tries on both HDMI ports (no monitor), then a gap before `*** Restart logging` that no key above moved | 0.04 + **0.45** |
| start4: DTB, `vc4-kms-v3d-pi4` overlay and its apply (0.21), `oneauto-mmcnr`, `cmdline.txt` | 0.40 |
| start4: `Image`, 16.4 MB | **1.37** |
| ARM start → the kernel's clock starts | 0.12 |

So the config.txt keys tried here don't matter; the kernel's size does (86 ms per MB raw, about 75 ms per MB of
`Image` as `Image.gz`), and 4.08 s is the bootloader's, which only the EEPROM settings or a newer bootloader change.

## Software-only pass before the first frame (0.16.0, nothing measured on a Pi or in the smoke yet)

The goal is to move "oneauto started" in the QEMU smoke (about 8.7 s, 8.4 s without the log copier) toward 7 s with no EEPROM
change. Most of that is the kernel and the firmware, which this pass doesn't touch. Every saving below is an estimate from
fork counts; the unified build's QEMU smoke prints the `oneauto started` time to compare against the 8.7 s.

Applied:

| change | est. saving | why it's safe |
|---|---|---|
| `oneauto-dev-perms`: one `chgrp` and one `chmod` for all the nodes, not a pair per node | 40-60 fewer fork+execs before OneAuto starts, about 0.03-0.1 s on the Pi and more under TCG (est.) | Same nodes, same owner and mode. BusyBox's `chgrp`/`chmod` are programs, so each node cost two. A failed `chgrp` still skips the `chmod` (the nodes stay root's 600). `test-rootfs.sh` checks the same node list and order |

Looked at and left alone, with the reason:

| lever | verdict |
|---|---|
| `initial_turbo` in config.txt | The firmware's default is 60 s already (`docs/research/boot-time-levers.md` F9). Adding it would only cost bytes in the 512-byte boot sector (the dev image's is at 511) |
| `boot_delay`, `disable_splash`, `avoid_warnings` | `boot_delay=0` and `disable_splash=1` are set; `avoid_warnings` is a legacy firmware-framebuffer key that does nothing with KMS and `max_framebuffers=0` |
| `quiet loglevel=0`, `rootwait` | Already set. `rootwait` polls with no fixed delay; `rootdelay` would add one |
| sysinit order (`mount -a`, dirs, dev-perms, logcopy check) | Each is needed before OneAuto (data partition, `/run/oneauto`, device owners, the debug switch). Starting `oneauto-logcopy check` in the background would overlap it with dirs and dev-perms (at most the 54-217 ms of its own run, `docs/dev/buildroot.md`) but needs oneauto-run to wait for a marker, and four tests pin the order. Not worth it for the gain; do it only if the smoke shows the check is the biggest piece left |
| `driver_async_probe=brcm-pcie` on cmdline.txt (K2) | est. 0-0.2 s, and only on the Pi; the smoke can't show it. Try it with `tools/dev-push.sh --ab-config` before it goes in |
| udev/mdev coldplug scope | `mdev -d` already runs as a `::once` line beside OneAuto (m4c I1); nothing waits for it |
| module loading | None before the first frame: `oneauto-modules` waits for `ui-up`, and hotplug has no modalias rule |
