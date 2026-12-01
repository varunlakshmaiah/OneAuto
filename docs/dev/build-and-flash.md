# Build, test, flash and update: for whoever resumes

This page is the map. The commands' full detail is in `docs/dev/buildroot.md` (building), `docs/user/install.md` (flashing and
the dev image) and `docs/design/ota-design.md` (updates). Where this page and those differ, the code and the script's own
header comment win. Nothing here was run again to write it.

## Repository layout

| Path | What it holds |
|---|---|
| `crates/oneauto` | The program: UI (Slint files in `ui/`, Rust in `src/ui/`), display, media, power, vehicle, settings |
| `crates/aa-*` | Android Auto: `aa-proto` (messages), `aa-transport` (USB), `aa-session` (TLS and session), `aa-channels`, `aa-wireless` (Bluetooth, hotspot, A2DP) |
| `crates/oneauto-*` | Features and helpers: `btmusic`, `camera`, `can`, `data`, `dsp`, `maps`, `mesh`, `net`, `obd`, `radio`, `screen`, `sensors`, `storage`, `update` |
| `buildroot/` | The Buildroot external tree: `configs/oneauto_rpi4_defconfig`, `board/oneauto/` (kernel and BusyBox fragments, root overlay, post-build scripts, `update-keys`, `update-url`), `package/` |
| `tools/` | `ci.sh`, `ci-shell.sh`, `br.sh`, `release-ota.sh`, `qemu-smoke.sh`, `qemu-ota.sh`, `dev-push.sh`, `hw-check.sh`, `soak.sh`, `ui-preview.sh` and the `test-*.sh` suites; `docker/` has the two build images |
| `docs/` | `user/`, `dev/`, `protocol/`, `design/` (with `adr/`), `security/`, `research/` |
| `hardware/` | `knob-pico/` (CircuitPython knob firmware) and `sensor-node/` (ESP32 sketch). Both untested |
| `legacy/` | The older Raspberry Pi OS path (`image/`, `system/`, `tools/deploy.sh`). The product is the Buildroot image |
| `secrets/`, `dist/` | **Git-ignored.** Keys and the head-unit pair; build outputs |

## Running the tests

Everything runs in Docker (Docker Desktop on the Mac, plain Docker on the server), so a Mac needs only Docker.

| Command | What it does |
|---|---|
| `tools/ci.sh [cargo args]` | `cargo test --workspace`, a release check, clippy `-D warnings` on the strict crate list, the DSP's CPU cost. `tools/ci.sh --no-fail-fast` runs all; `tools/ci.sh -p oneauto --test decode` runs one. After the 0.12 image pass: 1643 tests passed, none failed |
| `tools/ci-shell.sh` | Every shell suite (`tools/test-*.sh`, `image/`, `system/`, `buildroot/board/*/test-*.sh`) and shellcheck. 26 suites passed at the same point |
| `tools/br.sh check-kernel [dev]` | The kernel `.config` against `linux.fragment`, the module list, and the device-tree driver audit |
| `tools/qemu-smoke.sh car` or `dev` | Boots the built image in QEMU: init, "oneauto started", no panic, no respawn storm |
| `tools/qemu-ota.sh` | The update flow in QEMU with a model of the Pi firmware |
| `tools/ui-preview.sh` | Draws every screen to PNGs (`target-renders/`) without the Pi |

A flaky time-bound test (`push_never_blocks_and_counts_drops`) has failed once on a loaded server and passed on rerun.
QEMU timing gates can fail on a loaded host (`ONEAUTO_SMOKE_SLACK=2`); rerun before suspecting the code.
Hardware-side checks, run from the Mac against a dev Pi over SSH: `tools/hw-check.sh`, `tools/soak.sh`, `tools/g6-check.sh` (on the Pi, after a power pull).

## Building images

The images are built in the `oneauto-buildroot:trixie` container; the Buildroot tree and outputs live in the Docker
volume `oneauto-br` (`/build/out-car`, `/build/out-dev`). The repository is mounted read-only.

```sh
tools/br.sh fetch                  # once per volume
tools/br.sh build                  # car image
ONEAUTO_DEV_PUBKEY="$(cat ~/.ssh/oneauto_dev.pub)" tools/br.sh build dev
tools/br.sh check-kernel && tools/br.sh check-kernel dev
tools/br.sh release && tools/br.sh release dev   # dist/: .img.xz, .sha256, .legal-info.tar
```

- **A build needs the head-unit pair** (`secrets/headunit.crt`, `secrets/headunit.key`) readable by the container's
  user (uid 1000), or it fails. `ONEAUTO_NO_CERT=1 tools/br.sh build ...` builds without it (CI, QEMU).
- `release` refuses a tree that differs from `HEAD` or an output built from another commit, and bundles the sources
  (legal-info, `git archive`, the vendored crates) so the licence obligation is met by the release itself.
- A dev image built without `ONEAUTO_DEV_PUBKEY` has no SSH login, only the serial console.

### Building on the build server

`docs/dev/buildroot.md` ("Building on an x86_64 Linux server") describes the arrangement: a Linux x86_64 build server
holds a bare repository (`/srv/oneauto/repo.git`, the git remote `build-server`) and a working clone
(`/srv/oneauto/src`); an `env.sh` there sets resource limits (`ONEAUTO_DOCKER_ARGS`, `ONEAUTO_NICE`), and a small
`steps.sh` runs a detached chain of steps and logs them.

```sh
git push build-server <branch>
ssh user@build-server 'cd /srv/oneauto/src && git fetch -q && git checkout -q <branch> && git pull -q'
# then, on the server, after `. /srv/oneauto/env.sh`: ci.sh, ci-shell.sh, br.sh build, qemu-smoke.sh, br.sh release
```

Rules: name every container `oneauto-<script>-<pid>`
(the scripts already do); keep the limits; do not hold an ssh session open through a long step (use `steps.sh`);
`secrets/` and `dist/` in the server's clone must belong to uid 1000. **Signing keys never go to the server**: the
server builds, the Mac signs.

### Cautions for a volume that is not new

- **Docker's disk is finite and shared.** Docker Desktop on the Mac has one VM disk (about 131 GB on the maintainer's
  Mac) for every project, and overfilling it once wiped everything. A Buildroot output needs tens of GB; give Docker
  at least 60 GB and watch it.
- **Buildroot does not rebuild a package when only its options change.** In a volume that built 0.11 or earlier
  (each of `out-dev` and `out-car`, from `tools/br.sh shell`), run once before `tools/br.sh build`:
  `make bluez5_utils-dirclean` (otherwise BlueZ has no `Media1` and Bluetooth music cannot work),
  `make librtlsdr-reinstall` (otherwise `rtl_sdr` is missing) and, for dev, `make dropbear-dirclean` (otherwise
  dropbear's limits are missing). A fresh volume needs none. This is from CHANGELOG.md on `int`.
- A build from a worktree must be of a clean commit; `release` checks.

## Flashing a card the first time

Use Raspberry Pi Imager on a Mac (not Imager on Linux: it may wipe the music drive).

1. Check the download: `shasum -a 256 -c oneauto-<version>-rpi4.img.xz.sha256`.
2. Imager: Device Raspberry Pi 4; OS **Use custom**, the `.img.xz`; the card (8 GB or larger); say **No** to OS customisation.
3. Put the card in the Pi, the screen on `HDMI0` (next to the USB-C power port), power on. The first boot shows black,
   **reboots once by itself** (the one-time bootloader update; do not cut power if you can help it), then the splash and Home.
4. On the first boot the card gets its `ONEAUTO` music drive from the free space. A re-flash keeps it (from a Mac).
5. Every flash resets settings and pairings. Remove OneAuto from each phone's Bluetooth list and pair again.
   **Never restore a Bluetooth pairing backup after a re-flash.**
6. For the car image's first start in the car, follow `docs/user/first-run-checklist.md`.

## Dev image and car image

| | Car image | Dev image |
|---|---|---|
| Purpose | In the car | On the bench |
| Network | None. No SSH, no shell, no login prompt | Ethernet (DHCP) or Wi-Fi (`wifi.txt` on the boot partition); SSH as `dev` (and `root`) with the maintainer's key; a root shell on the serial console; clock by NTP; triage tools (`modetest`, `evtest`, `aplay`, `gst-inspect-1.0`) |
| Updates | Installs only a newer version, from the screen | Same, and an older or same version from a root shell with `--older` |
| Live loop | No | `tools/dev-push.sh` puts a new OneAuto or kernel on a running dev Pi |
| Size | 37.2 MiB root at 0.12.0-pre1 | 39.1 MiB root at 0.12.0-pre1 |

**One cannot be updated into the other**: root refuses a bundle of the other kind. Changing kind is a re-flash. Dev
images contain an SSH login and are meant never to be driven with; whether to run the dev image in the car at first is
an open decision (README.md). The certificate and its private half are in **both** images, so the images
themselves are not for publishing (see `docs/dev/releasing.md`).

## The head-unit certificate

The images carry `/etc/oneauto/headunit.crt` and `.key`, taken from the git-ignored `secrets/` at build time. Per the
documents it is the Android Auto Desktop Head Unit's already-public pair, and the maintainer allows it in public material
(`docs/design/ota-design.md` D12). It is the only private key an image may hold: `tools/release-ota.sh` refuses any other.
To use another pair, put `headunit.crt` and `headunit.key` on the boot partition; the Pi moves them to its data partition.

## Making and installing an update file

On the maintainer's Mac, with a build's `images/` directory copied from the server (public files only):

```sh
tools/release-ota.sh IMAGES_DIR NOTES_FILE     # NOTES_FILE: at most 24 lines of at most 160 characters
```

It writes `dist/ota/oneauto-<version>-<kind>.oaupd` and `dist/ota/oneauto-<kind>.idx`, signed with the release seed,
and **publishes nothing**: it prints the `gh release create ... --latest` command (a full release from `main`, because
the unit reads the latest non-draft, non-pre-release). It refuses an image that does not trust the release key, or that holds
any private key but the head-unit pair, and prints file names only.

Install on a unit:

- **From the screen** (car or dev): copy the `.oaupd` to the top of a USB drive or the `ONEAUTO` drive, then Settings
  › System › About › Check for update › Install, then Restart to finish. Or let it download once the repository is public.
- **From a root shell on a dev image**: `oneauto-update install /var/lib/oneauto/download/update.oaupd`, then
  `oneauto-update restart`; `oneauto-update install FILE --older` also accepts an older or the same version (dev only).
  `oneauto-update status` shows the state.

An update writes the inactive slot only (its boot files on the first partition and its root partition); the firmware pair
(`start4.elf`, `fixup4.dat`) is shared and never updated: a bundle with a different pair is refused ("flash this
version once").

## Signing keys

| Key | Where | Rule |
|---|---|---|
| Release seed | `secrets/ota-release.seed` in the repository checkout on the maintainer's Mac (git-ignored, mode 0600) | Used only by `tools/release-ota.sh`, in a container with no network |
| Recovery seed | `secrets/ota-recovery.seed`, same place | **Pending owner task: move it to offline storage and delete it from the Mac.** It signs the one update that replaces a lost or leaked release key |
| Public keys | `buildroot/board/oneauto/update-keys` (committed) | Every image trusts both. If both seeds are lost, units can only be re-flashed |
| Dev SSH key | `~/.ssh/oneauto_dev` and `.pub` | The public half goes into the dev image |

The seeds are never in the repository and never go to the server. This page records where they are; it did not open
them.
