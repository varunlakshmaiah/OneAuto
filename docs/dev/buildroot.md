# The Buildroot image (M4b)

The product image is a Buildroot 2025.02.20 system that boots straight into OneAuto (rulings R69–R75 in
the m4b plan). This page covers how to build it, what the build does, and the
sizes and times measured on the first build (2026-11-28). Flashing and using the image: `docs/user/install.md`.

## Build host

- Docker Desktop on an Apple Silicon Mac. Measured on 10 CPUs and an 8 GB VM; give Docker at least 60 GB of disk.
  The same scripts also run on an x86_64 Linux server (see "Building on an x86_64 Linux server" below).
- `tools/br.sh` builds and runs `oneauto-buildroot:trixie` (`tools/docker/Dockerfile.buildroot`): Debian Trixie, native
  to the host (arm64 or amd64), with Buildroot's host packages, the image tools, QEMU and rustup's Rust 1.100.0.
- Everything lives in the `oneauto-br` named volume. The kernel tree needs a case-sensitive filesystem, so `br.sh`
  refuses an output on a bind mount.
  - `/build/buildroot-2025.02.20` holds the Buildroot tree, with `dl/` for downloads.
  - `/build/out-car` and `/build/out-dev` are the outputs.
- The repo is mounted read-only at `/src/oneauto`, and its `buildroot/` tree at `/src/buildroot` as `BR2_EXTERNAL`.
  The only host directory the build writes is `dist/`, which is git-ignored.

## Commands

```sh
tools/br.sh fetch                 # once per volume: the Buildroot tarball, checked against its sha256
tools/br.sh build                 # the car image: /build/out-car/images/sdcard.img
ONEAUTO_DEV_PUBKEY="$(cat ~/.ssh/oneauto_dev.pub)" tools/br.sh build dev   # the dev image, with the dev user's SSH key
tools/br.sh check-kernel [dev]    # the kernel .config against linux.fragment, its modules, and the DT driver audit
tools/br.sh app [dev]             # OneAuto alone, into dist/dev-push/oneauto (after a build; for tools/dev-push.sh)
tools/br.sh kernel [dev]          # the kernel alone, into dist/dev-push/Image and Image.gz (likewise)
tools/br.sh release [dev]         # dist/oneauto-<version>-rpi4[-dev].img.xz, .img.xz.sha256 and .legal-info.tar
tools/br.sh shell                 # a shell in the container, in /build
```

Without `ONEAUTO_DEV_PUBKEY`, the dev image has no SSH login, only the root shell on the serial console (R78).
Without the head-unit certificate pair in the checkout's `secrets/`, readable by the build's user (uid 1000 in the
container), every build fails; `ONEAUTO_NO_CERT=1 tools/br.sh build …` makes one without it (CI, QEMU).

`build` runs these steps in order:
1. `config`: `make defconfig` from the committed defconfig (car, or car plus `dev.fragment`), and `OUT/oneauto-overlay`
   (the defconfig's second overlay, so a plain `make` from `br.sh shell` works on a fresh output). Then the checks:
   - `check-config.sh`: every defconfig line reached `.config`, only the GStreamer plugins in use are on, and the car
     image has no network service but M5's AP stack, no BlueZ client, tool or plugin, no WPS, and no getty or root
     login;
   - the rpi-firmware pin took;
   - car only: Buildroot's package list, without `host-*`, is exactly `buildroot/board/oneauto/car-packages.txt`
     (R79a).
2. `make`: everything except OneAuto.
3. `tools/build-br-app.sh`: OneAuto, cross-built (next section).
4. `make` again, which repacks the root filesystem and `sdcard.img` with OneAuto in it.

## The app cross-build (R74)

`tools/build-br-app.sh OUT` uses rustup's Rust, because Buildroot 2025.02's Rust is 1.82, below Slint's MSRV. It
follows research §5.4:

- `PKG_CONFIG=OUT/host/bin/pkg-config` is Buildroot's wrapper, which points at the staging sysroot.
  `PKG_CONFIG_ALLOW_CROSS=1` is set too.
- The linker and `CC` for `aarch64-unknown-linux-gnu` are `OUT/host/bin/aarch64-buildroot-linux-gnu-gcc`, and `AR` is
  its `-ar`.
- The build is `cargo build --locked --release --target aarch64-unknown-linux-gnu -p oneauto`. `CARGO_TARGET_DIR`
  and `CARGO_HOME` are in `OUT/cargo`, in the volume.
- **The same-triple case worked as it is.** The container is aarch64 too, so Cargo links the build scripts and proc
  macros with Buildroot's gcc against its glibc 2.41, then runs them in the container, which also has glibc 2.41. No
  `-Zhost-config` or wrapper linker was needed. If Buildroot's glibc ever becomes newer than the container's, build
  scripts will fail to start; then give the host its own linker, or move to an amd64 container.
- **The `binary_needs_only_target_libs` gate** runs before the install, and a failure stops the build. It requires:
  - no RPATH or RUNPATH;
  - every `NEEDED` library present in `OUT/target`;
  - the newest `GLIBC_2.x` the binary needs no newer than the target glibc's.
- The binary is installed, stripped, as `OUT/oneauto-overlay/usr/bin/oneauto`. The defconfig's `BR2_ROOTFS_OVERLAY`
  lists `$(BASE_DIR)/oneauto-overlay` after the external tree's overlay.

## Building on an x86_64 Linux server

`tools/ci.sh`, `ci-shell.sh`, `br.sh` and `qemu-smoke.sh` also run on an x86_64 Linux host with plain Docker Engine.
They were measured on a Linux x86_64 build server (Ubuntu 24.04, 8 vCPUs, 31 GB, Docker 29.0
alongside other services). The scripts don't fork by host:

- **Both images are native to the host.** On the server, `oneauto-build:trixie` and `oneauto-buildroot:trixie` are amd64.
  `ci.sh` runs the tests on x86_64 against Debian's amd64 GStreamer, ALSA and the other libraries. No test assumes
  arm64.
- **The app is a true cross-build there.**
  - `Dockerfile.buildroot` adds rustup's `aarch64-unknown-linux-gnu` std, which is a no-op on arm64.
  - Cargo builds the build scripts, proc macros and Slint's compiler with the container's gcc and runs them natively.
  - Only the target's code uses Buildroot's gcc, its pkg-config wrapper and staging.
  - `build-br-app.sh` sets the same variables on both hosts.
- **Buildroot's internal toolchain** builds for an x86_64 host as it does for arm64. QEMU `raspi4b` is TCG on both.
- **A Linux bind mount keeps host owners**, and the Buildroot container builds as `builder` (uid 1000). The server's
  clone is root's:
  - git refuses a repo that `builder` doesn't own, so the image sets `safe.directory '*'` for `builder`;
  - `secrets/` and `dist/` must belong to uid 1000, once per clone (below). Without that, `build` warns and bakes no
    certificate, and `release` can't write `dist/`.
- **The server's rules.** Every container is named `oneauto-<script>-<pid>`. Two variables, empty on the Mac, carry
  the server's limits:
  - `ONEAUTO_DOCKER_ARGS` adds `docker run` flags;
  - `ONEAUTO_NICE` prefixes the container's command.

  `/srv/oneauto/env.sh` sets them to `--cpus=6 --cpu-shares=512 --memory=20g` and `nice -n 19`. `docker build` runs
  under BuildKit and takes no CPU cap, but it only runs apt-get and rustup.

### Setup, once (everything under `/srv/oneauto`, which is root's, 0700)

```sh
# Mac: the bare repo is the remote build-server; only the public dev key goes to the server
git push build-server <branch>
scp ~/.ssh/oneauto_dev.pub user@build-server:/srv/oneauto/oneauto_dev.pub
# server: the clone, with the git-ignored secrets/ copied in (headunit.crt and headunit.key, 0600)
git clone -q /srv/oneauto/repo.git /srv/oneauto/src
mkdir -p /srv/oneauto/src/dist /srv/oneauto/logs && chown -R 1000:1000 /srv/oneauto/src/secrets /srv/oneauto/src/dist
```

### Commands

```sh
# Mac: send the branch; server: check it out
git push build-server <branch>
ssh user@build-server 'cd /srv/oneauto/src && git fetch -q && git checkout -q <branch> && git pull -q'
# server: as on the Mac, with env.sh's limits
cd /srv/oneauto/src && . /srv/oneauto/env.sh
bash tools/ci.sh && bash tools/ci-shell.sh
bash tools/br.sh fetch && bash tools/br.sh config && bash tools/br.sh build
ONEAUTO_DEV_PUBKEY="$(cat /srv/oneauto/oneauto_dev.pub)" bash tools/br.sh build dev
bash tools/br.sh check-kernel && bash tools/br.sh check-kernel dev
bash tools/qemu-smoke.sh car && bash tools/qemu-smoke.sh dev
bash tools/br.sh release && bash tools/br.sh release dev
```

Don't hold an ssh session open through a long step. `/srv/oneauto/steps.sh NAME CMD... -- NAME CMD...` runs steps
in order in the clone, with `env.sh`, and stops at the first failure. Each step logs to `/srv/oneauto/logs/NAME.log`
and its wall time to `logs/times.txt`. Start it detached, then poll the times file:

```sh
ssh user@build-server '(setsid /srv/oneauto/steps.sh build-car bash tools/br.sh build -- qemu-car bash tools/qemu-smoke.sh car \
  </dev/null >/srv/oneauto/logs/steps.out 2>&1 &) >/dev/null 2>&1 </dev/null'
ssh user@build-server 'tail -3 /srv/oneauto/logs/times.txt'
```

Fetching the images to the Mac (each legal-info tar is about 1 GB, so fetch it only for a release):

```sh
mkdir -p dist && scp 'user@build-server:/srv/oneauto/src/dist/oneauto-0.6.0-rpi4*.img.xz*' dist/
(cd dist && shasum -a 256 -c oneauto-0.6.0-rpi4.img.xz.sha256 oneauto-0.6.0-rpi4-dev.img.xz.sha256)
scp 'user@build-server:/srv/oneauto/src/dist/oneauto-0.6.0-rpi4*.legal-info.tar' dist/
```

### Measured on the server (2026-11-28, commit `26a6e1e`, empty volumes)

| step | server (6 of 8 vCPUs) | Mac (above; 10 CPUs) |
|---|---|---|
| `ci.sh`, from nothing (image build and a cold Cargo cache) | 7 min 33 s (`cargo test` 1 min 40 s, `check --release` 1 min 0 s, clippy 20 s) | — |
| `ci.sh` again | 26 s: 490 passed, 0 failed, 10 ignored, in 49 test binaries | — |
| `ci-shell.sh` | 32 s, then 29 s: every suite passes (`test-deploy.sh` too: it fails only in a git worktree) | — |
| `br.sh fetch` (with the `oneauto-buildroot` image build) | 1 min 38 s | — |
| `br.sh config` | 25 s | — |
| `br.sh build`, car, empty output | 67 min 29 s (cargo 2 min 10 s) | ≈ 34 min (a cold cargo build: 1 min 22 s) |
| `br.sh build dev`, empty output | 64 min 12 s (cargo 2 min 2 s) | 42 min 48 s (`-j4`, beside the car build) |
| `br.sh check-kernel`, then `check-kernel dev` | 1 min 6 s, 40 s | — |
| `qemu-smoke.sh car` | 4 min 4 s (one gate failed), 4 min 8 s (pass) | about 3 min |
| `qemu-smoke.sh dev` | 4 min 42 s (one gate failed), 4 min 47 s (pass) | about 4 min |
| `br.sh release`, `release dev` | 2 min 0 s each | 32 s, 31 s |

Buildroot ran each package about twice as long as the Mac's build:

| package | server | Mac |
|---|---|---|
| linux | 9 min 10 s | 4 min 36 s |
| host-gcc-final | 8 min 15 s | 4 min 2 s |
| host-cmake | 6 min 21 s | 5 min 1 s |
| host-gcc-initial | 5 min 12 s | 3 min 11 s |
| glibc | 5 min 0 s | 2 min 27 s |

- **The car image matches the Mac's Task 8 build of the same code** (the sizes measured above):
  - `/usr/bin/oneauto` is an aarch64 PIE with interpreter `/lib/ld-linux-aarch64.so.1`, and has no RPATH;
  - its `NEEDED` list is the Mac's, every entry from the target, and the newest glibc version it needs is
    `GLIBC_2.39`;
  - the stripped binary is 12,918,992 B, the same size;
  - `Image` is 16,491,008 B and `Image.gz` 7,143,032 B, both the same;
  - `rootfs.squashfs` is 23,228,416 B, one 4 KiB block more than the Mac's 23,224,320 B;
  - the target directory is 41.4 MiB, p1 has 40,339,456 B free, and there are 25 modules;
  - `check-kernel` prints the same lines (74 nodes, 1516 built in, 25 modules), and so does `check-kernel dev`.

  The dev `rootfs.squashfs` is 25,522,176 B (25,321,472 B on the Mac). It holds the dev key as
  `/home/dev/.ssh/authorized_keys`. Both images have the maintainer's certificate baked in.
- **QEMU is TCG here too, and slower and noisier.** `oneauto started` was 4.23–6.87 s in car and 5.16–7.65 s in dev,
  against the Mac's 3.45–4.11 s.
  - **The failures.** The 0.5 s gate failed once for each profile, both times on the card with `oneauto-debug`: car
    5.98 s against 4.40 s, dev 9.36 s against 7.34 s.
  - **Why the flag card is the weak spot.** `oneauto-logcopy check` mounts p1 and starts its loop before OneAuto, and
    OneAuto then runs at debug level, so a slower guest stretches that work.
  - **Load.** Other agents' `ci.sh` runs shared the server from about 17:39 UTC, during the first dev run.
  - **The reruns passed every check:** car with the flag at 6.69 s against 6.87 s, dev at 6.90 s against 7.56 s.
  - **Other timings.** `oneauto-logcopy check` took 109 and 217 ms per run (the Mac's: 54 ms), and the cold `fc-list`
    took 0.38 and 0.83 s. As on the Mac, rerun a timing gate that fails before trusting it.
- **Release files**, from commit `26a6e1e` (the commit before this section):

  | file | bytes | sha256 |
  |---|---|---|
  | `oneauto-0.6.0-rpi4.img.xz` | 31,974,760 | `e203256bdc8423cf51c4577af0dff39afb7aa27d6158fea5759b2a1713523da9` |
  | `oneauto-0.6.0-rpi4.legal-info.tar` | 991,006,720 | |
  | `oneauto-0.6.0-rpi4-dev.img.xz` | 33,692,952 | `b689634a82d5d078314a90da87cc822420482c4f6d343dd5514c2b447c055683` |
  | `oneauto-0.6.0-rpi4-dev.legal-info.tar` | 1,006,581,760 | |
- **Disk.** OneAuto's part of the server comes to about 49 GB:
  - `oneauto-br`, 29.9 GB (car 16 GB, dev 15 GB, `dl/` 1.5 GB);
  - `oneauto-target`, 5.6 GB, and `oneauto-cargo`, 0.4 GB;
  - the two images, 5.4 GB, and BuildKit's cache, 5.2 GB;
  - `dist/`, 2.1 GB.

## What the image does on its first boots (Task 6a)

### The bootloader update (R83)

p1 carries R59's EEPROM settings, so the card needs no Pi OS to set them (phase 1's `legacy/image/m4-tune.sh` did it with
`rpi-eeprom-config --apply`). `package/rpi-eeprom` pins the release:
- **Release:** `raspberrypi/rpi-eeprom` tag `v2026.10.30-2711-0138c0` (commit `236b4406`), the newest BCM2711 release
  at M4b. Its tarball is checked against `package/rpi-eeprom/rpi-eeprom.hash` (sha256
  `f7d3de94c4f08ad4e169de5849a51947e226defd3bc5cd63445e6f6ce4f50600`, 117 MB, downloaded once into `dl/`).
- **Image:** `firmware-2711/default/pieeprom-2026-10-30.bin`, the newest in the `default` channel, which is the one
  `rpi-eeprom-update` uses unless told otherwise.

`post-image.sh` makes the update with the release's own tools, as `rpi-eeprom-update` does:
1. The config is the image's own (`rpi-eeprom-config pieeprom.bin`), less R59's keys, then R59's under `[all]`. That is
   how `m4-tune.sh` merges them.
2. `rpi-eeprom-config --config boot.conf --timestamp T --out pieeprom.upd pieeprom.bin` writes the image.
3. `rpi-eeprom-digest -c 2711` writes `pieeprom.sig` (its sha256 and `ts: T`).
4. The build fails unless `rpi-eeprom-config pieeprom.upd` reads back all six values: R59's five and, since
   boot-quick, `DISABLE_HDMI=1` (below).

The read-back of the 2026-11-28 build:
```
[all]
BOOT_UART=0
WAKE_ON_GPIO=1
POWER_OFF_ON_HALT=0
[all]
BOOT_ORDER=0xf1
NET_INSTALL_ENABLED=0
NET_INSTALL_AT_POWER_ON=0
ENABLE_SELF_UPDATE=0
FREEZE_VERSION=1
```
The image's own config had `NET_INSTALL_AT_POWER_ON=1`, which costs about 1 s at every power-on.

`recovery.bin`, `pieeprom.upd` and `pieeprom.sig` are 608,227 bytes (610,304 of p1, in clusters). p1 still has
11,268,096 bytes free.

What the maintainer sees:
- **An extra reboot, once.** On the first boot the Pi 4's ROM finds `recovery.bin` on the card and runs it. It
  flashes `pieeprom.upd` (after checking it against `pieeprom.sig`), renames itself `RECOVERY.000` and reboots. The
  next boot is the normal one, with the new settings. Flashing the card again brings `recovery.bin` back, so the next
  first boot flashes the same image again, with one more reboot.
- **A power cut during the update.** `recovery.bin` is renamed only after a good flash, and the ROM always runs it
  from the card before the EEPROM. So the next boot runs the update again: this is Raspberry Pi's standard recovery.
- **Reverting.** In Raspberry Pi Imager, choose Misc utility images → Bootloader (Pi 4 family) → SD Card Boot, write
  it to a spare card, and boot the Pi from it until the green LED blinks rapidly. That writes Raspberry Pi's default
  bootloader and config. A Pi OS card that ran `m4-tune.sh` also has the previous config in
  `/var/lib/oneauto/eeprom-before.conf`.

QEMU never runs `recovery.bin` (it boots the kernel itself), so the smoke test only checks the card: all three files
are on p1, the read-back has R59's values, the `.sig` matches, and `recovery.bin` is the release's. The hardware
checklist's item 29 confirms the update itself. The dev image has no `vcgencmd`, so it checks that p1 shows
`RECOVERY.000` instead of `recovery.bin` (the Mac can read it), and the bootloader's build date in
`/proc/device-tree/chosen/bootloader/build-timestamp` (R83a).

### The font cache (R85a)

`post-build.sh` runs host-fontconfig's `fc-cache` on the target, so no boot scans the fonts. host-fontconfig has no
Kconfig symbol, so `external.mk` adds it to `PACKAGES`, as Buildroot's own Makefile adds host-localedef. Three
things make the cache valid on the card:
- **The target's config.** `fc-cache --sysroot` reads its own (host) `fonts.conf` under the sysroot, finds none, and
  writes its default cache directory there. `FONTCONFIG_FILE=/etc/fonts/fonts.conf` (a path under the sysroot) gives
  it the target's, whose first cachedir is `/var/cache/fontconfig`.
- **Whole-second mtimes.** A cache records its font directory's mtime to the nanosecond (`FcCacheTimeValid`), and
  squashfs keeps whole seconds. So `post-build.sh` drops the nanoseconds of the font directories first.
- **The same cache format.** host-fontconfig and fontconfig are both 2.16.0, and the build host is aarch64 too
  (`le64`, cache version 9).

The squashfs now holds `/var/cache/fontconfig` with two caches (`/usr/share/fonts` and its `dejavu`) and
`CACHEDIR.TAG`, about 15 KB. `/var/cache` stays read-only, so if fontconfig ever finds the cache stale, it writes a
new one to `$XDG_CACHE_HOME`. Since R111 that is `/run/oneauto/cache`, on the tmpfs, not the data partition: fontconfig opens its
cache's name in every cachedir with a plain `open(2)` and takes the newest valid one, so a FIFO an earlier boot left
on the data partition hung the first frame, and a copied cache naming a FIFO as a font hung the first Home render. With the squashfs
cache valid (qemu-smoke's `font_cache_prebuilt`), fontconfig writes nothing there, so the tmpfs costs nothing.

### The certificate import (R84, R84a)

The maintainer copies `headunit.crt` and `headunit.key` onto the boot partition from the Mac. `inittab` starts
`/usr/sbin/oneauto-import-cert` once, as root, beside OneAuto (`null::once:`): init doesn't wait for it, so the first
frame doesn't either. OneAuto loads the files at each phone connection, so a pair imported after it starts is used
from the next one. The script:
1. Finds p1 from the data partition's device in `/proc/mounts` (`mmcblk0` on the Pi, `mmcblk1` in QEMU). If the data partition isn't mounted, it
   stops: there is nowhere to put the pair, so p1 is left alone.
2. Mounts p1 read-only, `nodev,nosuid,noexec,umask=077`, at `/run/oneauto-boot` (mode 0700).
3. If both files are there, copies them to the data partition as oneauto (`setpriv --nnp chpst -u oneauto:oneauto`), from file
   descriptors root opened. Each is written as `NAME.tmp` with umask 077, synced, renamed into place, and synced
   again for the directory. This BusyBox has no `fsync` applet, so `sync` does both. Root never writes the data partition, so a
   process running as oneauto can't steer root's writes with a link.
4. Only then remounts p1 read-write, deletes both files, syncs and unmounts.
5. Logs one line to the kernel log (`dmesg`): no pair, imported, only one file (nothing touched), the data partition missing, or
   failed with the reason. On a failure before step 4, the pair stays on p1 and the next boot tries again.

OneAuto chooses the pair at each phone connection (`cert_paths` in `main.rs`): the data partition's when both files are there,
otherwise the one baked into the image (R89, next). `ONEAUTO_CERT` and `ONEAUTO_KEY` override both, and
`oneauto-run` sets neither. So a pair imported while OneAuto runs is used from the next connection, with no restart.
OneAuto logs the pair it resolves at start and at each session.

A Mac also writes AppleDouble files (`._headunit.crt`, `._headunit.key`) next to them. They hold Finder metadata,
not the key, and the import leaves them.

### The baked-in certificate (R89)

By the maintainer's instruction, the maintainer's builds carry the head-unit certificate in the squashfs, at
`/etc/oneauto/headunit.crt` and `.key`, owned by root:oneauto (gid 1001), mode 0640.
- **Where it comes from.** `post-build.sh` installs it from the repo's git-ignored `secrets/headunit.crt` and
  `secrets/headunit.key`. It reads them at `/src/oneauto/secrets`, the read-only repo mount that `build-br-app.sh`
  also uses; `ONEAUTO_SECRETS` overrides that path.
- **Ownership.** `post-fakeroot.sh` sets it under fakeroot, because post-build runs unprivileged.
- **The build log** names the certificate's subject and expiry, never the key.
- **Without both files** (or with files the build's user can't read), the build fails: a dev image once reached the
  Pi without the pair, and every phone session failed at TLS. With `ONEAUTO_NO_CERT=1` it prints a WARNING instead and
  the image has no certificate (CI and emulator builds). An earlier build's pair is removed from the target first.

The key is then in `sdcard.img`, and in any `.img.xz` that `br.sh release` makes from that build. The dev user is in
group oneauto (`users-dev.table`), so on a dev image `dev` can read the key too.

## The card layout (R116, 0.9.0-pre2)

The maintainer's ruling R116: at least 2 GB for the system, so updates (`docs/design/updates-design.md`) never need a re-flash for
room. 512-byte sectors; every partition on a 4 MiB boundary (`align = 4M`), each logical one 4 MiB after its EBR:

| entry | holds | MiB | sectors from | size |
|---|---|---|---|---|
| p1 | boot, FAT32 (0x0C), bootable | 4–68 | 8,192 | 64 MiB |
| p2 | extended (0x0F): its EBRs at 68 and 200 MiB | 68–2252 | 139,264 | 2,184 MiB |
| p5 | data, ext4 `oneauto-data` (logical) | 72–200 | 147,456 | 128 MiB |
| p6 | **root A**, squashfs (logical): `root=PARTUUID=0ea0be4b-06` | 204–2252 | 417,792 | 2 GiB |
| p3 | **root B** (primary), empty until the updater fills it | 2252–4300 | 4,612,096 | 2 GiB |
| p4 | media, exFAT, made at the first boot (`oneauto-storage`'s `P4_START`) | 4300– | 8,806,400 | to 1 MiB short of the card's end |

- **The image ends after root A's squashfs** (about 236 MiB): `genimage.cfg` has neither `fill` nor `size`, so its
  file is its last written byte, while the table describes the whole slots. Root A must be the last thing written
  and nothing after it may need writing, which is why data and root A share the extended partition and root B is a
  primary (`forced-primary`) after it; media stays primary for the Mac. `docs/design/updates-design.md` §13 has the reasoning.
- **Flashing.** `dd` writes the file's bytes. Raspberry Pi Imager writes and verifies the file's length, with no
  sparse writes; it zeroes the card's first and last MiB first (and on Linux may discard the whole card), so p4
  stops 1 MiB short of the end (`P4_TAIL`). The kernel mounts a 2 GiB partition holding a 34 MB squashfs: squashfs
  reads only its own length, and the firmware reads only p1.
- **The data partition by device:** `/dev/mmcblk0p5` in `fstab` (and `/dev/mmcblk1p5`, QEMU's card), not
  `LABEL=oneauto-data`, so `mount -a` probes nothing.
- **Smallest card: 8 GB** (the layout and the 64 MiB media minimum need 4,365 MiB). On a smaller card the boot goes on;
  the storage helper reads nothing past sector 0, writes nothing, logs `too small for OneAuto's layout` and leaves a
  note the Media screen shows.
- **From an older card** (0.9.0-pre1 and before: p2 the squashfs at 68 MiB, p3 data at 192 MiB, p4 media at 256 MiB):
  one re-flash, which loses the media (it starts inside root A now) and, as every flash, the data. Nothing reads the
  old exFAT's bytes; the helper makes a new p4 at 4300 MiB.
- **Tests.** `crates/oneauto-storage` works the table and `P4_START` out from `genimage.cfg` and checks an old card's
  exFAT is never read; `tools/test-br-config.sh` pins `genimage.cfg`; `tools/qemu-smoke.sh` boots it on an 8 GiB card
  (`image_ends_after_root_a`, `kernel_sees_the_layout`, `reflash_over_old_layout` with `ONEAUTO_OLD_IMAGE`,
  `card_too_small_for_layout`, `data_mount_by_device`).

## Debugging without a cable

The maintainer's bench has no Ethernet, so the dev image's SSH needed another way in, and a car image needed a way to
show its logs. The maintainer's steps are in `docs/user/install.md` §7.

### The FAT debug log (car and dev)

`/usr/sbin/oneauto-logcopy` is root's; OneAuto stays unprivileged. It is switched on by an empty file named
`oneauto-debug` on p1:
- **`check`** (`::sysinit:`, after `mount -a`, before OneAuto). It mounts p1 read-only (`nodev,nosuid,noexec,umask=077`,
  at `/run/oneauto-logcopy`, mode 0700), looks for the flag and unmounts.
  - **Without the flag**, that is all it does. Its cost is in the smoke results below.
  - **With it**, it writes the boot number (one more than the highest `ONEAUTO-LOG/<n>`) to `/run/oneauto-debug`, logs
    `oneauto-logcopy: on: …` to the kernel log, and starts a loop in the background that copies every 10 s.
- **`oneauto-run`** sees `/run/oneauto-debug` and adds `RUST_LOG=info,oneauto=debug,aa_session=debug,aa_channels=debug,aa_wireless=debug` (nusb stays at info), `GST_DEBUG=2,v4l2*:3`,
  `GST_DEBUG_NO_COLOR=1` and `GST_DEBUG_FILE=/run/oneauto-gst.log`. Root makes that file (oneauto, 0600) in `/run`,
  which only root can write, so OneAuto can write the file but can't swap it for a link. GStreamer truncates its file
  at start, so a restart first moves the last run's to `oneauto-gst.prev.log`.
- **Each copy:**
  1. Stages the files in `/run/oneauto-logcopy.d`. The data partition's `oneauto.log.1` and `oneauto.log`, and the last 2 MiB of each
     GStreamer log, are read by a process running as oneauto, so root never opens a path oneauto controls. Also
     staged: `dmesg`, `/proc/uptime`, and `boot.txt`, the boot-stage lines grepped from both logs.
  2. Mounts p1 read-write, copies the files into `ONEAUTO-LOG/<n>/`, deletes the oldest boots while `ONEAUTO-LOG` is
     over 20 MiB (never the current one), syncs and unmounts. So p1 is read-write only for the copy.
  3. Rotates GStreamer's log once tmpfs holds more than 2 MiB of it: the copy becomes `gst.1.log`, and the file is cut
     (as oneauto). GStreamer goes on writing at its old offset, so the file has a hole, and the NULs are dropped when
     it's copied.
- **At shutdown**, inittab's `killall` also stops the loop, and `oneauto-logcopy copy` makes a last copy after
  OneAuto's log is closed, before `umount -a`. A copy killed while it was writing has its p1 mount unmounted first.

**p1 is 64 MiB** (genimage.cfg), up from 32 MiB, so that `ONEAUTO-LOG` has room. The partitions after it are R116's
("The card layout" below).

**Risk.** With the flag, p1 is written every 10 s, and a power cut during a write can damage the FAT that holds the
firmware and kernel. The install guide says not to drive with it.

### Wi-Fi client (dev image only)

- **The kernel.** Since M5 the car kernel has cfg80211 and brcmfmac as modules (R111, "M5's kernel and packages"
  below). `dev.fragment` adds `linux-dev.fragment` over `linux.fragment`, which pins `CONFIG_PACKET` for udhcpc and
  the signed `regulatory.db` (the kernel's own keys, SHA-256 built in; R104). `check-kernel dev` checks the merged
  fragment (`merge-fragment.awk` takes `CONFIG_` lines too).
- **The packages.** The car's firmware and `wireless-regdb` (`/lib/firmware/regulatory.db` and `.p7s`, which the
  firmware trim keeps; `post-build.sh` fails a dev build without them), plus `wpa_supplicant` with nl80211, which
  `check-config.sh` still refuses in a car `.config` (R127), and `iw` (R104).
- **config.txt.** Both images keep the chips powered (no `disable-bt` or `disable-wifi`). Dev's adds `enable_uart=1`,
  for its console on the mini UART (R127).
- **`/usr/sbin/oneauto-wifi`** (installed by `post-build.sh` in dev only; `inittab.dev` runs it `::once:`, after
  OneAuto's line). As root, it:
  1. Waits up to 30 s for OneAuto's `/run/oneauto/ui-up` (its first frame, R112), so it never competes with the
     first frame; without it, it goes on, so SSH over Wi-Fi still works to push a fix.
  2. Mounts p1 read-only and reads `wifi.txt`: `ssid=`, `psk=` and optionally `country=`. Each value is the rest of
     the line; CR line ends, a UTF-8 BOM and one pair of surrounding double quotes are dropped.
  3. Writes `/run/wpa_supplicant.conf` with umask 077. The SSID is written as hex, so it needs no quoting. The psk is
     either the 64-digit hex key, or a quoted 8–63-character passphrase (wpa_supplicant reads a quoted value up to its
     last quote, with no escapes). With no psk it writes `key_mgmt=NONE`. A bad file is logged with the reason, never
     the psk, and nothing starts.
  4. If there's no `wlan0` yet, waits up to 30 s for `/run/oneauto-late/modules-ready`: since M6, `oneauto-modules`
     loads the Wi-Fi modules (cfg80211, brcmutil, brcmfmac with `feature_disable=0x2000` (below), brcmfmac-cyw, then
     mmcnr's host bcm2835-mmc; R134, R136, R142) and then turns module loading off. Then it waits up to 10 s for `wlan0`.
  5. Runs `iw reg reload` (below), then `wpa_supplicant -i wlan0 -D nl80211` in the foreground, piped to
     `oneauto-wifi watch`, and `udhcpc -b -A 3 -i wlan0 -s /usr/sbin/oneauto-wifi` (3 s between rounds of
     discovers, not 20: on the Pi the join often came after the first three, and the address 23 s after it).
- **The address.** As udhcpc's script, `oneauto-wifi` runs Buildroot's `default.script`, then writes
  `wlan0 <ip>` to `/run/oneauto-ip` on `bound` and `renew`, and removes it on `deconfig`. Diagnostics shows it as
  `ip: wlan0 <ip>` (`diagnostics.rs`). The car image has no such file, so the line isn't there.
- **`wifi.txt` stays on p1**, in plain text, by the maintainer's choice: it's the maintainer's own card.

- **The regulatory database (R104).** Built in (M4b), cfg80211 asked for `regulatory.db` before `/` was mounted,
  logged `cfg80211: failed to load regulatory.db`, and never asked again (`net/wireless/reg.c` keeps the error).
  Without it `country=` is ignored and the world domain keeps 5 GHz off: on the maintainer's Pi only 2.4 GHz joined. Since
  M5 cfg80211 is a module that `oneauto-wifi` loads with `/` up; it still runs `iw reg reload` after the modules, and
  logs `regulatory.db loaded` or the error. The
  database is signed; the dev kernel checks it with its built-in keys (`CFG80211_REQUIRE_SIGNED_REGDB`,
  `CFG80211_USE_KERNEL_REGDB_KEYS`, `CRYPTO_SHA256`, asserted by `check-kernel dev`); Buildroot's 2026 database is
  signed by wens, whose certificate is in the 6.18 tree.
- **The status (R104).** `/run/oneauto-wifi-status` holds one line, which Diagnostics shows as `wifi: …` and each
  change of which goes to the kernel log (and so to the FAT debug log): `starting`, `no wifi.txt`,
  `wifi.txt unreadable (line N)`, `scanning`, `network not found`, `network is WPA3-only …`, `associating`,
  `wrong password`, `can't join (…)`, `connected <ip>` and a few more (the maintainer's table: `docs/user/install.md` §7).
  `oneauto-wifi watch` reads wpa_supplicant's lines, which name the SSID, so it never echoes one: it matches
  `4-Way Handshake failed`, `CTRL-EVENT-SSID-TEMP-DISABLED … reason=WRONG_KEY` and a `reason=15` drop (wrong
  password), `CTRL-EVENT-CONNECTED`, `-DISCONNECTED`, `-ASSOC-REJECT` and `-AUTH-REJECT`, and logs only its own
  words, with a field's value only if it is a number or a capitals word. wpa_supplicant sends its scan events only to
  a control socket, so for "not found", a ticker writes `@tick` every 5 s, and after three with no join the watcher
  reads `iw dev wlan0 scan dump` and compares each SSID with `wifi.txt`'s in hex.
- **WPA3.** Buildroot's wpa_supplicant has SAE only with `BR2_PACKAGE_WPA_SUPPLICANT_WPA3`, which pulls in OpenSSL;
  the dev image doesn't have it, so it joins WPA2 and WPA2/WPA3 mixed networks, and says `network is WPA3-only` for
  the rest. Turning it on means `key_mgmt=WPA-PSK SAE` and `ieee80211w=1` in the config (`test-br-config.sh` asks
  for both if the option appears), and brcmfmac's SAE on the 43455 is unverified.
- **Power save.** brcmfmac turns power save on (`brcmf_cfg80211_set_power_mgmt: power save enabled`), and on the
  maintainer's Pi the link then dropped in and out. The watcher runs `iw dev wlan0 set power_save off` at each
  `CTRL-EVENT-CONNECTED` and logs `power save off`; it stays off across rejoins (checked every 5 s on the Pi).
- **Joins that ended after 10 s (fixed 2026-11-28, on the maintainer's Pi).** brcmfmac hands the WPA2 4-way handshake to
  the chip's own supplicant (`BRCMF_FEAT_FWSUP`) but never reports the port authorized, and wpa_supplicant 2.12
  waits for that report (`events.c`: "wait for driver port authorized indication"). So no `CTRL-EVENT-CONNECTED`
  came, the watcher never turned power save off and showed a stale status, and after 10 s wpa_supplicant logged
  `Authentication with … timed out`, left with reason 3 and paused the network (`CONN_FAILED`, `status 16`), for
  minutes at a time. The regulatory domain going `?` then `IN` is cfg80211 resetting it at each drop.
  When the client has the radio (R127: `wifi.txt` without `oneauto-ap`, or wireless off), `oneauto-modules` loads
  brcmfmac with `feature_disable=0x2000`, so wpa_supplicant runs the handshake (`Key negotiation completed`); the
  access point's brcmfmac has no parameter, as M5 verified it (a `brcmfmac.feature_disable` left on `cmdline.txt`
  would reach it too).
  The generated config also has `disable_btm=1`: the AP's 802.11v steering moved the Pi from 2.4 GHz to its 5 GHz
  BSS on DFS channel 100, which the Pi never joined (another 10 s timeout each time). An image older than this
  fix gets the first part from `brcmfmac.feature_disable=0x2000` at the end of `cmdline.txt`
  (`tools/dev-push.sh <ip> --cmdline`): BusyBox modprobe adds module options from the kernel command line.
- **`wifi.txt` parsing (R104).** Values are trimmed at both ends; one pair of straight or curly quotes (“…”, ‘…’) is
  removed, curly ones with a `smart quotes removed` note on the status; CR line ends, a UTF-8 BOM, blank lines and
  `#` comments are fine; any other line is `wifi.txt unreadable (line N)`. No value is ever logged.

Measured on the maintainer's Pi (2026-11-28): with the database, 5 GHz joins as well as 2.4 GHz; the join takes about
29 s from power-on. The rest is still unverified on hardware, and QEMU has no Wi-Fi: its smoke test checks the
config file, the timing, `regulatory.db loaded` and the `no Wi-Fi chip` status.

### The live development loop (dev image only, R103)

`tools/dev-push.sh` (maintainer's steps: `docs/user/install.md` §7) puts a new OneAuto or boot file on a running dev image.
The car image's files are unchanged: `test-rootfs.sh`'s `car_unaffected_by_dev` checks that `post-build.sh` leaves
the car's launcher, `inittab` and module list as the overlay has them, adds no `/root`, `/home`, marker,
`oneauto-wifi` or `oneauto-usb`, and puts the `--script` hook in no car file.

- **Root over SSH, key-only.** `post-build.sh` writes `$ONEAUTO_DEV_PUBKEY` to `/root/.ssh/authorized_keys` as well
  as `/home/dev`'s (`/` is the read-only squashfs, so both are baked in). dropbear runs `-s` without `-w`: root may log
  in, and no password is ever accepted, so root's empty one (for the serial console) doesn't work over SSH.
- **The host key on the data partition.** A `sysinit` line in `inittab.dev`, before OneAuto starts, makes `/var/lib/oneauto/dropbear`
  (0700) and bind-mounts it on `/run/dropbear`, where `/etc/dropbear` points, only while `ls -nd` shows a root-owned
  0700 directory: the data partition's root is oneauto's, and nothing runs as oneauto yet to swap it. dropbear `-R` writes its keys
  there on the first connection, and they last until the data partition is made again. Without the data partition they stay on the tmpfs.
- **The push path.** `post-build.sh` builds dev's `oneauto-run` from the car's, with its `unpriv /usr/bin/oneauto`
  line replaced by `oneauto-run.dev`: an executable `/run/oneauto-dev/oneauto` runs instead, through the same
  `setpriv --nnp chpst -u oneauto:oneauto -d …`. `/run` is a tmpfs `nosuid,nodev` without `noexec` (the test keeps it
  so), and only root writes it, so oneauto can't plant a binary there. Each start logs `oneauto-run: running …` to the
  kernel log; only a pushed binary is asked its `--version` (`oneauto 0.6.0 (<git describe>)`, from
  `ONEAUTO_DESCRIBE`, which `build-br-app.sh` sets), so a boot runs nothing extra. `/etc/oneauto-dev` marks the image.
- **`dev-push.sh`** checks for that marker, then builds with `tools/br.sh app dev` or `kernel dev`, and streams the
  file over the SSH connection (`cat >`, size-checked, renamed whole). Not `scp`: macOS's scp speaks SFTP, which
  dropbear has no server for. OneAuto restarts with `killall oneauto`, and init respawns `oneauto-run`.
- **A boot file on p1, and nothing else.** (The m5 hardware session, 2026-11-28, found p1 100 % full of a hidden
  `.off/` holding copies of p1's own files. A hand-built SSH command had `$f` expanded on the Mac, so the Pi ran
  `mv /run/x/ /run/x/.off` with p1 at `/run/x`, and BusyBox `mv` copied p1 into itself. The tool made that worse: it
  kept `NAME.new` and `NAME.bak` on p1, up to 47 MB of 64 for a kernel, with no free-space check and no cleanup on a
  signal.) Now, for each file: p1 is mounted read-only and the old file read into
  `dist/dev-push/p1-backup/<ip>-<time>-<tag>/` on the Mac; the new one is staged in `/run/oneauto-dev/p1.new`; then p1
  is mounted read-write and the file written over the old one in place, only if p1's copy still has the POSIX cksum
  of the Mac's, the staged one has the new one's, and `df` shows room (FAT frees the old clusters first; 64 KiB of
  slack), then synced and read back by cksum. Run again after a dropped connection, it finds the new file there and
  says so. Every remote p1 command undoes a mount an earlier run left first, and on any exit (a hang-up too) unmounts
  p1 and drops its staging. `test-dev-push.sh` runs each against a stand-in p1 whose directories and other files are
  read-only to it (it drops to `nobody` as root) and compares every file's cksum afterwards; `wifi.txt`'s content must
  reach no output, log or Mac backup.
- **`--clean-p1`** removes, by an explicit list, what older runs left (`config.txt`, `cmdline.txt`, `Image` and
  `Image.gz` with `.bak` or `.new`; the `.bak` ones read to the Mac first), and `.off/` only if each file in it has a
  twin at the same path on p1; otherwise it lists what doesn't and exits 1.
- **Boot times.** `--boot-times` reads the dev inittab's `boot-trace: st_clo … uptime …` marker (time before the
  kernel: ST_CLO / 1e6 less the uptime, wrapped at 2^32 µs, as `tools/boot-trace.sh` does), `Run /sbin/init`'s
  timestamp, and the last `oneauto started` and the first frame after it in OneAuto's log. `--ab-config FILE
  [--boots N]` saves `config.txt` on the Mac and writes FILE over it, then N times reboots, waits for SSH from a new
  `/proc/sys/kernel/random/boot_id` (5 s apart, up to 5 minutes), and reads those times; then it writes the Mac's copy
  back and prints each column's median. An EXIT trap writes it back on every other way out (an error, a Pi that never
  comes back, SIGINT, SIGTERM, SIGHUP), or prints the Mac's path if the Pi can't be reached.
- **`--script NAME`** (only the names `buildroot/board/oneauto/dev-scripts` lists: `oneauto-wifi`, `oneauto-usb`).
  `post-build.sh`, in its dev branch only, puts one line after each one's `#!`:
  `o=/run/oneauto-dev/scripts/NAME; [ "$0" = "$o" ] || [ ! -f "$o" ] || exec /bin/sh "$o" "$@"`. dev-push sends the
  repo's file there (root's, as the push path is), after checking the Pi's copy has the hook. `test-rootfs.sh` checks
  the dev copies are the repo's plus that line, and `car_unaffected_by_dev` that no car file has it.

- **`--image DIR [--boot]`** (the controller's `netimage.sh`, folded in). On the Pi, `/`'s major:minor from
  `/proc/self/mountinfo` (the field after `-` must say `squashfs`) and `/sys/dev/block/<maj:min>` give the root
  partition and its size, so it is `mmcblk0p6` on an R116 card and `mmcblk0p2` on an older one, never assumed; a
  squashfs bigger than it is refused with the overshoot. With `--boot`, one read-only look at p1 sums `df`'s free
  space and the sizes of the files to be replaced, against the new files plus a 32 KiB cluster each and 64 KiB. Then
  a tmpfs of its own (`/run/oneauto-dev/image`, root's 0700, the squashfs's size plus 16 MiB) gets private copies of
  `/bin/busybox`, its loader and `libc`/`libm`/`libresolv`, and the squashfs over the SSH connection (size-checked,
  retried on a drop); its SHA-256 is checked on the Pi before anything is written. A 255 from SSH at any of these
  steps prints `connection lost; nothing was written`. `--boot` writes the boot files genimage put on p1 (the names in
  `DIR/genimage-dev.cfg`, else the board's `genimage.cfg`) through the per-file path above, less `start4.elf`,
  `fixup4.dat` and R83's EEPROM files, and `cmdline.txt` with the card's own `root=`. Last, a detached script run by the
  private busybox (`setsid`) writes the partition (`dd conv=fsync`), drops the caches, hashes the first N bytes back,
  and on a match reboots through sysrq (s, u, b): init's shutdown lines would run from the half-replaced root. On a
  mismatch it writes once more, then stays up with `FAILED` in its status file, which the Mac reads while the old boot
  answers. The Mac waits up to 5 minutes for a new `boot_id` (without the re-reboot `--ab-config` does) and hashes
  the new boot's root partition again. A `seam(updates)` comment marks the one line that picks the partition: the
  inactive slot, once tryboot selection is built. Root writes nothing on the data partition here (netimage.sh copied
  its log there, a path oneauto owns).

Not yet verified on the Pi: the backup-first boot-file writes, `--clean-p1`, `--script`, `--image` and the USB-C link (each
needs a dev image built from this tree; the maintainer's steps are in `docs/user/install.md` §7).

### The USB-C network link (dev image only)

The Pi 4's USB-C port is wired to the BCM2711's DWC2 OTG controller, which can be a USB device. The dev image makes it
a CDC NCM network adapter (`oneauto-usb`), so one cable from a Mac gives power and SSH. Load tier 2.
- **Kernel (`linux-dev.fragment`).** The gadget core built in (`USB_GADGET=y`: with it `=m`, Kconfig would force the
  NOP transceiver the car builds in down to a module), and as modules `dwc2` (`USB_DWC2_PERIPHERAL`), `libcomposite`
  (configfs), `u_ether` and `usb_f_ncm` (`USB_CONFIGFS_NCM`). bcm2711_defconfig's 17 other configfs functions are
  set off by name, as the fixup would otherwise bring them back with `USB_CONFIGFS`. `external.mk` keeps the `=m`
  lines of every fragment the profile names (`LINUX_KCONFIG_FRAGMENT_FILES`): the car still names `linux.fragment`
  alone. The car kernel keeps `dwc2` built in (host mode) with its DT node off, as before.
- **Device tree.** Dev's `config.txt` gets `config-dev.txt` (`enable_uart=1`, `dtoverlay=dwc2,dr_mode=peripheral`),
  and post-image.sh writes `genimage-dev.cfg`, genimage.cfg plus `overlays/dwc2.dtbo`. The overlay turns on
  `/soc/usb@7e980000` with the mainline `brcm,bcm2835-usb` compatible. The host ports are unaffected: the four USB-A
  ports are the VL805's xHCI on PCIe, a separate controller, and this one drives only the USB-C port, now never as a
  host. Boot time: no driver binds the node until `oneauto-modules` loads `dwc2` after ui-up, so the kernel's boot is the
  same; the firmware loads and applies the 801-byte overlay before the kernel, which the m5 log puts at about 20 ms
  (`oneauto-mmcnr.dtbo` took 19 ms). **Estimated, not measured:** `--ab-config` with and without the line measures it.
  The DT audit (`check-kernel dev`, which now audits `config.txt` with `config-dev.txt`) allows the node a module driver.
- **Modules.** Dev's `/etc/oneauto/modules` is the car's list, then `modules.dev` (post-build.sh), so `check-kernel
  dev` checks the kernel's modules against both and the car's list is unchanged. They are `!` lines: the one loader,
  `oneauto-modules`, loads them by name after ui-up and before it locks module loading, only when the node's status is
  `okay`.
- **`oneauto-usb`** is started by `oneauto-modules` after the lock (init has no line for it), and stops at once unless
  the node's status is `okay` (QEMU, or the line removed). It mounts configfs, makes
  `usb_gadget/oneauto` (1d6b:0104, "OneAuto dev", one configuration with `ncm.usb0`, fixed locally administered MACs
  so the Mac keeps its settings), binds it to the controller, gives `usb0` 10.55.0.1/30, writes `usb0 10.55.0.1` to
  `/run/oneauto-ip` (Diagnostics' `ip:` line; `oneauto-wifi` and it now each write only their own line, under
  `flock`), and runs `udhcpd` on `usb0` only: one lease, 10.55.0.2, subnet only, no router or DNS. dropbear listens on
  every IPv4 address, so it answers there with no change.
- **The firewall.** `nft-dev.nft` accepts `iifname "usb0"` TCP 22 and UDP 67 (before its `iifname != "wlan0" accept`,
  which also covered them); the car's ruleset has no `usb0`.

### The UI on the Mac

`tools/ui-preview.sh` runs `cargo test -p oneauto --test render -- --ignored --exact render_screens_to_png` (R52) in
the build image, with ci.sh's cargo settings and target volume (`ONEAUTO_TARGET_VOLUME`), so only the crate rebuilds,
then opens `target-renders/*.png` on a Mac. That is the Pi's own renderer (Slint's software renderer into the
display buffer) with the Pi's fonts. A native window was the alternative: the `oneauto` crate needs GStreamer, ALSA,
DRM and evdev, so it would take a separate crate with stub data and Slint's winit backend, a second copy of the UI's
property wiring, and macOS fonts in place of DejaVu.


## M5's kernel and packages (Task 8)

Wireless Android Auto needs Bluetooth, the built-in Wi-Fi as an AP and a firewall in the car image (R110, R113). None
of it may slow the boot before the first frame (G1), so:
- **The radios and nftables are modules (R111, amending R70).** `linux.fragment` turns `CONFIG_MODULES` on, unsigned
  (the root is read-only squashfs) and uncompressed (BusyBox's modprobe reads no xz; squashfs compresses them). Its
  `=m` lines are bt, rfcomm, hci_uart (with its Broadcom part and serdev), cfg80211, brcmfmac (SDIO), mmcnr's host
  (bcm2835-mmc), nf_tables (inet), nf_conntrack and nft_ct. `external.mk` still drops every other module of
  `bcm2711_defconfig`, then puts the fragment's back, and `olddefconfig` raises what they select. Since M6,
  `oneauto-modules` (R142) loads them after `ui-up` when it says `wireless=on`, after M6's USB storage and exFAT
  modules, then sets `kernel.modules_disabled=1`, then starts `oneauto-wireless`.
  - **The kernel loads no module by itself (R134).** `CONFIG_MODPROBE_PATH=""`, so `request_module()` returns at once
    (`kernel/module/kmod.c`), and a socket, netlink family or device can't pull a module in before `ui-up`. In the first
    M5 dev image, dropbear's `[::]:22` listener loaded `ipv6.ko` at 2.8 s, before OneAuto; now dropbear listens on IPv4
    only, as before M5. `mdev.conf` has no modalias rule either. Every module is loaded by name, from
    `/etc/oneauto/modules` (`rootfs-overlay/etc/oneauto/modules`), in its order: the list includes what the kernel
    would ask for by name (nft_ct; drbg, jitterentropy_rng, sha512 and sha3_generic for the default RNG; cmac for
    Bluetooth pairing; rfcomm; brcmfmac-cyw, the 43455's vendor code in this kernel), and BusyBox's modprobe adds
    the rest from `modules.dep`. mmcnr's host comes after brcmfmac-cyw (R136). `br.sh check-kernel` fails unless the
    kernel's `modules.order` is exactly this list, and the DT audit lets only mmcnr and the Bluetooth node have module
    drivers.
  - **IPv6 is built, but never loaded.** The brief's `inet` table (`NF_TABLES_INET`) depends on IPv6 in Kconfig, which
    the car kernel had off (bcm2711 builds it as a module, so the fixup dropped it). But the firewall doesn't need
    `ipv6.ko`: `nf_defrag_ipv6` doesn't depend on it, and QEMU's dev smoke loads an inet table with `ct state`
    without it. So the list marks it `!` (built, not loaded), and the car has no IPv6 at all: R121's "IPv6 off on
    `wlan0`" holds with no sysctl (there is no `/proc/sys/net/ipv6`).
  - **No user namespaces (R135).** With them, OneAuto (uid 1001, no capabilities) could make a user and network
    namespace of its own, hold `CAP_NET_ADMIN` there, and reach nf_tables, the kernel's most-attacked netfilter code.
    Nothing in either image uses them.
  - **Only the symbols the modules use are exported** (`TRIM_UNUSED_KSYMS`; modpost trims the list at link time, so
    nothing is compiled twice). Without it the export tables of every built-in added 409 KB to the `Image`.
  - **No wireless extensions** (`CFG80211_WEXT` off): their compatibility code is built in, not part of cfg80211.ko,
    and hostapd and wpa_supplicant use nl80211.
  - The netfilter hooks are built in (`NETFILTER` is a bool), but not the ingress and egress hooks, nor netdev or
    ARP tables. Symbol versions (`MODVERSIONS`), device coredumps (brcmfmac's), RFCOMM TTYs, Bluetooth's debugfs and
    brcmfmac's USB bus and debug output are off too.
  - **Deferred probes:** with modules on, a device waiting on a supplier without a driver waits 10 s after the
    initcalls (`deferred_probe_timeout`) instead of giving up at their end. In the Pi 4 B's DT no device names a
    driverless node as a supplier (the PMU and the CPUs point at the CPU and L2 nodes only), so nothing in the boot
    path should wait. Hardware item M5-2 should still check `dmesg` for `deferred probe pending`.
- **`config.txt` drops `disable-bt` and `disable-wifi`.** The chips stay powered, but no driver binds them until the
  modules load.
  - **mmcnr, the Wi-Fi chip's SDIO host, isn't probed during boot (R136).** Its driver, bcm2835-mmc, is a module, and
    the board's own overlay (`oneauto-mmcnr.dtso`, compiled by `post-image.sh` onto p1) leaves mmcnr only that
    driver's compatible: its second one, `brcm,bcm2835-sdhci`, would let sdhci-iproc take it at boot. bcm2835-mmc has
    no asynchronous probe, and its power-up sleeps 2 × 10 ms on the boot thread (`mmc_power_up`) before the SDIO
    scan; the first M5 build would have paid that on the Pi, where `disable-wifi` had kept mmcnr off. The SD card is
    on emmc2 (`mmc@7e340000`, `brcm,bcm2711-emmc2`, mmc0), driven by sdhci-iproc, built in and asynchronous, so the
    root mount doesn't need bcm2835-mmc. QEMU's card is on mmcnr, so `qemu-smoke.sh` leaves the overlay out, and
    sdhci-iproc takes QEMU's card there instead of bcm2835-mmc.
  - **The Bluetooth path probes nothing radio-related either.** The PL011 (amba-pl011, built in) probes at boot as
    it did before M5, when it was the dev console, and registers a serdev controller with the `bluetooth` child as a
    device. No driver binds it until hci_uart loads, and the chip's power line (`shutdown-gpios`, on the firmware's
    GPIO expander) is driven only by hci_bcm's probe. The mini UART (8250, built in) now probes as the console UART. Bluetooth keeps the PL011 (the `uart0` serdev child), so the dev console moves to the mini UART:
  `post-image.sh` adds `enable_uart=1` to dev's `config.txt` and `console=ttyS0,115200` to its `cmdline.txt`, and
  `inittab.dev`'s getty runs on the kernel console (R127). The DT's `stdout-path` is `serial0`, the mini UART, so the
  kernel never writes to the Bluetooth UART. QEMU still has `ttyAMA0`: `qemu-smoke.sh` applies `disable-bt` itself.
- **The dev image's brcmfmac is the car's module.** `linux-dev.fragment` now only pins packet sockets for udhcpc, and
  `oneauto-wifi` loads brcmfmac, brcmfmac-cyw and then bcm2835-mmc instead of re-probing the SDIO bus, so `wifi.txt`
  still works.
- **The packages** (car defconfig): `bluez5_utils` 5.79 with every client, tool and plugin option off (the network
  plugin defaults to on), `dbus`, `hostapd` 2.12 (nl80211, internal crypto, no WPS, EAP, VLAN or ACS), `nftables`,
  `brcmfmac_sdio-firmware-rpi` (Bluetooth and Wi-Fi) and `wireless-regdb`. BusyBox adds `udhcpd` (R119), and
  `modprobe` and `sysctl` are pinned on. Dev adds `bluetoothctl` and `btmon`, and keeps `wpa_supplicant`.
  `check-config.sh` now allows these in a car `.config`, and refuses there any BlueZ client, monitor, tool, OBEX, test,
  experimental, deprecated or plugin option, hostapd's WPS, BlueALSA, bluez-tools and wireless-tools, as well as
  `wpa_supplicant`, dropbear, dnsmasq, a getty and the rest, as before.
- **Trims (`post-build.sh`).** Only the Pi 4 B's radio firmware stays: the CYW43455's files in `cypress/` and
  `brcm/`, and the names brcmfmac and btbcm ask for (`brcmfmac43455-sdio.raspberrypi,4-model-b.{bin,clm_blob,txt}`
  then `brcmfmac43455-sdio.*`; `BCM4345C0.raspberrypi,4-model-b.hcd` then `BCM4345C0.hcd`), and `regulatory.db*`.
  hostapd_cli goes (no control socket, R118), and of dbus's tools only dbus-daemon and dbus-uuidgen stay (dev keeps
  dbus-send and dbus-monitor).
- **`/var/lib/bluetooth`** is a link to `/var/lib/oneauto/bluetooth` on the data partition (R129; `post-build.sh`).
- **`post-image.sh` copies the board's `config.txt` on every build.** rpi-firmware installs it only when that package
  is rebuilt, so the first M5 car build still had `disable-bt` and `disable-wifi` on p1 (`qemu-smoke.sh` showed it:
  the card named an overlay p1 no longer holds). The copy also keeps dev's `enable_uart=1` to one line, though
  `br.sh build` runs the script twice.

### Measured (Task 8, 2026-11-28; after review round 1)

| item | before (M4b, and b9332ff) | after |
|---|---|---|
| car `Image` | 16,288,256 B | 16,423,424 B (+135,168 B, +0.8 %; first M5 build +202,752 B) |
| car `Image.gz` | 7,062,813 B | 7,115,809 B (+52,996 B) |
| `Image` without the export trim | | 16,818,688 B (+530,432 B, first M5 build) |
| dev `Image` | 16,892,416 B (Wi-Fi built in) | 16,423,424 B (the car's kernel: same `.config`) |
| car `rootfs.squashfs` (LZ4 HC, 128 KiB blocks) | 16,855,040 B (b9332ff, with Tasks 1–7's OneAuto) | 21,540,864 B (+4,685,824 B) |
| `/lib/modules` | | 3,782,094 B uncompressed, 26 modules |
| `/lib/firmware` | | 713,564 B (2,718,881 B before the Pi 4 B trim) |
| dev `rootfs.squashfs` | 19,304,448 B (M4b) | 23,801,856 B |
| p1 free of 64 MiB (car) | 40,617,984 B | 40,431,616 B |

The `Image` growth (from the `System.map`s of the first M5 build): the trimmed export tables (39 KB), module support
(the loader, relocation, the `request_module` paths), the netfilter hooks, a little IPv6 (about 10 KB) and PKCS#7
verification for `regulatory.db`'s signature. Review round 1 took 67,584 B of that back: it took out symbol
versions, device coredumps, user namespaces, netfilter's ingress and egress hooks and the netdev and ARP tables, and
moved bcm2835-mmc out to a module. At the firmware's estimated SD read (0.2–0.6 s for 19 MB, m4c F2) the extra 135 KB is 1.5–4 ms, inside
R94's 30 ms: hardware item M5-2 measures it.

The squashfs: by package, uncompressed, the modules 3.8 MB, BlueZ 1.3 MB, hostapd 1.3 MB, libnl 1.0 MB, nftables
0.9 MB, dbus 0.8 MB, the Pi 4 B's firmware 0.7 MB, libnftnl 0.2 MB. squashfs reads on demand, so none of it is read
before the first frame.

`br.sh check-kernel` (car; dev gives the same lines):
```
check-config: /build/out-car/build/linux-custom/.config matches linux.fragment
module | /soc/serial@7e201000/bluetooth | brcm,bcm43438-bt | drivers/bluetooth/hci_bcm.c | CONFIG_BT_HCIUART_BCM=y && CONFIG_BT_HCIUART=m | Bluetooth: hci_uart binds the PL011 serdev child after ui-up (R111)
module | /soc/mmcnr@7e300000 | brcm,bcm2835-mmc | drivers/mmc/host/bcm2835-mmc.c | CONFIG_MMC_BCM2835_MMC=m | the Wi-Fi SDIO host: bcm2835-mmc after ui-up, so the chip is not enumerated during boot (R136)
br-dt-audit: 74 enabled nodes: 63 built in, 2 as modules, 9 allowed, 0 missing a driver
br.sh: kernel 6.18.50: 1497 built in, 26 modules, as etc/oneauto/modules lists them
```
Against M4b's 70 enabled nodes (62 built in, 8 allowed), the four new ones are mmcnr (a module, R136), the mini UART
(built in), mmcnr's `wifi@1` (allowed: brcmfmac binds by SDIO ID) and `uart0`'s Bluetooth child (a module).

The car packages (R79a, `car-packages.txt`) gain bluez5_utils, dbus, hostapd, libnl, nftables, libmnl, libnftnl,
brcmfmac_sdio-firmware-rpi and wireless-regdb. BlueZ's libglib2 and dbus's expat were already there.

#### QEMU, and the boot A/B

Both smokes pass, with Task 8's checks: no radio or firewall module's banner before `oneauto started` on any boot
(`modules_after_start`), an empty modprobe path and no module loaded on dev's plain card (`kernel_never_autoloads`),
and, on dev, `/etc/oneauto/modules` loading in order with no autoload, no IPv6, an inet table with `ct state`
loading, and pairing's crypto registered (`explicit_modules_load`). That check found a load-order bug the static
tests couldn't: jitterentropy_rng's init asks for sha3-256 by name, so with no autoload sha3_generic must come first
(the list now orders the crypto so). The module check skips dev's `wifi.txt` card: there `oneauto-wifi` loads
cfg80211 and brcmfmac once OneAuto's process runs, which in QEMU came 0.8 s before its start line; Task 9 makes it
wait for `ui-up`. With the card on PIO, QEMU's boot times are noisier too: one dev smoke had its second boot 0.55 s
later than the first (the check allows 0.5 s), and the rerun 0.03 s.

**The A/B** (car, `oneauto started`, two boots per smoke, three smokes each, alternating, on the quiet Mac; b9332ff's
image built in its own output):

| image | the six boots | median |
|---|---|---|
| b9332ff (no Task 8) | 3.83, 3.76, 3.60, 3.61, 3.60, 3.62 s | 3.615 s |
| Task 8 | 4.67, 4.53, 4.58, 4.50, 4.42, 4.51 s | 4.52 s |
| b9332ff with mmcnr on sdhci-iproc (a DT overlay for the test, nothing rebuilt) | 4.50, 4.44, 4.45, 4.42, 4.43, 4.47 s | 4.445 s |

`Run /sbin/init` is the same in all three (median 0.98–1.00 s), and so are the root mount (0.86–0.94 s) and
OneAuto's binary (12.9 MB in both images). The 0.9 s is all after init, in the stretches that read the card: init to
The data partition's mount +0.33 s, the data partition to OneAuto's start +0.5 s. **It is QEMU's root card, not the image:** QEMU puts the card on
mmcnr, and with bcm2835-mmc a module (R136) sdhci-iproc drives it there, by PIO ("using PIO" on the console), where
bcm2835-mmc used the DMA engine. b9332ff's image booted the same way is as slow (4.445 s), and the 0.075 s left
between it and Task 8's image is Task 8's own cost in QEMU. On the Pi the card is on emmc2, under sdhci-iproc with
and without Task 8, so this doesn't apply there. QEMU's `oneauto started` is about 4.5 s from now on; compare with
that, not with the pre-M5 runs (Task 10's `oneauto_frame_line_unchanged`).

The pre-M5 runs at the integrate merge (about 2.5–2.8 s) against b9332ff's 3.6 s here suggest that Tasks 1–7 added
about 0.9 s in QEMU before Task 8: OneAuto's binary grew from 10.2 MB to 12.9 MB, read over the same card. That pair
was not measured back to back.

## Measured (2026-11-28, Buildroot 2025.02.20, kernel 6.18.50 `cff533ae`, firmware `6f0881cb`)

### Times

| step | car | dev |
|---|---|---|
| Toolchain and its host dependencies, busybox and the kernel configure (Tasks 2 and 3) | 14 min 6 s (step times) | included below |
| First `make` after that | 19 min 56 s (`-j11`) | — |
| First `make` from an empty output, toolchain included | ≈ 34 min (the sum of the two rows above) | 42 min 48 s (`-j4`, alongside the car build) |
| `br.sh build` after that, with a cold Cargo cache | — | 1 min 56 s (cargo: 1 min 22 s) |
| `br.sh build` with nothing changed | 54 s (cargo: 12.7 s) | — |
| `br.sh release` (xz, sha256, legal-info, tar) | 32 s | 31 s |

The research's estimate was 45–90 min. The largest Buildroot steps for car were:

| package | time |
|---|---|
| host-cmake (only host-lzo, for host-squashfs, needs it) | 5 min 1 s |
| linux | 4 min 36 s |
| host-gcc-final | 4 min 2 s |
| host-gcc-initial | 3 min 11 s |
| glibc | 2 min 27 s |

Adding `cmake` to `Dockerfile.buildroot` would skip host-cmake, saving about 5 minutes per fresh output.

### Sizes

| item | car | dev |
|---|---|---|
| `Image` (uncompressed) | 16,288,256 B (15.5 MiB; 19,212,800 B before boot-quick's trims) | 16,892,416 B (Wi-Fi) |
| `Image.gz` (`gzip -9 -n`, beside `Image` on p1) | 7,062,813 B | 7,384,017 B |
| p1 free of 64 MiB | 40,617,984 B | 39,692,288 B |
| `rootfs.squashfs` (LZ4), p2 from 68 MiB | 15,601,664 B (19,087,360 B before final-wave's trims) | 19,304,448 B |
| target directory, uncompressed | 28 MiB (35 MiB before) | — |
| `/usr/bin/oneauto`, stripped | 10,241,200 B (Chakra Petch embedded) | same size |
| `sdcard.img` | 268,435,456 B (256 MiB, a power of two) | same |

Measured on the integrate merge (2026-11-28). `Image.gz` adds about 7 MB of incompressible data to the card, so the
car `img.xz` grows (see the CHANGELOG); dropping it once the maintainer has timed `kernel=Image.gz` takes that back.

### Checks

The binary (`readelf -d` and `-V` on `out-car/target/usr/bin/oneauto`, the same in dev):
- `NEEDED` lists libgstvideo-1.0.so.0, libgstbase-1.0.so.0, libgstreamer-1.0.so.0, libgobject-2.0.so.0,
  libglib-2.0.so.0, libgstapp-1.0.so.0, libgstallocators-1.0.so.0, libgio-2.0.so.0, libfontconfig.so.1, libasound.so.2,
  libgcc_s.so.1, libm.so.6, libc.so.6 and ld-linux-aarch64.so.1. Every one is in the target's `/lib` or `/usr/lib`.
- There is no RPATH. The interpreter is `/lib/ld-linux-aarch64.so.1`.
- The newest version it needs is `GLIBC_2.35`; the target glibc's newest is `GLIBC_2.41`.

The partition table (`sfdisk -d sdcard.img`, the same in car and dev):
```
label: dos
label-id: 0x0ea0be4b
sdcard.img1 : start=        8192, size=       65536, type=c, bootable
sdcard.img2 : start=       73728, size=       40960, type=83
sdcard.img3 : start=      393216, size=      131072, type=83
```

The squashfs (`unsquashfs -lls`) has:
- `/usr/bin/oneauto` and `/usr/bin/oneauto-run`;
- `/usr/lib/gstreamer-1.0/libgstvideo4linux2.so`, `libgstapp.so` and `libgstvideoparsersbad.so`;
- `/usr/share/fonts/dejavu/DejaVuSans.ttf` (and Bold), and `/etc/fonts/fonts.conf`.

At Task 4 the squashfs had no fontconfig cache, and the first boot wrote one to `$XDG_CACHE_HOME` on the data partition. That page
said Buildroot had no host fontconfig, which was wrong: `package/fontconfig` defines host-fontconfig, with no Kconfig
symbol. Since Task 6a the cache is built into the squashfs (R85a, above). Since S-M5 (0.9.0 fix round) so is the
GStreamer registry, `/usr/lib/gstreamer-1.0/registry.bin`: `post-build.sh` runs OneAuto's own `gst::init`
(`--media-check --init-only`) under `qemu-aarch64 -L <target>` (the build image's `qemu-user`), so the registry names
the plugins at their runtime paths. Before, it lived on the data partition, where one crafted registry would have run
in GStreamer's C parser at every boot. On the Pi the two v4l2 plugins, which register an element per device they find
as they load, are scanned again in memory at each `gst::init`; the read-only file is never written.

Shells and network tools:
- car: BusyBox's `sh`, `ash`, `getty` and `udhcpc` applets exist, but nothing starts the last two (R78). Since M5
  `udhcpd` is there too, for the AP (R119).
- dev: dropbear is added as well.

p1 (`mdir -i boot.vfat`) holds only R72's files, and since Task 6a R83's:
- `start4.elf`, `fixup4.dat`, `config.txt`, `cmdline.txt`, `Image` and `bcm2711-rpi-4-b.dtb`;
- `overlays/vc4-kms-v3d-pi4.dtbo`, and until M5 `disable-bt.dtbo` and `disable-wifi.dtbo`;
- `recovery.bin`, `pieeprom.upd` and `pieeprom.sig`.

The car `cmdline.txt` is `root=PARTUUID=0ea0be4b-02 rootfstype=squashfs ro rootwait quiet loglevel=0`; dev adds
`console=ttyAMA0,115200` (`console=ttyS0,115200` since M5, R127).

The data partition (`debugfs -R 'stat /' data.ext4`, and the image's data partition region is byte-identical to it):
- `/` is mode 0755, owned by 1001:1001 (oneauto).
- Its label is `oneauto-data`, with a 1 KiB block size and 65536 blocks. It holds only `lost+found`.

The kernel (`tools/br.sh check-kernel`, car and dev):
```
check-config: /build/out-car/build/linux-custom/.config matches linux.fragment
br-dt-audit: 70 enabled nodes: 62 built in, 8 allowed, 0 missing a driver
br.sh: kernel 6.18.50: 1561 built in, 0 modules
```
The 8 allowed nodes are gpiomem, the HEVC decoder, V3D, the four CPU nodes (where only EDAC matches) and `l2-cache0`,
each with its reason in `tools/br-dt-audit.sh`. With `CONFIG_I2C_BRCMSTB` removed from the built `.config`, the audit
fails on both HDMI DDC buses (`/soc/i2c@7ef04500`, `/soc/i2c@7ef09500`), which was Task 2's Critical.

### Release files

Version 0.5.0, from `tools/br.sh release` and `release dev`. Each run took about 32 s. The sha256 sums are of the
files as written.

| file | bytes | sha256 |
|---|---|---|
| `oneauto-0.5.0-rpi4.img.xz` | 21,972,952 | `76551b9dea392cb9017a895b0f490b26f66da05b95e7df43318e4de8045520c1` |
| `oneauto-0.5.0-rpi4.legal-info.tar` | 781,373,440 | `3223b27bdd5b2e57189f774d8c0073f44b65f6643adac4b34563edb6292aa8d1` |
| `oneauto-0.5.0-rpi4-dev.img.xz` | 22,654,376 | `f36b28e371501e6f66b14fe13363820f4f9a7c9094265f85955adca1d1174fef` |
| `oneauto-0.5.0-rpi4-dev.legal-info.tar` | 789,606,400 | `14df74778a0d0626506cc73bf7add538a72fb63c2bdeea7006092d5d437caa2a` |

Each `.img.xz` has a `.img.xz.sha256` beside it, which `shasum -a 256 -c` accepts. Each one decompresses to exactly
its build's `sdcard.img` (256 MiB; xz ratio 0.082). The dev image was built without `ONEAUTO_DEV_PUBKEY`. The 0.6.0
release (built with the maintainer's `~/.ssh/oneauto_dev.pub` for dev) replaces these files and this table.

The Task 4 legal-info tar held Buildroot's `legal-info/`: `manifest.csv`, the licences, and the sources of the target
and host packages (482 MB of target sources and 256 MB of host sources). It also held `buildroot-2025.02.20.tar.xz`,
because legal-info can't save Buildroot's own source outside a git checkout.

Since Task 6a, `release`:
- **Refuses** an image whose squashfs has no `usr/bin/oneauto` (`unsquashfs -l`), a tree that differs from
  `HEAD`, and an output built from another commit. `build` records the commit in `OUT/oneauto-commit`, with
  `-dirty` if the tree differed; `release` needs it to equal `HEAD`. Otherwise the tar wouldn't hold the source built.
- **Runs `make legal-info` first.** Then it writes every file as `.part` and renames them only when all are made, so
  a failure leaves no image in `dist/` without its sources.
- **Adds OneAuto's side to the tar**, which also covers the crates' MIT and Apache-2.0 notices and Slint's GPLv3
  source:
  - `oneauto-<v>-src.tar.xz`, which is `git archive HEAD`;
  - `oneauto-<v>-cargo-vendor.tar.xz`, which is `cargo vendor --locked` of `Cargo.lock`: 589 crates, about 64 MB as xz;
  - `NOTE-ONEAUTO.txt`, which says what each file is, and that the README's "Buildroot source code has not been
    saved" warning is answered by the Buildroot tarball beside it.
- rpi-eeprom's 117 MB tarball is now among legal-info's sources too.

## What the first build found

- **`oneauto` didn't build on its own.** `cargo build -p oneauto` failed with `cannot find function set_boxed_logger
  in crate log`.
  - The cause: `set_boxed_logger` needs log's `std` feature, and only the test graph turned it on (env_logger is a
    dev-dependency).
  - It broke the native `cargo build --release -p oneauto` in `legacy/tools/deploy.sh` too.
  - The fix: `crates/oneauto/Cargo.toml` asks for `log`'s `std` feature.
- **`make legal-info` failed** on the kernel's `LICENSES/preferred/GPL-2.0`.
  - The cause: Buildroot checks each licence file against every hash file of its package. Its stock linux and
    linux-headers hashes are for older kernels, and the 6.18 file is a newer text.
  - The fix: `external.mk` uses only our hash files for the two kernel packages. Those files now pin the pinned
    tree's three licence files as well as the tarball.

## The QEMU smoke test (Task 5)

```sh
tools/qemu-smoke.sh        # car: two boots of one card, about 3 min
tools/qemu-smoke.sh dev    # dev: two boots, then a boot with the data partition zeroed, about 4 min
```

It runs in the builder container, after `tools/br.sh build [dev]`. It boots copies of `out-<profile>/images/sdcard.img`
in QEMU 10.0's `raspi4b` (TCG, 4 × A72, 2 GiB), never the image itself. The kernel, DTB, `config.txt` and
`cmdline.txt` come from the copy's p1. The consoles, the cards and car's data partition logs stay in `/build/smoke/<profile>` in
the volume. `tools/test-qemu-smoke.sh` (in `ci-shell.sh`) checks the command line, and that the lines it waits for
are the ones the Rust code prints.

The test adds two things the card itself doesn't have:
- **To the kernel's command line:** the image's own `cmdline.txt` plus `earlycon=pl011,mmio32,0xfe201000
  console=ttyAMA0,115200 loglevel=7 printk.time=1`. `loglevel=0` would hide `Run /sbin/init`, which is a `KERN_INFO`
  line.
- **To the DTB:** `config.txt`'s overlays, applied by the test because QEMU boots the kernel itself and the firmware
  never runs. Two are left out:
  - `vc4-kms-v3d-pi4` turns on the HVS and HDMI. QEMU has neither, so the kernel takes a synchronous external abort
    at 0.39 s and panics.
  - `disable-wifi` turns off `mmcnr` (`fe300000`), and QEMU puts the SD card on that controller. Without it the
    kernel waits for the root device for ever. On the Pi the card is on EMMC2.

  `disable-bt` is added. The card has none since M5 (R111), but QEMU has no Bluetooth, so the test takes it from the
  build's overlays (p1 holds only `config.txt`'s). Without it the PL011 is `ttyAMA1`, so `console=ttyAMA0` opens
  nothing: "Warning: unable to open an initial console", and no getty and no OneAuto output on the dev console. The
  dev card's own `console=ttyS0` comes first, so the test's `ttyAMA0` is `/dev/console`, where the dev getty runs.

Each boot must show:
- `Run /sbin/init`;
- `oneauto started` within 120 s;
- the no-display line: `display: no display connected (no DRM card has one, and none is vc4); trying again in 5s`;
- exactly one start in the 30 s after it (`no_respawn_storm`). With no display OneAuto keeps running and retries
  every 5 s (`display/run.rs`), so a second start means it died;
- no `panic`, `Oops`, `Internal error` or `EXT4-fs error`.

The two profiles differ:
- **car.** OneAuto's output goes to `/dev/null` (`null::respawn`), so the test reads its log from the data partition. That means a copy
  of the data partition, with the journal of the killed guest replayed by `e2fsck`, then `debugfs cat`. A log line reaches the card
  only when the guest writes it back, 30–40 s later, so each boot runs to 80 s after OneAuto's start, then QEMU is
  killed. That's a power cut, not a shutdown. The console must show no `login:` and no reply to a typed `echo`
  (`qemu_car_has_no_login_prompt`).
- **dev.** OneAuto logs on the console. The test logs in as root on the serial getty and checks:
  - `/` is the squashfs, `ro`;
  - The data partition is `rw,nosuid,nodev,noexec,noatime`;
  - OneAuto runs as uid and gid 1001 with `NoNewPrivs: 1`;
  - the GStreamer registry is the squashfs's, root's 0644, and none is on the data partition (S-M5).

  It times a registry build and a font scan, then runs `poweroff`. Then it boots a card with the data partition zeroed
  (`qemu_boots_without_data`): OneAuto must still start and log `settings: … using defaults`.
- **Second boot**, both profiles: the same card again. `oneauto started` may be at most 0.5 s later than on the first
  boot, and no boot writes a `gst-registry.bin` on the data partition (S-M5). In dev, the data partition must mount without `recovery complete`, which shows that `poweroff` unmounted it.
- **Planted files** (`planted_data_files`, dev's second boot, R111): the data partition's root is oneauto's, so an earlier boot's
  OneAuto could have left anything there. The test runs `fc-list` with OneAuto's own environment, as oneauto, past a
  FIFO and a link to one under the squashfs cache's names in the data partition's old cache directory. Then it puts a FIFO, a link to
  one, a directory and an 8 GiB sparse file at the old registry name `gst-registry.bin` in turn, and kills OneAuto
  each time: the next OneAuto must log its decoder line (it got past `gst::init`); since S-M5 nothing reads that name,
  so the last plant is still there as planted.

**M6 (R142, R146): the card's media partition and the late modules.** Card `a` is an 8 GiB copy (`card a 8192M`,
since R116), so its first boot makes p4; the other cards are the image padded to 256 MiB, too small for the layout. Run at the M6 Phase 1 integration (results
in "M6 Phase 1: local music" below):
- `storage_after_ui_up`, every boot: `oneauto-modules` saw OneAuto's `ui-up` (no "no ui-up" line), and no
  `oneauto-modules:` or `oneauto-storage:` line comes before `oneauto started`. `modules_after` also counts SCSI's and
  the USB storage drivers' banners.
- `p4_created_to_card_end`, car and dev: the first boot logs `created`, `formatting`, `is type 07` and `mounted`, and
  `sfdisk -d` of the copy shows p4 at root B's end (8806400, read from the image's table), to 1 MiB short of the
  card's end rounded down to 4 MiB (7962624 sectors), type 7, with bytes 0–493 of sector 0 and both EBRs the image's.
- `p4_kept_second_boot`, car and dev: mounted, no `formatting` or `created`, and the same exFAT serial.
- dev: `kernel_never_autoloads` now expects the loader's modules (every loaded module is in `/etc/oneauto/modules`,
  the storage set among them), `modules_locked` (`kernel.modules_disabled` is 1, `/run/oneauto-late` root's 0755),
  `mounts_are_read_only` (`/run/media/internal exfat ro,nosuid,nodev,noexec,noatime,` with oneauto's gid and masks,
  `/dev/mmcblk1p4` root's 600), and `explicit_modules_load` counts the list plus the seven storage modules (R164's
  `ntfs3` among them).
- `reflash_keeps_media`, dev: a file put on p4 through a root remount, a poweroff, the image written over the copy's
  start; the next boot logs `adopted`, the file is there, the serial unchanged.
- `p4_format_resumes_after_cut`, car: a fresh 8 GiB copy, QEMU killed (SIGKILL) within 50 ms of the console's
  `oneauto-storage: formatting`; the table then holds p4 as `da`, and the next boot formats, flips to 7 and mounts.
- `card_too_small_for_layout` (was `no_room_on_256mib_card`), car's debug card and dev's certificate card: one
  `too small for OneAuto's layout` line, sector 0 the image's, and (dev) the Media screen's note.
- `oneauto_frame_line_unchanged`, car: the first boot's `oneauto started` within 0.5 s of `ONEAUTO_M5_STARTED`, the
  base image's on the same host (passed to the container; skipped without it).
- Task 13: `media_thread_after_first_frame`, every boot (OneAuto's media thread logs its first line SPLASH_WAIT after
  the start, QEMU drawing no frame); dev's `registry_second_boot_within_20ms` (`oneauto --media-check --init-only`, as
  oneauto with the data partition registry, median of 3 on each boot) and `media_check_on_image` (the CI's audio fixtures copied
  from p1 onto p4, each decoded by the image's GStreamer and FFmpeg; the decoder per file in the output).

Since the debug-access work, the smoke test also covers the FAT debug log and `wifi.txt`. With the default volume
it runs in `oneauto-br`; `ONEAUTO_BR_VOLUME` picks another, as for `br.sh`.
- **dev, first boot** (`no_debug_flag_no_p1`): p1 is not mounted, nothing of the debug log is in `/run`, OneAuto
  runs with `RUST_LOG=info`, and `oneauto-logcopy check` without the flag is timed over 10 runs.
- **dev, a card with `oneauto-debug` and a throwaway `wifi.txt`:**
  - `qemu_debug_log_on_p1`: the boot number is 1, and OneAuto runs with the debug environment and a 0600 GStreamer
    log that oneauto owns. After `poweroff`, `ONEAUTO-LOG/1` holds all five files, with debug lines, and an uptime
    past 30 s. OneAuto must start no more than 0.5 s later than without the flag.
  - `qemu_wifi_txt_config`: `/run/wpa_supplicant.conf` is root's 0600 and byte-for-byte as expected (compared by
    md5, so the psk is never typed on the console). The psk is nowhere on the console or in `ONEAUTO-LOG`.
- **car, a card with `oneauto-debug`:** `ONEAUTO-LOG/1/oneauto.log` reaches p1 through the 10 s copies, and the files
  are there after QEMU is killed (a power cut). The same 0.5 s gate applies.

Run on the integrate merge (2026-11-28): all pass. car: `oneauto started` at 2.76 s and 2.53 s (Run /sbin/init 0.84 s
and 0.67 s), 2.50 s with the flag, and the card with its data partition zeroed boots. dev: 2.64 s and 2.64 s, 2.68 s with the flag and
`wifi.txt`; `oneauto-logcopy check` without the flag takes 54 ms under TCG. The 496116b base was about 2.7–2.9 s.

### Results (2026-11-28, the Task 4 images, Docker Desktop on Apple Silicon)

The times are the guest's uptime, from the kernel's timestamp and OneAuto's own line. The table is one run of each.
Over every passing boot that day, `oneauto started` ranged from 2.65 s to 3.55 s. The 3.55 s was a first car
boot whose second boot took 2.70 s. TCG's speed follows the host's load, so if the 0.5 s gate fails, rerun it first.

| boot | `Run /sbin/init` | the data partition mounted | `oneauto started` | starts in 30 s | registry inode |
|---|---|---|---|---|---|
| car, first | 0.93 s | 1.71 s | 2.90 s | 1 | 15 (made in this boot) |
| car, second (after a kill) | 0.81 s | 1.67 s, after `recovery complete` | 2.91 s | 1 | 15 (kept) |
| dev, first | 0.85 s | 1.62 s | 2.94 s | 1 | 15 (made in this boot) |
| dev, second (after `poweroff`) | 0.83 s | 1.55 s, clean | 2.79 s | 1 | 15 (kept) |
| dev, the data partition zeroed | 0.78 s | not mounted | 2.83 s | 1 | none: the data partition is missing |

`oneauto started` is printed before GStreamer and fontconfig start, so the second-boot gate measures the boot path
(including car's journal replay), not the registry. The registry check does that. The first-use costs, measured in
the dev guest as root with an empty `GST_REGISTRY` or `XDG_CACHE_HOME` in `/tmp`, then again (BusyBox `time`, real):

| | first (build) | second (reuse) | build cost |
|---|---|---|---|
| GStreamer registry (`gst-inspect-1.0`) | 0.14 s | 0.02 s | 0.12 s |
| fontconfig cache (`fc-list`, the five DejaVu Sans files) | 2.06 s (1.49 s of it sys) | 0.05 s | ≈ 2.0 s |

These are TCG times, slower than a Pi 4. With no display, OneAuto never renders, so it never builds the font cache in
QEMU: `/var/lib/oneauto/cache` stays empty, and the second-boot check can't cover fontconfig. The registry
OneAuto writes is 26,233 bytes, mode 0600, owned by oneauto.

### Console excerpts

car, first boot (the whole console after init; the typed `echo` is the test's, echoed by init's console):
```
[    0.926422] Run /sbin/init as init process
[    1.707790] EXT4-fs (mmcblk1p3): mounted filesystem 9ecb2650-2c23-479b-9f7c-2dde07a35702 r/w with ordered data mode. Quota mode: none.

echo "M-""SHELL"
qemu-system-aarch64: terminating on signal 15 from pid 28 (timeout)
```
car, its data partition log (`car-1.oneauto.log`; the decoder line repeats every 5 s):
```
[1970-01-01T00:00:02Z INFO  oneauto] oneauto started 2.90s after boot
[1970-01-01T00:00:02Z INFO  oneauto::settings] settings: /var/lib/oneauto/settings.toml: No such file or directory (os error 2); using defaults
[1970-01-01T00:00:03Z ERROR oneauto::display::run] video decoder: GStreamer element missing: v4l2h264dec (gstreamer1.0-plugins-good); trying again in 5s
[1970-01-01T00:00:05Z WARN  oneauto] no frame on screen within 3s; starting audio anyway
[1970-01-01T00:00:07Z ERROR oneauto::display::run] display: no display connected (no DRM card has one, and none is vc4); trying again in 5s
```
car, second boot: `[    1.668756] EXT4-fs (mmcblk1p3): recovery complete`, then the same.

dev, first boot:
```
[    0.845610] Run /sbin/init as init process
[    1.618626] EXT4-fs (mmcblk1p3): mounted filesystem 1d3e6385-5646-4b47-8db3-604ac1e30c93 r/w with ordered data mode. Quota mode: none.
Welcome to Buildroot
(none) login: Waiting for interface eth0 to appear[1970-01-01T00:00:02Z INFO  oneauto] oneauto started 2.94s after boot
[1970-01-01T00:00:03Z INFO  oneauto::settings] settings: /var/lib/oneauto/settings.toml: No such file or directory (os error 2); using defaults
..[1970-01-01T00:00:08Z ERROR oneauto::display::run] display: no display connected (no DRM card has one, and none is vc4); trying again in 5s
..... timeout!
run-parts: /etc/network/if-pre-up.d/wait_iface: exit status 1
```
dev, as root:
```
/dev/root / squashfs ro,relatime,errors=continue 0 0
/dev/mmcblk1p3 /var/lib/oneauto ext4 rw,nosuid,nodev,noexec,noatime,errors=remount-ro 0 0
Uid:	1001	1001	1001	1001
Gid:	1001	1001	1001	1001
NoNewPrivs:	1
     15 -rw-------    1 1001     1001         26233 Jan  1 00:00 gst-registry.bin
     14 -rw-r--r--    1 1001     1001          1955 Jan  1 00:00 oneauto.log
```
dev, `poweroff`:
```
# [   43.237728] EXT4-fs (mmcblk1p3): unmounting filesystem 1d3e6385-5646-4b47-8db3-604ac1e30c93.
umount: devtmpfs busy - remounted read-only
The system is going down NOW!
Requesting system poweroff
[   45.288346] reboot: Power down
```
dev, the data partition zeroed:
```
[    1.445312] LABEL=oneauto-data: Can't lookup blockdev
(none) login: Waiting for interface eth0 to appear[1970-01-01T00:00:02Z INFO  oneauto] oneauto started 2.83s after boot
[1970-01-01T00:00:02Z ERROR oneauto::logging] log file /var/lib/oneauto/oneauto.log: Read-only file system (os error 30); logging to stderr only
[1970-01-01T00:00:02Z INFO  oneauto::settings] settings: /var/lib/oneauto/settings.toml: No such file or directory (os error 2); using defaults
..[1970-01-01T00:00:08Z ERROR oneauto::display::run] display: no display connected (no DRM card has one, and none is vc4); trying again in 5s
```

### Results with Task 6a's images (2026-11-28, afternoon)

The host was busier than in Task 5's runs (load average 3–6 from other work), so every time is about 1 s later,
`Run /sbin/init` included. Compare boots within one run, not with the table above.

| boot (dev, one run) | `oneauto-import-cert` line | `oneauto started` |
|---|---|---|
| first, p1 without a pair | 2.68 s, "no headunit.crt or headunit.key" | 4.94 s |
| second (after `poweroff`) | the same | 4.23 s |
| The data partition zeroed | "data partition is not mounted", p1 never mounted | 4.79 s |
| a fresh card with a throwaway pair on p1 | 3.85 s, "imported …" | 4.06 s |

- **The import** finished before OneAuto's start line in both cases. It runs beside OneAuto, so it doesn't move that
  line. Run by hand as root with p1 empty, it takes 0.08–0.09 s (a read-only mount, a look, an unmount).
- **After the import,** the data partition holds `headunit.crt` and `headunit.key` as 0600 1001:1001, with the same sha256 as the
  pair put on p1. p1 no longer has them after `poweroff`.
- **The baked certificate** (R89) is root:1001 0640 in `/etc/oneauto`, and `chpst -u oneauto:oneauto cat` reads
  the key.
- **car** passes as before, and its console shows the import's "no headunit" line. Its runs were 5.86 s then 3.95 s
  for `oneauto started`, the noisiest of the day.

The font cache, as root in the first dev boot, once the crng was ready:

| `fc-list` with an empty `XDG_CACHE_HOME` | first | second |
|---|---|---|
| Task 6a's squashfs cache (no cache file written) | 0.21–0.24 s | 0.06–0.08 s |
| a cold scan (`/var/cache/fontconfig` left out of a copy of `fonts.conf`) | 0.58–0.60 s | — |

**Task 5's 2.06 s cold figure was mostly the crng.** QEMU disables the RNG200, so the kernel's random pool is ready
only at about 40 s. fontconfig's first `getrandom()` before then waits while the kernel makes entropy, and that time
counts as the caller's system time (1.5 s of the 2.06 s). With the first Task 6a image, the first `fc-list` took
1.68 s (1.52 s sys) and wrote no cache file, and `random: crng init done` appeared during it. The smoke test now
reads one byte of `/dev/random` before it times anything. The real cold scan is about 0.6 s in TCG. The Pi 4 has the
RNG200 built in, so this wait is QEMU's alone. R85a still removes the scan itself.

### What the first boots found

Nothing in the image had to change. Every failure was in how QEMU differs from the Pi, and the test now handles
each one:
- **The PL011 is `ttyAMA1` without `disable-bt`.** The console line had no device behind it, so after `Run /sbin/init`
  the console was silent. Fixed by applying `config.txt`'s overlays.
- **`vc4-kms-v3d-pi4` panics QEMU** (no HVS or HDMI).
- **`disable-wifi` hides the SD card in QEMU.**

  The test leaves out both overlays.
- **`raspi4b` can't reboot.** After a panic the kernel prints "Reboot failed -- System halted" and QEMU keeps running,
  so `panic=-1` is useless here. The test stops on the console's `panic` line. On `poweroff` QEMU exits by itself.

What the boots show, which is QEMU-only or by design:
- The decoder line `GStreamer element missing: v4l2h264dec` every 5 s: QEMU has no VCHIQ, so there's no `/dev/video10`.
- Dev's `ifup` waits 15 s for an `eth0` that QEMU lacks (no GENET).
- `random: crng init done` at about 40 s: QEMU disables the RNG200. The car kernel builds `HW_RANDOM_IPROC_RNG200` in.
- A car log loses its last 30–40 s at a power cut. The guest writes the log back only after 30 s, and the log file is
  never fsynced (`logging.rs`). The settings file is fsynced (`settings.rs`).

## USB drives: an accepted risk, and the one setting (S-H1, 0.9.0 fix round)

The security audit of 0.9.0-rc1 (`docs/security/audit-0.9.0-rc1.md`, H1) found that any USB device, a phone's USB
gadget included, gets its NTFS or ext4 filesystem parsed by the kernel as root, at once and with no pairing: a bug in
`ntfs3` or ext4 is kernel code execution. The read-only, `nodev,nosuid,noexec` mount doesn't change that, since the
kernel parses the metadata to mount it. **The maintainer keeps NTFS and ext4 (2026-11-30): an accepted risk.**

The choice is one line: `/etc/oneauto/usb-filesystems` in the squashfs (`rootfs-overlay/etc/oneauto/`), root's, which
`oneauto-storage hotplug` reads at each USB drive. It lists `exfat vfat ntfs ext4`; `exfat vfat` makes the car read
FAT and exFAT only, and a drive of another filesystem gets a note on the Media screen ("NTFS drives aren't read here
... Format it as exFAT"). A file with none of the words reads FAT and exFAT only. OneAuto can't change it (it is on
the read-only root; `settings.toml`, which OneAuto writes, has no say). An opt-in the maintainer switches on in the car
would be a file on the boot partition, read as `oneauto-debug` is. Every removable mount is `ro,nosuid,nodev,noexec,
noatime,nosymfollow`, and ext4 with `noload` (no journal replay on someone else's disk).

## The OBD broker (S-H2, 0.9.0 fix round)

With an OBD-II adapter fitted, OneAuto used to hold its tty (or BlueZ's RFCOMM socket) and could send the car any
request: a compromised OneAuto could reset ECUs or put raw frames on the bus (security audit 0.9.0-rc1, H2; earlier
O-I1). Now `oneauto-obd` holds the adapter: its own uid and gid `obd` (users.table), the only group that may open
ttyUSB and ttyACM (mdev.conf), started by root on OneAuto's first request (oneauto-power's `o`, which OneAuto sends
when the Vehicle screen first opens or "connect at start" is on, after ui-up: tier 3), with no new privileges, no
capabilities, no other group, a seccomp filter (oneauto-data's deny list, and sockets AF_UNIX and AF_BLUETOOTH only:
no network) and a socket in root's `/run/oneauto-obd` (obd:oneauto 0750). It connects a Bluetooth adapter's RFCOMM
link itself, so OneAuto never has that socket; OneAuto only finds the bonded adapter through BlueZ.

OneAuto's requests are a closed set (`crates/oneauto-obd/src/broker.rs`): the dialogue's setup commands, mode 01 for
the supported-PID maps and the PIDs it reads, modes 03 and 07, and mode 04 only as `A` then `X <token>`, rate-limited
to 20 a second. Anything else (another AT command, a header change, a monitor, a raw frame, another mode or PID) is
answered `?` and never reaches the adapter. The replies come back as printable ASCII only, bounded, and OneAuto's
fuzzed parsers decode them. The simulator stays in OneAuto.

**What a compromised OneAuto can still do to the car:** read the data the dialogue reads, and clear the trouble codes,
but only by forging the two presses (the token passes through OneAuto, so that much it can fake), only with the car
standing still by the broker's own last speed reading (0 km/h within 10 s), at most once in ten minutes and three
times while the broker runs. It can't send any other request or any frame. While no adapter is open, a compromised
OneAuto could still open its own RFCOMM socket to a bonded Bluetooth adapter (Bluetooth sockets need no privilege, and
OneAuto needs them for calls); while the broker holds the link, an adapter takes no second one.

## M6 Phase 1: local music (0.8.0)

Built on the x86_64 server at 0.8.0, in a Buildroot volume of its own (`ONEAUTO_BR_VOLUME=oneauto-br-m6`,
`--cpus=4`), from empty outputs; the base it is compared with is `m6-base` (`44cfdcc`), built in
`oneauto-br-m6base` from a copy of 0.6.0's car output with the kernel reconfigured (`br.sh kernel`) and rebuilt.

| step | time |
|---|---|
| `check-kernel` car, from an empty output (toolchain, kernel) | 49 min 42 s |
| `build` car after it | 37 min 48 s |
| `check-kernel dev`, `build dev`, empty output | 42 min 44 s, 37 min 6 s |
| `build`, `build dev` again (OneAuto only changed) | 3 min 27 s, 2 min 8 s |

`check-kernel` car and dev: 74 enabled DT nodes (63 built in, 2 modules, 9 allowed, 0 missing a driver), 1,500 built
in, 33 modules, exactly `etc/oneauto/modules`. M6's eight: `scsi_common`, `scsi_mod`, `sd_mod`, `usb-storage`, `uas`,
`exfat`, `ntfs3` (R164) and none else (no CRC module). **The `Image` didn't grow:** 16,423,424 B, as m6-base's.

**Sizes, car** (`rootfs.squashfs`; the target directory, uncompressed, per Buildroot's `packages-file-list.txt`):

| | m6-base | 0.8.0 | change |
|---|---|---|---|
| `rootfs.squashfs` | 21,549,056 B | 26,820,608 B | **+5,271,552 B (5.0 MiB; R162's Phase 1–2 budget is 12 MB)** |
| target directory | 41,224 KiB | 51,548 KiB | +10,324 KiB |
| `/usr/lib/gstreamer-1.0` | 1,052 KiB (5 plugins) | 3,380 KiB (19 plugins) | +2,328 KiB |
| `/lib/modules` | 3,888 KiB | 4,888 KiB | +1,000 KiB |
| `/usr/bin/oneauto` | 12,918,992 B | 13,799,632 B | +880,640 B (its libraries are m6-base's: no libgstaudio) |

Per package in the target, what M6 adds: ffmpeg 4,368,520 B (libavcodec 2.7 MB, libavutil 0.7 MB, libswscale 0.4 MB,
which gst1-libav selects), gst1-plugins-base +1,563,288 B (playback, typefind, audioconvert, audioresample, ogg,
vorbis), libvorbis 861,312 B, gst1-plugins-good +810,994 B (isomp4, wavparse, audioparsers, id3demux, apetag), the
kernel's modules +981,203 B, `oneauto-storage` 443,208 B, gst1-libav 256,488 B, gst1-plugins-ugly 133,464 B (asf),
gst1-plugins-bad +55,256 B (aiff), exfatprogs 51,056 B (`mkfs.exfat` alone) and libogg 34,432 B.

The dev `rootfs.squashfs` is 29,294,592 B (0.6.0's dev was 25,522,176 B; m6-base's dev wasn't built). Both images
have the maintainer's certificate baked in, and dev has the dev key.

**QEMU** (`tools/qemu-smoke.sh car|dev` on the server; dev's media check needs the CI fixtures in the volume first:
`docker run --rm -v oneauto-br-m6:/build -v $PWD:/src:ro -w /src oneauto-build:trixie bash tools/make-media-fixtures.sh
/build/media-fixtures`). The results are in the M6 integration report and below.

- **dev, all passed** (one run needed `ONEAUTO_SMOKE_SLACK=2`, its gates all within 0.5 s anyway; the run before it
  failed only the 0.5 s second-boot gate, 6.13 s then 7.98 s):
  - `media_check_on_image`: all 21 CI fixtures decode from p4 with the image's GStreamer 1.24.13 and FFmpeg 6.1.5, as
    oneauto: AAC (ADTS and M4A) `avdec_aac`, AC-3 `avdec_ac3`, E-AC-3 `avdec_eac3`, DTS `avdec_dca`, ALAC 16/44.1 and
    24/96 `avdec_alac`, FLAC 16/44.1 and 24/88.2, 96, 176.4, 192 `avdec_flac`, MP3 `avdec_mp3`, **Opus `avdec_opus`**
    (no libopus needed), Vorbis `vorbisdec`, WMA v2 `avdec_wmav2`, WAV and AIFF with no decoder. The gapless pair gives
    44,223 and 43,977 frames, 88,200 together, exactly the source's: 1.24's GstAudioDecoder applies the clipping meta,
    as 1.26 does.
  - `registry_second_boot_within_20ms`: `gst::init` with the data partition registry 36.2 ms on the first boot, 32.6 ms on the
    second (medians of 3, TCG); other runs 36.3/27.8 and 65.1/38.0 ms. A fresh registry (`gst-inspect-1.0`, 19 plugins)
    took 0.38 s, then 0.09 s reused.
  - The storage checks: p4 made to the card's end (524288 sectors at 524288, type 7, p1–p3 unchanged), mounted
    `ro,nosuid,nodev,noexec,noatime` with `gid=1001,fmask=0137,dmask=0027,iocharset=utf8`, kept on the second boot
    (same serial), adopted after the reflash with its file; module loading off; 29 modules loaded, all listed; no
    module, loader, helper or media-thread line before OneAuto's start on any of the eight boots.
- **car, all passed at the 0.5 s gates** (run `ab-m6-3`, and again with the gates at 2 s): p4 made to the card's end
  and kept with its serial on the second boot; **the power cut** (QEMU killed at `oneauto-storage: formatting`) left
  p4 type `da`, and the next boot formatted it, flipped it to 7 and mounted it; one `no room` line on the 256 MiB
  card; the data partition zeroed boots; the FAT debug log survives a power cut; no module, loader, helper or media-thread line before
  OneAuto's start.
- **G1, `oneauto started`, car (QEMU TCG on the shared server):** m6-base's and 0.8.0's car smokes run interleaved,
  each giving two boots. The host's load (other agents' builds) swung single boots from 5.0 to 9.1 s, so only the
  interleaved medians mean anything:
  - first round, before two fixes: m6-base 6.23 s (5.23, 6.19, 6.27, 7.49), 0.8.0 6.55 s (5.85, 6.15, 6.95, 7.50).
    Two pre-frame costs were found and removed: `oneauto-modules` forked BusyBox's `sleep` ten times a second beside
    OneAuto's start (now a `read -t` on a FIFO), and OneAuto linked libgstaudio and libgsttag for one `AudioInfo`
    (now read from the caps; its `NEEDED` list is m6-base's again);
  - second round, after them: **m6-base 6.22 s (5.55, 6.08, 6.36, 7.93), 0.8.0 5.95 s (5.18, 5.93, 5.96, 6.31)**.

  QEMU can't resolve R94's 30 ms: hardware item M6-1 decides.
- **Four checks the storage wave wrote but couldn't run were wrong** and are fixed: exFAT doesn't show `uid=0`; the
  `/run/media` mount count counted `ls` lines; a stray console character before a kernel timestamp read as 0 s; and
  the power cut killed `timeout`, not QEMU, so the "cut" format finished. `ONEAUTO_M5_STARTED` now reaches the
  container. `ONEAUTO_SMOKE_SLACK` widens the 0.5 s start gates on a loaded host (default 0.5).

**The release** (`br.sh release dev`, `br.sh release` on the server, from `a91cfb6`; 3 min 9 s and 2 min 30 s):

| file | bytes | sha256 |
|---|---|---|
| `oneauto-0.8.0-rpi4-dev.img.xz` | 36,819,400 | `dc1893f7fd0f8f85dd95448ebaea97e35c908e2b7c1ea54f046f99c45a94c3f9` |
| `oneauto-0.8.0-rpi4.img.xz` | 34,971,396 | `cdaf8abd3175de38170d61b61a52889c9f4b7659fa5b362ef5fcb2230f61f8cd` |
| the legal-info tars | 1,020,313,600 and 1,004,564,480 | |

On the Mac they're in `dist/` as `oneauto-0.8.0-m6audio-rpi4-dev.img.xz` and `oneauto-0.8.0-m6audio-rpi4.img.xz`, each
with its `.sha256` (`shasum -a 256 -c`: OK). Both have the maintainer's certificate baked in; dev has the dev key.

## Boot time: the levers that need no measurement (boot-quick)

The maintainer's Pi 4 showed about 13 s by eye from power-on to Home, with `boot: start 2.80s frame 3.03s` in
Diagnostics, and the splash never seen. These levers come from `docs/research/boot-time-levers.md` (on `m4c-boot-plan`). Each is
one commit, so any one can be reverted alone. None has been timed on the Pi yet: the maintainer's stopwatch decides.

### One HDMI sync (F1)

`config.txt` has `max_framebuffers=0` (it was 2). The firmware no longer reads the EDID or drives a mode, so the
monitor gets its first signal at vc4's modeset, when OneAuto opens the display. Before, it locked to the firmware's
signal, lost it when vc4 turned that output off at bind (`vc4_crtc_disable_at_boot`), and locked again after
OneAuto's modeset.
- **Detection doesn't change.** vc4 reads the hotplug line and, failing that, probes DDC itself, and OneAuto takes
  the first connected connector. The legacy `hdmi_force_hotplug` and the other `hdmi_*` keys do nothing under KMS, so
  none is set (m4-research §1, and the test refuses them). For a monitor vc4 can't see, add
  `video=HDMI-A-1:1920x1080@60D` to `cmdline.txt` on the Mac: `D` forces the connector on.
- **The screen stays black until OneAuto's modeset.** It was black then anyway: `disable_splash=1`, and vc4 turned the
  firmware's output off at bind.
- **The splash.** It shows for about 0.23 s (start to first frame), then Home. A PC monitor takes 1–3 s to lock (est.),
  so the splash will likely still be gone before the monitor shows a picture. What changes is that the picture
  arrives one lock sooner. Seeing the splash would need OneAuto to hold it longer, or a panel that locks in under
  0.2 s.
- **The bootloader too.** R83's `pieeprom.upd` now adds `DISABLE_HDMI=1` to R59's settings, so the EEPROM bootloader
  never shows its HDMI diagnostics screen either. The cost: a card that doesn't boot shows only the green LED's
  flash code, not the diagnostics screen. To see that screen again, write Raspberry Pi Imager's bootloader image
  (Reverting, above). It takes effect on the first boot of a freshly flashed card, which reflashes the EEPROM and
  reboots once, as before.

### OneAuto before the device scan (I1)

init used to run four `sysinit` lines in turn before it started OneAuto: proc, `mount -a`, `mdev -d` (which walks
all of `/sys/dev` and runs a rule match, and sometimes a fork, for every node before it returns) and the USB
re-announce. Now:
1. `mount -t proc` and `mount -a` (sysfs, `/run`, `/tmp` and the data partition) are still in the foreground. **The data partition is mounted before
   OneAuto starts**, so OneAuto never runs on defaults while the card is fine (G6). These are the only mounts it waits
   for.
2. `/usr/sbin/oneauto-dev-perms` gives the nodes OneAuto opens `root:oneauto 660`, as `mdev.conf` does: `/dev/dri/*`,
   `/dev/video*`, `/dev/dma_heap/*`, `/dev/snd/*`, `/dev/input/event*` (no `/dev/vcio` since S-M3), and every USB device node but
   hubs (`bDeviceClass` 09 stays `root:root`), for a phone plugged in at power-on. devtmpfs has made them all as
   `root:root 600`. It runs `chgrp` before `chmod`, so no node is ever wider than its final mode.
3. `mdev -d`, then the USB re-announce, run in one `::once` line: BusyBox init starts it, and the certificate import,
   just before OneAuto, and waits for neither. The scan sets every owner exactly as before, and mdev keeps following
   hotplug with the same `mdev.conf`, so a node that appears later gets the same rule.

`test-rootfs.sh` checks it: `early_perms_match_mdev_conf` runs the script on a stand-in `/dev` and `/sys` and checks
every node it touches against `mdev.conf`'s rule, and that it skips hubs and nodes OneAuto doesn't open.
`coldplug_beside_oneauto` checks the sysinit lines are exactly the three above, with nothing in the background, and
that `mdev -d` runs once, from the `once` line.

A phone that enumerates after the permission step but before mdev listens gets its owner from mdev's scan. OneAuto
retries a phone it can't open (`Refused` is never cached, `aa-transport/src/usb.rs`), so it opens the phone once
mdev has run.

### Kernel built-ins (K1)

`linux.fragment` turns off the `=y` drivers of `bcm2711_defconfig` that OneAuto never uses (every `=m` was already
dropped): virtualisation (KVM), NFS client, server and root, F2FS, MD, USB mass storage, UAS and SCSI, NVMe, USB
gadget, DWC3, the USB network adapters, binder, IR, USB and PCI TV and webcam drivers, joysticks and netfilter
(netfilter's hooks are back since M5, for the AP's firewall: R111, R121).
Since 0.7.0 the car kernel also has no Ethernet driver (`BCMGENET`): its synchronous probe, with the UniMAC MDIO bus
it creates, took 0.19 s of the maintainer's Pi's boot, ahead of the SD card's and xHCI's drivers (`docs/dev/boot-times.md`).
The MDIO driver stays built in, with no device to bind. `linux-dev.fragment` builds GENET in again, so the dev image
keeps `eth0`, and the DT audit allows the car's driverless GENET node.
`test-br-config.sh` (`kernel_fragment_drops_unused_builtins`) pins the list, that dev builds `BCMGENET` in, and that
the touchscreen drivers (a car panel may be I2C), `USB_DWC2` and HID multitouch stay. `tools/br.sh
check-kernel` must still pass: every fragment line reached `.config`, and the DT audit finds a driver for every
enabled node. The `Image` sizes are under "Kernel forms" below.

### Kernel forms: raw `Image` or `Image.gz` (F2)

p1 now holds the same kernel twice: `Image` (raw, what `config.txt` boots) and `Image.gz` (`gzip -9 -n`, made by
`post-image.sh`). The Pi 4 firmware gunzips a gzip kernel itself, so `Image.gz` trades a smaller SD read for the
VPU's gunzip time. Which wins on the maintainer's card is a stopwatch question.

To try `Image.gz`, on the Mac:
1. Put the card in; the boot partition (p1, small FAT) mounts in Finder.
2. In `config.txt`, change `kernel=Image` to `kernel=Image.gz`. Save, eject.
3. Time five cold boots (below). To go back, change it to `kernel=Image` again.

A typo in `kernel=` means no boot (the green LED flashes an error), with nothing on screen: fix the line on the Mac.

Measured on the maintainer's Pi (2026-11-28): `kernel=Image.gz` gave no gain, 8.4 s before the kernel against 8.1 s with
the raw `Image`, so `Image` stays the default. `tools/dev-push.sh <ip> --ab-config <file>` times such a change over
several boots (`docs/user/install.md` §7).

### Timing it with a stopwatch

1. Pin the monitor to its HDMI input (no input auto-scan), and leave it on.
2. Flash the image. Its first boot updates the EEPROM and reboots once by itself (R83); let it reach Home, then
   power off.
3. For each of five boots: power off for 10 s, start the stopwatch as you plug the power in, stop it when Home is on
   the screen. Note the median and Diagnostics' `boot: start … frame …` line.
4. Compare with the old ≈ 13 s. Then try `Image.gz` (above) and time five more.
