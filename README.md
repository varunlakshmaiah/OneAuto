<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/images/oneauto-logo-dark.svg">
    <img src="docs/images/oneauto-logo.svg" alt="OneAuto" width="438">
  </picture>
</p>

<p align="center"><b>A fast-booting custom Linux head unit for car enthusiasts, built from scratch on the Linux kernel.</b></p>

<p align="center">
  <a href="https://github.com/varunlakshmaiah/OneAuto/actions/workflows/ci.yml?query=branch%3Amain"><img src="https://img.shields.io/github/actions/workflow/status/varunlakshmaiah/OneAuto/ci.yml?branch=main&label=CI" alt="CI"></a>
  <a href="https://github.com/varunlakshmaiah/OneAuto/releases/latest"><img src="https://img.shields.io/github/v/release/varunlakshmaiah/OneAuto?include_prereleases&sort=semver" alt="Latest release"></a>
  <a href="COPYING"><img src="https://img.shields.io/badge/licence-GPL--3.0-blue" alt="Licence: GPL-3.0"></a>
  <img src="https://img.shields.io/badge/platform-Raspberry%20Pi%204-c51a4a?logo=raspberrypi&logoColor=white" alt="Platform: Raspberry Pi 4">
  <img src="https://img.shields.io/badge/Rust-stable-dea584?logo=rust&logoColor=white" alt="Rust">
  <img src="https://img.shields.io/badge/Buildroot-Linux-2b6cb0" alt="Buildroot">
  <a href="https://github.com/varunlakshmaiah/OneAuto/releases"><img src="https://img.shields.io/github/downloads/varunlakshmaiah/OneAuto/total?label=downloads" alt="Downloads"></a>
</p>

![OneAuto's Home screen at 1920 × 1080 in the Main layout with the Glacier colours: the next turn from Android Auto, the phone's music with its cover, the phone and the car](docs/images/home.png)

**1.3 s to first frame · paced 60 Hz projection · A/B OTA · CAN, OBD-II, SDR radio, mesh, offline maps**

OneAuto turns a Raspberry Pi 4 into a car head unit that shows its first picture about **1.3 seconds** after the
kernel starts. It is two things, both written for this project: a Rust application that implements the Android Auto
protocol and draws its own interface, and a minimal Linux image, built with Buildroot from the kernel up, that boots
straight into it. There is no Android, no desktop distribution and no vendor firmware layer underneath, so every part
of the system is open, understood and changeable.

It shows Android Auto from a phone over USB or Wi-Fi, takes calls, plays local music and video, and reads the car
itself: CAN bus, OBD-II, sensors, tyre pressures and radio through an SDR.

It is an independent engineering project by its maintainer, developed and tested in a 2016 compact sedan. It is
not a certified automotive product.

## Themes

A theme is a **layout** (the core) and a **colour scheme**, picked in Settings › Display & Home › Theme. The five cores
change the layout, the way around, the shapes and the type:

<table>
  <tr>
    <td width="50%"><a href="docs/images/home.png"><img src="docs/images/home.png" alt="Home in the Main core, Glacier colours"></a><br><sub><b>Main</b>: rounded cards and a side rail (Glacier colours)</sub></td>
    <td width="50%"><a href="docs/images/core-race.png"><img src="docs/images/core-race.png" alt="Home in the Race core, Race colours"></a><br><sub><b>Race</b>: cut corners, condensed type, mono labels (Race colours)</sub></td>
  </tr>
  <tr>
    <td><a href="docs/images/core-cockpit.png"><img src="docs/images/core-cockpit.png" alt="Home in the Cockpit core, Glacier colours"></a><br><sub><b>Cockpit</b>: round dials and a floating dock of round keys (Glacier colours)</sub></td>
    <td><a href="docs/images/core-editorial.png"><img src="docs/images/core-editorial.png" alt="Home in the Editorial core, Amber colours"></a><br><sub><b>Editorial</b>: no cards, large type on thin lines, text tabs on top (Amber colours)</sub></td>
  </tr>
  <tr>
    <td><a href="docs/images/core-mosaic.png"><img src="docs/images/core-mosaic.png" alt="Home in the Mosaic core, Ember colours"></a><br><sub><b>Mosaic</b>: square tiles edge to edge, a column of tiles to navigate (Ember colours)</sub></td>
    <td><sub>Twelve colour schemes (Amber, Race, Glacier, Volt, Rosso, Ember, Aurora, Synthwave, Stealth, Heritage,
    Ultraviolet and the light Daylight for strong sun) apply to every core, so any layout can take any colours.</sub></td>
  </tr>
</table>

## Settings

Settings opens on seven tiles (Display & Home, Sound, Phone & Android Auto, Connections, Vehicle, Power, System), each
showing its current state, with quick toggles above them. A tile opens its group: the sections on the left, one
section's controls on the right, never more than two levels deep. Every control says what it does: sliders with − and
+, switches and segmented choices. A choice with many options opens a sheet that lists them all, and anything that
needs attention (pairing, power, an update) asks in a confirm sheet first. The touchscreen, a knob or the steering
keys all work.

<table>
  <tr>
    <td width="50%"><a href="docs/images/settings-home.png"><img src="docs/images/settings-home.png" alt="Settings home with seven tiles and quick toggles"></a><br><sub>The tiles, each with its state, and the quick toggles</sub></td>
    <td width="50%"><a href="docs/images/settings-display.png"><img src="docs/images/settings-display.png" alt="Display and Home: night mode and brightness sliders"></a><br><sub>A group: its sections on the left, the sliders and a segmented choice on the right</sub></td>
  </tr>
  <tr>
    <td><a href="docs/images/settings-theme.png"><img src="docs/images/settings-theme.png" alt="The theme picker: five layouts and twelve colour schemes"></a><br><sub>The theme picker: five layouts, twelve colour schemes</sub></td>
    <td><a href="docs/images/settings-sheet.png"><img src="docs/images/settings-sheet.png" alt="A choice sheet for Android Auto video quality"></a><br><sub>A choice opens a sheet (Android Auto video)</sub></td>
  </tr>
  <tr>
    <td><a href="docs/images/settings-power.png"><img src="docs/images/settings-power.png" alt="Power with the confirm sheet"></a><br><sub>Power, with its confirm sheet</sub></td>
    <td><a href="docs/images/update.png"><img src="docs/images/update.png" alt="Software update downloading"></a><br><sub>Software update: check, download, verify, install, restart</sub></td>
  </tr>
</table>

## Screenshots

**Drive and vehicle**

<table>
  <tr>
    <td width="33%"><a href="docs/images/drive-touring.png"><img src="docs/images/drive-touring.png" alt="Drive, Touring view"></a><br><sub>Touring: speed, gear, tyres, coolant and the next turn</sub></td>
    <td width="33%"><a href="docs/images/drive-track-day.png"><img src="docs/images/drive-track-day.png" alt="Drive, Track day view"></a><br><sub>Track day: lap timing on a GNSS line, g-forces</sub></td>
    <td width="33%"><a href="docs/images/drive-main.png"><img src="docs/images/drive-main.png" alt="Drive, Main view"></a><br><sub>Main: shift lights, boost, temperatures, economy</sub></td>
  </tr>
  <tr>
    <td><a href="docs/images/drive-engine.png"><img src="docs/images/drive-engine.png" alt="Drive, Engine view"></a><br><sub>Engine: boost, fuel rate, load, pedal and battery</sub></td>
    <td><a href="docs/images/camera.png"><img src="docs/images/camera.png" alt="Reverse camera with guide lines"></a><br><sub>Reverse camera guide lines (a test frame behind them)</sub></td>
    <td><a href="docs/images/race-drive-main.png"><img src="docs/images/race-drive-main.png" alt="Drive, Main view in the Race core"></a><br><sub>Drive's Main view in the Race core</sub></td>
  </tr>
</table>

**Media**

<table>
  <tr>
    <td width="50%"><a href="docs/images/now-playing.png"><img src="docs/images/now-playing.png" alt="Now Playing"></a><br><sub>Now Playing: local FLAC, bit-perfect to a USB DAC</sub></td>
    <td width="50%"><a href="docs/images/library.png"><img src="docs/images/library.png" alt="Music library, Albums"></a><br><sub>The library: albums with their covers, search, playlists</sub></td>
  </tr>
  <tr>
    <td><a href="docs/images/equaliser.png"><img src="docs/images/equaliser.png" alt="Ten-band equaliser"></a><br><sub>Ten-band equaliser and presets in the built-in DSP</sub></td>
    <td><a href="docs/images/split.png"><img src="docs/images/split.png" alt="Android Auto split layout"></a><br><sub>Split layout: Android Auto's picture on the left (a test pattern here)</sub></td>
  </tr>
</table>

**Radio and off-grid**

<table>
  <tr>
    <td width="33%"><a href="docs/images/radio-fm.png"><img src="docs/images/radio-fm.png" alt="FM radio with RDS"></a><br><sub>FM with RDS through an RTL-SDR</sub></td>
    <td width="33%"><a href="docs/images/radio-spectrum.png"><img src="docs/images/radio-spectrum.png" alt="Spectrum and waterfall"></a><br><sub>Spectrum and waterfall</sub></td>
    <td width="33%"><a href="docs/images/emergency.png"><img src="docs/images/emergency.png" alt="Emergency receiving page"></a><br><sub>Emergency page: receive-only channels by group</sub></td>
  </tr>
  <tr>
    <td colspan="2"><a href="docs/images/map.png"><img src="docs/images/map.png" alt="Offline map with track, places and layers"></a><br><sub>Offline map: the drive's track, places, aircraft, vessels and mesh nodes</sub></td>
    <td><a href="docs/images/messages.png"><img src="docs/images/messages.png" alt="Mesh messages"></a><br><sub>Mesh messenger with SOS</sub></td>
  </tr>
</table>

**System**

<table>
  <tr>
    <td width="50%"><a href="docs/images/diagnostics.png"><img src="docs/images/diagnostics.png" alt="Diagnostics"></a><br><sub>Diagnostics: boot times, video pacing, temperature, the log</sub></td>
    <td width="50%"></td>
  </tr>
</table>

<sub>Rendered from the real UI code with the software renderer the Pi uses; sample data shown. The map's grid is a
synthetic test map, not map data. `tools/ui-preview.sh` renders every screen on a Mac or Linux machine with
Docker.</sub>

## Goals

- **Seconds-fast boot.** The first picture appears about 1.3 s after the kernel starts (the Pi 4's firmware adds
  about 3.3 s before that, which software cannot change).
- **Smooth, paced video.** Phone video is decoded in hardware and shown on the display's vblank with a small,
  self-correcting queue ([ADR 0003](docs/design/adr/0003-video-pacing.md)).
- **A unit that survives the car.** Read-only root, power cuts without damage, a watchdog and safe mode, and
  over-the-air updates that fall back automatically.

## Why OneAuto

| | |
|---|---|
| **Boots in seconds, from cold** | First frame about 1.3 s after the kernel starts; no sleep mode or standby battery drain needed to feel instant |
| **Smooth projection** | Hardware H.264/HEVC decoding presented on the display's vblank with a self-correcting queue: no judder, no tearing |
| **Built to survive a car** | Read-only root file system, power cuts without damage, a hardware watchdog and a safe mode |
| **Safe updates** | Signed A/B over-the-air updates: the new version runs on trial and falls back automatically if it fails |
| **Defence in depth** | Risky parsers (maps, Bluetooth audio, network, CAN, radio) run as separate restricted processes with their own users, seccomp filters and resource limits; the CAN bus is listen-only unless explicitly allowed |
| **Your car's data, on screen** | CAN with DBC files, OBD-II, GNSS, motion and temperature sensors, tyre pressures, a reverse camera, steering-wheel keys |
| **Radio and off-grid** | FM with RDS, AM and shortwave through one RTL-SDR, an emergency page, a mesh messenger with SOS, offline maps |
| **Open and private** | GPL-3.0, no account, no telemetry, no cloud; published security reviews; every line can be read and changed |

## How it compares

A general comparison with the two usual alternatives. Factory and aftermarket units vary widely between models;
the middle columns describe what is typical, not any specific product.

| | Typical factory (OEM) head unit | Typical aftermarket Android head unit | OneAuto |
|---|---|---|---|
| Cold boot to usable screen | Often 10–30 s for the full system (a reverse camera may come up sooner) | Often 20–40 s from cold; many hide it with a sleep mode that draws standby power | About 1.3 s to the first frame after the kernel (plus about 3.3 s of Pi firmware) |
| Android Auto video | Usually smooth, tuned to one screen | Varies; often unpaced or scaled, so soft or juddery | Hardware decode, paced to vblank, at the panel's native mode |
| Software updates | Dealer or occasional OTA; ends when the model is dropped | Rare; often stuck on an old Android release | Signed A/B OTA with automatic fallback; source available forever |
| Operating system | Closed (QNX, Linux or Android Automotive) | A full Android build, often with vendor apps | Minimal Buildroot Linux: kernel, BusyBox, the app; read-only root |
| Security model | Closed, varies | Often outdated Android patches, preinstalled apps | Restricted helper processes, seccomp, listen-only CAN by default, published reviews |
| Vehicle data | Deep, but only what the maker exposes | Usually limited to a CAN adapter ("canbox") | CAN with DBC files, OBD-II, sniffer, own sensor bus, canbox |
| Radio | AM/FM, sometimes DAB | AM/FM tuner chip | FM with RDS, AM, shortwave, spectrum view and tyre sensors through one SDR |
| Customisation | None | Launchers and apps | All of it: the source is open (GPL-3.0) |
| Privacy | Often connected, with data collection | Vendor apps and services | No account, no telemetry, nothing leaves the car unless you ask |
| Polish and certification | Fully integrated, certified, warranted | Plug-and-play harnesses | A DIY project: you fit it, wire it and take responsibility for it |
| Typical cost | Part of the car | Low to moderate | A Raspberry Pi 4, a display and parts you choose |

**Trade-offs, honestly:** OneAuto is not certified, has no climate-control integration, depends on the publicly
available Desktop Head Unit certificate (see the disclaimer), and fitting it takes wiring and some Linux comfort.
Many of its car features are tested in software and simulators and await verification on more hardware.

## Features and status

"Works" means seen working on a Raspberry Pi 4 with the dev image. "Software only" means built and covered by unit
tests, simulators or an emulator (QEMU), not yet verified on hardware.

| Works | Software only | Planned |
|---|---|---|
| Boot to the first frame in about 1.3 s after the kernel | Drive displays against real sensors (motion sensor, GNSS, temperature) | DRM digital radio |
| Wired Android Auto inside the UI (full, split and strip layouts) | Detecting and adding hardware on the Devices page | aptX and LDAC |
| Wireless Android Auto (pairing, reconnect, cable takeover) | OBD-II, the clock module, ignition and power-latch wiring | Weather-satellite reception, hobby receivers |
| Hands-free calls (answer, dial, audio both ways) | Joining a Wi-Fi network | |
| Local music (17 formats, gapless, resume) and video (H.264 and HEVC in hardware) | Reverse camera, display mode and touch calibration, steering-wheel keys | A climate screen, an enclosure design |
| Media library: artists, albums, songs, search, playlists | CAN reading, DBC, sniffer, the sensor bus, canbox | A USB Wi-Fi adapter, WPA3, 6 GHz |
| Watchdog and safe mode | Bluetooth music (A2DP, AVRCP) | |
| Over-the-air updates: install, trial, confirm, automatic fallback | Mesh messenger and SOS; offline raster maps with places and tracks | |
| | Radio: tyre sensors, FM with RDS, AM and shortwave, spectrum, emergency page | |

The car image has so far run only in the emulator; the dev image is the one verified on hardware.
`CHANGELOG.md` records what was checked in each release.

## Roadmap

Planned work, roughly in order. Nothing here is built yet unless marked; contributions are welcome
(see [CONTRIBUTING.md](CONTRIBUTING.md)).

**Next**
- [ ] Dashcam and CSI camera: recording, retention and incident protection are software complete and simulated, untested on hardware; the Dashcam page (Apps), Settings rows, status-bar dot and incident strip are built and rendered in all five cores (docs/user/dashcam.md)
- [ ] Download updates to the large media partition instead of the 128 MB data partition (decided against for now: a read-write window on exFAT is unsafe, see [update-staging](docs/dev/update-staging.md); today's 52 MB bundle fits; revisit with a larger data partition at the next layout change)
- [ ] ADS-B and AIS decoders in the image, so aircraft and ships appear on the map (the radio modes and map layers exist) (0.19.0: DRM30, APRS, radiosondes and satellite passes are software complete and simulated; ADS-B and AIS are not)
- [ ] Track Day: 0–100 km/h and quarter-mile timers, stored tracks and a results log (the lap timer exists)
- [ ] Decode local AAC and opt-in mSBC calls in a restricted process, like Bluetooth music
- [x] UI polish: draggable sliders (0.19.0: the drive alert sliders now drag, the others already did; Loudness stays a stepper) and the next turn beside Android Auto in Editorial and Mosaic (already worked; renders added for all five cores)

**Navigation and maps**
- [x] Offline turn-by-turn navigation: place search, routing, spoken directions, rerouting (0.18.0: software-complete, tested on the simulator only, not yet on real roads)
- [x] Several stops (up to five), speed-limit sign with an optional spoken alert, names on the map, and a Navigate key on Home (0.19.0: simulator and unit tests only)
- [x] Vehicle parts: a Bluetooth OBD-II adapter (scan, pair, remember), BLE tyre sensors, a Climate page, a second knob, an LED ring and a fan (0.19.0: software complete, simulated; untested on hardware; BLE scanning is active, not passive)
- [x] Routes across neighbouring map packs, and a pack check that does not hold up routing (0.19.0: packs built with `--margin` overlap and a route joins them; tested on synthetic grids only)
- [x] Vector map tiles (0.18.0: drawn from vector PMTiles, day and night; not yet seen on a Pi)
- [x] Kannada, Hindi, Tamil, Telugu (and Bengali) for what a driver sees and hears: shaped map labels and user data (place, track and Wi-Fi names) in those scripts, and spoken directions in Hindi, Kannada, Tamil and Telugu (0.19.0: software complete and rendered in tests, simulated; untested on hardware, prompts want a native speaker's review; the screen's own text stays English)

**Radio**
- [~] DRM digital radio decoder (0.19.0: Dream's console build packaged and run as the radio's helper; builds and runs in a container, no DRM signal was available to test decoding; not on a Pi)
- [~] Hobby decoding (0.19.0, software complete, simulated, untested on hardware): APRS and RS41 radiosonde decoders in the radio process, offline satellite passes (SGP4); the Hobby page (Radio > Tools > Hobby: APRS, sondes, passes with a sky plot, DRM), Settings rows and the APRS and sonde map layers are in; lightning is not done (see docs/user/radio-hobby.md)
- [ ] Amateur transceiver support, for licensed operators

**Car and controls**
- [ ] Climate screen driven by CAN signals, for cars that expose them (0.19.0: software complete, simulated; untested on hardware)
- [ ] Second knob, context-aware knob mapping and RGB rings (0.19.0: software complete, simulated; untested on hardware)
- [ ] Pairing a Bluetooth OBD-II adapter (USB adapters work today) (0.19.0: software complete, simulated; untested on hardware)
- [ ] A printable enclosure and mounting design

**Media and calls**
- [ ] Styled subtitles (0.19.0: ASS/SSA basic subset, tested with hostile files and renders) and more software video codecs (VP9, MPEG-2 and MPEG-4 are already in; AV1 via dav1d not added: needs a new package and plugin that could not be verified without a build)
- [ ] Call audio: echo cancellation and noise suppression are in (0.16, synthetic signals only); microphone auto-EQ is software complete in 0.19.0, simulated and untested on a real microphone (measurement, design, the `call_mic_eq` setting applied in calls, and Settings > Sound > Phone calls > Calibrate microphone), see [call audio](docs/user/call-audio.md)

**Boot and platform**
- [ ] Reach 6 s from power-on (now about 7.8 s): smaller kernel, then bootloader settings (plan in `docs/design/boot-6s.md`; opt-in fast kernel and fast-boot profile coded, not built or timed on a Pi; software alone reaches about 7.0 to 7.5 s)
- [ ] Wake on ignition
- [ ] A desktop UI simulator for trying screens without a Pi (partial in 0.19.0: `tools/sim.sh` renders every screen to PNGs in Docker, see [simulator](docs/user/simulator.md); no live window)

**Using more of the Raspberry Pi 4** ([full table and plan](docs/dev/pi4-capabilities.md))
- [ ] Monitor brightness and power over HDMI DDC/CI and CEC, so night mode dims HDMI screens
- [ ] Bluetooth LE tyre sensors and BLE OBD-II adapters (0.19.0: software complete, simulated; untested on hardware)
- [ ] Dashcam on the hardware H.264 encoder, with incident saves from the motion sensor (0.19.0: software complete, simulated; untested on hardware)
- [ ] CSI camera (libcamera) for reverse and dash views (0.19.0: software complete, simulated; untested on hardware)
- [ ] GPU-rendered UI and GPU vector maps (V3D), after measuring the boot-time cost (`[perf] renderer` setting and an opt-in Mesa image option exist; the renderer itself needs a Pi, see `docs/design/boot-6s.md`)
- [ ] Core isolation for video and audio pacing; temperature-driven fan; power button (0.19.0: software complete, simulated; untested on hardware)
- [ ] USB SSD boot; USB mass-storage mode for copying maps and music from a laptop (software complete, simulated with fakes; untested on hardware), hardware boot options page, I2S board output, second HDMI screen (software complete, headless renders; untested on hardware); main-screen rotation not offered
- [ ] Second screen on HDMI 1; I2S DAC or amplifier HATs; DSI touchscreens

**Hardware verification:** many features are built and tested only in software and simulators (radio and tyre
sensors, CAN and canbox, reverse camera, ignition and power wiring, sensors, OBD-II, mesh, knob, the car image).
Reports from real hardware are especially welcome.

**Not planned:** native CarPlay, an on-device voice assistant, SMS read-aloud, 360° camera views, Pi 5 support, and
decoding private radio traffic (phone, pager, trunked or encrypted systems).

## Compatible hardware

**Required:** a Raspberry Pi 4, a microSD card (8 GB+), an HDMI display with USB touch, a USB audio output (DAC or
sound card) and a 5 V supply (a 12 V → 5 V automotive converter in the car). That alone runs wired and wireless
Android Auto, local media, Bluetooth music and over-the-air updates.

**Add hardware to unlock more:**

| Add this | Unlocks | Connects |
|---|---|---|
| USB sound card + microphone | Hands-free calls, voice assistant | USB |
| Reverse camera + USB capture stick | Reverse view with guide lines | USB |
| Opto-isolator board + relay | Ignition-aware clean shutdown, auto-reverse, night mode, amplifier switch-on | GPIO 17, 16, 20 in; 27, 22 out |
| USB OBD-II adapter (ELM327) | Engine data, fault codes, fuel estimate, gear | USB |
| MPU-6050 · USB GNSS · DS18B20 · DS3231 · ADS1115 | G-force and Track day, true speed and lap timer, temperatures, offline clock, analogue senders | I2C, 1-Wire, USB |
| RTL-SDR (Blog V3/V4/V4L) | FM with RDS, AM, shortwave, spectrum, tyre pressures, Emergency page, aircraft and ships | USB |
| Meshtastic LoRa board | Off-grid messages, positions, SOS | USB |
| Canbox (Raise or HiWorld) | Steering-wheel keys, doors, reverse from the car | UART or USB serial |
| CAN HAT (MCP2515, 2-channel) | Listen-only car CAN data with DBC files, a private sensor bus | SPI |
| Raspberry Pi Pico knob | Rotary control and hard keys | USB |

Fit it in stages and add each part from **Settings › Vehicle › Devices › Detect hardware**; detection only reads,
nothing is sent to the car. The **[hardware guide](docs/user/hardware-guide.md)** has the full unlock map, the pin
map and the step-by-step integration; exact part choices are in [hardware-list.md](docs/user/hardware-list.md), and
wiring in [power](docs/user/power-wiring.md), [pins](docs/user/pi4-pin-plan.md) and
[sensors](docs/user/drive-sensors.md).

## Quick start

1. Download a release image (`oneauto-<version>-rpi4-dev.img.xz`) from
   [Releases](https://github.com/varunlakshmaiah/OneAuto/releases), or build one (below).
2. Check it: `shasum -a 256 -c oneauto-<version>-rpi4-dev.img.xz.sha256`.
3. Write it with Raspberry Pi Imager (OS: *Use custom*; no OS customisation).
4. Connect the display to `HDMI0`, power on. The first boot reboots once by itself (a one-time bootloader update),
   then shows the splash and Home.
5. Plug in a phone with Android Auto, or pair it over Bluetooth for wireless Android Auto.

Details: [docs/user/install.md](docs/user/install.md), [docs/dev/build-and-flash.md](docs/dev/build-and-flash.md)
and, before using it in a car, [docs/user/first-run-checklist.md](docs/user/first-run-checklist.md). The
[user guide](docs/user/user-guide.md) covers every screen.

## Architecture

```
phone ──USB/Wi-Fi──> aa-transport ─> aa-session (TLS) ─> aa-channels ─┬─> video: GStreamer V4L2 decoder ─> KMS planes
                     aa-wireless (Bluetooth, hotspot)                  ├─> audio: in-process mixer ─> ALSA
                                                                       └─> input, sensors, navigation, media status
oneauto (Slint UI on KMS, settings, media, power, vehicle) ── restricted helpers: storage, maps, net, update,
                                                              btaudio, mediad, obd, can, radio
Buildroot image: BusyBox init, read-only root, data partition, A/B slots for updates
```

- `crates/aa-*`: the Android Auto protocol (protobuf messages, USB and TCP transport, TLS session, channels,
  wireless start-up).
- `crates/oneauto`: the program (UI, display, media, power, vehicle, settings).
- `crates/oneauto-*`: features and restricted helper processes.
- `buildroot/`: the Buildroot external tree (defconfig, kernel fragments, root overlay).
- `tools/`: build, test and bench scripts. `hardware/`: firmware for the optional knob and sensor nodes.
  `legacy/`: the older Raspberry Pi OS path.

Design documents are in [docs/design/](docs/design/) with the decision records in
[docs/design/adr/](docs/design/adr/); the protocol notes are in [docs/protocol/](docs/protocol/). The approved design
mockups for the themes and Settings are static pages in [docs/design/mockups/](docs/design/mockups/)
(`tools/export-mockups.js` regenerates them).

## Building and testing

Everything runs in Docker, so a Linux or macOS machine needs only Docker and git.

```sh
tools/ci.sh            # the Rust workspace's tests and clippy, in a Debian Trixie container
tools/ci-shell.sh      # the shell test suites and shellcheck
tools/br.sh fetch      # once: Buildroot sources into a Docker volume
tools/br.sh build dev  # the dev image (tools/br.sh build for the car image)
tools/br.sh release dev   # dist/: .img.xz, .sha256 and the .legal-info.tar (GPL corresponding source)
```

An image build needs a head-unit certificate pair in the git-ignored `secrets/` directory; `ONEAUTO_NO_CERT=1`
builds without it. See [docs/dev/build-and-flash.md](docs/dev/build-and-flash.md),
[docs/dev/buildroot.md](docs/dev/buildroot.md) and [docs/dev/releasing.md](docs/dev/releasing.md).

## Disclaimer and trademarks

- OneAuto is not affiliated with, sponsored by or endorsed by Google. **Android Auto is a trademark of Google LLC.**
  Other names are trademarks of their owners and are used only to describe compatibility.
- The Android Auto protocol is implemented independently for interoperability, from public open-source
  implementations and observation of traffic between the maintainer's own devices. No Google SDK, code or
  confidential material is used.
- To be accepted by a phone, a head unit presents a certificate. Images use the publicly available Desktop Head Unit
  certificate pair, which this repository does not contain. Google may stop accepting it at any time, and OneAuto
  would then stop working with phones until a replacement is found. That pair is public, so it is not a security
  boundary.
- Fitting and using OneAuto in a vehicle is at your own risk. It is not a certified product, and wiring mistakes can
  damage a car's electrical system. **Never interact with the unit while driving**; follow your local laws.
- The software is provided without warranty, as stated in the GNU General Public License.

## Contributing and security

See [CONTRIBUTING.md](CONTRIBUTING.md) and the [Code of Conduct](CODE_OF_CONDUCT.md). Report vulnerabilities
privately as described in [SECURITY.md](SECURITY.md); past reviews are in [docs/security/](docs/security/).

## Licence

OneAuto is free software under the GNU General Public License, version 3 or later ([COPYING](COPYING)).
Bundled fonts are under the SIL Open Font License; see [NOTICE](NOTICE).

## Acknowledgements

- **LIVI** by Lasse Heitgres ([f-io/LIVI](https://github.com/f-io/LIVI), GPL-3.0-or-later): a reference for
  Android Auto protocol behaviour and a source of protocol test vectors.
  *Based on LIVI by Lasse Heitgres (https://github.com/f-io/LIVI).*
- **aasdk** ([opencardev/aasdk](https://github.com/opencardev/aasdk), originally by f1x.studio, GPL-3.0): a reference
  for protocol behaviour and message layouts.
- The Linux kernel, Buildroot, GStreamer, FFmpeg, BlueZ, Slint and the many Rust crates OneAuto builds on.
- The Chakra Petch, Barlow Condensed and Share Tech Mono fonts.
