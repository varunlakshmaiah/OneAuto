# Boot in 6 s: the plan, and the GPU question

Status: software complete as far as software goes; **nothing here is measured on a Pi, and every opt-in below is OFF in the default
image.** Numbers come from `docs/dev/boot-times.md`, `docs/research/boot-time-levers.md` and the CHANGELOG; "est." is an estimate.

## 1. Where the 7.8 s goes

Power-on to the first frame, from the dev image on the maintainer's Pi 4 (warm reboots, `tools/dev-push.sh --boot-times`):

| stage | s | source |
|---|---|---|
| reset, BootROM, EEPROM bootloader (SDRAM init), `start4.elf` loaded | 4.08 | boot-times.md, start4's own log |
| `start4.elf`: SD again at 50 MHz, `config.txt` | 0.19 | same |
| an unexplained gap before `*** Restart logging` | 0.45 | same (no config key moved it) |
| DTB, `vc4-kms-v3d-pi4` overlay (0.21), `oneauto-mmcnr`, `cmdline.txt` | 0.40 | same |
| `Image` read from the SD card (16.4 MB at 86 ms per MB) | 1.37 | same |
| ARM start to the kernel's clock | 0.12 | same |
| **before the kernel's clock starts** | **6.62** | median of 8 boots, range 6.61 to 6.68 |
| kernel start to the first frame (init at about 0.9 s, `oneauto started`, splash) | about 1.2 | README, CHANGELOG 0.11 (first frame 1.28 to 1.33 s) |
| **power-on to the first frame** | **about 7.8** | the README's figure |

So 85 % of the time is before Linux runs, and 4.1 s of it is the bootloader. The README's "3.3 s of firmware" is the 2020 figure for
start4's first instruction; on this board and EEPROM the whole firmware stage up to the kernel is 5.2 s plus the 1.37 s kernel read.
The target of 6 s needs 1.8 s off. Software can take, at best, a third of it.

## 2. Candidates, gain and risk

Gains are against the 7.8 s. "Software" means a change in this repo that is safe to build and test without a Pi.

| # | trim | est. gain | risk | where it lives | state |
|---|---|---|---|---|---|
| 1 | `kernel=Image.gz` (the firmware gunzips it) | **0.14 s, measured** (load 0.59 + gunzip 0.63 against 1.37) | low; the slot and the update bundle must carry `Image.gz` (7 MB, so the bundle shrinks by 9 MB) | `ONEAUTO_FAST_BOOT=1`, `tools/boot-fast.sh` | coded, tested on fake p1 and a FAT image |
| 2 | a smaller `Image`: `-Os` and unused code off (section 3) | 0.1 to 0.3 s (each raw MB is 86 ms, each gzipped MB 75 ms; est. 1.5 to 3 MB) | low to medium; `-Os` slows the kernel's own code a little; `COMPAT`, `BPF_SYSCALL`, `IO_URING` off must not be needed by a dependency | `ONEAUTO_FAST_KERNEL=1`, `linux-fast.fragment` | coded, config-checked, not built |
| 3 | `rcupdate.rcu_expedited=1 rcupdate.rcu_normal_after_boot=1` | 0.02 to 0.1 s | low; expedited RCU is on only until boot ends | `ONEAUTO_FAST_BOOT=1`, `tools/boot-fast.sh` | coded |
| 4 | `driver_async_probe=brcm-pcie` | 0 to 0.2 s | medium; USB probe order changes (the VL805 is behind that bridge) | `tools/boot-fast.sh apply P1 --async-pcie` | coded, untried; time it first |
| 5 | `DEFERRED_STRUCT_PAGE_INIT` | 0.02 to 0.2 s | low; the build drops it silently if the architecture refuses, `check-kernel` then says so | `linux-fast.fragment` | coded |
| 6 | `cma-256` on the vc4 overlay instead of the 508 MiB default | 0 to 0.05 s | medium; video, map and dmabuf buffers live in CMA | not shipped; try with `tools/dev-push.sh --ab-config` | idea only |
| 7 | a bootloader step: UART log, then the bootloader's 4.08 s and the 0.45 s gap | unknown, the only place left that can reach 6 s | the EEPROM; a wrong write can stop the Pi booting | `tools/boot-eeprom-prepare.sh` (prints only) | steps printed |
| 8 | init: start `oneauto-logcopy check` beside dirs and dev-perms | at most 0.05 to 0.2 s (its own run, buildroot.md) | low; four tests pin the sysinit order | not done: boot-times.md already judged it not worth a change | left alone |
| 9 | `boot_delay=0`, `disable_splash=1`, `quiet loglevel=0`, `rootwait`, `max_framebuffers=0`, `disable_fw_kms_setup=1`, `DISABLE_HDMI=1`, `force_eeprom_read=0`, explicit `kernel=`/`device_tree=` | 0 more | none | already in the default image | done |
| 10 | `dtoverlay=disable-bt`, `force_turbo`, a lower `arm_freq` | 0, or worse | the Bluetooth and the overclock are in use; 6.67 s without the overclock (boot-times.md) | not possible or measured worse | rejected |

All of 1 to 5 together: about 0.3 to 0.8 s, so **7.0 to 7.5 s**. That is honest: the 6 s goal is the bootloader's. The kernel's size
is the only large lever OneAuto owns, and it is a few hundred milliseconds.

What would reach 6 s, if anything does (hardware, not software):

- the bootloader's UART log (row 7) names the 4.08 s and the 0.45 s gap; if the gap is a wait that a newer bootloader removes, that
  is 0.45 s on its own;
- a faster SD card: the firmware reads at 11.6 MB/s, which smells like the card's speed class, not the Pi's limit. One A2 or UHS-I
  card against the current one is a ten-minute experiment, and a smaller `Image` gains in proportion;
- booting from a USB SSD (docs for that are with the storage work) reads the kernel faster but starts xHCI first; unmeasured.

## 3. The fast kernel (`linux-fast.fragment`)

Built only with `ONEAUTO_FAST_KERNEL=1 tools/br.sh build [dev]`, into its own output (`out-car-fastkernel` (`-fastboot` for the boot files' build)), so the default output is never
touched. `tools/br.sh config` appends the fragment to the defconfig's `BR2_LINUX_KERNEL_CONFIG_FRAGMENT_FILES`; `check-kernel` merges
it over `linux.fragment` (`merge-fragment.awk`) and checks the built `.config` against the merge. It holds only trims:

| symbol | why it is safe here |
|---|---|
| `CC_OPTIMIZE_FOR_SIZE=y` | smaller code, a few percent slower kernel code; the UI is not kernel-bound |
| `COMPAT` off | the image's userland is all AArch64 |
| `IO_URING`, `BPF_SYSCALL` off | OneAuto's system-call filter (`oneauto-data/src/sandbox.rs`) already denies both, and the command line sets their sysctls off |
| `SWAP`, `KEXEC` off | a read-only root has no swap, nothing boots a second kernel |
| `DEBUG_FS`, `SLUB_DEBUG` off | nothing mounts debugfs; the Bluetooth debug files are already off |
| `DEFERRED_STRUCT_PAGE_INIT=y` | struct page setup moves off the boot CPU |

`tools/test-br-config.sh` (`fast_kernel_is_opt_in`) pins that: no defconfig names the fragment, `br.sh` adds it only under the variable, no
symbol it unsets is set by `linux.fragment` (nor the reverse), none of the symbols the image depends on (modules, vc4, the sound card,
squashfs, ext4, xHCI, the watchdog, seccomp, networking, Bluetooth) is turned off, and the merged result agrees with itself.

Not done, on purpose: no kernel was built (the brief forbids it), so the size gain is an estimate. The first fast build prints the
`Image` size next to the default's 16,423,424 B; if it saves under 0.5 MB the profile is not worth carrying and should go.

## 4. The fast-boot profile (`kernel=Image.gz`, RCU, optional async probe)

Two ways in, neither automatic:

- **At build time:** `ONEAUTO_FAST_BOOT=1` makes `post-image.sh` write `kernel=Image.gz` into the build's `config.txt` (so the one-sector
  boot sector and `tryboot.txt` carry it) and add the two RCU words to `cmdline.txt`; the slot then holds `Image.gz`, not `Image`.
- **On a built card, offline:** `tools/boot-fast.sh apply P1` (P1 a mounted boot partition or `sdcard.img` itself, which needs mtools),
  `revert P1` to undo, `print` for the lines. It keeps the config sector at 512 bytes, copies `Image.gz` into the slot, keeps
  `cmdline.txt` one line, and applying twice changes nothing more. `--async-pcie` adds row 4's word. It is a shell script on a copy of the
  files: it never writes the bootloader and nothing in a build calls it.

A signed update (`tools/release-ota.sh`) packs the slot as built, so a fast-boot build's updates carry `Image.gz`. Mixing (a hand-edited card, then an update from a
different build) was not tried: an update replaces the slot's files and its boot sector together, which should leave a consistent pair either way, but only the update tests with a real card can say.

`tools/dev-push.sh --ab-config FILE --boots N` is the way to time any of this: it boots N times with a candidate `config.txt` and prints the
medians.

## 5. The bootloader (EEPROM)

`tools/boot-eeprom-prepare.sh` prints three blocks and does nothing else (a test runs it with failing `rpi-eeprom-*` stand-ins on `PATH`):
**measure** (a `BOOT_UART=1` build of the EEPROM config and `uart_2ndstage=1` to see the 4.08 s stage by stage), **candidates** (what is left to try,
one at a time, since the image already carries R83's `BOOT_ORDER=0xf1`, no network install, no self-update, `FREEZE_VERSION=1`,
`DISABLE_HDMI=1`) and **undo**. Candidates are honest: none of the documented keys is expected to shorten the stage, and the 4.08 s may
be fixed by the bootloader version and the card. Run by hand by the owner, one change per boot series.

## 6. Init and the app: the load-tier audit

Read: `crates/oneauto/src/main.rs` from `main` to the first frame, and the three gates after it.

- Before the display thread is spawned, `main` does: the sandbox (a system-call filter install), logging, the settings load (it logs
  `settings loaded in N ms`), and builds channels and handles. `Vehicle::new`, `Net::default`, `UpdateLink::default`, `Voice::new` and
  `AudioSink::new` start no thread and open no device (their own comments and constructors: tier 3, started on demand).
- After the display thread: audio, input, the mic, the media thread, the power thread, the health layer, the wireless thread and the
  radio all wait on `first_commit` (or `SPLASH_WAIT`) before they do anything. No always-on work was found on the first-frame path.
- One finding, not a boot one: the `diagnostics` helper thread wakes every 100 ms for the whole run, also while the Diagnostics page is
  shut. It is idle work, not before-first-frame work, and does not change the boot; it could be a condition variable. Left as is.

Nothing was changed in the app, so there are no before/after numbers: the only timing of the first-frame path is the Pi's (`oneauto
started` and `first frame on screen` in the log, `tools/dev-push.sh --boot-times`), or a QEMU image boot (`tools/qemu-smoke.sh`),
and both need an image build, which this branch does not do. The Cargo release profile (section 8) was looked at for the same reason.

## 7. GPU-rendered UI (`[perf] renderer`)

**Decision: not feasible to finish without a Pi, so only the setting, the image option and this analysis ship. There is no `gpu` cargo
feature**, because a feature that compiled but could not be run would be the unbuildable-in-practice code the project avoids.

What exists in Slint 1.19.1 (the version in `Cargo.lock`): `renderer-femtovg` (OpenGL ES 2, public `slint::platform::femtovg_renderer::FemtoVGRenderer`
with an `OpenGLInterface` trait to supply the GL context), `renderer-skia-opengl` and `-vulkan` (Skia, a very large native build and a
C++ toolchain), and the `linuxkms` backend with the same renderers (it owns the display, DRM and input). The lock file holds `i-slint-backend-linuxkms`
and `i-slint-renderer-skia` as optional entries but not femtovg's crate, so enabling it changes `Cargo.lock` too.

Why it is not a flag away:

1. OneAuto does **not** use Slint's backend. It has its own KMS engine (`display/kms.rs`: atomic commits of dumb buffers, the phone's NV12 video
   on a plane under the UI's ARGB overlay plane, vblank pacing, the cursor plane), and the UI is a `MinimalSoftwareWindow` drawn into a mapped buffer
   (`ui/mod.rs`). A GPU renderer would have to draw into **GBM buffer objects** that the same engine scans out as framebuffers
   (`drmModeAddFB2` with modifiers) instead of its dumb buffers, and a buffer's life (render, fence, flip, release) would have to join the existing pacing.
2. The EGL context needs `libgbm`, `libEGL` and `libGLESv2` (Mesa) in the image and the V3D kernel driver; neither is in the car image.
3. None of it can be validated without a V3D: the software EGL in a container has no scan-out, so frame time, tearing, memory,
   and above all **boot time** (Mesa's load, V3D's probe, shader compilation on the first frame) are hardware numbers. The README
   itself says to measure the boot cost first; the likeliest outcome is that the first frame stays software and the GPU takes over later.

What ships:

- `[perf] renderer = "software" | "gpu"` in the settings file (`crates/oneauto/src/settings.rs`, `PerfSettings`): default `software`;
  `gpu` is accepted and saved, runs `software` with the log line `perf: renderer "gpu" asked for, but this build has only the software renderer`;
  an unknown word or a wrong type keeps the default. Test: `perf_renderer` in `crates/oneauto/tests/settings.rs`. No Settings page row yet,
  so the screen tests are untouched.
- `buildroot/configs/oneauto_gpu.fragment` and `board/oneauto/linux-gpu.fragment`: Mesa 25 with the V3D and VC4 Gallium drivers, EGL, OpenGL ES, GBM
  (symbols read from Buildroot 2025.02.20's `package/mesa3d/Config.in`), and the kernel's V3D driver built in. `ONEAUTO_GPU=1 tools/br.sh build [dev]` merges them into
  their own output (`out-car-gpu`). The default and dev defconfigs have none of it, and `tools/test-br-config.sh` (`gpu_is_opt_in`)
  asserts that, and that the merged GPU defconfig still passes the car rules.
- The licence record: Mesa is MIT, libdrm MIT; they land in Buildroot's legal-info like every package; nothing is added to the default image.

Cost (what can be said without building): the default `Cargo.lock` is untouched; Mesa's size in the image is roughly 20 to 30 MB uncompressed
(est.; the squashfs is 21.5 MB today with 236 MiB of root); the V3D driver probes during boot, est. 0.05 to 0.15 s, which is why it is
a separate kernel fragment. To decide for real, someone needs a Pi, the GPU fragment, and a `FemtoVGRenderer` on an EGL surface from a GBM
device: measure frame time on the Map page and the boot to the first frame, both ways.

## 8. Cargo release profile

There is no `[profile.release]`: the defaults apply (opt-level 3, no LTO, 16 codegen units, `panic = "unwind"`).
`panic = "abort"` is out: the display, audio and health threads catch panics and restart (`panics.rs`, `health/watchdog.rs`, `display/run.rs`).

Measured here (native aarch64 Docker, `cargo build --release -p oneauto --bin oneauto`, one job, `strip`ped, this branch's tree):

| profile | build time | stripped `oneauto` |
|---|---|---|
| default | 510 s | 29,500,720 B |
| `lto = "thin"`, `codegen-units = 1` | 671 s (+32 %) | 27,206,976 B (-2.29 MB, -7.8 %) |

(The image's binary is 12.9 MB per docs/dev/buildroot.md, so this host build differs in features or target; only the ratio is meaningful.)
**Not changed.** The binary is paged in from squashfs on demand, so 7.8 % of its size is at most a few tens of milliseconds, and no start-up
timing exists to show a gain; without that number the longer build and the risk of a different inlining are not justified. To decide: build the
image once each way and compare `oneauto started` with `tools/dev-push.sh --boot-times` (the binary can be pushed alone with `tools/br.sh app`).
