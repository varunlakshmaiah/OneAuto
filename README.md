# OneAuto

OneAuto is an Android Auto head unit for the Raspberry Pi 4. It is two things: a Rust program that implements the
Android Auto protocol and draws its own screens, and a small Linux image built with Buildroot that boots straight
into it. It shows Android Auto from a phone over USB or Wi-Fi, takes calls, and plays local music and video.

It is an independent engineering project by its maintainer, developed and tested in a 2016 compact sedan. It is
not a certified automotive product.

## Goals

- **Seconds-fast boot.** The first picture appears about 1.3 s after the kernel starts (the Pi 4's firmware adds
  about 3.3 s before that, which software cannot change).
- **Smooth, paced video.** Phone video is decoded in hardware and shown on the display's vblank with a small,
  self-correcting queue ([ADR 0003](docs/design/adr/0003-video-pacing.md)).
- **A unit that survives the car.** Read-only root, power cuts without damage, a watchdog and safe mode, and
  over-the-air updates that fall back automatically.

## Features and status

"Works" means seen working on a Raspberry Pi 4 with the dev image. "Software only" means built and covered by unit
tests, simulators or an emulator (QEMU), not yet verified on hardware.

| Works | Software only | Planned |
|---|---|---|
| Boot to the first frame in about 1.3 s after the kernel | Drive displays against real sensors (motion sensor, GNSS, temperature) | DRM digital radio |
| Wired Android Auto inside the UI (full, split and strip layouts) | Detecting and adding hardware on the Devices page | aptX and LDAC |
| Wireless Android Auto (pairing, reconnect, cable takeover) | OBD-II, the clock module, ignition and power-latch wiring | Weather-satellite reception, hobby receivers |
| Hands-free calls (answer, dial, audio both ways) | Joining a Wi-Fi network | More themes |
| Local music (17 formats, gapless, resume) and video (H.264 and HEVC in hardware) | Reverse camera, display mode and touch calibration, steering-wheel keys | A climate screen, an enclosure design |
| Media library: artists, albums, songs, search, playlists | CAN reading, DBC, sniffer, the sensor bus, canbox | A USB Wi-Fi adapter, WPA3, 6 GHz |
| Watchdog and safe mode | Bluetooth music (A2DP, AVRCP) | |
| Over-the-air updates: install, trial, confirm, automatic fallback | Mesh messenger and SOS; offline raster maps with places and tracks | |
| | Radio: tyre sensors, FM with RDS, AM and shortwave, spectrum, emergency page | |

The car image has so far run only in the emulator; the dev image is the one verified on hardware.
`CHANGELOG.md` records what was checked in each release.

## Hardware

- A Raspberry Pi 4, a microSD card of 8 GB or more, and an HDMI display with a USB touchscreen.
- A USB audio device (a DAC for music, a USB sound card and microphone for calls).
- A 12 V to 5 V automotive converter for the car.
- Optional: an RTL-SDR Blog V4, a USB GNSS receiver, a DS3231 clock, motion and temperature sensors, a CAN HAT, an
  OBD-II adapter, a camera, and a Pico-based control knob.

The full list, with what each part connects by and what the code expects, is in
[docs/user/hardware-list.md](docs/user/hardware-list.md). Wiring: [power](docs/user/power-wiring.md),
[pins](docs/user/pi4-pin-plan.md), [sensors](docs/user/drive-sensors.md).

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
                                                              btaudio, obd, can, radio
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
[docs/design/adr/](docs/design/adr/); the protocol notes are in [docs/protocol/](docs/protocol/).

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
