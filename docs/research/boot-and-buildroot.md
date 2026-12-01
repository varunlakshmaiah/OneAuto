# M4 / M4b research: boot time, read-only root, Buildroot, QEMU

Date: 28 Nov 2026. Research only. Nothing here has been run on the Pi. Numbers marked **est.** are my estimates; everything else has a source in [brackets] (list at the end). "Verified here" means I checked it in this repo's Docker setup.

## 0. The findings that matter most

1. **The firmware stage sets the floor, and we can't change much of it.** Raspberry Pi engineers measured about **3.3 s from power-on to the first instruction of `start4.elf`**, about 2 s of it SDRAM training [5]. In 2021 the figure was about **3.5 s to start4's first SD access** [6]. Later firmware removed about 2.5 s from the start4 stage (−1.7 s in 2020, −0.8 s in 2021) [5]. The 2026 whitepaper says gains measured in seconds are not achievable at that stage [4]. **So G1's "splash ≤ 3 s", measured to OneAuto's first commit, cannot be met on a Pi 4:** Linux can't start before about 4 s. The maintainer needs to restate that target (§7.4).
2. **The EEPROM defaults cost about a second or more on every cold boot.** The default Pi 4 config sets `NET_INSTALL_AT_POWER_ON=1` [9]: "display the network install UI for longer on a cold boot" [8]. Network install itself adds "approximately 1 second" because it starts USB to look for a keyboard [1]. Turn both off [4].
3. **Buildroot's current LTS is 2025.02.x (2025.02.20, Nov 2026), not 2026.02.** LTS releases now come every two years (2025.02, 2027.02) and get three years of support; 2026.02 is a normal release [27]. 2025.02.x ships **Rust 1.82**, 2026.02.x ships 1.88 and 2026.08.x ships 1.97.1, but **Slint 1.19.1 needs Rust 1.95** and gstreamer-rs 0.25 needs 1.92 [29]. OneAuto also uses edition 2024, which needs Rust 1.85 or later. **So Buildroot's `cargo-package` can't build OneAuto on the LTS.** Build it outside Buildroot with rustup, against Buildroot's sysroot (§5.4).
4. **Buildroot leaves `v4l2-probe` off by default** (`BR2_PACKAGE_GST1_PLUGINS_GOOD_PLUGIN_V4L2_PROBE`) [27]. Without it, `v4l2h264dec` is never registered, because GStreamer registers the M2M decoders only from `gst_v4l2_probe_and_register` under `GST_V4L2_ENABLE_PROBE` [26]. It must be turned on.
5. **The read-only-root mode in `raspi-config` needs an initramfs.** It installs Debian's `overlayroot`, which is an initramfs-tools `init-bottom` script and depends on cryptsetup, and it adds `overlayroot=tmpfs` to the command line [12][13]. That puts the initramfs back on the boot path: the firmware must load it (the whitepaper's Pi 3B+ log shows an 11.7 MB `initramfs8`) and then run it [4]. Use an `ro` root from fstab plus tmpfs mounts and a small ext4 data partition instead (§4). Note that **ext4 `data=journal` is deprecated, with removal planned for January 2028** [23]. Keep `data=ordered` together with OneAuto's existing fsync, rename, fsync-directory pattern.
6. **QEMU 10.0 in Trixie (10.0.13, verified here) can boot the Pi kernel on `raspi4b` over serial, but only with TCG.** The raspi4b machine removes the PCIe and GENET nodes from the DTB, so there is no xHCI USB and no Ethernet [32]. It has no vc4 KMS and no VideoCore codec, and the VideoCore firmware never runs, so `config.txt` is not tested [31][32]. It is good for one thing: checking that the kernel and init start, that OneAuto logs `oneauto started`, and that it then keeps logging `no display connected` without crashing.

## 1. Pi 4 firmware boot stages

### 1.1 Stages and their costs

| Stage | What runs | Cost | Notes |
|---|---|---|---|
| BootROM | Checks OTP and nRPIBOOT, optionally `recovery.bin` on SD, then loads the 2nd stage from SPI EEPROM [1] | part of the next row | can't be changed [4] |
| EEPROM bootloader | Clocks, **SDRAM init/training (~2 s)**, reads the EEPROM config, walks `BOOT_ORDER`, starts SD, loads `start4.elf` [1][5] | **~3.3 s to start4's first instruction (2020)** [5]; **~3.5 s to start4's first SD access (2021)** [6] | SDRAM time depends on the number of dies; caching the training was rejected by Pi engineers [5][6]. +~1 s with network install enabled [1] |
| `start4.elf` + `fixup4.dat` | Reads config.txt, HAT EEPROM and PoE probes, camera and display auto-detect, HDMI/EDID, loads the DTB, applies overlays, loads `cmdline.txt`, the kernel (and initramfs) [5] | ~4 s in 2020, then −1.7 s and −0.8 s from later firmware [5]. Typical CM4: rainbow at ~5 s, kernel at ~8 s with defaults [6] | Firmware gunzips a gzip `kernel8.img` (Pi OS ships one: 8.2 MB gz, 22 MB raw; verified here from the 2023 kernel .deb). The Pi docs install either `Image.gz` or `Image` as `kernel8.img` [22] |
| Linux kernel to PID 1 | | Stock Pi OS, no initramfs: **1.17 s / 1.12 s** (`systemd-analyze`) [7][37] | |
| Userspace | | Tuned stock Pi OS: **2.47 s / 2.45 s** to the default target [7][37]; stock Trixie Lite on a Zero W: 2 min 20 s, dominated by cloud-init and NetworkManager [14] | |

Measurement tools [4]: set `BOOT_UART=1` for timestamped bootloader stages (development only), `sudo vclog --msg` for the firmware log with timestamps from EEPROM hand-off, `printk.time=1` for the kernel, and `systemd-analyze` for userspace. The Pi packages `rpi-analyse-boot` and `rpi-trace-boot` (Perfetto) also help. The firmware log has a line for each file it loads, so it shows exactly what the kernel load costs.

### 1.2 EEPROM settings (`sudo rpi-eeprom-config --edit`)

| Setting | Default [1] | Default Pi 4 image [9] | M4 value | Why |
|---|---|---|---|---|
| `BOOT_ORDER` | `0xf41` (SD, USB-MSD, restart) | `0xf41` | `0xf1` (SD, then retry); `0xf4` for a USB SSD later | Each mode that fails "adds measurable latency" [4] |
| `BOOT_UART` | 0 | 0 | 0 (1 only while measuring) | Serial I/O slows the boot [4] |
| `NET_INSTALL_ENABLED` | 1 on Pi 4 | (default) | **0** | +~1 s: USB is started to look for a keyboard [1] |
| `NET_INSTALL_AT_POWER_ON` | — | **1** | **0, or delete the line** | Shows the net-install UI longer on a cold boot [8]. It overrides `NET_INSTALL_ENABLED` [1] |
| `DISABLE_HDMI` | 0 | — | 1 (measure it) | Removes the bootloader diagnostics screen and network install [1]. Failures then show only on the LED |
| `HDMI_DELAY` | 5 | — | leave | Diagnostics stay hidden for 5 s unless an error is fatal [1] |
| `SD_BOOT_MAX_RETRIES` | 0 | — | leave | |
| `WAKE_ON_GPIO` | 0 (no line) | **1** | Car: 0, with `POWER_OFF_ON_HALT=1` | With WAKE=0 and POWER_OFF=1, halt turns all PMIC outputs off [1]. This matters for the ACC shutdown design (spec §10) |
| `POWER_OFF_ON_HALT` | 0 | — | see above | |
| `ENABLE_SELF_UPDATE` | 1 | 1 | **0** | G6: no EEPROM rewrites at boot. The Pi recommends this for industrial products [8] |
| `FREEZE_VERSION` | 0 | — | **1**, after updating to the latest `default` release | Stops `rpi-eeprom-update` from changing the boot path [1] |
| `USB_MSD_*` | 20 s discover, 2 s per LUN [1] | | only for USB boot | |

The Rev 1.2 board has its own VL805 SPI EEPROM; `vl805.bin` updates apply to Rev ≤ 1.3 only [1]. Before measuring, update to the newest `default` bootloader: the 2026 releases include SDRAM firmware changes [8].

### 1.3 Firmware variants

- `start4.elf`: standard. **Keep it.**
- `start4cd.elf` (cut-down): "removes support for codecs, 3D and debug logging" and can only be selected with `gpu_mem=16` [2]. The H.264 decoder (`bcm2835-codec`) is a VCHIQ/MMAL client of the firmware's codec, so **the cut-down firmware breaks decoding**. It is smaller, 778 K against 2.2 M [6], but a 2020 test saw no time saved [5].
- `start4x.elf` (extra camera and codec features) is larger. `start4db.elf` is the debug build. We need neither.

### 1.4 config.txt

Pi OS Trixie already sets `dtoverlay=vc4-kms-v3d`, `max_framebuffers=2`, `disable_fw_kms_setup=1`, `arm_boost=1`, `auto_initramfs=1`, `camera_auto_detect=1`, `display_auto_detect=1`, `dtparam=audio=on` and `disable_overscan=1` [10].

| Option | M4 value | Source / why |
|---|---|---|
| `boot_delay`, `boot_delay_ms` | 0 (already the default) | Default 0 [3]. A 2020 test saw no effect [7] |
| `disable_splash` | 1 | Skips the rainbow screen [2]. A small saving |
| `initial_turbo` | leave | The default changed from 0 to 60 "to reduce boot time" in Nov 2024 [2]. Early boot code already runs at the maximum safe clocks [4] |
| `force_turbo` | don't set | Redundant with the `performance` governor. It "might set the warranty bit" together with `over_voltage` [2] |
| `arm_boost` | irrelevant | `arm_freq=2000` is set explicitly. `gpu_freq=750` also speeds up the firmware's kernel load: about 20% less load time on a Zero 2 W [35] |
| `auto_initramfs` | **0** (after the first boot) | No initramfs. The kernel has ext4 and SDHCI built in [21] |
| `disable_fw_kms_setup` | 1 (already) | vc4 parses the EDID itself [2] |
| `dtoverlay=vc4-kms-v3d` | keep, default CMA, HDMI audio on | Parameters: `cma-*`, `noaudio`, `nohdmi`, `composite` [21] |
| `hdmi_*` (`hdmi_group/mode/force_hotplug/ignore_edid`) | don't use | These are legacy options and "don't work with Pi OS Bookworm and later" [3]. Use `video=HDMI-A-1:…` on the command line if a mode ever has to be forced. OneAuto picks the mode itself |
| `camera_auto_detect`, `display_auto_detect` | 0, 0 | Avoid I²C probes [4]. A DSI car panel would later need its overlay named explicitly |
| `ignore_lcd=1`, `force_eeprom_read=0`, `disable_poe_fan=1` | set | Skip the I²C probes for the touch display, HAT EEPROM and PoE fan [2][4] |
| `max_framebuffers=0` | **measure first** | Skips the firmware's HDMI I²C and EDID probe, but removes simplefb, so nothing can appear before vc4 loads [4] |
| `dtparam=audio=off` | set | Drops `snd_bcm2835` (firmware audio). HDMI audio comes from vc4 (`vc4hdmi0`) [10] |
| `dtoverlay=disable-bt`, `dtoverlay=disable-wifi` | set in the car profile | Removes the brcmfmac and hci_uart probes and their firmware loads [21]. Development uses Ethernet. M5 may need Wi-Fi back |
| `kernel=kernel8.img`, `device_tree=bcm2711-rpi-4-b.dtb` | explicit | Avoids the firmware's file search, and its directory walks are slow [5]. Keep the FAT partition free of unneeded files [5] |
| `os_check` | n/a | Pi 5 only [2] |
| `enable_uart` | 0 (default) | The firmware then passes `8250.nr_uarts=0` |
| `gpu_mem` | default | The codec runs in firmware. `gpu_mem=16` forces the cut-down firmware [2] |

### 1.5 Published fast-boot results

| Result | Board | Endpoint | Source |
|---|---|---|---|
| 1.174 s kernel + 2.467 s userspace | Pi 4, PIOS64 | `systemd-analyze` (no firmware) | [7] |
| 1.116 s + 2.454 s = 3.571 s (from 20.1 s) | Pi 4, Pi OS | `systemd-analyze` | [37] |
| ~3.3 s to start4 + ~4 s in start4 (before the −2.5 s firmware fixes) | Pi 4 | power-on to kernel | [5] |
| ~8 s power-on to kernel, defaults | CM4 | | [6] |
| 3.4 s power-on to userspace, Buildroot; kernel stage ~400 ms; kernel trimmed from 25 MiB to 8.5 MiB; dropping initramfs −0.28 s; dropping probes −0.63 s | Zero 2 W | GPIO edge | [35] |
| Buildroot 4.7–5.9 s, Pi OS Full 70–77 s | Zero W, Pi 1 (Pi 4 row empty) | interactive shell | [34] |
| Buildroot 25 s against tuned Raspbian 28 s | Pi 4 | "usable", U-Boot chain | [36] |
| CM5 ~7 s to OS with defaults | CM5 | `vclog` "Starting OS" | [4] |

I found no trustworthy primary source for "Pi 4, 2–4 s from power-on to userspace". The 2–4 s figures that circulate are `systemd-analyze` totals, and those leave out the 3.5–5 s of firmware.

## 2. Kernel

### 2.1 Command line

| Parameter | Effect | M4 |
|---|---|---|
| `quiet` / `loglevel=N` | `quiet` = loglevel 4. The whitepaper suggests 3 as a compromise. Serial output is the main cost [4][20] | `quiet loglevel=3`. `loglevel=0` also hides KERN_EMERG |
| `console=serial0,115200` | Synchronous 115200-baud output, ~87 µs per character | **remove** (keep only for QEMU) |
| `console=tty1` | fbcon text on HDMI | Phase 1: keep for debugging. Buildroot: build with `CONFIG_VT=n` |
| `lpj=` | Skips delay-loop calibration (up to 250 ms per CPU) [20] | **No effect on arm64.** `arch/arm64/kernel/time.c` sets `lpj_fine = arch_timer_rate / HZ`, so calibration is already skipped [21] |
| `rootwait` | Waits until the root device appears; there is no fixed delay [20] | Keep. Avoid `rootdelay=`. The SD driver (`sdhci-iproc`) probes asynchronously [21] |
| `fastboot` | **Not a kernel parameter.** systemd-fsck reads it as `fsck.mode=skip` [18] | Don't use it. Set fstab `passno` per filesystem instead (§4) |
| `fsck.mode=skip` | Skips **every** fsck [18] | No: the data partition should still be checked. Use `passno 0` for root |
| `noinitrd` | Ignores a configured initrd [20] | Harmless, and has no effect with `auto_initramfs=0` |
| `consoleblank=0` | Already the default [20] | not needed |
| `logo.nologo`, `vt.global_cursor_default=0` | Hide the Tux logo and the cursor [20] | Set (cosmetic, for a clean screen) |
| `ro` | Mounts root read-only [20] | **Set** (§4) |
| `cloud-init=disabled` | Turns cloud-init off [15] | Set after the first boot |
| `driver_async_probe=brcm-pcie` | `pcie-brcmstb` probes synchronously, with a fixed `msleep(100)` plus up to 100 ms link polling [21] | Experiment: may save ~0.1–0.2 s for SD boot |
| `nokaslr` | Pi kernels have `RANDOMIZE_BASE=y` [21] | Negligible; leave it |

### 2.2 Built-in or module, for what OneAuto needs

| Function | Kconfig | Pi OS kernel [21] | Buildroot fragment |
|---|---|---|---|
| vc4 KMS + HDMI | `DRM`, `DRM_VC4` | m, m | **y**. `DRM_V3D` n (software UI) |
| HDMI audio | `SND`, `SND_SOC` (vc4 HDMI codec) | m, m | y, y |
| USB audio | `SND_USB_AUDIO` | m | y |
| H.264 M2M | `VIDEO_CODEC_BCM2835` → selects `BCM2835_VCHIQ_MMAL`, `BCM_VC_SM_CMA`; needs `MEDIA_SUPPORT`, `VIDEO_DEV`, `MEDIA_CONTROLLER` | m (`BCM2835_VCHIQ`=y, `MEDIA_SUPPORT`=m) | y |
| dma-heap | `DMABUF_HEAPS`, `_SYSTEM`, `_CMA` | y | y |
| evdev / HID | `INPUT_EVDEV`, `USB_HID`, `HID_GENERIC`, `HID_MULTITOUCH` | y, –, –, m | y |
| xHCI (VL805) | `PCIE_BRCMSTB` (default y with `ARCH_BRCMSTB`), `USB_XHCI_HCD`, `RESET_RASPBERRYPI` | y | y |
| dwc2 (USB-C OTG) | `USB_DWC2` | y | y |
| Netlink (nusb hotplug) | `NET` | y | y; no IPv6, netfilter, cfg80211 or BT |
| Root fs | `EXT4_FS`, `SQUASHFS` / `EROFS_FS` | y / m / m | squashfs y with LZ4 (or EROFS y) |
| Drop | `BT`, `BRCMFMAC`, `CFG80211`, `VIDEO_BCM2835` (camera), unicam, ISP, `SND_BCM2835`, `KALLSYMS` [4], `IKCONFIG` | m | n |

With everything built in, set `CONFIG_MODULES=n`. That removes kmod, udev coldplug and `modprobe`, and the deferred-probe timeout drops from **10 s (with `CONFIG_MODULES`) to the end of initcalls** (`drivers/base/dd.c`) [21]. Pi OS modules are XZ-compressed (`MODULE_COMPRESS_XZ=y`) [21], so every module load in phase 1 includes a decompression.

### 2.3 Initramfs
Pi OS Trixie ships initramfs-tools with `auto_initramfs=1` [10][11]. The kernel has ext4 and the SD driver built in, so no initramfs is needed. Dropping it saved 0.28 s even on a Zero 2 W [35]. On the Pi 4 the saving is **est. 0.3–1.5 s**: the firmware load of a ~10 MB file, the unpack, and udev running in the initrd.

### 2.4 Known slow probes on the Pi 4
- **PCIe/VL805:** after PERST# deassert the driver waits a fixed 100 ms, then polls for link-up for up to 100 ms more; the probe is synchronous [21]. On boards without a VL805 EEPROM (Rev 1.4+), the kernel then asks the firmware to load the VL805 firmware (`RPI_FIRMWARE_NOTIFY_XHCI_RESET`) [21]. Our Rev 1.2 has its own VL805 EEPROM [1]. USB enumeration of the phone comes after this and takes hundreds of ms; OneAuto handles it after the first commit.
- **Wi-Fi/BT:** brcmfmac and hciuart firmware loads, plus `bluetooth.service`. Remove them with `disable-wifi` / `disable-bt` [21].
- **Camera / display / HAT:** firmware I²C probes. Disable them in config.txt (§1.4).
- **Deferred probes:** use `dmesg | grep -i defer` and `/sys/kernel/debug/devices_deferred`. A consumer waiting on a supplier that never appears waits `deferred_probe_timeout` (10 s with modules) [20][21]. Check this once per new DT/overlay set.

### 2.5 Kernel config knobs
- **`CONFIG_PRINTK=n`:** possible only under `EXPERT` and makes diagnosis "very difficult" [21]. Keep printk, use `quiet`. Revisit only if the kernel stage is still over budget.
- **`CONFIG_EMBEDDED`** no longer exists (rpi-6.12.y `init/Kconfig` has only `EXPERT`) [21].
- **Module signing:** off in the Pi defconfig, so there is nothing to gain.
- **Compression:** arm64 has no self-decompressor, so the firmware either loads the raw `Image` or gunzips `kernel8.img` [22]. Buildroot's Pi config uses `kernel=Image` (uncompressed) [27]. Which is faster depends on the firmware's SD read speed (HS-SDR, ≤ 52 MB/s on pre-Pi 5 boards [4]) against VPU gunzip time. **Measure both with `vclog --msg`.** Trimming the kernel (25 MiB down to 8.5 MiB in [35]) matters more than the compression choice.
- **KASLR:** leave it on.

## 3. Phase 1: Pi OS Lite (Trixie) tuning

### 3.1 What the current image runs
The Pi OS Lite manifest for 2026-10-06 [11] shows: kernel **6.18.50** (Pi OS has moved to 6.18; M1–M3 were written against rpi-6.12 sources), systemd 257, cloud-init 25.2, NetworkManager 1.52, avahi-daemon, bluez, udisks2, cron, polkitd, man-db, e2fsprogs, rpi-eeprom, rpi-connect-lite, rpi-usb-gadget, rpi-swap with systemd-zram-generator (zram replaced dphys-swapfile), userconf-pi, console-setup, keyboard-configuration, systemd-timesyncd, initramfs-tools. **Not present:** triggerhappy, ModemManager (explicitly removed, `modemmanager-` [10]), rsyslog and dphys-swapfile. Debian 13 makes `/tmp` a tmpfs by default [19]. The default fstab mounts `/boot/firmware` vfat `defaults 0 2` (fsck.fat on every boot) and `/` ext4 `defaults,noatime 0 1` [10].

### 3.2 What to disable (`legacy/image/m4-tune.sh`, run once after first boot)

| Unit(s) | Action | Note |
|---|---|---|
| cloud-init (`cloud-init-main`, `-local`, `-network`, `cloud-config`, `cloud-final`) | `touch /etc/cloud/cloud-init.disabled` plus `cloud-init=disabled` in cmdline [15] | On a Zero W, cloud-init-main alone took 19 s [14]. Purging can pull out netplan and NetworkManager; simulate the purge first [14] |
| `NetworkManager-wait-online.service` | disable | Nothing should pull in `network-online.target` |
| `NetworkManager`, `wpa_supplicant` | keep in dev; mask in the car profile | No network at runtime |
| `bluetooth.service`, `hciuart`/`bthelper@` | disable / mask | together with `disable-bt` |
| `avahi-daemon.service` + `.socket` | disable | ~4.6 s on a Zero W [14] |
| `apt-daily{,-upgrade}.timer`, `man-db.timer`, `e2scrub_all.timer`, `e2scrub_reap.service`, `fstrim.timer`, `dpkg-db-backup.timer`, `logrotate.timer` | disable | Also prevents writes on the read-only root |
| `rpi-eeprom-update.service` | disable | Combined with `FREEZE_VERSION=1` |
| `keyboard-setup.service`, `console-setup.service` | disable | tty-only |
| `raspi-config.service` | disable | It sets the CPU governor. Our `oneauto-cpu-performance.service` already sets `performance` |
| `userconfig.service` (userconf-pi), `rpi-resize`, `sshswitch` | disable after the first boot | first-boot only |
| `systemd-timesyncd` | mask in the car profile | No network, no RTC. OneAuto's TLS verifier ignores time (`AcceptAny`, `aa-session/src/tls.rs`) |
| zram swap (`systemd-zram-setup@zram0`, `dev-zram0.swap`) | mask | 4 GB RAM. ~8 s CPU on a Zero W [14] |
| `udisks2`, `cron`, `rpi-connect` user units, `polkit` | disable | |
| `ssh` | keep in dev | |

Check the result with `systemctl list-unit-files --state=enabled` and `systemctl list-timers --all`.

### 3.3 `systemd-analyze`
- `systemd-analyze` gives the kernel + userspace total. It starts at kernel entry, so the firmware time is not included.
- `systemd-analyze critical-chain oneauto.service` shows what OneAuto actually waits for. This is the number to work on.
- `systemd-analyze blame` is sorted by duration, not by criticality, so read it with critical-chain [14].
- `systemd-analyze plot > boot.svg` and `systemd-analyze verify /etc/systemd/system/oneauto.service` are also useful.
- `tools/boot-report.sh` already records these.

### 3.4 Starting `oneauto.service` early
By default, every service gets `Requires=`/`After=sysinit.target` and `After=basic.target`; `DefaultDependencies=no` removes those [17]. OneAuto needs:
- the user database (on root);
- journald (implicit `After=systemd-journald.socket` [16]);
- `/var/lib/oneauto` mounted;
- device nodes. In phase 1 vc4 and the codec are modules that udev loads during coldplug, but OneAuto already retries the display open every 100 ms for its first 5 s (`display/run.rs`, `open_retry`). Ordering on udev settle would only add delay.

```ini
[Unit]
DefaultDependencies=no
After=systemd-journald.socket systemd-udevd.service var-lib-oneauto.mount
Wants=systemd-udevd.service
Conflicts=shutdown.target
Before=shutdown.target
[Service]
# PrivateTmp=yes with DefaultDependencies=no becomes PrivateTmp=disconnected (own tmpfs) [16]
# Replace StateDirectory=/CacheDirectory= (see 4.4)
ReadWritePaths=-/var/lib/oneauto
[Install]
WantedBy=sysinit.target
```
Check the result with `systemctl show -p After,Requires,Wants oneauto` and with critical-chain. Expected (**est.**): OneAuto runs within 0.5 s of PID 1 and its first commit lands once vc4 has probed.

### 3.5 Replacing systemd on Pi OS
Don't. The Pi OS packages (raspberrypi-sys-mods, NetworkManager, cloud-init, rpi-swap) assume systemd, and Debian's other inits are unsupported there. A tuned systemd userspace already gets to its target in about 2.5 s [7][37]. The phase 2 image (BusyBox init) is where init time goes to near zero.

## 4. Read-only root and power-cut safety (G6)

### 4.1 `raspi-config nonint do_overlayfs`
- It apt-installs `overlayroot` and prepends `overlayroot=tmpfs` to `cmdline.txt` [12].
- It can separately make `/boot/firmware` read-only in fstab (`enable_bootro`) [12].
- `overlayroot` (from cloud-initramfs-tools 0.18.debian14 in Trixie) depends on `initramfs-tools` and `cryptsetup` and ships `scripts/init-bottom/overlayroot` (verified here).
- **So it requires the initramfs**: est. +0.3–1.5 s (§2.3), and a larger initrd because of cryptsetup.
- Every write then lands in RAM, so settings would need a separate persistent mount anyway.
- **Not recommended.**

### 4.2 Recommended layout
```
# /etc/fstab (phase 1)
PARTUUID=xxxxxxxx-01  /boot/firmware   vfat   ro,noauto,nofail              0 0
PARTUUID=xxxxxxxx-02  /                ext4   ro,noatime                    0 0
PARTUUID=xxxxxxxx-03  /var/lib/oneauto ext4   rw,noatime,nodev,nosuid,noexec,errors=remount-ro,nofail,x-systemd.device-timeout=2s  0 2
tmpfs  /var/log          tmpfs  mode=0755,size=16m  0 0
tmpfs  /var/tmp          tmpfs  mode=1777,size=16m  0 0
tmpfs  /var/lib/systemd  tmpfs  mode=0755,size=4m   0 0
# dev profile only: tmpfs /var/lib/NetworkManager; /etc/resolv.conf -> /run/NetworkManager/resolv.conf
```
- **Root:** `ro` on the kernel command line and in fstab, and **passno 0**, so no fsck. A filesystem that is never mounted rw never needs its journal replayed. Note that ext4 *does* replay a dirty journal even on an `ro` mount, so `ro,noload` is the strict form [23].
- **journald:** `Storage=volatile`.
- **`/etc/machine-id`:** generate it on the first, read-write boot.
- **SSH host keys and unit enabling:** do these before the switch to ro.
- `/tmp` is already a tmpfs [19].
- **Data partition (p3, ~64 MB ext4):** create it with `mkfs.ext4 -E lazy_itable_init=0,lazy_journal_init=0` [4] and `chown oneauto:oneauto`.
- **Development:** `legacy/tools/deploy.sh` must run `mount -o remount,rw /` … `sync; mount -o remount,ro /`, or the binary could live on p3. Pick one in M4.

### 4.3 Writes and ext4 options
- OneAuto's settings write is already the correct pattern: temp file in the same directory, `sync_all`, `rename`, then `sync_all` on the directory (`settings.rs`).
- A load falls back to defaults when parsing fails.
- The capped log appends and flushes once a second without fsync. With `data=ordered`, a power cut can lose the tail of the log, but the file never gains garbage data [23].
- Keep `data=ordered` (the default). **Don't adopt `data=journal`:** it is deprecated, with removal planned for January 2028, and it disables delalloc and O_DIRECT [23].
- Keep `commit=5` (the default) [23]: the app's fsync already makes settings durable, so a longer commit interval only risks the log.
- Don't use `barrier=0` (unsafe on power loss) [4][23] or `sync` (more writes for no gain over explicit fsync).
- f2fs gains nothing at this size.
- **Card-level risk:** filesystem measures can't stop flash firmware from corrupting data under a power fault. 13 of 15 SSDs tested failed under power faults [24], and SD cards are the same class of device. Use an industrial or high-endurance card, or a USB SSD with power-loss protection.

### 4.4 Unit changes forced by a read-only root
- `StateDirectory=` and `CacheDirectory=` create their directories at start. They also add `Requires=` + `After=` on the mount [16]. If p3 fails to mount, **OneAuto would not start at all**, which would fail G1/G6.
- **The fix:**
  - drop both settings;
  - use `ReadWritePaths=-/var/lib/oneauto` (the `-` means "ignore if missing");
  - set `GST_REGISTRY=/var/lib/oneauto/gst-registry.bin` and `XDG_CACHE_HOME=/var/lib/oneauto/cache`.
- The GStreamer registry rebuilds itself when `/dev/video*` changes, because of the v4l2 plugin's dependency [26]. `GST_REGISTRY_UPDATE=no` stops rescans once the registry is good [25].
- Keep `ProtectSystem=strict` (it doesn't conflict with an ro root).
- `PrivateTmp` becomes `disconnected` under `DefaultDependencies=no` [16].

### 4.5 The FAT boot partition
- Nothing needs it after boot. Pi OS mounts it rw with an fsck [10]; change that to `ro,noauto,nofail 0 0`, or drop it from fstab.
- Mount it only for kernel and EEPROM updates in dev mode.
- The EEPROM writes nothing to it on a normal boot. `recovery.bin` and `pieeprom.upd` are only acted on when present [1].
- With `ENABLE_SELF_UPDATE=0` there are no EEPROM writes at boot.

### 4.6 G6 test: 50 random power pulls (`tools/g6-power-test.sh`, to be written in M4)
- **Hardware:** a switchable supply: a smart plug with a local HTTP API, or a USB relay. The script takes `POWER_OFF_CMD` and `POWER_ON_CMD` from the environment. A dev SSH link over Ethernet. A test-only churn mode on the Pi that rewrites `settings.toml` through the real atomic path every 200 ms, with the log at its normal rate.
- **Before the test:**
  - write the baseline, `sha256sum /dev/mmcblk0p2 > baseline`, with root mounted ro;
  - check `e2fsck -fn /dev/mmcblk0p3` (unmounted) is clean.
- **Each cycle (×50):**
  1. Power on.
  2. Draw a random delay: half of the cuts land in [0.3 s, 15 s] to hit firmware, kernel, fsck/journal replay and OneAuto start-up; half land in [20 s, 90 s] during churn.
  3. Cut power and wait 3 s.
  4. Power on and wait up to 60 s for `first frame on screen` (`journalctl -b -u oneauto`).
  5. Record:
     - `journalctl -k -b | grep -E 'EXT4-fs (error|warning)|FAT-fs|I/O error|mmc[0-9].*error'`;
     - `findmnt -no OPTIONS /` contains `ro`;
     - `settings.toml` parses (`python3 -c 'import tomllib,sys;tomllib.load(open(sys.argv[1],"rb"))'`);
     - `systemctl is-active oneauto`;
     - the boot time.
- **Pass:**
  - 50/50 boots reach the first frame, with no fs errors;
  - `sha256sum /dev/mmcblk0p2` is identical to the baseline at the end (an ro root must be bit-identical);
  - `e2fsck -fn` on p3 (after `umount`) is clean;
  - `fsck.vfat -n /dev/mmcblk0p1` is clean;
  - every `settings.toml` read equals either the previous or the new content.

## 5. Phase 2: Buildroot

### 5.1 Release
- Use **2025.02.x** (LTS until 2028.02) [27][38].
- 2026.08.x (Rust 1.97.1) is non-LTS and is supported only until the next release.

### 5.2 `raspberrypi4_64_defconfig` in 2025.02.20 [27]
- **Target:** `BR2_aarch64`, `cortex_a72`.
- **Toolchain:** the **internal** toolchain with C++, glibc by default (2.41). Kernel headers 6.6.
- **Kernel:** raspberrypi/linux commit `576cc10e` = **6.6.28 (Apr 2024)**, `bcm2711` defconfig. DTBs: `bcm2711-rpi-4-b`, `-400`, `-cm4`, `-cm4s`.
- **Firmware:** `rpi-firmware` at `5476720d` (Apr 2024), variant `PI4` (`start4.elf`/`fixup4.dat`). The other variant options are `PI4_X`, `PI4_CD` and `PI4_DB`. The package also has `CONFIG_FILE`, `CMDLINE_FILE` and `INSTALL_DTB_OVERLAYS` (default y) settings.
- **Init:** BusyBox init (`BR2_INIT_BUSYBOX`, the default). Other choices: sysv, OpenRC, systemd, tini, none.
- **Rootfs:** ext4, 120M. `kmod` and `xz` are included.
- **Board scripts:** `board/raspberrypi/post-build.sh` adds a tty1 getty. `post-image.sh` generates `genimage.cfg` from `genimage.cfg.in` (32M FAT `boot.vfat` holding every DTB, the firmware files and the kernel, plus `rootfs.ext4`) and runs genimage.
- **Boot files:** `config_4_64bit.txt` has `kernel=Image`, `gpu_mem_*=100`, `dtoverlay=miniuart-bt` and `arm_64bit=1`, and **no vc4 overlay**. `cmdline.txt` is `root=/dev/mmcblk0p2 rootwait console=tty1 console=ttyAMA0,115200`.
- **Newer releases:** 2026.08.x switches the Pi 4 defconfig to the external Bootlin glibc toolchain and kernel commit `21b41014` (Dec 2025) [27].

**What to change:**
- Pin the kernel and firmware to the pair Pi OS ships (kernel 6.18.50 `cff533ae`, firmware `6f0881cb` [11]), so the vc4/codec behaviour matches the tested OS. The firmware pin needs an `RPI_FIRMWARE_VERSION` override in a BR2_EXTERNAL.
- Use our own `config.txt` (§1.4 + `dtoverlay=vc4-kms-v3d`) and our own `cmdline.txt`.
- Install only the DTBs and overlays that are used; this also speeds up the firmware's FAT walks [5].

### 5.3 Packages (2025.02.20 versions [27])

| Need | Symbol | Version / note |
|---|---|---|
| GStreamer core | `BR2_PACKAGE_GSTREAMER1` | 1.24.13 (Trixie has 1.26) |
| appsrc / appsink | `BR2_PACKAGE_GST1_PLUGINS_BASE` + `_PLUGIN_APP` | Many base plugins default to y (audioconvert, videoconvertscale, playback, typefind…). Turn off those we don't use. `libgstallocators` and `libgstvideo` are always built |
| v4l2h264dec | `BR2_PACKAGE_GST1_PLUGINS_GOOD` + `_PLUGIN_V4L2` + **`_PLUGIN_V4L2_PROBE`** | The probe defaults to off [26][27]. V4L2 selects libgudev only if a udev provider is selected |
| h264parse | `BR2_PACKAGE_GST1_PLUGINS_BAD` + `_PLUGIN_VIDEOPARSERS` | videoconvert is not needed: zero-copy NV12 goes to KMS |
| ALSA | `BR2_PACKAGE_ALSA_LIB` | 1.2.13 (`alsa-utils` only for debugging) |
| Fonts | `BR2_PACKAGE_FONTCONFIG`, `BR2_PACKAGE_DEJAVU` (+ `_SANS`) | 2.16.0, 2.37. OneAuto loads fontconfig through dlopen (`yeslogic-fontconfig-sys` + dlib), so it must be present |
| libdrm | not needed | The `drm` crate is pure Rust. Add `libdrm` + `modetest` only for debugging |
| /dev | `BR2_ROOTFS_DEVICE_CREATION_DYNAMIC_MDEV` | eudev 3.2.14 is the alternative |
| kmod | drop when `CONFIG_MODULES=n` | |
| Rootfs | `BR2_TARGET_ROOTFS_SQUASHFS` (LZ4) or `_EROFS`. `BR2_TARGET_GENERIC_REMOUNT_ROOTFS_RW=n` | Immutable, no journal [4] |
| User | `BR2_ROOTFS_USERS_TABLES` (makeusers) | `oneauto -1 oneauto -1 * - - -` |
| Files | `BR2_ROOTFS_OVERLAY`, `BR2_ROOTFS_POST_BUILD_SCRIPT`, `BR2_ROOTFS_POST_IMAGE_SCRIPT`, `BR2_LINUX_KERNEL_CONFIG_FRAGMENT_FILES` | Keep them in a BR2_EXTERNAL tree in the repo (`buildroot/`) |

### 5.4 Building the Rust binary
- **`cargo-package`** (`$(eval $(cargo-package))`) vendors dependencies at download time and builds offline with `host-rustc` [28]. That is clean, but it is pinned to the release's Rust: **1.82 on the LTS, below Slint's 1.95 MSRV** [29]. **Not viable** on 2025.02.x. Overriding `host-rust-bin` means maintaining hashes ourselves.
- **Recommended: cross-compile outside Buildroot against its staging sysroot.** This is simpler and keeps the same toolchain as `tools/ci.sh`. Buildroot documents using `output/host/` directly or through `make sdk` [28]. Its `output/host/bin/pkg-config` wrapper already defaults `PKG_CONFIG_SYSROOT_DIR` and `PKG_CONFIG_LIBDIR` to the staging directory [27].
  ```sh
  export PATH=$BR_OUT/host/bin:$PATH
  export PKG_CONFIG=$BR_OUT/host/bin/pkg-config PKG_CONFIG_ALLOW_CROSS=1
  export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-buildroot-linux-gnu-gcc
  cargo build --release --target aarch64-unknown-linux-gnu -p oneauto
  install -D -m0755 target/aarch64-unknown-linux-gnu/release/oneauto $OVERLAY/usr/bin/oneauto   # then make
  ```
  **Gotcha:** in an arm64 container, host and target are the same triple. With `--target`, Cargo uses the linker from `[target.<host triple>]` for build scripts too, so build scripts get linked against Buildroot's glibc 2.41. That works only while the container's glibc is the same or newer (Trixie: 2.41). If it ever breaks, use an amd64 container or a wrapper linker.
- Alternative: copy the Trixie-built binary over, since glibc 2.41 matches. That depends on GStreamer 1.26 against 1.24 symbols, so it is not reproducible. Avoid it.

### 5.5 Build host: Docker Desktop on Apple Silicon
- **An arm64 Debian container works.** Buildroot's own CI image is built for `linux/arm64/v8` [27], and the internal toolchain builds natively.
- **The Bootlin external toolchains are x86_64-only** (`depends on BR2_HOSTARCH = "x86_64"`), so 2026.08's Bootlin-based Pi 4 defconfig won't configure on this host as it stands. The Arm AArch64 14.2 toolchain accepts an aarch64 host [27].
- **Host packages** [28]: which, sed, make, binutils, build-essential, diffutils, gcc/g++, bash, patch, gzip, bzip2, perl, tar, cpio, unzip, rsync, file, bc, findutils, awk, wget, plus python3, ncurses-dev, git, ca-certificates.
- Buildroot refuses to build if `PATH` or `LD_LIBRARY_PATH` contains the current directory (`.` or an empty entry), or if `PATH` contains spaces, tabs or newlines (`support/dependencies/dependencies.sh`).
- **Case sensitivity:** the kernel tree has names that differ only by case (e.g. `xt_connmark.h` and `xt_CONNMARK.h`; verified in rpi-6.12.y). **Build in a named Docker volume** (`docker volume create oneauto-br`; `-v oneauto-br:/build`), not on the default case-insensitive APFS through a bind mount. Copy only `output/images/` out. This is also much faster than virtiofs for millions of small files.
- **Build time and disk (est.):** first full build 45–90 min on an M-series Mac with Docker given ≥ 8 cores and 8 GB RAM (the internal gcc/glibc takes ~15 min, the kernel ~10 min, glib/GStreamer ~10 min). The volume needs 10–15 GB, and `dl/` ~1.5 GB. Rebuilds after a config change take minutes. Give Docker Desktop a disk of at least 60 GB.

### 5.6 Init, /dev, permissions, hardening without systemd
- **Init:**
  - Use a minimal `/etc/inittab` instead of Buildroot's default, which runs `rcS`, remounts root rw and runs swapon [27]:
    ```
    ::sysinit:/bin/mount -t proc proc /proc
    ::sysinit:/bin/mount -a                      # sysfs, devtmpfs (auto), tmpfs /tmp /run, data part (ext4)
    ::sysinit:/sbin/mdev -d                      # netlink daemon, initial scan of /sys/dev, then hotplug
    ::respawn:/usr/sbin/setpriv --nnp /usr/bin/chpst -u oneauto:oneauto /usr/bin/oneauto-run
    ::shutdown:/bin/umount -a -r
    ```
  - `respawn` gives the same behaviour as `Restart=always`.
  - `mdev -d` does its initial scan over `/sys/dev`, which covers char devices such as `bus/usb/BBB/DDD`, and then listens on netlink [30]. Buildroot's `S10mdev` also runs a coldplug `modprobe` of every modalias [27]; that is not needed with `CONFIG_MODULES=n`.
- **Permissions:**
  - devtmpfs creates `bus/usb/%03d/%03d` without a mode, i.e. root 0600 (`usb_devnode`) [21].
  - BusyBox `chpst -u` sets a **single** group (`setgroups(1, …)`) [30], so give the device nodes group `oneauto` with an `/etc/mdev.conf` (rules match `DEVNAME` paths [30]):
    ```
    dri/card[0-9]+       root:oneauto 660
    video[0-9]+          root:oneauto 660
    dma_heap/.*          root:oneauto 660
    snd/.*               root:oneauto 660
    input/event[0-9]+    root:oneauto 660
    SUBSYSTEM=^usb$;TYPE=^9/;bus/usb/[0-9]+/[0-9]+  root:root 660
    SUBSYSTEM=^usb$;bus/usb/[0-9]+/[0-9]+  root:oneauto 660
    ```
    The last two rules mirror `70-oneauto-usb.rules`. mdev stops at the first matching rule, and USB device uevents carry `TYPE=class/sub/proto` (`drivers/usb/core/driver.c`) [21], so the earlier rule keeps hubs (class 9) root-only. The `ENV=` parts match anywhere in the value (mdev.c `env_matches()` runs an unanchored `regexec`; only the device regex must match the whole name), hence the anchors: `TYPE=9/.*` would also match `239/2/1`, a class many phones report. `mdev -d`'s initial scan sets `SUBSYSTEM` but no `TYPE`, so the hub rule only applies to hotplug events; the inittab re-announces the USB devices once mdev listens (M4b Task 3).
- **Hardening equivalents:**
  - an unprivileged uid with no capabilities;
  - `setpriv --nnp`: BusyBox's setpriv supports only `--nnp`, `--inh-caps` and `--ambient-caps` [30];
  - an immutable squashfs root (stronger than `ProtectSystem=strict`);
  - the data partition mounted `nodev,nosuid,noexec`;
  - no listeners, and no network config at all in the car image;
  - `chpst -m` for a memory limit (an rlimit, weaker than `MemoryMax`).
- **What we lose:** namespaces (`PrivateTmp`, `Protect*`), `DevicePolicy`, `RestrictAddressFamilies`. Seccomp would have to be done in the app (out of scope).

### 5.7 Published Buildroot numbers
- Zero 2 W: 3.4 s to userspace [35].
- Zero W / Pi 1: 4.7–5.9 s to a shell [34].
- Pi 4 with U-Boot: 25 s [36].
- No primary source gives a Pi 4 figure for power-on to a KMS app. Our target relies on §7.3's budget.

## 6. Testing without hardware

### 6.1 QEMU `raspi4b`
- Added in QEMU 9.0.
- **Trixie has `qemu-system-arm` 1:10.0.13** (it provides `/usr/bin/qemu-system-aarch64`). Its machine list shows `raspi4b  Raspberry Pi 4B (revision 1.5)`, and the container has no `/dev/kvm` (all verified here). This is TCG only.
- **Emulated:** 4× Cortex-A72 with **2 GiB** RAM [31][32]; GIC, DMA, CPRMAN, system timer, GPIO, PL011 and mini-UART, RNG, a mailbox "Frame Buffer", **DWC2 USB2**, SDHCI plus **EMMC2**, thermal, mailbox and firmware properties, SPI, I²C [31].
- **Missing in 10.0** [31]:
  - the PCIe root port and GENET. `raspi4_modify_dtb` NOPs the `brcm,bcm2711-pcie` and `brcm,bcm2711-genet-v5` nodes [32];
  - PWM;
  - vc4 HVS/HDMI, V3D, VCHIQ/MMAL (no `/dev/video10`).
- QEMU master (11.x) adds the PCIe root complex and GENET, with only MSI/MSI-X still missing. qemu-xhci + `usb-kbd` would then become possible [31][32].
- **The VideoCore firmware never runs** (direct `-kernel` boot). So `config.txt`, overlays (vc4 stays `status = "disabled"` in the base DTB [21]) and `cmdline` handling by the firmware are untested.
- **SD images must be a power-of-two size** (`hw/sd/sd.c`) [32].

### 6.2 Command line
Based on QEMU's own `tests/functional/test_aarch64_raspi4.py` [32]. Its timeout is 480 s, against 90 s for most tests [32].
```sh
truncate -s 256M sdcard.img      # genimage output padded to a power of two
qemu-system-aarch64 -M raspi4b -nographic -no-reboot \
  -kernel Image -dtb bcm2711-rpi-4-b.dtb \
  -drive file=sdcard.img,if=sd,format=raw \
  -append "earlycon=pl011,mmio32,0xfe201000 console=ttyAMA0,115200 root=PARTUUID=0e0a0001-02 rootwait ro panic=-1"
```
- QEMU's test uses `root=/dev/mmcblk1p2`, but a real Pi 4 names the card `mmcblk0`. Set `disk-signature` in genimage and boot by `PARTUUID` in both, so the device name doesn't matter.
- `-initrd rootfs.cpio` is the alternative: QEMU's second test boots a cpio initrd to a shell this way [32].
- **The timed run is not done.** My attempt to time this boot in the container was blocked by the session's permission policy. TCG speed on Apple Silicon is therefore **unmeasured**. Plan on tens of seconds and give the test a 180 s timeout.

### 6.3 What the smoke test checks (`tools/qemu-smoke.sh`, pexpect-style like Buildroot's `support/testing/infra/emulator.py` [27])
1. The console shows `Run /sbin/init` (the kernel boots on the real bcm2711 DTB with our config fragment).
2. `oneauto started` appears within 60 s.
3. `no display connected` appears (no vc4) while the process stays alive, with no respawn loop, over 30 s.
4. No `panic`, `Oops` or `EXT4-fs error`.
5. The root is mounted `ro` (if the test opens a console in the dev build).

The test can't check G1 timing, KMS, decode, USB or audio; those stay in the hardware test plan.

### 6.4 QEMU `virt` as a second smoke test
- The Pi kernel has no virtio (no `VIRTIO*` in bcm2711_defconfig) [21], so `virt` needs its own kernel: Buildroot's `qemu_aarch64_virt_defconfig` builds mainline 6.12.27 [27].
- Run the *same* rootfs with: `qemu-system-aarch64 -M virt -cpu cortex-a72 -smp 4 -m 2G -nographic -kernel Image -append "root=/dev/vda ro console=ttyAMA0" -drive file=rootfs.squashfs,if=none,format=raw,id=hd0 -device virtio-blk-device,drive=hd0` (adapted from `board/qemu/aarch64-virt/readme.txt` [27]).
- Optional: `-device virtio-gpu-pci` exposes a DRM card with no NV12 overlay, which exercises OneAuto's layout-test failure path (R14).

## 7. Recommended plan

### 7.1 M4 (Pi OS Lite, ≤ 12 s, G6)
1. **Measure first** (checklist item): `vclog --msg`, `systemd-analyze`, `critical-chain oneauto.service`, and a camera video. That gives the baseline for every step.
2. **EEPROM:** update to the latest `default`, then set `BOOT_ORDER=0xf1`, `NET_INSTALL_ENABLED=0`, `NET_INSTALL_AT_POWER_ON=0`, `ENABLE_SELF_UPDATE=0`, `FREEZE_VERSION=1`, and `DISABLE_HDMI=1` (measure it).
3. **config.txt** (§1.4): `legacy/image/config.txt.append` gains `disable_splash=1`, `camera_auto_detect=0`, `display_auto_detect=0`, `ignore_lcd=1`, `force_eeprom_read=0`, `disable_poe_fan=1`, `dtparam=audio=off`, `kernel=`/`device_tree=`, and `dtoverlay=disable-bt` in the car profile. `auto_initramfs=0` is applied by `m4-tune.sh` after the first boot, in case first-boot steps need the initrd.
4. **cmdline:** `console=tty1 root=PARTUUID=…-02 rootfstype=ext4 ro rootwait quiet loglevel=3 logo.nologo vt.global_cursor_default=0 cloud-init=disabled` (no serial console, no `fsck.repair`).
5. **systemd:** the §3.2 list, plus the §3.4 unit (`DefaultDependencies=no`, no StateDirectory/CacheDirectory).
6. **Read-only root:** §4.2 fstab, p3 created by `m4-tune.sh` (or by the seed), journald volatile, and the deploy.sh remount.
7. **G6:** §4.6 script and 50 pulls.
8. Record everything in `docs/dev/boot-times.md`.

### 7.2 M4b (Buildroot, ≤ 6 s)
1. `tools/docker/Dockerfile.buildroot` (Debian arm64 + host packages) and the named volume.
2. A BR2_EXTERNAL `buildroot/` tree:
   - `configs/oneauto_rpi4_defconfig` (from 2025.02.20 `raspberrypi4_64`);
   - `board/oneauto/{config.txt,cmdline.txt,genimage.cfg,linux.fragment,users.txt,rootfs-overlay/}`.
3. Kernel: the Pi OS commit pin, the §2.2 fragment, `CONFIG_MODULES=n`, `CONFIG_VT=n`, squashfs LZ4.
4. `tools/build-br-app.sh`: the §5.4 cross build, then `make`.
5. `tools/qemu-smoke.sh` (§6.2–6.3), wired into `tools/ci.sh` as an optional step.
6. Hardware: `vclog --msg` + `dmesg` timestamps + the OneAuto `first frame on screen` line. Compare compressed and raw `Image`.

### 7.3 Budgets (power-on → OneAuto first display commit; **est.** unless cited)

| Stage | Phase 1 (Pi OS) | Phase 2 (Buildroot) | Basis |
|---|---|---|---|
| BootROM + EEPROM (SDRAM ~2 s) → start4 | 3.0–3.5 | 3.0–3.5 | [5][6] |
| start4: config, DTB, overlays, kernel (+ no initramfs) | 1.0–2.0 (8–10 MB gz kernel) | 0.5–1.0 (≤ 10 MB raw `Image`, 1 DTB, 1–3 overlays) | [5][35] |
| Kernel → PID 1 | 1.0–1.5 | 0.4–0.8 (built-in, no modules, quiet, no VT) | [7][37][35] |
| Init → OneAuto exec, with devices ready | 0.8–1.5 (udev loads vc4 + codec) | 0.05–0.2 (BusyBox init, mdev -d) | |
| OneAuto → first commit (modeset + first Slint frame) | 0.3–0.6 | 0.2–0.4 | |
| **Total** | **6.1–9.1 s** (gate 12 s) | **4.2–5.9 s** (gate 6 s) | |
| HDMI monitor lock (not counted, G1) | 1–2 s | 1–2 s | spec G1 |

### 7.4 Main risks
1. **The G1 splash target (≤ 3 s to OneAuto's first commit) can't be met.** The firmware reaches start4 at ~3.3–3.5 s [5][6], so the earliest realistic first commit is ~4.5 s (Buildroot) or ~6 s (Pi OS). **Owner decision:** restate the target, for example "first commit ≤ 1 s after kernel start" or "splash ≤ 5 s".
2. **The phase 2 ≤ 6 s gate has 0.1–1.8 s of margin** and depends on firmware time we can't tune. The kernel load (raw against gz, size) and `DISABLE_HDMI`/`max_framebuffers` are the remaining levers.
3. **Rust and Buildroot version skew:** LTS Rust 1.82 against MSRV 1.95 forces the external build (§5.4). Watch the same-triple linker gotcha.
4. **Kernel drift:** Buildroot LTS defaults to rpi-6.6.28 and Apr-2024 firmware, while Pi OS is on 6.18.50. Pin the Pi OS pair, or vc4/codec behaviour proven in phase 1 may differ.
5. **Buildroot GStreamer details:** `v4l2-probe` must be on (§5.3). The registry must be built on the target, at first boot onto p3.
6. **G6 at card level:** flash FTLs can corrupt data on a power cut whatever the filesystem does [24]. Choose the card or SSD for power-loss behaviour, and treat the 50-pull test as the gate.
7. **`StateDirectory`/`CacheDirectory` on an ro root** can stop OneAuto from starting (§4.4). The fix is a small unit change.
8. **QEMU's limits:** it covers boot, init and graceful degradation only. TCG speed is unmeasured here.
9. **Hidden waits:** deferred-probe and fw_devlink stalls (10 s with modules) and `NET_INSTALL_AT_POWER_ON` are silent multi-second costs. Check `dmesg` and `vclog` on each image.

## Sources
1. Raspberry Pi docs, bootloader configuration and boot flow: https://www.raspberrypi.com/documentation/computers/raspberry-pi.html#raspberry-pi-bootloader-configuration (source: https://github.com/raspberrypi/documentation/tree/develop/documentation/asciidoc/computers/raspberry-pi)
2. Raspberry Pi docs, config.txt: https://www.raspberrypi.com/documentation/computers/config_txt.html
3. Raspberry Pi docs, legacy config.txt options: https://www.raspberrypi.com/documentation/computers/legacy_config_txt.html
4. Raspberry Pi Ltd, *Optimising boot time on Raspberry Pi SBCs*, RP-010196-WP-1, Jun 2026: https://pip-assets.raspberrypi.com/categories/685-app-notes-guides-whitepapers/documents/RP-010196-WP-1-Optimising%20boot%20time%20on%20Raspberry%20Pi%20single-board%20computers.pdf
5. raspberrypi/firmware#1375 (timg236, pelwell, popcornmix, JamesH65, 2020–2022): https://github.com/raspberrypi/firmware/issues/1375
6. Pi forums, "CM4 very slow from power-on to kernel start" (timg236, 2021): https://forums.raspberrypi.com/viewtopic.php?p=1896611
7. Pi forums, "Shortening the boot time of a Raspberry Pi 4": https://forums.raspberrypi.com/viewtopic.php?t=277010
8. rpi-eeprom Pi 4 release notes: https://github.com/raspberrypi/rpi-eeprom/blob/master/firmware-2711/release-notes.md
9. rpi-eeprom default Pi 4 SD config: https://github.com/raspberrypi/rpi-eeprom/blob/master/imager/2711-config/boot-conf-sd.txt
10. pi-gen (Trixie): `stage1/00-boot-files/files/{config.txt,cmdline.txt}`, `stage1/01-sys-tweaks/files/fstab`, `stage2/*/00-packages`: https://github.com/RPi-Distro/pi-gen
11. Pi OS Lite 2026-10-06 manifest and release notes: https://downloads.raspberrypi.com/raspios_lite_arm64/images/raspios_lite_arm64-2026-10-06/2026-10-06-raspios-trixie-arm64-lite.info and https://downloads.raspberrypi.com/raspios_lite_arm64/release_notes.txt
12. raspi-config, `enable_overlayfs`/`enable_bootro`: https://github.com/RPi-Distro/raspi-config/blob/master/raspi-config
13. Debian overlayroot (cloud-initramfs-tools): https://packages.debian.org/trixie/overlayroot
14. hallard.me, "Speed up boot time on Pi Zero with Raspbian Trixie" (Aug 2026): https://hallard.me/speed-up-boot-time-on-pi-zero-with-raspbian-trixie/
15. cloud-init, Disable cloud-init: https://docs.cloud-init.io/en/latest/howto/disable_cloud_init.html
16. systemd.exec(5), implicit dependencies: https://www.freedesktop.org/software/systemd/man/latest/systemd.exec.html
17. systemd.special(7): https://www.freedesktop.org/software/systemd/man/latest/systemd.special.html
18. systemd-fsck@.service(8) and src/fsck/fsck.c (`fastboot`→skip): https://www.freedesktop.org/software/systemd/man/latest/systemd-fsck@.service.html, https://github.com/systemd/systemd/blob/main/src/fsck/fsck.c
19. Debian 13 release notes §5.1.6: https://www.debian.org/releases/trixie/release-notes/issues.en.html
20. Kernel command-line parameters: https://docs.kernel.org/admin-guide/kernel-parameters.html
21. raspberrypi/linux rpi-6.12.y / rpi-6.18.y: `arch/arm64/configs/bcm2711_defconfig`, `init/calibrate.c`, `arch/arm64/kernel/time.c`, `drivers/pci/controller/pcie-brcmstb.c`, `drivers/reset/reset-raspberrypi.c`, `drivers/base/dd.c`, `drivers/usb/core/usb.c`, `drivers/staging/vc04_services/*/Kconfig`, `arch/arm/boot/dts/broadcom/bcm2711-rpi-ds.dtsi`, `arch/arm/boot/dts/overlays/README`: https://github.com/raspberrypi/linux/tree/rpi-6.12.y
22. Raspberry Pi docs, building the kernel (`Image.gz` → `kernel8.img`): https://www.raspberrypi.com/documentation/computers/linux_kernel.html
23. ext4 admin guide: https://docs.kernel.org/admin-guide/ext4.html
24. Zheng et al., "Understanding the Robustness of SSDs under Power Fault", FAST '13: https://www.usenix.org/conference/fast13/technical-sessions/presentation/zheng
25. GStreamer, running and environment variables: https://gstreamer.freedesktop.org/documentation/gstreamer/running.html
26. gst-plugins-good 1.24 `sys/v4l2/gstv4l2.c`: https://gitlab.freedesktop.org/gstreamer/gstreamer/-/blob/1.24/subprojects/gst-plugins-good/sys/v4l2/gstv4l2.c
27. Buildroot 2025.02.x tree (`configs/raspberrypi4_64_defconfig`, `board/raspberrypi/`, `package/rpi-firmware/`, `package/gstreamer1/`, `package/busybox/{inittab,mdev.conf,S10mdev}`, `package/rust-bin/rust-bin.mk`, `toolchain/toolchain-external/*/Config.in`, `support/docker/Dockerfile`, `support/dependencies/dependencies.sh`, `board/qemu/aarch64-virt/readme.txt`, `docs/manual/release-engineering.adoc`): https://gitlab.com/buildroot.org/buildroot/-/tree/2025.02.x (also 2026.02.x, 2026.08.x)
28. Buildroot manual (system requirements, cargo-package, "Using the generated toolchain outside Buildroot"): https://buildroot.org/downloads/manual/manual.html
29. crates.io: slint 1.19.1 (`rust_version` 1.95) https://crates.io/crates/slint/1.19.1; gstreamer 0.25.0 (1.92) https://crates.io/crates/gstreamer/0.25.0
30. BusyBox `util-linux/mdev.c`, `util-linux/setpriv.c`, `runit/chpst.c`: https://github.com/mirror/busybox
31. QEMU docs, Raspberry Pi boards (master): https://www.qemu.org/docs/master/system/arm/raspi.html; v10.0.0: https://gitlab.com/qemu-project/qemu/-/blob/v10.0.0/docs/system/arm/raspi.rst
32. QEMU v10.0.0 `hw/arm/raspi4b.c`, `hw/arm/bcm2838_peripherals.c`, `hw/sd/sd.c`, `tests/functional/test_aarch64_raspi4.py`, `tests/functional/meson.build`: https://gitlab.com/qemu-project/qemu/-/tree/v10.0.0
33. Debian qemu-system-arm (trixie): https://packages.debian.org/trixie/qemu-system-arm
34. instant-pi: https://github.com/IronOxidizer/instant-pi
35. kittenlabs, "Extreme Pi Boot Optimization" (Sep 2024): https://kittenlabs.de/blog/2024/09/01/extreme-pi-boot-optimization/
36. Pi forums, "Raspberry Pi 4 Power Up / Boot Time": https://forums.raspberrypi.com/viewtopic.php?t=314355
37. singleboardbytes, "How to fast boot Raspberry Pi 4": https://singleboardbytes.com/637/how-to-fast-boot-raspberry-pi.htm
38. Buildroot LTS: https://lts.buildroot.org/
