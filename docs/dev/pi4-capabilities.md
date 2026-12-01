# Raspberry Pi 4 capabilities: what OneAuto uses, and what it could

Checked against the code on `main` (0.12.2 and the core-theme UI). **Used** means wired into the app or image and
tested; **partly** means present but not exploited; **unused** means not in the image or code.

## 1. Capability table

| Area | Pi 4 capability | Status | How OneAuto uses it today / the gap |
|---|---|---|---|
| Video | H.264 hardware decode (1080p60, V4L2 stateful) | **Used** | Android Auto video and local video (`v4l2h264dec` in GStreamer) |
| Video | HEVC hardware decode (up to 4K60, stateless) | **Used** | Local HEVC video |
| Video | H.264 hardware **encode** (1080p30) | Unused | No recording or streaming path |
| Video | MJPEG / JPEG hardware decode | Unused | Not exposed in the mainline kernel; USB camera MJPEG decodes in software |
| Display | HVS composition: planes, hardware scaling | **Used** | Video plane plus UI plane, vblank-paced presentation |
| Display | HDMI 0 | **Used** | Main screen at its native 60 Hz mode |
| Display | HDMI 1 | Partly | Only as an audio-output fallback; no second screen |
| Display | HDMI **CEC** | Unused | Not in the kernel config or the app |
| Display | HDMI **DDC/CI** (monitor brightness and power) | Partly | DDC reads EDID only; brightness on HDMI monitors isn't controlled |
| Display | DSI display port | Unused | No DSI panel support in the image |
| Display | Composite video out (3.5 mm TRRS) | Unused | Not enabled |
| GPU | V3D (OpenGL ES 3.1, Vulkan 1.2) | Unused | Deliberate: software-rendered UI, no Mesa (boot time) |
| Camera | CSI-2 port, Unicam and ISP (libcamera) | Unused | Kernel config leaves them out; cameras are USB (UVC, capture sticks) |
| CPU | 4× Cortex-A72, DVFS, overclock | **Used** | The app, the restricted helpers, software UI; overclocked |
| CPU | Core isolation and affinity (isolcpus, sched affinity) | Unused | Video, audio and UI share all cores |
| CPU | AES/SHA crypto extensions | Not present | BCM2711 has none: TLS and Wi-Fi crypto run in software |
| System | Hardware watchdog | **Used** | Watchdog and safe mode |
| System | Thermal sensor, throttling flags | **Used** | Diagnostics page; no fan control |
| System | Hardware RNG | Partly | The kernel uses it; nothing else needed |
| Boot | EEPROM bootloader, `tryboot` A/B | **Used** | A/B over-the-air updates with automatic fallback |
| Boot | EEPROM boot settings (boot order, delays, UART) | Partly | Not tuned (owner's decision pending); the main boot-time lever |
| Boot | USB and SSD boot, network boot | Unused | SD only (NVMe off; USB storage is a late module) |
| Boot | Wake from halt (GPIO 3) | Unused | Power handled by the latch board and root's helper |
| Audio | HDMI audio | **Used** | A fallback output |
| Audio | 3.5 mm PWM audio | Partly | Listed as the last fallback; no chime or alert role |
| Audio | I2S / PCM on the header | Unused | All audio is USB (DAC, sound card) |
| USB | Host ports (2× USB 2, 2× USB 3) | **Used** | Phone (AOAP), DAC, mic, RTL-SDR, GNSS, OBD-II, mesh, capture, knob, drives |
| USB | USB 3 bandwidth (SSD, fast drives) | Partly | Drives work; nothing needs USB 3 speed yet |
| USB | USB-C OTG gadget | Partly | Development network (`usb0`); no mass-storage or serial gadget |
| Network | Gigabit Ethernet | Partly | Development only |
| Wireless | Wi-Fi 802.11ac, AP plus client | **Used** | Wireless Android Auto hotspot and Wi-Fi internet at once |
| Wireless | Bluetooth Classic | **Used** | Wireless AA start (RFCOMM), HFP calls, A2DP sink and AVRCP |
| Wireless | Bluetooth **Low Energy** | Unused | No BLE scanning or GATT |
| Header | GPIO inputs and outputs | **Used** | Ignition, latch, amplifier, reverse, lights |
| Header | Hardware PWM (2 channels) | Partly | Backlight on GPIO 18; the second channel is free |
| Header | I2C (up to 6 buses) | **Used** | IMU, clock module, ADC on bus 1 |
| Header | 1-Wire | **Used** | DS18B20 temperature probes |
| Header | SPI (several buses) | **Used** | Two-channel CAN HAT on SPI0; other buses free |
| Header | UARTs (up to 6) | **Used** | Canbox, serial GNSS; others free |
| Header | GPCLK clock outputs | Unused | — |

## 2. Recommended features per unused or partly used capability

| # | Feature | Capability | Value | Effort | Notes |
|---|---|---|---|---|---|
| 1 | **Monitor brightness and power over DDC/CI and CEC**: night mode really dims HDMI screens; screen off with the ignition | HDMI DDC/CI, CEC | High | Low | Only monitors that support DDC/CI; CEC for TVs and some panels |
| 2 | **BLE tyre sensors** (cheap valve-cap sensors) | Bluetooth LE | High | Medium | An alternative to the RTL-SDR tyre path; frees the dongle for radio |
| 3 | **Dashcam**: loop recording, incident save on an IMU g-spike, trip clips | H.264 encoder (+ CSI camera) | High | Medium | Storage on USB 3 SSD or the media partition; loop with a size cap |
| 4 | **CSI camera** (Camera Module 3 Wide) for reverse and dash | CSI-2, Unicam, ISP (libcamera) | High | Medium | Lower latency and better picture than USB capture; adds libcamera to the image |
| 5 | **GPU-rendered UI** (Slint OpenGL ES renderer) | V3D | High | Medium | Smoother animations, lower CPU, higher resolutions; measure Mesa's boot-time cost first |
| 6 | **GPU vector maps** | V3D | High | High | Pairs with offline navigation on the roadmap |
| 7 | **Faster boot**: tuned EEPROM settings, then **USB SSD boot** | EEPROM, USB 3 | High | Low–Medium | The path to the 6 s target |
| 8 | **Core isolation** for video and audio pacing | CPU affinity | Medium | Low | One core reserved for the video pipeline and the mixer; less judder under load |
| 9 | **Second screen** on HDMI 1: a cluster-style Drive display, or a passenger screen | HDMI 1, HVS | Medium | Medium | A second KMS output and a second Slint window |
| 10 | **Mass-storage gadget**: plug the unit into a laptop to copy maps and music onto its media partition | USB-C OTG | Medium | Low | Only while parked; media partition unmounted meanwhile |
| 11 | **I2S DAC or amplifier HAT** | I2S | Medium | Low | Frees a USB port and lowers latency; can drive speakers without an external amplifier |
| 12 | **BLE OBD-II adapters and phone-proximity wake** | Bluetooth LE | Medium | Medium | — |
| 13 | **Temperature-driven PWM fan** | Second PWM channel | Medium | Low | Quieter and cooler than a fixed fan |
| 14 | **Chimes and alerts on the 3.5 mm jack** when the amplifier is off | PWM audio | Low | Low | Parking-sensor beeps, warnings |
| 15 | **Power button and wake from halt** | GPIO 3 | Medium | Low | A real button, or ignition wake without the latch board |
| 16 | **RGB knob rings** (WS2812) | SPI | Low | Medium | Roadmap: physical controls |
| 17 | **LIN bus** for body modules (windows, mirrors) | Spare UART + LIN transceiver | Low | High | Car-specific |
| 18 | **Composite out** for a mirror or headrest monitor | Composite video | Low | Low | — |
| 19 | **DSI touchscreen** support | DSI | Medium | Low | A hardware option: real backlight control, no HDMI or USB touch |
| 20 | **Network boot** for development | Ethernet, EEPROM | Dev | Low | Faster image testing |

## 3. Plan

**Phase A, quick wins (low effort):**
- 1: DDC/CI and CEC brightness and power
- 8: core isolation
- 13: fan control
- 15: power button
- 10: mass-storage gadget
- 7: EEPROM tuning (needs the owner's approval)

**Phase B, the camera and recording stack:**
- 4: CSI camera through libcamera
- 3: dashcam on the H.264 encoder, with incident triggers from the IMU and storage limits
- 7: USB SSD boot and storage

**Phase C, wireless:**
- 2: BLE tyre sensors
- 12: BLE OBD-II and proximity, sharing one BLE scanner in a restricted process

**Phase D, the GPU:**
- 5: the Slint OpenGL renderer behind a setting, with boot time measured both ways
- then 6: vector maps and the navigation roadmap item

**Phase E, extra outputs:**
- 9: second screen
- 11: I2S audio
- 14: chimes
- 18: composite
- 19: DSI

Every addition keeps the project's rules: nothing loads before the first frame, untrusted input parsed in a
restricted process, and a hardware check per item in the release notes.
