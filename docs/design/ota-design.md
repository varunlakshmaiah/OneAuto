# Over-the-air updates (N-2)

Replaces `docs/design/updates-design.md` (the earlier sketch, kept for its research). Load tier **3**: nothing runs before the
first frame; after `ui-up` the root helper reads four bytes of device tree and two 512-byte sectors, and the rest runs
only when the maintainer asks.

## 1. Decisions

| # | Decision | Why |
|---|---|---|
| D1 | **Boot switch: the firmware's `tryboot` flag with `tryboot.txt`**, slots as `os_prefix` directories `a/` and `b/` on the one FAT p1. **No layout change, no EEPROM change.** | It is what Ubuntu Core's `piboot` ships on the Pi; the card layout (R116) already has both root slots. `autoboot.txt` + `tryboot_a_b` needs a FAT partition per slot (a re-flash and a new table) and still rewrites one file on p1 to commit. |
| D2 | **The VideoCore firmware (`start4.elf`, `fixup4.dat`) stays shared at p1's top level and is never written by an update.** A bundle names its pair by SHA-256; the root helper refuses one whose pair differs ("flash this version once"). | `start_file=` with a directory is undocumented; writing p1's top level is the riskiest write there is. The firmware is pinned (`pins.mk`) and changes rarely. Per-slot firmware could follow one hardware check of `start_file=` with a directory (not in the plan). |
| D3 | `config.txt` and `tryboot.txt` are each **exactly one 512-byte sector**: `[all]`, `os_prefix=a/` (or `b/`), then the build's `config.txt` without comments, padded with newlines. **Arming and committing each rewrite one sector in place through the raw partition** (no mount, so no FAT, directory-entry or boot-sector write). | The smallest atomic step the card offers. The board's config is 398 bytes (car) and 452 (dev) of 512; the packer refuses one that doesn't fit. |
| D4 | **Downloads go to the data partition (ext4, journaled), not the media partition.** | The bundle is **about 46 MB (car) / 52 MB (dev)**, not 245 MB (§9): it fits. p4 is exFAT (no journal: a power cut mid-write can damage the maintainer's music) and is mounted read-only by design (R144). If bundles ever outgrow the data partition, the inactive root slot (2 GiB, unused) is the staging place; no layout change. |
| D5 | **Download, parse and show run in OneAuto (uid `oneauto`, seccomp); a root helper `oneauto-update` re-verifies everything itself and does every write.** | The root side trusts nothing from OneAuto but a path; a separate download uid adds little while the fetch is `net`'s shared HTTPS code (seam below). |
| D6 | **Car: never a downgrade or a same-version reinstall, enforced by root. Dev: only from a root shell, `oneauto-update install FILE --older`; never from the screen** (root takes `install-older` only on the dev image). **car ↔ dev never cross**, enforced by root. | A downgrade reopens fixed holes; a dev bundle would put SSH on a car. The dev image has SSH, so a screen confirmation would add UI for no one. Changing kind is a re-flash. |
| D7 | **Hosting: GitHub Releases of the main repository** (`varunlakshmaiah/OneAuto`, releases cut from `main`); index URL `https://github.com/varunlakshmaiah/OneAuto/releases/latest/download/oneauto-<kind>.idx`, configurable. No token on the unit, ever. | The maintainer's choice. Until the repository is public the check gets 404 and says "Updates aren't published yet, or the update server can't be reached"; USB and media-partition updates work meanwhile. |
| D8 | **Checking is manual by default** (the Software update page). The setting "Check when online" (`update_check_online = true`) checks once per boot when the internet is reachable and only shows a line on Home. **Installing always needs a tap; restarting into the new version needs a second tap.** | Avoids surprise downloads and restarts. |
| D9 | **Driving: Install and "Restart to finish" are refused while OBD-II reports a speed above walking pace** (the buttons say "Stop the car to …"); without an adapter there is no speed signal, and the maintainer's tap is the gate. A download may run while driving; the install writes at idle I/O priority and never touches the running system. | No ignition or speed input exists yet (`power/ignition.rs` is simulated); OBD-II speed is the only one. |
| D10 | **Two signing keys in every image:** the release key (on the maintainer's Mac, in git-ignored `secrets/`) and a recovery key (generated with it, then moved offline). Either may sign. | A lost or leaked release key is fixed by one recovery-signed update that ships a new key list. |
| D11 | **Health = first frame + OneAuto's own checks (not safe mode, the audio device opens or the board has none) + 30 s with no OneAuto restart.** No first frame within 90 s, no healthy report within 90 s of it, or any OneAuto restart: roll back. | Extends `/run/oneauto/ui-up` and the crash accounting (`/run/oneauto-exits`) the reliability layer already keeps. |
| D12 | **The head-unit pair `etc/oneauto/headunit.{crt,key}` stays baked in the root image and may be in public bundles** (owner ruling: it is the Desktop Head Unit's published pair). The release tool refuses **any other** private key. | See §8. |

**Bootloader requirement.** `tryboot.txt` needs a Pi 4 bootloader from **2021-03-18 or later** (default channel since
2021-04-19; beta 2020-10-28). The maintainer's image flashes the pinned **2026-10-30** bootloader at first boot (R83), so it
qualifies. The helper also refuses to install when `/proc/device-tree/chosen/bootloader/tryboot` is missing (firmware
too old to report the flag). Read-only check on the Pi: the hardware test plan H0 (the bootloader's
`build-timestamp` from the device tree, and `tryboot` listed in `/proc/device-tree/chosen/bootloader/`). Pi 4 boards rev 1.0/1.1 also need an EEPROM that is
not write-protected; the maintainer's is rev 1.2.

## 2. What the firmware does (sources in §12)

- `reboot "0 tryboot"` sets a **one-shot** flag: "if set, is cleared but causes `tryboot.txt` to be loaded instead of
  `config.txt`"; "a crash or reset will cause the original `config.txt` file to be loaded on the next reboot". It is
  lost at power-off. The kernel passes it from `reboot(2)`'s `RESTART2` argument (` tryboot` after the partition number).
- `os_prefix` applies to the kernel, initramfs, `cmdline.txt`, DTBs and overlays; "unless the expected kernel and .dtb
  can be found at the new location/name, the prefix is ignored". Overlays come from `${os_prefix}overlays/` only if
  `${os_prefix}overlays/README` exists. So every slot carries `overlays/README`, and **p1's top level has no kernel**: a
  slot missing its kernel fails visibly instead of booting something else.
- `include` is not read by the bootloader: so `config.txt` is self-contained (D3).
- `/proc/device-tree/chosen/bootloader/tryboot` is 1 in a tryboot boot (32-bit big-endian).

## 3. p1 and the slots

```
config.txt       512 B: [all] / os_prefix=a/ / the build's settings      the default slot
tryboot.txt      512 B: the same, or os_prefix=b/ once b/ is verified    the slot a tryboot restart boots once
start4.elf fixup4.dat recovery.bin pieeprom.upd pieeprom.sig              shared, never written by an update
a/  Image  bcm2711-rpi-4-b.dtb  cmdline.txt (root=PARTUUID=0ea0be4b-06 …)  overlays/README  overlays/*.dtbo
b/  the same files; cmdline.txt says root=PARTUUID=0ea0be4b-03
```

Root A is p6, root B is p3 (R116, unchanged). Which slot runs: `root=` in `/proc/cmdline`. Which is the default:
`config.txt`'s `os_prefix`. Whether this boot is a trial: the device-tree flag. Nothing else decides the boot.
`config.txt` is now the updater's: a hand edit lasts until the next update, and one that changes its size stops
updates ("config.txt was edited") until a re-flash. The board's options live in `board/oneauto/config.txt`.

**First installation.** Cards flashed before this image have the old p1 (one large `config.txt`, files at the top),
so the OTA image is flashed **once** (Raspberry Pi Imager, as today). The partition table is unchanged; the flash
resets the data partition as every flash does; p4's media is kept (R146).

## 4. The flow

1. **Check.** OneAuto fetches the signed index (§6) and/or looks for `*.oaupd` on mounted drives and the media
   partition (`/run/media/*`, top directory). It shows the newest acceptable version and the notes.
2. **Download** (online only) to `/var/lib/oneauto/download/oneauto.oaupd.part`, resumable with HTTP `Range` from the
   stable URL each attempt (GitHub's signed asset URLs expire), only when the data partition has the remaining size
   plus 16 MiB free; then the index's SHA-256 over the whole file, then rename. The file goes once it is installed
   (or refused), so the data partition is lent, not spent. A definite refusal (404, 403, a bad
   range) ends the retries; network drops retry with backoff (2 s doubling to 60 s, at most 8 tries a check).
3. **Install** (tap). OneAuto writes `install <path>` to root's FIFO. The root helper opens the path itself (§7),
   then **verifies the whole file before any write**: signature, manifest rules, kind, board, version, `from`, the
   firmware pair against p1's, every part's SHA-256.
4. **Write the inactive slot**, in this order: point `tryboot.txt` at the default slot; mount p1 read-write once;
   replace the slot's directory; unmount; write the root partition (exclusive open, so never a mounted one). Every
   byte written is hashed again as it is written, so a file changed between the passes can't slip through.
5. **Read back** everything from the card (page cache dropped with `BLKFLSBUF`) and compare with the manifest.
6. **Arm:** `tryboot.txt` ← the new slot's sector (one raw sector write, read back). Status "Restart to finish".
7. **Restart** (second tap, D9). init's clean shutdown runs; its line before the unmount, `oneauto-update shutdown`,
   sees root's one-shot request, unmounts everything itself and calls `reboot(RESTART2, "0 tryboot")`. **This syscall is the only step QEMU can't run** (§10).
8. **Trial.** The firmware boots `tryboot.txt`'s slot once and clears the flag. After `ui-up` the helper watches
   health (D11). **Confirm:** `config.txt` ← the very sector in `tryboot.txt` (one raw sector write, read back). The
   new version is now the default.
9. **Anything else rolls back by itself:** an unhealthy verdict makes the helper reboot normally; a crash loop is a
   restart, so the same; a hang the watchdog catches, a kernel panic (`panic=5` is added to the command line), a power
   cut or the key turned off all reset the Pi, and the flag is gone, so `config.txt` boots the old slot. A hang before
   the watchdog starts (before the first frame) waits for the next power cycle, which in the car is the next stop.
10. **Result.** The helper keeps one record in root's directory on the data partition (`update-state/state`):
    `trying` before the restart, `updated` or `rolled-back` (with the reason) after. The next start shows it once on
    Home and always on the Software update page, in plain words: *"0.10.0 didn't start properly (no picture within
    90 s), so OneAuto went back to 0.9.0 by itself. Nothing was lost."*

### Power cut at each step

The fault model is the SD card's: a 512-byte write lands whole or not at all (what ext4 and FAT already assume).

| Step | What is being written | A power cut here, then power on |
|---|---|---|
| 1–2 check, download | the data partition (journaled ext4) | Old system boots. The `.part` file resumes. |
| 3 verify | nothing | Old system boots. |
| 4a `tryboot.txt` ← default | one sector | Old system boots (`config.txt` unchanged). Either content names a whole slot. |
| 4b inactive slot's directory on p1 | FAT, directory and data sectors of p1 (the default slot's files are never rewritten) | Old system boots. The half-written directory is never named by either boot file. |
| 4c inactive root partition | p3 or p6 | Old system boots. The partition is never named. |
| 5 read back | nothing | Old system boots. |
| 6 arm `tryboot.txt` ← new | one sector | Old system boots. `tryboot.txt` names the old or the verified new slot. |
| 7 restart requested | nothing on the card | The flag is volatile: old system boots, the record says "trying", the next start shows "didn't confirm". |
| 8 trial, before confirm | data partition only (the new OneAuto's own files) | Flag already consumed: **old system boots**, result "rolled back". |
| 8 confirm `config.txt` ← new | one sector | Old or new boots, both whole. If new: the helper sees it is the default and records "updated". |
| after confirm | the record | New system boots. |

Under that model no step can leave the card unbootable: `crates/oneauto-update/tests/power_cut.rs` cuts the power at
every one of an update's writes against a model of the firmware, and tools/qemu-ota.sh cuts the real image at the
steps one can time (§10). **What the model can't cover:** a card whose controller
corrupts sectors it wasn't writing when power drops. The writes on p1 that expose the boot partition to such a card:
the two one-sector writes (arm, commit) and one read-write mount per update (Linux sets and clears FAT's dirty bit in
p1's boot sector at mount and unmount, plus the FAT and directory sectors of the new slot's files). Mitigation: an
A1/industrial card with power-loss protection, and ignition-sense hold-up once fitted (power-clock seam). Worst case:
the card is re-flashed (the hardware test plan).

### 4a. Staging on the media partition (optional; library only)

Decision (0.19.0): **p5 stays the default and nothing changes for units in the field.** Today's bundle (46-52 MB) fits with the 16 MB reserve, so no unit needs more. `oneauto_update::staging` is the capacity fallback for a larger bundle, written and tested but **not wired** into OneAuto or the root helper:

| Option | Verdict |
|---|---|
| Inactive root slot as staging | Needs root to write it, so the download would have to flow through the helper; the install then overwrites its own source. Rejected. |
| New raw staging partition in the image layout | Safest at run time (own journal-free raw area, never mounted), but a partition-table change cannot reach units by OTA. Optional for new images later. |
| Temporary read-write p4 window (`staging::stage`) | Works on today's layout. Window = remount rw, one directory, resumable download with the whole-file SHA-256 before the final name exists, directory fsync, window closed on every path (guard), second SHA-256 from the read-only mount. Music files are never written. A cut inside the window leaves a `.part` and exFAT's dirty flag, not a corrupt bundle. |

Why not wired: p4 is mounted `uid=maps,gid=oneauto,fmask=0137,dmask=0027` and exFAT takes its owner and masks per mount, not per file; whether a remount can change them is unverified, and an unprivileged writer therefore cannot be given one directory today. Wiring needs the helper's `stage-open`/`stage-close` requests (root remount, mkdir) and one test on a real p4. Until then a short p5 is the existing "not enough room" message, with the USB and music-partition route.

## 5. The bundle (`oneauto-<version>-<kind>.oaupd`)

| Bytes | Field |
|---|---|
| 8 | `ONEAUTO` + `0x01` |
| 4 | manifest length M, little-endian, 1–16384 |
| M | manifest (UTF-8 lines, exact order below; no unknown line) |
| 64 | Ed25519 signature over the 12 + M bytes before it |
| rest | the `boot` files in manifest order, then `root` |

```
version 0.10.0
build 2026-12-01.8c3eeb9          letters, digits, . _ + -; at most 64
kind car                          car | dev
from 0.9.0                        the oldest running version this installs over
board pi4
firmware <sha256 start4.elf> <sha256 fixup4.dat>
boot <len> <sha256> config.txt    first, at most 4 KiB, must make one sector (D3)
boot <len> <sha256> cmdline.txt   second, one line, no root= (the helper adds the slot's)
boot <len> <sha256> <name>        kernel, DTB, overlays/README, overlays/*.dtbo: names config.txt uses must be here
root <len> <sha256>               the squashfs, 1 B to 2 GiB
```

Names: plain or under `overlays/`, nothing hidden, no other directory, at most 64 characters. At most 20 MiB of boot
files. The signature is checked before the manifest is parsed, and at most 16 KiB is read before it. Keys:
`/etc/oneauto/update-keys` in the read-only root, one 64-hex-digit Ed25519 public key a line.

## 6. The index and where updates come from

`oneauto-<kind>.idx`, at most 8 KiB, plain text, signed by the same keys:

```
oneauto-index 1
version 0.10.0
build 2026-12-01.8c3eeb9
kind car
from 0.9.0
size 36741120
sha256 <whole bundle>
url https://github.com/varunlakshmaiah/OneAuto/releases/download/v0.10.0/oneauto-0.10.0-car.oaupd
note What's new, one line each: at most 24 lines of at most 160 printable characters
sig <Ed25519 over every byte before this line, 128 hex digits>
```

The notes are shown as plain text, never interpreted. A replayed old index only means "no update".

**GitHub Releases (D7).** The index URL above is a stable alias: `…/releases/latest/download/NAME` answers **302** to
`…/releases/download/<tag>/NAME`, which answers **302** to a signed, short-lived URL on
`release-assets.githubusercontent.com` (measured 2026-11-30; older repositories used `objects.githubusercontent.com`),
which serves `206` to a `Range` request. **Hosts contacted: `github.com` and `release-assets.githubusercontent.com`.**
The fetch follows at most 5 redirects, HTTPS only, certificates checked against the image's CA bundle, and never stores
a redirected URL. "Latest" is the newest release that is neither a draft nor a pre-release, so OTA releases are cut as
full releases. GitHub's limit is **2 GiB per release file**; a bundle is ~46–52 MB, and the format caps the root at
the slot's 2 GiB. While the repository is private the unauthenticated request gets 404: a definite refusal, shown as
"Updates aren't published yet, or the update server can't be reached".

Trade-offs, three lines: **GitHub Releases** (chosen): free, already where the code is, 2 GiB a file, CDN; needs a public
repository and the redirect hosts above. **Any static host** (Cloudflare R2, a VPS): one host, your own domain, but
yours to keep up. A self-hosted server can serve the index later.

**Offline:** the same `.oaupd` on a USB drive's or the media partition's top directory, found by the same check.

## 7. Privileges

| Who | Runs as | Does |
|---|---|---|
| OneAuto | `oneauto`, no-new-privs, seccomp | the UI, the check, the index parse and download (through the `Fetch` seam), the drive scan, OneAuto's health marker |
| `oneauto-update serve` | root, started by `oneauto-modules` after `ui-up` (tier 3) | facts at start; the trial's watch, confirm or rollback; one request at a time from its FIFO; the status file |
| `oneauto-update shutdown` | root, init's shutdown line before the unmount | `reboot(RESTART2, "0 tryboot")` only if the helper left its one-shot request in `/run/oneauto-update/` |

The FIFO is `/run/oneauto-update/request` (root's 0755 directory, the FIFO `root:oneauto 0620`, as `oneauto-power`'s).
A request is one line of at most 4 KiB: `install <path>`, `install-older <path>` (dev image only) or `restart`.
The helper:
- **opens the path itself**, only under `/var/lib/oneauto/` (OneAuto's download) or `/run/media/` (root's read-only
  drive mounts), with `openat2` beneath that directory, no symlinks, no magic links, `O_NONBLOCK`, and takes only a
  regular file of at most 2 GiB + 21 MiB;
- **verifies everything again**, with the image's keys, its own version (`/etc/oneauto/release` in the read-only root,
  security audit L9) and kind;
- **writes only** the inactive slot's directory on p1, the inactive slot's root partition and the two sectors, all
  computed from fixed constants and the card that holds the data partition, never from the request; the root partition
  is opened `O_EXCL` (refused if mounted) and its size checked;
- **restarts only** after verifying and arming a slot in this run, and only on the request;
- keeps its state in `update-state/` on the data partition, a root 0700 directory it opens with `O_NOFOLLOW` and uses
  through that descriptor only (OneAuto owns the partition's root and could rename the directory, never enter it);
- writes `/run/oneauto-update/status` (tmp + rename, 0644) for OneAuto to read, and logs each step to the kernel log;
- runs its writes at idle I/O priority and nice 19, so audio never starves.

## 8. Keys, releases and secrets

- **First use** of `tools/release-ota.sh` on the maintainer's Mac makes `secrets/ota-release.seed` and
  `secrets/ota-recovery.seed` (0600, never printed, never committed: `secrets/` is git-ignored) and writes both public
  keys to `buildroot/board/oneauto/update-keys` (public; commit it). Images built after that trust both. Then move
  `ota-recovery.seed` to offline storage and delete it from the Mac.
- **Server builds never see a key.** Build on the server as today; copy the build's `images/` (public files) to the
  Mac; `tools/release-ota.sh IMAGES car|dev [NOTES]` packs and signs there, in a local container that mounts the seed
  read-only, and writes `dist/ota/`: the bundle and the index. It **prints** the `gh release create/upload` commands;
  nothing is published by it.
- **Release-tool checks** (each refuses): the image's `update-keys` lacks the release key (updated units could never
  update again); `/etc/oneauto/release` doesn't match the kind; `config.txt` doesn't make one sector; **any private key
  in the root image other than `etc/oneauto/headunit.key`** (by name: `*.key`, `*_key`, `id_*` without `.pub`,
  `*.seed`, `ota-*`; and by content: a file containing `PRIVATE KEY`). Only file names are printed.
- **What the root image carries from `secrets/` or the build's environment:** `etc/oneauto/headunit.crt` and
  `etc/oneauto/headunit.key` (car and dev; the Desktop Head Unit's published pair, an owner-approved inclusion);
  `root/.ssh/authorized_keys` and `home/dev/.ssh/authorized_keys` (dev only: the maintainer's SSH **public** key from
  `ONEAUTO_DEV_PUBKEY`). Nothing else. Dropbear's host keys and the hotspot passphrase are made on the unit, on the data
  partition. `wifi.txt` is never in a bundle (a bundle holds only the slot's listed files).
- **Release key lost:** sign the next release with the recovery key; its image lists a new release key and the
  recovery key. **Leaked:** the same, as soon as possible; until a unit installs it, the leaked key can sign updates,
  but each still needs the maintainer's two taps and comes only from the configured URL or a drive in the car. **Both
  lost:** units can only be re-flashed.

## 9. Budgets

| | Measured or computed |
|---|---|
| Bundle | measured on this branch's dev build: root squashfs 35.4 MB (car ≈ 29 MB), kernel `Image` 16.4 MB (the one config.txt boots today; `Image.gz` would be 7.1 MB), DTB 56 KB, overlays < 50 KB: **≈ 46 MB car, ≈ 52 MB dev**; 9 MB less each with `Image.gz` |
| Download | 46 MB at 2 / 10 / 20 Mbit/s (weak, typical, good phone hotspot): 184 / 37 / 18 s |
| Verify | SHA-256 on the Pi 4's A72 (no crypto extensions, ~100 MB/s): ~0.5 s a pass, 3 passes |
| Write + read back | 46 MB at an A1 card's ~15 MB/s write, ~40 MB/s read: **≈ 5 s**; p1's directory about 1 s |
| Trial | the boot, then 30 s healthy: about 45 s from the tap to "Updated" |
| Image cost | `oneauto-update` 0.6 MB in the root (measured), two keys (130 B), `/etc/oneauto/release`; p1 holds a second slot only after an update (+16.5 MB with `Image` of 64 MiB: two slots, the firmware, the EEPROM files and ONEAUTO-LOG's 20 MB fit) |
| Boot cost | none before the first frame; the firmware reads a 512-byte `config.txt` (was 2.6 KB) and looks in `a/`: to be measured (H-plan step H2) |
| Data partition | the download needs its size + 16 MiB free of 128 MiB (library ≤ 16, OBD ≤ 16, log 1), and is deleted once installed |

## 10. What QEMU proves, and the seam

`tools/qemu-ota.sh` boots the dev image's card in QEMU with **a model of the Pi firmware in the harness**: it reads
`config.txt`, or `tryboot.txt` when the flag is set, follows `os_prefix` to that slot's kernel, DTB and `cmdline.txt`
on the card's p1, and sets `/chosen/bootloader/tryboot` in the DTB to the flag. The flag is set when the helper prints
its restart line (the syscall it would make, `reboot(RESTART2, "0 tryboot")`, is the one thing not run for real) and
cleared at every boot. Everything else is the real image: the helper, its writes to p1 and p3/p6, the read-back, the
trial, the commit, the rollback. Not provable in QEMU: the firmware itself (tryboot, `os_prefix`, the bootloader's
choice), the watchdog (QEMU's resets the machine at once, so it is off there), SD power-loss behaviour, audio hardware.
Those are the hardware plan's (the hardware test plan).

The scenarios, in one run on the server: a tampered bundle refused before any write (p3, `b/` and `tryboot.txt`
untouched); A to B with the power cut while `b/`'s boot files are written, while its root is written, once it is
armed, and during its trial, each followed by a boot of A that works, then B confirmed and booting; B to A with the
power cut as the confirm is written (either slot boots whole); a version whose OneAuto never reports healthy rolled
back by itself, A booting with the reason on record. The test key (`[7; 32]`) goes into copies of the root only.

## 11. Data across updates

Updates never write the data partition or the media partition, except the download file and the helper's record.
A new version that changes a data file's format writes it **under a new name** (`settings.v2.toml`), migrating from the
old file on first start, and never deletes or rewrites the old one: a rollback runs the old version on its own file
(changes made during the trial are lost). Additive changes need nothing: every store reads with `#[serde(default)]`
and ignores unknown keys (tested: a newer `settings.toml` loads). The bundle's `from` refuses an update over a version
too old to have the migration.

## 12. Sources

- Raspberry Pi documentation, [Fail-safe OS updates (tryboot)](https://www.raspberrypi.com/documentation/computers/raspberry-pi.html)
  and [config.txt: autoboot.txt, tryboot_a_b, os_prefix, overlay_prefix, include, the `[tryboot]` filter](https://www.raspberrypi.com/documentation/computers/config_txt.html)
- [rpi-eeprom release notes (Pi 4)](https://github.com/raspberrypi/rpi-eeprom/blob/master/firmware-2711/release-notes.md):
  2020-10-28 tryboot (beta), 2021-04-19 "Implement tryboot for OS upgrade fallback" promoted to default, 2022-10-18 /
  2022-12-01 `[tryboot]` filter and `tryboot_a_b`
- [snapd `bootloader/piboot.md`](https://github.com/canonical/snapd/blob/master/bootloader/piboot.md) (Ubuntu Core: per-kernel
  directories on the one FAT partition, `config.txt`/`tryboot.txt` with `os_prefix`; `autoboot.txt` not relied on)
- GitHub, [About releases](https://docs.github.com/en/repositories/releasing-projects-on-github/about-releases)
  ("Each file included in a release must be under 2 GiB"); the redirect chain measured with `curl` on 2026-11-30
