# OneAuto design

Date: 27 November 2026
Status: draft, waiting for approval

OneAuto is a car head unit built from scratch. It runs a minimal Linux on a Raspberry Pi, with an Android Auto receiver written by us. This document is meant to be complete enough to plan the build from without going back to the maintainer.

## 1. Why this exists

The maintainer already has two working setups on the same Raspberry Pi 4:

- **LineageOS with the maintainer's own Android app.** Android Auto works and graphics are smooth, but booting takes far too long for a car (typically 40–70 s on a Pi 4).
- **Raspberry Pi OS with LIVI**, an open-source Rust head unit (github.com/f-io/LIVI, GPL-3.0). It boots faster, but video and graphics are visibly worse than on LineageOS.

OneAuto should give both: **LineageOS-level smoothness with a boot time measured in seconds.** It is written from scratch. LIVI and other projects are references for behaviour only.

## 2. Goals

| # | Goal | Measured by |
|---|---|---|
| G1 | **Fast cold boot.** Phase 1 (Raspberry Pi OS Lite): power on → OneAuto UI ≤ 12 s. Phase 2 (Buildroot image): ≤ 6 s. Splash out of the Pi ≤ 3 s in both. | Phone camera from power on to the UI being visible. The splash target is measured to OneAuto's **first display commit** (logged, with time since power on). The monitor's own HDMI lock time (1–2 s) varies and is recorded separately, not counted. `systemd-analyze` for the Linux part. *Builder's call:* ≤ 12 s is a pass/fail gate from M4 on. M0–M3 only record the numbers and must not regress by more than 1 s from the previous milestone. |
| G2 | **Smooth Android Auto video.** 60 fps with no visible judder. Over a 5-minute drive simulation (maps panning and scrolling), fewer than 0.5% of frames repeated or dropped. | Frame present timestamps logged by OneAuto and compared with vblank times. |
| G3 | **Sharp output.** Video and UI at the panel's native resolution with no scaler in between. On the development monitor that is 1920×1080. | Display mode read back from KMS. Visual check. |
| G4 | **Responsive touch.** Touch-to-photon latency ≤ 100 ms on wired Android Auto. | 240 fps phone-camera recording of finger and screen. |
| G5 | **Complete wired Android Auto:** video, touch, media, navigation and system audio, microphone (voice assistant), night mode, driving status, now-playing and navigation metadata. | Feature checklist against the realme GT 6 test phone. |
| G6 | **Survives power cuts.** Pulling power at any moment never corrupts the system. | 50 power pulls at random times, each followed by a clean boot. |

## 3. Non-goals for version 1

These may come later, but nothing in v1 depends on them:

- **Wireless Android Auto.** Planned as milestone M5, using a separate USB Wi-Fi adapter.
- **CarPlay.** It needs an Apple MFi authentication chip and, for a product, Apple's MFi programme.
- **Running Android apps** on the head unit.
- Instrument cluster or second-display output.
- DAB+/FM radio, GPS receiver, reverse camera.
- Over-the-air updates. The SD or SSD image is reflashed by hand in v1.
- Yocto / AGL and macOS or Android builds of the head unit itself.

## 4. Anti-goals

Any of these makes the project a failure, even if it technically works:

- Boot time slides back toward Android's. Every milestone records G1, and none may regress it (see G1).
- Judder or blur. Frames shown at the wrong time, or a non-native or non-60 Hz mode, as seen with LIVI.
- Code copied wholesale from other projects. OneAuto is written by us. OneAuto is GPLv3 (section 7.12), so reading GPL projects (LIVI, aasdk, OpenAuto) for protocol layouts and behaviour is fine, and our `.proto` files may follow their field numbers. Wire compatibility requires that anyway. The code and the protos are still typed out by us, not pasted in.
- Security holes of the kinds found in LIVI:
  - world-writable root sockets;
  - sudo rules that point at user-writable binaries;
  - unauthenticated network ports that can change settings.
- A dependency on Google Mobile Services or on any cloud service at runtime.

## 5. Constraints

- **Hardware now:** Raspberry Pi 4 Model B Rev 1.2, 4 GB, with a fan.
  - Development display: Gigabyte M27F over HDMI. 1920×1080; the EDID prefers 60 Hz and also offers 120/144 Hz. It is not a touchscreen.
  - Test phone: realme GT 6.
- **Hardware later:** the car unit stays on a **Pi 4**, with a **landscape-native, 60 Hz touchscreen** over HDMI or DSI (maintainer's decision). Size and resolution are not chosen yet, so the design must not hard-code 1920×1080. Portrait-native panels are excluded, because the Pi 4's display hardware can't rotate the video plane 90°.
- **Maintainer's existing Android app** (Kotlin/Java, the maintainer's own code) already does Android Auto on LineageOS. It is the **primary reference** for the protocol work. Its logic is ported to Rust by hand, not wrapped. The maintainer provides the path to its source at M0.
- **Pi 4 limits:**
  - No suspend-to-RAM, so every start is a cold boot.
  - The H.264 hardware decoder is the stateful `bcm2835-codec` (V4L2 M2M, `/dev/video10`).
  - The H.265 hardware decoder is the stateless `rpi-hevc-dec` (`/dev/video19`). It outputs NV12 with the Broadcom `SAND128` tiled modifier, which generic GL and Wayland paths often cannot import.
- **Overclock already proven on this board:** CPU 2.0 GHz, GPU 750 MHz, `over_voltage=6`, CPU governor kept at `performance`. Stable at 49 °C idle with no throttling. Keep it, but every milestone re-checks `vcgencmd get_throttled`.
- **Android Auto protocol:** phones expect the head unit to present a Google-signed certificate during TLS.
  - OneAuto is a personal project. It uses the **same head-unit certificate and key as the maintainer's existing app**, which come from an open-source project. They are loaded **from a file at runtime** (path set in config) and never committed to the repo.
  - A product would need Google's Android Auto partner programme. That is out of scope.
- **Development machine:** an Apple Silicon Mac. It cannot build Linux images natively, but it can cross-compile Rust for `aarch64-unknown-linux-gnu`, or the build can run on the Pi itself.

## 6. Approaches considered

| | Approach | Trade-off | Decision |
|---|---|---|---|
| **A** | Raspberry Pi OS Lite + one native Rust app that drives the display directly. Later the same app goes onto a Buildroot image. | Fastest route to Android Auto on screen: normal tools, `apt`, development on the Pi. Boot about 8–12 s at first; the Buildroot move later brings about 4–6 s. | **Chosen** |
| B | Buildroot image from day one + the same app. | Best boot from the start, but the first 1–2 weeks go on the image, and every library change means an image rebuild. | Rejected for now. It becomes phase 2 of A |
| C | Yocto / AGL + app with a Flutter UI. | Industry-aligned, but builds take hours, it needs a Linux build host, and AGL images aren't built for fast boot. | Rejected |
| — | LineageOS/AOSP + Android app | Already tried. Smooth, but the boot is too slow, which is the problem we are solving. | Rejected |
| — | Fork LIVI | Not from scratch (the maintainer's goal). It also carries LIVI's compositor, its unpaced video and the security issues found during research. | Rejected |

## 7. Design decisions

### 7.1 Process model

```
systemd
 └─ oneauto.service  (user "oneauto", not root)      ← the whole head unit in v1
      threads: usb/session · media · display/vsync · ui · audio
(M5 only) oneauto-netd.service (root, hardened)      ← BlueZ + hostapd for wireless
```

- **One process in v1.** It owns the USB link to the phone, the Android Auto session, decoding, the display and the UI. That means no IPC, no compositor and one thing to start at boot.
- **It runs as an unprivileged user** in the `video`, `render`, `input` and `audio` groups. A udev rule gives that user access to the Android phone's USB device in accessory mode.
- **No network listeners in v1.**
- **The late helpers (M6, R142 to R147):** after OneAuto's first frame (`/run/oneauto/ui-up`), root's `oneauto-modules` loads the storage, filesystem and radio modules, then turns module loading off, and starts `oneauto-storage`, which makes, adopts or mounts the card's media partition. mdev runs `oneauto-storage` for each USB drive. They mount read-only, `nodev,nosuid,noexec`, under `/run/media/`, and write their state in root's `/run/oneauto-late/`. OneAuto asks them nothing: it reads `/proc/self/mountinfo`.
- **Hardening:** the unit uses systemd sandboxing (`NoNewPrivileges`, `ProtectSystem=strict`, `PrivateTmp`, and so on).

### 7.2 Display: direct KMS, two planes, fixed 60 Hz

This section is the fix for LIVI's blur and judder.

- **Who owns the display:** OneAuto opens the DRM card with a display connected itself (vc4 is `card0` or `card1`, whichever probed first) and owns DRM master. There is no Wayland compositor and no X.
- **Mode selection:**
  - Use the connector's EDID preferred mode, or the mode set in OneAuto's config.
  - Refresh must be **exactly 60 Hz** (59.94 is acceptable).
  - Never pick the highest refresh rate.
  - The chosen mode is logged at start-up.
- **Planes (ruling R13: vc4 fixes the primary plane at zpos 0):**
  - **Bottom plane (primary on vc4):** Android Auto video, NV12. It is scaled by the display hardware (the Pi's HVS) from the stream size to the projection area.
  - **Overlay plane above it (zpos 1):** the UI, premultiplied ARGB, at the panel resolution.
  - UI pop-ups draw over the video. Where the UI is transparent (alpha 0), the video shows through.
  - *(Ruling R14: if test-only commits show the driver rejects this layout, OneAuto falls back to a black primary plane with the video on an overlay at zpos 1 and the UI on another at zpos 2, and logs which layout it uses.)*
- **Zero-copy video:**
  - Decoded frames arrive as dmabufs from the V4L2 decoder.
  - They are imported straight into DRM framebuffers with the correct format and modifier: linear NV12/YUV420 for H.264, NV12 + `SAND128` for H.265.
  - No GPU blit or CPU copy on the normal path.
- **One atomic commit per vblank.** Each commit updates the video plane and the UI plane only when that plane changed.
- **UI redraws only on change.** It renders on input, a state change or an animation; never in a free-running loop.
- **No desktop backend in v1** *(builder's call)*. The development machine is a Mac, and passing USB accessory mode through a VM is unreliable. Development happens on the Pi itself, over SSH and Ethernet.

### 7.3 Video pipeline and frame pacing

This section is the fix for LIVI's unpaced frames.

- **Decoding:** GStreamer through `gstreamer-rs`: `appsrc → h264parse → v4l2h264dec → appsink`, with dmabuf output. The appsink hands buffers to the display thread; it does not render them itself.
- **Codec:** in v1, OneAuto offers the phone **H.264 only**, which is the simplest zero-copy path on the Pi 4. H.265 (SAND128) is a later, measured experiment.
- **Pacing (ruling R9):**
  - Decoded frames go into a FIFO jitter buffer of up to **6 frames**. Playback starts once **2 frames** are buffered (≈ 33 ms latency).
  - At each vblank the next frame in pts order goes on screen. A frame whose pts gap to the next is about 2 refreshes (30 fps content) is held for 2 vblanks.
  - If the buffer runs dry, the last frame stays on screen and playback re-buffers to 2. Each such vblank is a repeat if the next frame's pts shows it was due (the stream is late), and idle if the phone sent nothing because its screen did not change. If the buffer grows past 5 (the phone's clock is faster than the display's), the oldest frame is dropped to catch up.
  - A pts that goes backwards, or jumps by more than 500 ms, flushes the buffer.
  - Repeats and drops are counted and logged once per minute. These counts are the G2 metric. Idle vblanks are logged with them, outside it.
  - *(27 Nov 2026: replaces the original 2-frame timestamp queue, which failed G2 in simulation. Rulings R8/R9 in the M1 ledger. In simulation, bursts of up to 4 frames stay under 0.02% bad. R10 adds a catch-up rule: when the buffer has held ≥ 3 frames for 2 s, one frame is dropped, so latency returns to about 33 ms after drift or underruns.)*
- **Late joining:** SPS/PPS and the latest keyframe group are cached, so a decoder restart, for example after a resolution change, shows a picture immediately.
- **Video size:** Android Auto offers fixed tiers: 800×480, 1280×720, 1920×1080 and larger. OneAuto requests the **smallest tier that covers the projection area without upscaling**, capped at 1920×1080 on the Pi 4, at **60 fps**.

### 7.4 Android Auto protocol stack (our own code)

| Crate | Responsibility |
|---|---|
| `aa-proto` | Our own `.proto` definitions, compiled with `prost`. Written from the maintainer's Kotlin/Java app first, with GPL projects (aasdk, LIVI) as a cross-check for field numbers. |
| `aa-transport` | USB: find the phone with `nusb` and switch it to accessory mode (AOAP control requests 51/52/53), then the bulk read/write loop. Wi-Fi/TCP is added in M5. |
| `aa-session` | Framing: channel, flags, length and fragmentation. Version exchange. The TLS 1.2 handshake carried inside protocol frames (`rustls`, OneAuto as client, certificate and key from a file). Service discovery. The per-channel state machine. Ping and keepalive. |
| `aa-channels` | Video, audio (media, guidance, system), microphone, input (touch, keys), sensors (night mode, driving status), media status and navigation status. Bluetooth is added with M5. |
| `oneauto` | The app: wires the session to media, display, UI and audio, plus settings and logging. |

**Testing:**
- Record real sessions from the realme GT 6 with `usbmon`/Wireshark, stored outside the repo because they contain personal data.
- Replay those recordings in unit tests for framing, TLS record splitting and channel state.
- Every parser must handle truncated or malformed frames without panicking. The phone is an untrusted input.

### 7.5 UI

- **Toolkit: Slint, under GPLv3**, which matches OneAuto's licence (7.12). Slint's royalty-free licence excludes embedded devices, so the GPLv3 option is the one that applies.
  - We draw into our own KMS primary plane through Slint's custom platform API.
  - Its GPU renderer (femtovg) or software renderer is picked by benchmark in M1.
  - Fallback if Slint can't share the two-plane KMS setup cleanly: a small UI of our own using `tiny-skia` and `cosmic-text`.
- **Screens in v1:**
  1. A splash that holds while the phone connects.
  2. A "connect your phone" screen.
  3. The full-screen Android Auto projection.
  4. A minimal settings page: display mode, Android Auto video tier and DPI, volume, and a log/diagnostics view.
- The look and any home or launcher screen beyond this are open (section 10).

### 7.6 Input

- **Touch:** evdev multi-touch (protocol B) mapped to Android Auto touch events in projection coordinates.
- **Mouse:** the development monitor isn't a touchscreen, so a mouse acts as a single-finger touch.
- **Keys and rotary:** keyboard and rotary encoder events map to Android Auto key codes. Rotary hardware is not chosen yet.

### 7.7 Audio

- **v1 uses ALSA directly**, with `dmix` for mixing, to keep boot light. Output goes to the device chosen in config: HDMI on the development monitor; a USB DAC or amplifier in the car.
- **Streams:** media, guidance and system, mixed together. Guidance and system ducks media to about 30% while they play.
- **Microphone:** a USB microphone through ALSA, streamed to the phone on the microphone channel.
- **Later:** move to PipeWire if Bluetooth calls in M5 need it, provided boot time still meets G1.

### 7.8 DPI

- The Android Auto DPI is a **fixed setting**: default 160, adjustable from 120 to 240.
- It is never derived from the monitor's physical size. LIVI's derived value (83 DPI on the 27-inch monitor) made text chunky.

### 7.8b Night mode, driving status, metadata *(builder's calls)*

- **Night mode:** a manual setting (day / night). The Pi has no clock or light sensor at boot, so there is no automatic mode in v1. A light sensor or the car's headlight wire on a GPIO pin can be added later.
- **Driving status:** reports **"driving" by default**, the safe choice: the phone restricts typing while moving. A "bench mode" setting reports "parked" for desk testing only, and it resets to off at every boot.
- **Now-playing and navigation metadata (G5):** received, parsed and shown on the diagnostics page. The phone already draws them inside the projection, so v1 has no extra status bar, which keeps the full screen for Android Auto.

### 7.9 Boot, phase 1 (Raspberry Pi OS Lite, 64-bit, Trixie)

- **Firmware** (`config.txt` and EEPROM):
  - `disable_splash=1`, `boot_delay=0`, `auto_initramfs=0`.
  - Keep the overclock.
  - EEPROM `BOOT_ORDER` tries only the boot device actually used.
- **Kernel command line:** `quiet loglevel=0 fastboot`. No `splash` or Plymouth, and no serial console.
- **systemd:**
  - Disable cloud-init after first setup.
  - Disable `NetworkManager-wait-online`, the apt timers and anything else not needed.
  - `oneauto.service` is ordered as early as its devices allow.
- **Storage:** read-only root with an overlayfs, and a small writable partition for settings and logs. A fast A2 SD card first, then a USB 3 SSD.
- **Packaging:** a native binary, not an AppImage. Runtime libraries come from the OS.
- **Measurement:** every milestone records the G1 numbers in `docs/dev/boot-times.md`.

### 7.10 Boot, phase 2 (after M4)

- A Buildroot image containing only the kernel, firmware, GStreamer (core plus the V4L2 and KMS plugins in use), ALSA, `rustls` dependencies and OneAuto. BlueZ and hostapd are added with M5.
- Same app binary, rebuilt against Buildroot's toolchain.
- Target G1 ≤ 6 s.

### 7.11 Configuration and logs

- **Settings:** one TOML file on the writable partition, read at start-up and written atomically (write to a temporary file, then rename).
- **Logs:** a ring buffer in RAM, plus a capped file on the writable partition. The diagnostics page shows the latest boot times, the current display mode, frame repeat/drop counters, temperature and throttling state.

### 7.12 Licensing and dependencies

- **OneAuto is a personal project, licensed GPL-3.0-or-later** (maintainer's decision). The code is written by us (see section 4).
- **Dependencies** must be GPLv3-compatible:
  - Rust crates: MIT/Apache.
  - GStreamer: LGPL.
  - Slint: GPLv3.
- **The head-unit certificate is not part of the source and is never distributed** with OneAuto.

## 8. Milestones

Each milestone ends with its checks passing on the Pi 4.

| # | Milestone | Done when |
|---|---|---|
| M0 | Workspace, Pi OS Lite image, `oneauto.service` skeleton, USB phone detection and accessory-mode switch, raw frame logging. A boot time baseline is recorded. **Feasibility check:** confirm the realme GT 6 offers 1080p at 60 fps over H.264 (from its service-discovery reply, once TLS works, or from LIVI's logs). | The realme GT 6 switches to accessory mode, frames are logged, the baseline is in `docs/dev/boot-times.md`, and 1080p60 H.264 is confirmed, or G2/G3 are adjusted. |
| M1 | Version exchange, TLS, service discovery, video channel, H.264 decode, two-plane KMS display with frame pacing, splash screen. | Android Auto video on screen at native 1080p60. G2 and G3 met. Slint renderer choice made. |
| M2 | Touch and mouse input, media, guidance and system audio with ducking, microphone. | Maps, music and voice assistant usable. G4 met: measured as mouse click to photon until a touch panel is available, then re-measured with touch. |
| M3 | Sensors (night mode, driving status), now-playing and navigation metadata, settings page, diagnostics page. | G5 checklist complete. |
| M4 | Boot tuning, read-only root, power-cut test. | G1 phase 1 (≤ 12 s) and G6 met. |
| M4b | Buildroot image. | G1 phase 2 (≤ 6 s). |
| M5 | Wireless Android Auto: `oneauto-netd` (BlueZ RFCOMM + hands-free profile, hostapd 5 GHz 80 MHz on a separate USB Wi-Fi adapter, dnsmasq). | Wireless session as smooth as wired (G2), and the Pi stays reachable over its built-in Wi-Fi or Ethernet. |
| M6 | Local media (plan the m6-media plan, rulings R140–R164 in docs/design/adr/): music from the card's own `ONEAUTO` exFAT partition and USB drives (0.8.0), then video, the library and sandboxed decoding. | Every audio format of the maintainer's matrix plays; the USB DAC is bit-perfect at the file's rate with no phone; one music source at a time against Android Auto; resume after a power cut; G1 unchanged (hardware items M6-1 to M6-15). |

## 9. Left to the builder

- Crate and module layout inside the workspace, beyond the names in 7.4.
- Exact library versions. Use current stable versions.
- Cross-compiling from the Mac versus building on the Pi.
- The Slint renderer choice: GPU or software, chosen by benchmark in M1.
- Internal threading and channel types, logging format, test harness details.
- The UI's visual details within the screens listed in 7.5, until the maintainer's answers in section 10 settle the look.

## 10. Decisions and open items

**Decided by the maintainer (27 Nov 2026):**
- Personal/hobby project, licensed GPLv3. Slint is the UI toolkit.
- The head-unit certificate is the same one the maintainer's app uses, from an open-source project. It is loaded from a file.
- The maintainer's Kotlin/Java app is the primary protocol reference, ported by hand.
- The car unit is a Pi 4 with a landscape 60 Hz touchscreen.

**Builder's calls** (owner can override): see the items marked *builder's call* in G1, 7.2 and 7.8b, plus the M0 feasibility check and the M2 mouse-based touch measurement.

**Still open; they don't block M0–M2:**
- The exact car screen model and resolution (needed by M2 for touch).
- Whether v1 gets its own home screen beyond projection (needed by M3).
- Car integration, needed by M4: ignition (ACC) sensing with delayed shutdown, and the audio output in the car.
