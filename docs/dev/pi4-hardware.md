# Raspberry Pi 4 hardware inventory

What the Raspberry Pi 4 Model B offers, what OneAuto uses today, and what each part could do for a head unit.
Written 2026-11-28, when OneAuto was at 0.6.0 with wireless Android Auto (M5) in progress.

Status key:
- **Used**: in the shipped image and working on the maintainer's Pi.
- **In progress**: being built in a current milestone.
- **Planned**: in a written plan or on the roadmap.
- **Idea**: possible, with no plan yet.
- **Unused**: no use foreseen.

Items marked *(unverified)* come from general knowledge of the board and were not checked on this project's hardware.

## Processor and graphics

| Hardware | What it is | Status | Notes |
|---|---|---|---|
| CPU | BCM2711, 4× Cortex-A72 at 1.5 GHz (the maintainer's board runs at 2.0 GHz), 64-bit ARMv8, NEON | Used | |
| Crypto extensions | Not present: the Pi 4's CPU has no AES/SHA acceleration | n/a | TLS and Wi-Fi crypto run in software. That is enough for Android Auto. |
| GPU (VideoCore VI, V3D) | OpenGL ES 3.1, Vulkan 1.2 | Unused | The UI is drawn on the CPU (Slint's software renderer), which keeps the first frame at about 0.17 s. Ideas: a GPU-rendered UI with animations, 360° camera stitching. |
| Hardware video scaler (HVS) | Composes and scales several display planes | Used | Video plane, UI plane and cursor plane. |
| RAM | 1 to 8 GB LPDDR4, depending on the board | Used | OneAuto needs well under 1 GB. |

## Video codecs and image processing

| Hardware | Capability | Status | Notes |
|---|---|---|---|
| H.264 decoder | Up to 1080p60 (`v4l2h264dec`, bcm2835-codec) | Used | Android Auto video. |
| HEVC (H.265) decoder | Up to 4K60, stateless (`rpi-hevc-dec`) | Planned | Media playback (M6). 8-bit in hardware; 10-bit falls back to software. Needs two GStreamer 1.24 backports. |
| H.264 encoder | 1080p30 | Idea | A dashcam, or recording the reverse camera. |
| JPEG codec | Hardware encode and decode | Idea | Album art, camera snapshots. |
| Image signal processor (ISP) | Scaling, colour conversion | Idea | Camera feeds, video scaling. |
| VP9, AV1, MPEG-2, MPEG-4 ASP | No hardware decoder | n/a | Software only (M6 Phase 3). Expect 720p to 1080p limits. |

## Displays and cameras

| Hardware | Capability | Status | Notes |
|---|---|---|---|
| 2× micro-HDMI 2.0 | 4K60 on one port, or two screens | Used (one) | HDMI 0 is the port next to USB-C. Idea: a second screen for gauges or a passenger. |
| HDMI-CEC | Control a screen's power and input | Idea | Screen on and off with the ignition. |
| HDMI audio | Up to 8 channels | Used | Fallback output. |
| DSI display port | Ribbon-cable touchscreens (e.g. the official 7") | Idea | A simpler screen than HDMI plus USB touch. |
| Parallel RGB (DPI) on GPIO | Drives raw LCD panels | Idea | For a custom panel. Uses most GPIO pins. |
| Composite video out | Analogue video on the 3.5 mm jack | Unused | *(unverified)* |
| CSI-2 camera port | Pi cameras, or an analogue-video decoder chip (e.g. ADV7280-M) | Planned | A low-latency reverse camera (car integration). |

## Audio

| Hardware | Capability | Status | Notes |
|---|---|---|---|
| USB audio | Any USB DAC | Used | The maintainer's Fosi Audio ZD3: 48 kHz, S32_LE, bit-perfect. |
| HDMI audio | See above | Used | Fallback. Not bit-perfect: it goes through the `hdmi:` ALSA device. |
| 3.5 mm jack | PWM analogue output, low quality | Used | Last fallback. |
| I²S / PCM on GPIO | Direct digital audio to DAC or amplifier boards, and audio input | Idea | A DAC-and-amp board inside the unit, with no USB DAC. |

## Connectivity

| Hardware | Capability | Status | Notes |
|---|---|---|---|
| Wi-Fi (CYW43455) | 802.11ac, 2.4 and 5 GHz, client or access point | In progress | Wireless Android Auto (M5) uses it as a 5 GHz access point. The dev image uses it as a client (`wifi.txt`). It needs `regulatory.db` for the country setting. |
| Bluetooth 5.0 + BLE | Same chip, on a UART | In progress | Wireless Android Auto pairing. Later: calls and music (M5b). Ideas: BLE tyre-pressure sensors, a phone key. |
| Gigabit Ethernet | BCM54213PE PHY, GENET MAC | Dev only | Its driver costs about 0.2 s at boot. Planned: drop it from the car image. |
| USB 3.0 ×2, USB 2.0 ×2 | VL805 xHCI controller on PCIe | Used | Phone, DAC, mouse and keyboard. Planned: USB drives (M6), cameras, a radio tuner. |
| USB-C port as a USB device | "Gadget" mode (dwc2): the Pi appears as a device to another computer | Idea | One cable from a Mac for power plus network (dev access without Wi-Fi). Or a wireless Android Auto adapter for a factory head unit. *(unverified on this board)* |
| PCIe | One lane, used by the USB controller | Used | Not available for other devices on the Model B. |

## Storage and boot

| Hardware | Capability | Status | Notes |
|---|---|---|---|
| microSD slot | UHS-I | Used | Boot (FAT), system (squashfs, read-only) and data (ext4) partitions. Planned: an auto-sized exFAT media partition (M6). |
| Bootloader EEPROM | Boot settings stored on the board | Used | OneAuto applies its fast-boot settings on the first boot (R83). |
| USB boot, network boot | Boot from a USB drive or the network | Unused | Disabled to save boot time. |
| Signed boot | The bootloader can verify what it loads | Idea | Tamper-proof images. *(unverified for the Pi 4 Model B)* |

## The 40-pin GPIO header

| Interface | Possible use in a head unit | Status |
|---|---|---|
| SPI | CAN bus through an MCP2515 board: steering buttons, reverse gear, doors | Planned (car integration) |
| I²C | A real-time clock, an ADC for resistive steering buttons, an FM tuner chip, light sensors | Planned (car integration) |
| UART (up to 6) | A GPS module, a canbox, a serial console | Idea |
| PWM (2 channels) | Screen backlight dimming, fan speed | Idea |
| Plain GPIO | Ignition sense, the reverse wire, the illumination wire, buttons, a rotary volume knob, an IR receiver | Planned (car integration) |
| GPIO3 wake | Wake the Pi from halt on a pin: "wake on ignition" | Planned (car integration) |
| 1-Wire, GPCLK, SDIO, JTAG | Sensors and debugging | Unused |

Never connect a car's 12 V signals directly to a pin: they are 3.3 V only. Use an optocoupler or a protected interface board.

## Built-in system features

| Hardware | Status | Notes |
|---|---|---|
| Hardware watchdog (bcm2835-wdt) | Planned | Reliability milestone: reboot if the system ever hangs. |
| Hardware random-number generator | Used | By the kernel. |
| Temperature sensor | Used | Shown in Diagnostics. |
| Under-voltage and throttle flags (the hwmon driver's poll of the firmware, `hwmonN/throttled`) | Used | Shown in Diagnostics (R80). OneAuto has no `/dev/vcio` (S-M3): the board's kernel patch shows the flags in sysfs. |
| System timer (`ST_CLO`) | Used | The boot-trace marker reads it to measure the time before the kernel starts. |
| Unique serial number, OTP bits | Idea | Per-unit identity for updates. |
| RUN and GLOBAL_EN pins | Planned | Hard reset and power control from an ignition board. |
| ACT (green) and PWR (red) LEDs | Idea | Boot and fault codes without a screen. |
| PoE header | Unused | |

## What the Pi 4 does not have

- **A real-time clock.** It forgets the time when powered off. Fix: an I²C clock module, or take the time from the phone or GPS.
- **Suspend-to-RAM.** Every start is a cold boot, which is why boot time matters. Halt plus wake-on-pin is the closest.
- **GPS, CAN, an amplifier or a microphone.** All are add-ons.
- **A fan header.** A fan runs from the GPIO header's 5 V pin or a PWM pin.

## Measured on the maintainer's board (2026-11-28)

| Measurement | Value |
|---|---|
| Kernel start → OneAuto started | 1.37 s |
| Kernel start → first frame | 1.54 s |
| Power-on → kernel start (bootloader and firmware) | about 8.1 to 8.4 s, where 3.5 to 4.5 s was expected |
| Wi-Fi join after boot (2.4 GHz) | about 29 s |
| Temperature while projecting | 45 to 46 °C |

## First candidates to use

1. The hardware watchdog (reliability).
2. GPIO wake and ignition sensing (car power behaviour).
3. The CSI port (a fast reverse camera).
4. CAN over SPI (steering buttons and car data).
5. USB-C gadget mode (dev access over one cable).
6. A rotary volume knob.
