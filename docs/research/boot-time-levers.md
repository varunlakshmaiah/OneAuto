# M4c research: boot-time levers for the Buildroot image

Date: 28 Nov 2026. This page builds on `docs/research/boot-and-buildroot.md` (§1 firmware, §2 kernel, §5.6 init, §7.3 budget) and
doesn't repeat it. Numbers marked **est.** are my estimates. Everything else has a source in [brackets] (list at the
end), or is a line of the pinned sources (kernel `cff533ae`, BusyBox, the board files) that I read for this page.
Nothing here has been measured on the Pi yet. Task 2 of the m4c plan does that.

## 0. What the maintainer's numbers say

| measure | value | what it holds |
|---|---|---|
| Power-on to Home on the monitor, by eye | ≈ 13 s | firmware, kernel, init, OneAuto, and the monitor's lock |
| Diagnostics: `boot: start 2.80s frame 3.03s` | 2.80 s / 0.23 s | kernel start → OneAuto's `main`, then → first commit |
| What's left | ≈ 10 s | pre-kernel (BootROM, EEPROM, `start4.elf`, the `Image` load) plus the monitor |

1. **The monitor almost certainly locks twice, and the second time it locks after OneAuto's first frame.**
   - With `max_framebuffers=2` (our `config.txt`), `start4.elf` probes HDMI, reads the EDID and drives a mode for its
     framebuffer [2][3].
   - At bind, vc4 turns off any pixel valve the firmware left running: `vc4_drm_bind` calls
     `vc4_crtc_disable_at_boot` for every CRTC when it isn't in firmware-KMS mode (`vc4_drv.c`; `vc4_crtc.c` checks
     `PV_CONTROL_EN` and `PV_VCONTROL_VIDEN`, then calls `vc4_crtc_disable`).
   - So the monitor syncs to the firmware's signal, loses it at vc4's bind, and has to sync again after OneAuto's
     modeset. The splash (0.23 s) and the switch to Home both happen while it's still syncing, which is exactly what
     the maintainer sees.
   - Matching the modes (`hdmi_group`/`hdmi_mode`) can't prevent this. Those are legacy options that KMS ignores [3 in
     m4-research], `disable_fw_kms_setup=1` already stops the firmware passing its mode to the kernel [2], and vc4
     disables the firmware's output whatever its mode was.
   - The only fix is for the firmware not to drive HDMI at all (§1.1, lever F1).
2. **Kernel → OneAuto takes 2.80 s against a budget of 0.45–1.0 s** (research §7.3).
   - The kernel waits for every probe, synchronous and asynchronous, before it mounts root. `prepare_namespace` calls
     `wait_for_device_probe()`, then `wait_for_root` for `rootwait` (`init/do_mounts.c`). So `Run /sbin/init` lands at
     the end of the slowest probe chain.
   - BusyBox init then runs the four `sysinit` lines one after another: proc, `mount -a` (ext4 p3, with a journal
     replay after every power cut), the `mdev -d` coldplug, and the USB re-announce loop. Only then does it start
     `oneauto-run`.
   - On the Pi, these steps can't be told apart today. `tools/boot-trace.sh` (Task 1) separates them.
3. **Pre-kernel is only estimated.**
   - 2020 measurements: ≈ 3.3 s to `start4.elf`'s first instruction, then ≈ 4 s inside it [4]. One Pi 4 run started the
     ARM at 8.1 s [4]. Later firmware took ≈ 2.5 s out of the `start4` stage [m4-research 5].
   - Our extra costs: an 18.3 MiB raw `Image`, HDMI/EDID (F1), and one I²C probe that isn't disabled yet (F3).
   - The dev image has no `vclog`. Task 1 instead reads the SoC's free-running 1 MHz system timer (`ST_CLO` at
     `0xfe003004`), which counts from reset or from the bootloader's start [4][5], beside `/proc/uptime`. The
     difference is the pre-kernel time.

## 1. Levers, with evidence and expected saving

The "saving" column is time to the first commit unless it says "perceived" (the monitor). R55 keeps both numbers.

### 1.1 Firmware stage (EEPROM, `config.txt`, kernel file)

| # | lever | state today | expected saving | evidence |
|---|---|---|---|---|
| F1 | `max_framebuffers=0` (config.txt) + `DISABLE_HDMI=1` (EEPROM) | `max_framebuffers=2`; DISABLE_HDMI unset | **est. 0.05–0.7 s Pi time, plus one monitor lock (est. 1–3 s perceived)** | "disabling the framebuffer eliminates the firmware's HDMI I2C and EDID probe entirely" [3]. Cost: no simplefb, so nothing shows before vc4 [3]. OneAuto's splash is the first picture anyway. DISABLE_HDMI turns off the bootloader's diagnostics screen [1]. With HDMI probes on, a Zero 2 W log shows EDID retries from 1.34 s to 2.08 s (no monitor) [7]. vc4's disable at bind is in §0 |
| F2 | Kernel image size: trim the built-ins (K1), then compare raw `Image` with gzip | 19,212,800 B raw | **est. 0.2–0.6 s** | The firmware reads SD at HS-SDR 4-bit, a 52 MB/s ceiling [3]; real rates are lower. Zero 2 W: a 9.3 MB gzip kernel took 1.54 s [7]. Pi 3B+ whitepaper log: `kernel8.img` (10.1 MB gz) from 4.13 s to 6.76 s [3]. 64-bit kernels can't self-decompress, so the file is large [4]. The gzip case adds VPU gunzip time: measure both [m4-research §2.5] |
| F3 | `ignore_lcd=1` | unset | est. ≤ 0.05 s | Skips the I²C probe for the official touch display [2]. `display_auto_detect=0` is a different key [2] |
| F4 | `BOOT_ORDER=0xf1`, `NET_INSTALL_*=0`, `ENABLE_SELF_UPDATE=0`, `FREEZE_VERSION=1` (R83) | on p1 since Task 6a; applied at first boot | **≈ 1 s, if the maintainer's 13 s was measured before the update** | Network install costs ≈ 1 s (USB keyboard scan) [1]. A failed boot mode "adds measurable latency" [3]. **Re-measure before anything else** |
| F5 | `BOOT_UART=0`, `SD_BOOT_MAX_RETRIES=0`, `HDMI_DELAY` | 0, 0 (defaults); HDMI_DELAY moot with F1 | 0 | Retries only follow a failure [1]. HDMI_DELAY only defers the diagnostics screen [1] |
| F6 | `WAKE_ON_GPIO`, `POWER_OFF_ON_HALT` | 1, 0 (image defaults) | 0 at power-on | They decide how `halt` behaves, not boot [1]. Leave them for the ACC design |
| F7 | `USB_MSD_PWR_OFF_TIME=0` | 1000 (default) | est. 0 (SD boot never starts xHCI) | Rev ≤ 1.3 boards add the long power-off only when the bootloader starts xHCI [1]. Keep it unless the UART log shows the wait |
| F8 | `boot_delay=0`, `disable_splash=1`, `auto_initramfs=0`, `disable_fw_kms_setup=1`, `camera_auto_detect=0`, `display_auto_detect=0`, `force_eeprom_read=0`, `disable_poe_fan=1`, explicit `kernel=`/`device_tree=` | **all set** | 0 more | [2][3][4]. Explicit names skip the firmware's file search [4] |
| F9 | `initial_turbo`, `arm_boost`, `gpu_freq=750` | default 60 s since Nov 2024; `arm_freq=2000`, `gpu_freq=750` set | 0 more | Early boot code already runs at the maximum safe clocks [3]. initial_turbo's default became 60 "to reduce boot time" [2]. Core overclock cut a Zero 2 W's kernel load by ≈ 20 % [7] |
| F10 | `dtparam=audio=on` | on (R65, the 3.5 mm jack) | est. < 0.02 s | One VCHIQ audio probe. Keep it for R65 |
| F11 | Delete `pieeprom.upd`, `pieeprom.sig` and `RECOVERY.000` after the update | kept | ≈ 0 | With self-update off nothing reads them [1]. Not worth a G6-relevant write to p1 |
| F12 | Pi 5-only keys (`PSU_MAX_CURRENT`, `PCIE_PROBE`); the eMMC fast path | — | n/a | Pi 5 or CM4/CM5 only [1][6]. No Pi 4 SD boot-time change in the 2711 release notes since 2022 [6] |

### 1.2 Kernel

| # | lever | expected saving | evidence |
|---|---|---|---|
| K1 | **Turn off the built-ins OneAuto doesn't use** (every one that's `=y` in `bcm2711_defconfig`, since every `=m` is already dropped): `KVM`, `NFS_FS`/`ROOT_NFS`/`NFSD`, `F2FS_FS`, `USB_STORAGE`/`USB_UAS`/`SCSI`/`BLK_DEV_SD`, `BLK_DEV_NVME`, `MD`, `IP_PNP`, `USB_GADGET` and its configfs functions, `USB_DWC3`, `USB_DWCOTG`, `USB_LAN78XX`/`USB_USBNET`/`USB_NET_SMSC95XX`, `RC_CORE`/`LIRC`, `MEDIA_USB_SUPPORT`/`MEDIA_PCI_SUPPORT`, `INPUT_JOYSTICK`, `INPUT_TOUCHSCREEN` (keep HID multitouch), `MFD_WM5102`, `ANDROID_BINDER_IPC`, `FB_BCM2708`, `LOGO`, `BPF_JIT`, `NETFILTER` | est. 0.2–0.5 s of `Image` load (F2), plus est. 0.05–0.2 s of initcalls | The pinned `bcm2711_defconfig` builds all of these in (read for this page). The Zero 2 W went from a 25 MiB to an 8.5 MiB kernel and reached a 400 ms kernel stage [7]. The whitepaper lists trimming among the Linux levers [3]. Keep `BCMGENET` (the dev image's Ethernet) and everything in `linux.fragment` |
| K2 | `driver_async_probe=brcm-pcie` | est. 0–0.2 s | `pcie-brcmstb` sleeps 100 ms after PERST#, then polls up to 100 ms for link-up, and its probe is synchronous (`pcie-brcmstb.c`). The SD host is already asynchronous (`sdhci-iproc.c`: `PROBE_PREFER_ASYNCHRONOUS`). `wait_for_device_probe()` still waits for it, so the gain is overlap only. `driver_async_probe=` takes a driver list [11] |
| K3 | `CONFIG_DEFERRED_STRUCT_PAGE_INIT=y` | est. 0.02–0.2 s (4–8 GB) | On an arm64 board it cut `memmap_init` from 231 ms to 8.6 ms [10]. That work runs before `time_init`, so dmesg shows it as 0.000000. Only the ST_CLO figure sees it. The bootloader's `numa=fake` [1] gives each node its own init thread |
| K4 | Deferred probes and `fw_devlink` | 0 unless T2 finds a stall | With `CONFIG_MODULES=n` the deferred-probe timeout is 0: waits end at the end of initcalls, not after 10 s (`dd.c`: `driver_deferred_probe_timeout` is 10 only with modules). Look for `deferred` and `returned -517` in the trace before touching `fw_devlink=` [11] |
| K5 | `quiet loglevel=0` | already set | Serial output is the cost, and there's none [3]. The dev image's `console=ttyAMA0` is silent at loglevel 0 |
| K6 | `rootwait`, not `rootdelay` | already | `rootwait` polls with no fixed delay (`do_mounts.c`). `rootdelay=` would add a fixed sleep [11] |
| K7 | `lpj=` | 0 | arm64 takes `lpj` from the arch timer, with no calibration loop [m4-research §2.1] |
| K8 | `CONFIG_CMDLINE` | 0 | The firmware passes `cmdline.txt` in the DT, and that wins (`CMDLINE_FROM_BOOTLOADER`). Reading a 90-byte file costs nothing |
| K9 | `CONFIG_PRINTK=n`, `CONFIG_BUG=n` | est. < 0.03 s | With loglevel 0, printk only formats into the ring buffer. Without it there are no traces, no `EXT4-fs error` for G6 and no boot-trace. **Rejected** |
| K10 | `initcall_debug` | a tool, not a lever | Prints `initcall %pS returned %d after %lld usecs` (`init/main.c`) and `probe of %s returned…` (`dd.c`). With no kallsyms (R70), `%pS` prints a raw address (`lib/vsprintf.c`, `special_hex_number`), so boot-trace resolves it against System.map, under `nokaslr` |

### 1.3 Init

| # | lever | expected saving | evidence |
|---|---|---|---|
| I1 | **Put the device permissions on the first-frame path and the coldplug after it**: a sysinit that `chgrp oneauto` + `chmod 660` the nodes OneAuto opens (`/dev/dri/*`, `/dev/video*`, `/dev/dma_heap/*`, `/dev/snd/*`, `/dev/input/event*`, `/dev/vcio`). devtmpfs has already made them. Then `mdev -d` and the USB re-announce move to `::once`, after `oneauto-run` | est. 0.05–0.5 s (T2's "mdev scan done − p3 mounted") | `mdev -d` walks all of `/sys/dev` before it forks, and its caller waits ("so that caller can be sure everything is up-to-date", `mdev.c` `daemon_init`). Each rule is a regex match, and `null` and `console` each fork `@chmod` (our `mdev.conf`) |
| I2 | **Mount p3 alongside the device setup:** proc and sysfs first, then p3 in the background while I1 runs, then a wait, all before `oneauto-run` | est. 0.02–0.3 s; most after a power cut (journal replay) | ext4 journal replay after an unclean shutdown "can add several seconds" [3]. The car always loses power. p3 **must** be mounted before OneAuto runs (§2) |
| I3 | Leave `oneauto-import-cert` as it is (`::once`, beside OneAuto) | 0 | Already off the path (R84a) |
| I4 | Dev image only: its getty, dropbear and `ifup` are `::once`/`::respawn` and run beside OneAuto | 0 | Measure G1 with them present, or on the car image with the camera |

### 1.4 OneAuto

| # | lever | expected saving | evidence |
|---|---|---|---|
| O1 | Exec → `oneauto started`: the dynamic loader and page-ins from the squashfs | worth work only if T2 shows > 0.15 s | `main` logs the start line after `logging::init`. Before it, ld.so maps and relocates the GStreamer, glib, ALSA and fontconfig libraries from LZ4 squashfs. **Prelink is gone:** deprecated in glibc 2.35 and removed in 2.36 [12]. **Static GStreamer:** LGPL relinking obligations and a much larger binary; rejected unless this gap dominates |
| O2 | Start → first frame (0.23 s) | 0 | Already inside the 0.2–0.4 s budget (§7.3) |

### 1.5 Telling the monitor apart from the Pi

- **Pi time:** pre-kernel (ST_CLO marker) + `first frame` uptime. This is G1's measure (research §7.3: the monitor's lock
  isn't counted). `tools/boot-trace.sh` prints it.
- **Monitor lock:** the camera's power-on → picture, minus the Pi time.
- **Check the ST_CLO origin once.** Film the board's power LED and the screen with `BOOT_UART=1` and `uart_2ndstage=1`
  on a 3.3 V USB-serial adapter (GPIO 14/15). The bootloader prints per-stage timestamps [1][3][2]. pelwell says the
  4B's timer "is started by the bootloader EEPROM" [4], while [5] says it starts at SoC reset. The difference is
  BootROM time.
- **The green ACT LED:** the firmware flashes it while it reads the SD card, then the kernel's `mmc0` trigger takes it
  over (`bcm2711-rpi-4-b.dts`: `linux,default-trigger = "mmc0"`). On camera it marks the end of the SD reads before
  the kernel, and the kernel's first card access.
- **The monitor itself:** a PC monitor's "auto input" scan or its standby wake adds seconds of its own. Vendor
  timeouts run from 2 to 15 s [13]. Pin the Gigabyte to its HDMI input for every measurement, and leave the car panel
  for its own test.

## 2. Constraints the levers must keep

- **G6:**
  - p3 is mounted before OneAuto runs. Otherwise OneAuto would start on defaults, and its first settings write would
    replace the maintainer's file.
  - Same mount options; the root stays read-only.
  - The EEPROM change goes through R83's signed `pieeprom.upd` and recovery, with a power-cut-safe retry.
- **Security:**
  - The device nodes keep `root:oneauto 660`, and USB hubs stay root's.
  - The car image gains nothing: the ST_CLO marker and the trace options are dev-only.
  - K1 removes attack surface (NFS, netfilter, gadget, binder).
- **R65/R80:** keep the jack audio (`dtparam=audio=on`) and the firmware mailbox (`vcio`).

## Sources

1. Raspberry Pi docs, bootloader configuration (`BOOT_UART`, `BOOT_ORDER`, `SD_BOOT_MAX_RETRIES`, `DISABLE_HDMI`, `HDMI_DELAY`, `ENABLE_SELF_UPDATE`, `NET_INSTALL_*`, `WAKE_ON_GPIO`, `POWER_OFF_ON_HALT`, `USB_MSD_PWR_OFF_TIME`, `SDRAM_BANKLOW`): https://www.raspberrypi.com/documentation/computers/raspberry-pi.html#raspberry-pi-bootloader-configuration (source `documentation/asciidoc/computers/raspberry-pi/eeprom-bootloader.adoc`, https://github.com/raspberrypi/documentation)
2. Raspberry Pi docs, config.txt (`disable_fw_kms_setup`, `ignore_lcd`, `force_eeprom_read`, `disable_poe_fan`, `disable_splash`, `auto_initramfs`, `initial_turbo`, `arm_boost`, `uart_2ndstage`): https://www.raspberrypi.com/documentation/computers/config_txt.html
3. Raspberry Pi Ltd, *Optimising boot time on Raspberry Pi SBCs*, RP-010196-WP-1, Jun 2026: Display (`max_framebuffers=0`), Linux, Storage Media, Filesystem/fsck, the Pi 3B+ firmware log: https://pip-assets.raspberrypi.com/categories/685-app-notes-guides-whitepapers/documents/RP-010196-WP-1-Optimising%20boot%20time%20on%20Raspberry%20Pi%20single-board%20computers.pdf
4. raspberrypi/firmware#1375 (timg236 2020-07-30: 3.3 s to start.elf, ~4 s in it; pelwell 2020-07-30: 4B starts the ARM at 8.1 s, "timer started by the bootloader EEPROM"; popcornmix: 64-bit kernel is stored uncompressed; pelwell: explicit `kernel=`/`device_tree=` skip searching): https://github.com/raspberrypi/firmware/issues/1375
5. cleverca22, ST_CLO against `/proc/uptime` (gist linked from [4]): https://gist.github.com/cleverca22/58784f67690bfb97492f3f439ff00ed7
6. rpi-eeprom, Pi 4 release notes (to 2026-11-23): https://github.com/raspberrypi/rpi-eeprom/blob/master/firmware-2711/release-notes.md
7. kittenlabs, "Extreme Pi Boot Optimization" (Sep 2024): https://kittenlabs.de/blog/2024/09/01/extreme-pi-boot-optimization/
8. raspberrypi/linux `cff533ae` (Pi OS 6.18.50): `drivers/gpu/drm/vc4/vc4_drv.c`, `vc4_crtc.c`, `init/do_mounts.c`, `init/main.c`, `drivers/base/dd.c`, `drivers/pci/controller/pcie-brcmstb.c`, `drivers/mmc/host/sdhci-iproc.c`, `lib/vsprintf.c`, `arch/arm64/configs/bcm2711_defconfig`, `arch/arm/boot/dts/broadcom/bcm2711-rpi-4-b.dts`: https://github.com/raspberrypi/linux/tree/cff533aec2fa601846766b32ff57204e0a61bed7
9. BusyBox `util-linux/mdev.c` (`daemon_init`, `initial_scan`): https://github.com/mirror/busybox/blob/master/util-linux/mdev.c
10. CentOS Stream 9 MR 3984, "redhat: configs: set DEFERRED_STRUCT_PAGE_INIT" (sa8775p: memmap_init 231 ms → 8.6 ms): https://gitlab.com/redhat/centos-stream/src/kernel/centos-stream-9/-/merge_requests/3984
11. Kernel command-line parameters (`driver_async_probe`, `initcall_debug`, `log_buf_len`, `fw_devlink`, `deferred_probe_timeout`, `rootdelay`, `nokaslr`): https://docs.kernel.org/admin-guide/kernel-parameters.html
12. glibc NEWS (2.35: prelink deprecated; 2.36: removed): https://sourceware.org/git/?p=glibc.git;a=blob;f=NEWS
13. IDK MSD-5401 manual, §8.5 input settings (input monitoring timeout 2–15 s): https://www.manualslib.com/manual/1580418/Idk-Msd-5401.html?page=83
