# Safe updates: A/B system slots with automatic rollback

**Superseded by `docs/design/ota-design.md` (N-2).** Kept for its research and the layout record (§13); where they differ, ota-design.md rules.

Status: design plus the pure logic (`crates/oneauto-update`). **The card layout is built** (0.9.0-pre2, ruling R116:
§13): both root slots, the extended partition, the data partition by device. The boot still runs slot A only: the
tryboot selection, `autoboot.txt`, the one-sector `config.txt` and the root helper are not built yet. Load tier: **3**. A normal boot
costs one 4-byte read after `ui-up`; nothing runs, loads or allocates before the first frame.

## Decisions for the maintainer

1. **One re-flash.** Cards from before 0.9.0-pre2 have the old layout and no updater, so the A/B layout must be
   flashed once. That re-flash resets the data partition (settings, paired phones) as every re-flash does, and, since
   R116 moved the media partition, **the music on the old p4 too** (§12).
2. **Slot size: 2 GiB per root slot** (R116, the maintainer: "at least 2 GB for the system partition"; the car's squashfs
   is 33.5 MB today). The media partition starts after both slots, at 4300 MiB, fixed from then on.
3. **N = 30 s.** A new system is kept once its first frame has been on screen for 30 healthy seconds. With no first
   frame within 60 s, it is rolled back.
4. **A failed trial restarts at once** into the previous system (recommended). The alternative is to wait for the
   next ignition cycle.
5. **The signing key.** You generate an Ed25519 key and keep it offline (not in the repo). The image ships its public
   half. We recommend a second, spare key in the image, for rotation.
6. **Inserted drives.** A drive with an update file only updates the Settings row: no pop-up while driving
   (recommended). The alternative is a manual check only.
7. **Downgrades are refused.** Going back to an older version needs a re-flash. The manual "go back" in §6 is optional.
8. **The SD card.** One 512-byte write per update (the commit) relies on the card's power-loss behaviour (§8). We
   recommend an industrial or high-endurance card that advertises power-loss protection.
9. **`panic=5` on the kernel command line.** A kernel panic then reboots, so it falls back, instead of hanging
   (seam reliability).
10. **One kernel per slot: `Image.gz`.** It is 0.14 s faster than `Image` (docs/dev/boot-times.md), and two slots of
    `Image` would crowd p1.

## 1. Recommendation in one paragraph

Keep MBR. Put **both boot slots as directories `a/` and `b/` on the existing FAT p1**, selected by the Pi 4
firmware's own one-shot **tryboot** flag:
- `config.txt` boots the default slot;
- `tryboot.txt` boots the trial once, after `reboot "0 tryboot"`.

Both files are exactly one 512-byte sector, rewritten in place. Put **root A in p6, a logical partition inside an
extended p2** that also holds the data partition (p5), and **root B in the primary p3** after it. M6's media p4 stays a
primary partition, now at 4300 MiB (R116; §13 says why this order). The updater is a **small custom Rust crate plus a root helper**. Its format is a
signed text manifest followed by the files, streamed straight into the inactive slot and read back before the trial
is armed.

No EEPROM setting changes, and nothing new runs before the first frame. The cost in the boot path is two extra
partition-table sectors and a directory lookup, below the ±0.04 s measurement noise (§14).

## 2. What the Pi 4 bootloader offers

The maintainer's bootloader is build 2026-10-30. Every feature below is years older than that, and **none needs an EEPROM
setting**. R59's settings (`BOOT_ORDER=0xf1`, `FREEZE_VERSION=1`, `ENABLE_SELF_UPDATE=0`, `DISABLE_HDMI=1`) stay as
they are.

### The tryboot flag

- **Setting it:** `reboot "0 tryboot"`, that is `reboot(2)` `RESTART2` with the argument `"0 tryboot"`. The kernel's
  Raspberry Pi firmware driver passes the flag with `SET_REBOOT_FLAGS`.
- **Lifetime:** the flag lives in a clear-on-read register, so it lasts one boot, and it is lost at power-off.
- **Effect:** with the flag set, both the bootloader and `start4.elf` read **`tryboot.txt` instead of `config.txt`**,
  and `tryboot.img` instead of `boot.img`.
- **Visibility:** the flag shows at `/proc/device-tree/chosen/bootloader/tryboot`.

This file-level tryboot is what snapd's "piboot" uses on the Pi.

### autoboot.txt

`autoboot.txt` lives on the first FAT partition. It has `boot_partition=N`, a `[tryboot]` filter and `tryboot_a_b=1`,
which keeps `config.txt` but switches the partition. It came in the 2022-10/11 bootloader releases. It needs **a
bootable FAT partition per slot**: FAT, with `start.elf` on it.

### os_prefix

`os_prefix` is prepended to "kernels, initramfs, `cmdline.txt`, `.dtbs` and overlays". Two rules matter:
- **It is ignored unless the kernel and DTB exist at the prefix.** So p1's top level must hold no kernel, or a
  broken slot would quietly boot it.
- **Overlays stay shared unless `${os_prefix}overlays/README` exists.** So every slot carries `overlays/README`.

### start_file, fixup_file and include

- **`start_file` and `fixup_file`** select the firmware pair on a Pi 4. They must be a matched pair.
- **`include`** works in `start4.elf` but **not in the bootloader**. The bootloader only takes its settings (such as
  `start_file`) from `config.txt` itself, or from `tryboot.txt`.
- **Line length:** config lines are limited to 98 characters.

### Not verified on the maintainer's board yet (hardware checks, §15)

- whether `start_file` with a directory works;
- whether the bootloader still wants a top-level `start4.elf` to call p1 bootable (it is kept, §4);
- the flag after a watchdog reset.

## 3. Options compared

### Layouts

| | Tier-0 cost | Power-cut safety | M6 media (p4 primary at 256 MiB) | Existing cards | Complexity |
|---|---|---|---|---|---|
| **B1. MBR, extended p3 = root B + data; p4 media unchanged** (recommended) | +2 sectors (EBRs) in the partition scan, < 1 ms | One sector per commit; a write never touches the default slot | **Unchanged**: same start, same type, primary, the Mac sees it as before | One re-flash (0.6 has no updater); keeps media | Small: genimage makes it all, and no first-boot table writes for A/B |
| B2. MBR, extended p4 at 256 MiB = root B + media | +2 EBR sectors | Same | Media moves to p6 at 388 MiB, inside an extended partition. R146's adopt logic and the "Mac copies music" story change; macOS's handling of logical partitions is untested | One re-flash | M6's helper writes EBRs and the MBR |
| A. GPT | Protective MBR + header + 16 KiB of entries + the backup header at the card's end | Same as B, if done right | M6's helper must write GPT entries with CRCs and move the backup header to the real end at first boot | One re-flash | Highest: two tables to keep in step, every time |
| C. Image files on a bigger system partition (kernel + squashfs pairs as files) | An initramfs or a stage-1 init to loop-mount the root: +25 ms or more (the firmware reads at 86 ms/MB), plus a loop device | Good with ext4 underneath | Unchanged | One re-flash | Medium, and it breaks "nothing new before the first frame" |
| D. One FAT boot partition per slot (`autoboot.txt`) | The bootloader reads `autoboot.txt`, then mounts a second FAT: a few ms | Best FAT isolation between slots | Needs 7 partitions | One re-flash | More partitions, and data and media move again |
| E. Kernel-defined devices (`dm-mod.create`, `blkdevparts=`) | The kernel grows (`CONFIG_MD` is off today); `blkdevparts` copies the whole table into cmdline | Fine | Unchanged | One re-flash | Clever and fragile: two partition tables |

Two more facts shaped this:
- **There is no room in today's MBR for a second root slot.** It already has four primaries: boot, root, data, media.
- **The kernel can only mount a block device as root without an initramfs**, so a second root needs its own
  partition entry. B1 is the only option that adds that entry without touching M6's geometry, the boot path or the
  image size (256 MiB).

### Engines

| | Fit |
|---|---|
| **RAUC** | C with glib and OpenSSL, about 3 MB. CMS/X.509 signatures; it has a D-Bus service. The Pi needs its "custom" bootloader backend (a community tryboot backend exists, as a script). Too heavy for one job. |
| **SWUpdate** | C, many handlers and a web server. RSA or CMS signatures. Its bootloader handlers target U-Boot, GRUB and EFI Boot Guard, not tryboot. Heavy. |
| **Mender** | Needs U-Boot or GRUB, about 1–2 s more boot. Ruled out by the boot-time rule. |
| **Custom** (recommended) | About 850 lines of Rust with comments (the format, the slot logic, install, the health rule, the USB scan and the Settings model, all tested here), plus a small root helper still to write. It uses `ring`, already in the tree through rustls, so no new crate. It is built around tryboot, with no daemon framework. |

## 4. Boot selection

p1 holds:

```
config.txt          one sector: boots the default slot
tryboot.txt         one sector: boots the trial (or the default, between updates)
start4.elf fixup4.dat   the flash's own pair, kept so p1 always counts as bootable; never updated
recovery.bin pieeprom.upd pieeprom.sig  R83's one-time EEPROM files; never written by an update
a/  b/              each: start4.elf fixup4.dat Image.gz bcm2711-rpi-4-b.dtb cmdline.txt config.txt
                          overlays/README overlays/*.dtbo
ONEAUTO-LOG/        the debug log (dev image)
```

`config.txt`, for slot A. This is `slots::boot_sector`: the slot lines, then the build's own `config.txt` without
comments, padded with newlines to 512 bytes. The board's current config fills 446 of 512 bytes.

```
[all]
os_prefix=a/
start_file=a/start4.elf
fixup_file=a/fixup4.dat
arm_64bit=1
kernel=Image.gz
device_tree=bcm2711-rpi-4-b.dtb
... (the rest of board/oneauto/config.txt)
```

`a/cmdline.txt` is `root=PARTUUID=0ea0be4b-06` followed by the build's arguments. `b/cmdline.txt` uses `-03`.

**Which slot booted** comes from `root=` in `/proc/cmdline`. **Whether this is a trial** comes from the device-tree
flag. **Which slot is the default** comes from `config.txt`. Nothing else is stored: the root helper keeps no state
file, so there is nothing for a power cut, or for the `oneauto` user, to corrupt.

A build's `config.txt` may not:
- set `os_prefix`, `start_file`, `fixup_file`, `include`, `cmdline`, `overlay_prefix`, `start_x`, `start_debug` or
  `initramfs`;
- contain a `/`;
- have a line over 98 characters.

It must name `kernel=` and `device_tree=`. If a future config outgrows one sector, the packer refuses to build it. The
planned answer is then a short `config.txt` with `include a/config.txt`, once that has been verified on the Pi and its
cost (one more small file) measured.

## 5. The update file (`*.oaupd`)

| Bytes | Field |
|---|---|
| 8 | `ONEAUTO` + `0x01` (format 1) |
| 4 | manifest length M, little-endian, 1–16384 |
| M | manifest, UTF-8 |
| 64 | Ed25519 signature over the 12 + M bytes before it |
| rest | the boot files in manifest order, then the root image |

The manifest:

```
version 0.8.0
board pi4
boot 446 <sha256> config.txt
boot 51 <sha256> cmdline.txt
boot 2272928 <sha256> start4.elf
...
boot 0 <sha256> overlays/README
root 15601664 <sha256>
```

The rules (`format::parse_manifest`):
- **Required files:** config.txt and cmdline.txt come first, each at most 4 KiB, so they are checked before any big
  write. `start4.elf`, `fixup4.dat` and `overlays/README` are also required.
- **Names** are plain, or under `overlays/`, at most 64 characters. Nothing hidden and no other directory, so nothing
  can reach `recovery.bin` or the other slot.
- **Sizes:** boot files at most 32 MiB each and 20 MiB together. The root image is between 1 byte and 2 GiB.
- **No unknown lines** are allowed. A new key means a new format number.

How a file is checked:
- The signature is checked **before** the manifest is parsed.
- At most 16 KiB is read before that check.
- Each file's SHA-256 is checked as it streams.
- So an install needs no temporary copy, which suits a read-only USB mount and, later, a network stream.

This is an integrity check on update files. It is **not** secure boot, and nothing is burned into the chip. The
trusted public keys are `/etc/oneauto/update-keys` in the squashfs, and any of them may sign.

The maintainer's packing tool, `tools/mkupdate` (not built), is `format::pack` over Buildroot's `images/`:
- the files `rpi-firmware/start4.elf`, `fixup4.dat`, `Image.gz`, the DTB and the overlays;
- the board's `config.txt`;
- `cmdline.txt` without `root=`;
- `rootfs.squashfs`.

The 32-byte private seed is used only there.

## 6. Slots, the trial and the rollback rule

Slot states are derived each boot (`slots::Facts`):

| State | Meaning |
|---|---|
| **Confirmed** | the slot `config.txt` names |
| **Trial** | booted through `tryboot.txt` (the flag is set, and it is not the default) |
| **Inactive** | the other one: the only slot an install may write. It may be empty, old or half written. |

An install (`install::install`) needs a normal boot, where the booted slot is the default:

1. Copy `config.txt`'s sector into `tryboot.txt`, so a stray tryboot restart boots the default.
2. Empty the inactive slot's directory.
3. Stream `config.txt` and `cmdline.txt`, check them, and work out the new boot sector. Write `config.txt`, then the
   slot's own `cmdline.txt` (with its `root=`), then the other boot files, then the root image to p6 or p3.
4. Read everything back from the card itself and compare the hashes.
5. Write the new slot's sector into `tryboot.txt`.

Settings then shows **Restart now**. The helper calls `reboot "0 tryboot"` only on that tap, never by itself.

The trial:
- The trial boots. After `ui-up`, the helper polls the health source once a second (`health::Rule`, seam reliability).
- **Confirm** once the first frame has been on screen for **N = 30 s** with nothing unhealthy. The commit
  (`install::commit`) copies `tryboot.txt`'s sector, the one that booted this trial, into `config.txt`.
- **Roll back** on anything unhealthy (OneAuto restarting, the watchdog, a kernel oops), or if there is no first frame
  within 60 s. Rolling back is a plain reboot: the flag is already gone, so `config.txt` boots the old system.
- If the trial never gets as far as userspace (a kernel that hangs), the next power-on boots the old system. `panic=5`
  makes a panic do that by itself.

After a commit, the old system stays whole in the other slot until the next update overwrites it. A manual "go back"
would only rewrite `config.txt` to name that slot. It is optional (decision 7), and the test
`updates_alternate_slots_and_keep_the_previous_one_whole` shows the old slot still boots.

**The data rule:** a new version must still read p5's data in a way its predecessor can, because a rollback runs the
older version on the newer data. Use new file names for new formats; never rewrite old files in place.

## 7. Where an update can come from

- **A USB drive, or the internal media partition** (tier 3). OneAuto looks at a drive only in two cases:
  - when the user taps **Check for update on USB**;
  - when M6's storage helper mounts a drive (seam storage: OneAuto watches `/proc/self/mountinfo`).

  The scan (`source::scan`):
  - reads the top directory only, at most 256 entries;
  - takes `*.oaupd` names, any case, but skips `._*` (the AppleDouble files macOS leaves on FAT and exFAT);
  - opens at most 8 of them, reading at most 16 KiB of each;
  - checks the signature and the file length;
  - offers the newest version newer than the running one.
- **Wi-Fi, later** (design only). This is a Settings tap, "Check online", on a known network: never automatic, and
  never on the phone's hotspot without asking.
  - It fetches a small signed index over HTTPS (rustls is already in the tree), then streams the same `.oaupd`
    straight into the inactive slot: no temporary copy, and p4 stays read-only.
  - The signature, not TLS, is what the device trusts.
  - A dropped connection leaves the slot inactive, and the install starts again. HTTP range resumes come later.
  - It needs about 25 MB per update.

## 8. Power-cut safety

**The fault model.** The power goes off before any write, and a write in progress lands whole or not at all. That is
sector atomicity, the same assumption ext4 and every SD-card filesystem make.

Under that model, **every power cut leaves both `config.txt` and `tryboot.txt` naming a whole slot**:
- the inactive slot is the only one written;
- the two sectors change only to name a slot that has been read back whole (or the default).

`tests/power_cut.rs` proves this. It runs a full update and cuts the power at each of its 21 writes, from a fresh card and from one whose last trial rolled back. After
each cut it checks:
- that power-on boots the old system, whole;
- that `tryboot.txt` would also boot a whole slot;
- that rerunning the update finishes it.

The firmware in that test is a model of `start4.elf` written apart from the code under test. It also checks a damaged
file, an unhealthy trial, a kernel that never boots, and slots alternating over three updates.

| Step | Writes | If the power goes now |
|---|---|---|
| 1 | `tryboot.txt` ← `config.txt`'s sector | The default boots. A stray tryboot boots the default too. |
| 2–3 | the inactive slot's directory and root partition | The default boots. The inactive slot is just incomplete. |
| 4 | reads only | The same. |
| 5 | `tryboot.txt` ← the new sector | The default boots. A tryboot would boot the verified new slot. |
| 6 | the flag | Volatile: lost, and the default boots. |
| trial | nothing | The flag is gone, and the default boots. |
| commit | `config.txt` ← `tryboot.txt`'s sector | Old or new, and both are whole slots. |

**The residual risk, without sector atomicity.** Cheap cards can tear a write.
`a_torn_write_matters_only_at_the_commit` shows that, of the updater's own writes, only the commit's one sector can
then leave the card unbootable. That window is a few milliseconds per update.

Below the updater, vfat also writes:
- the directory entry of `config.txt` and `tryboot.txt` (their mtime);
- FAT-table sectors while the inactive slot's files are allocated. Those sectors can also hold the default slot's
  cluster chains.

A torn write there is the same class of risk. The mitigations:
- the card (decision 8);
- ignition-sense hold-up (seam power-clock), so commits don't race the key;
- optionally, writing the two sectors through the raw partition at their `FIBMAP` offset, which skips the mtime write.

No layout protects against a card whose FTL corrupts unrelated data on power loss.

**Fragmentation.** The firmware reads a fragmented kernel more slowly. So the helper refuses to arm a slot whose files
take more than 8 extents each (`FIEMAP`), and rewrites them instead.

## 9. The root helper (design; not built tonight)

**What it is.** `/usr/sbin/oneauto-update` is a Rust binary that runs as root. The post-`ui-up` late launcher starts
it, after the first frame, the same way as the module loader. If the device-tree flag is 0, it waits for requests and
does nothing else.

**What it does:**
- **Reads the facts:** `config.txt` through a read-only mount of p1, in its own mount namespace under
  `/run/oneauto-update/` (root, 0700), then `/proc/cmdline` and the flag.
- **In a trial,** it runs `health::watch`, then either commits or reboots.
- **Requests:**
  - OneAuto writes the chosen path into `/run/oneauto/update-request`. The helper only reads it: `O_NOFOLLOW`, at most
    4 KiB.
  - The path must resolve to a regular file on a read-only mount under `/run/media/`.
  - The helper opens and verifies the file itself, with the image's keys. It never trusts OneAuto's check.
  - "restart" works only when `tryboot.txt` names a slot this helper verified during this boot.
- **Status:** it writes `/run/oneauto-update/status` (root-owned directory, rename in place) for OneAuto to read. Root
  never writes through a path the `oneauto` user can replace.
- **Writing:**
  - It mounts p1 read-write only during an install, then unmounts it.
  - It writes p6 and p3 through their block devices with `O_DIRECT|O_DSYNC`, and reads them back with `O_DIRECT`.
  - It takes `flock` on `/run/oneauto-update/lock`.
  - It runs at idle I/O class and nice 19, so audio and logging never starve.
- **What it never does:**
  - writes `recovery.bin` or `pieeprom.*`;
  - touches the EEPROM;
  - writes the default or the booted slot;
  - reboots without the user's tap.

**The health stand-in** until the reliability module lands:
- `/run/oneauto/ui-up`'s time is the first frame;
- a change of OneAuto's pid, meaning `oneauto-run` respawned it, is unhealthy.

**Hardware used:**
- the bootloader's tryboot register, for rollback with no software running;
- the SD card;
- the bcm2835 watchdog (reliability's), which turns a userspace hang into a reboot and so a fallback.

The Pi 4 has no SHA-256 hardware. ring's SHA-256 hashes a 20 MB root in well under a second on the A72.

## 10. The Settings entry (`ui::UpdateView`, seam ui-shell)

There is one row in Settings, "Software update". ui-shell renders `text()`, `button()` and `percent()`, sends
`Event`s, and runs the `Effect`s through the helper.

| State | Text | Button |
|---|---|---|
| Idle | — | Check for update on USB |
| Checking | Looking for an update on USB… | — |
| NoUpdate | No newer update on the USB drive. | Check for update on USB |
| Found | OneAuto 0.8.0 is on the USB drive. | Install 0.8.0 |
| Installing | Installing 0.8.0… 42% | — |
| Ready | 0.8.0 is installed. OneAuto restarts into it and keeps it if it starts properly. | Restart now |
| Updated / RolledBack / Failed | Updated to 0.8.0. / 0.8.0 didn't start properly, so OneAuto went back to the version before it. / The update stopped: …. Nothing changed. | Check for update on USB |

Nothing is scanned before the first tap or the first drive mount.

## 11. The load tier

The whole feature is tier 3.
- **Before the first frame:** nothing.
- **After `ui-up`:** the helper starts and reads 4 bytes of device tree.
- **In a trial:** it also polls once a second for at most about 90 s.
- **Otherwise:** only on a tap or a drive mount.

## 12. Migration

**Cards from before 0.9.0-pre2** need one re-flash with the R116 image, because they have the old layout and no
updater.
- **Reset:** the data partition, as on any re-flash. The maintainer re-pairs the phone. The head-unit certificate
  re-imports from p1 (R84a) as before.
- **Lost:** the media partition's files. The old p4 started at 256 MiB, which is inside root A now; the storage helper
  never reads there, and makes a new p4 at 4300 MiB. Copy the music off on the Mac first.
- **Left behind, unread:** whatever the old card held past the image's end (about 236 MiB): the old p4's and the old
  data partition's bytes inside root A's and root B's ranges. Nothing mounts or reads them; an update to root B
  overwrites part of them.

From then on, every update goes through USB, and a re-flash of an R116 image keeps the media (R146 adopts the exFAT
at 4300 MiB).

## 13. The layout (R116, built in 0.9.0-pre2)

The partition map, in 512-byte sectors. The disk signature stays `0x0ea0be4b`. Every partition starts on a 4 MiB
boundary, and each logical one 4 MiB after its EBR (genimage puts the EBR at the partition's offset less `align`):

| Part | Type | Start | Sectors | MiB | Holds |
|---|---|---|---|---|---|
| p1 | 0x0C FAT32 LBA | 8192 | 131072 | 4–68 | boot (later also `a/`, `b/`, the one-sector `config.txt` and `tryboot.txt`) |
| p2 | 0x0F extended | 139264 | 4472832 | 68–2252 | the EBR chain: EBRs at 68 and 200 MiB |
| p5 | 0x83 logical | 147456 | 262144 | 72–200 | data, ext4 `oneauto-data`, 128 MiB |
| p6 | 0x83 logical | 417792 | 4194304 | 204–2252 | **root A** (squashfs), 2 GiB |
| p3 | 0x83 primary | 4612096 | 4194304 | 2252–4300 | **root B**, 2 GiB, empty on a new card |
| p4 | 0x07 exFAT | 8806400 | to 1 MiB short of the end | 4300– | media (M6 R146; the storage helper's `P4_START`) |

**Why this order and not this design's first sketch** (root A in p2, an extended p3 holding root B and data). The maintainer wants the
image file to stay small (R116), so it may write only the table, p1, data and root A's squashfs, and must end there.
- So root A has to be the last thing written, with nothing after it that must exist: no EBR, no filesystem.
- Root B and media come after it, never in the image. MBR has four entries, and media must be primary, so a Mac
  mounts it.
- Root B, after root A, can't be logical: its EBR would lie past the image's end. So it is primary too.
- That leaves one entry: an extended partition holding data, then root A.
- The sketch's order would put data or root B past root A's squashfs, so the image would have to carry gigabytes of
  zeros.

**The image** ends after root A's squashfs: genimage.cfg has no `fill` and no `size`, so the file is its last written
byte (about 236 MiB). The table still describes the whole 2 GiB slots.
- `dd` writes exactly the file's bytes. Raspberry Pi Imager writes every byte of the file and reads back the file's
  length only, with no sparse writing. Before writing it zeroes the card's first and last MiB (macOS, Linux). On Linux
  it also discards the whole card, media included. So p4 stops 1 MiB short of the card's end (`P4_TAIL`), and a
  re-flash that keeps the media is Imager on the Mac, or `dd`.
- The rest of root A and all of root B keep whatever the card held. squashfs reads only its own length (its
  superblock's `bytes_used`), and the firmware reads only p1.
- QEMU proves it: `tools/qemu-smoke.sh` boots an 8 GiB card holding the 236 MiB image.

What changed for it:
- **`genimage.cfg`:** `extended-partition = 2`; data, root A (`size = 2048M`) and root B (`size = 2048M`,
  `forced-primary`, no image) after p1; no `fill`, no `size`.
- **`cmdline.txt`:** `root=PARTUUID=0ea0be4b-06`.
- **`fstab`:** the data partition by device, `/dev/mmcblk0p5` (and `/dev/mmcblk1p5`, QEMU's card), instead of
  `LABEL=oneauto-data`. BusyBox resolves a label by probing every block device, root B's old bytes too; a device path
  skips the probing.
- **M6's helper:** entries 1–3 are a fixed constant now (`mbr::TABLE`), `P4_START` is root B's end, and the card is
  found from the data partition's device (p5). It still writes only sector 0's entry 4; the EBRs are never touched.
  An exFAT left at 256 MiB by an older image is never read. p4 ends 1 MiB short of the card's end (Imager zeroes
  that MiB). A card below 4365 MiB (an 8 GB card is the smallest)
  gets a note on the Media screen and nothing written.
- **Not yet:** the slot directories on p1 and the one-sector `config.txt`/`tryboot.txt` (post-image.sh), `panic=5`,
  the `oneauto-update` root helper (§9), its late-launcher line, `/etc/oneauto/update-keys`, and an mdev rule making
  `mmcblk0p6` and `mmcblk0p3` `root:root 600`, as M6 does for p4. `tools/dev-push.sh --image` writes the running
  slot meanwhile (its hook marks where the inactive slot will go).

## 14. The boot-time account

| Where | Change | Expected cost |
|---|---|---|
| bootloader and start4 | `tryboot.txt` read instead of `config.txt`; `config.txt` shrinks from about 2.6 KB to one sector | ≤ 0 |
| start4 | the slot's files under `a/` (one more directory, plus `a/overlays/`) | < 1 ms (estimate) |
| start4 | one kernel per slot; `Image.gz` (decision 10) | −0.14 s against `Image`, measured |
| kernel | the partition scan reads 2 EBR sectors | about 0.5 ms (estimate) |
| init | fstab by device path, not by label (built: R116) | a saving |
| userspace | nothing before `ui-up`; then 4 bytes | 0 in tier 0 |

Measure the image with `tools/dev-push.sh --ab-config` (median of 3 boots) before adopting it. The noise is ±0.04 s.

## 15. Hardware checks (for the maintainer's checklist)

1. **The trial boots.** `reboot "0 tryboot"` (BusyBox's `reboot` takes no argument, so through the helper, or a few-line
   `reboot(2)` test binary on the dev image) boots `tryboot.txt`'s slot once. `/proc/device-tree/chosen/bootloader/tryboot` reads 1, and the next
   reboot comes back to `config.txt`'s slot.
2. **The flag is lost at power-off.** Pull the power during a trial: the next boot is `config.txt`'s slot.
3. **The firmware pair moves.** `start_file=b/start4.elf` with `fixup_file=b/fixup4.dat` loads b/'s firmware (change
   one byte in b/'s `start4.elf` version string and read `vcgencmd version`).
4. **The top-level `start4.elf`.** Without it, does p1 still boot? (Kept in the design in either case.)
5. **Overlays.** `b/overlays/README` makes overlays load from `b/overlays/`.
6. **A missing kernel.** A slot without its kernel: is the prefix ignored (the expected, documented behaviour), so
   the boot fails visibly, with no silent top-level fallback?
7. **The watchdog.** A watchdog reset during a trial boots `config.txt`'s slot.
8. **The pre-kernel time** with the new p1 (median of 3), against today's 6.48 s with `Image.gz`.
9. **Root B mounts.** `root=PARTUUID=0ea0be4b-03` mounts the primary p3. (Root A on the logical p6 is what every
   0.9.0-pre2 card boots.) The kernel time to the first commit is unchanged.

## 16. What is built, and the seams

`crates/oneauto-update` (pure logic, Mac-tested in Docker):

| Module | What it does |
|---|---|
| `format` | the file, signatures, versions, pack |
| `slots` | the boot sectors, cmdline, the slot states |
| `install` | the install and commit, over a `Card` trait |
| `health` | the mark-good rule |
| `source` | finding update files on drives |
| `ui` | the Settings model |

The tests:
- `tests/power_cut.rs`: the simulated card, the firmware model, and a cut at every write;
- random-bytes tests for the file parser and the manifest parser.

The seams:
- `seam(reliability)`: `health::HealthSource`, and `panic=5`;
- `seam(ui-shell)`: `ui::UpdateView`, `Event` and `Effect`;
- `seam(storage)`: drive mounts reach `Event::DriveMounted`, and mounts live under `/run/media/`;
- `seam(power-clock)`: hold-up power, so a commit doesn't race the ignition.

Sources:
- [config.txt documentation](https://www.raspberrypi.com/documentation/computers/config_txt.html) (autoboot.txt,
  tryboot_a_b, os_prefix, start_file, include, `/proc/device-tree/chosen/bootloader/tryboot`)
- [Ubuntu's A/B boot on the Raspberry Pi](https://ubuntu.com/hardware/docs/boards/explanations/piboot-ab/) (the
  register is clear-on-read; the folder-based slots)
- [rpi-eeprom release notes, 2022-11-25](https://newreleases.io/project/github/raspberrypi/rpi-eeprom/release/v2022.11.25-138a1)
  (the `[tryboot]` filter and tryboot_a_b)
- [Bootlin: safe updates with RAUC on the Raspberry Pi 5](https://bootlin.com/?p=19769)
