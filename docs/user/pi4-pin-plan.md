# Raspberry Pi 4: the pin and port plan (0.11.0)

Can one Pi 4 take every part of the staged build without running out of pins or ports? Short answer: **yes on pins,
with five GPIOs to spare; no on USB without a powered hub.** The first thing to run out is USB bus power (1.2 A for
all four ports), then the four USB ports themselves.

The code's defaults follow this plan: `settings::DEFAULT_PINS` (ignition 17, keep-power 27, amplifier 22, reverse 16,
lights 20) and `settings::PINS`, the pins the Devices page offers, which root's `oneauto-power` checks again.

Alternate functions are from the Raspberry Pi documentation's GPIO tables and the BCM2711 peripherals datasheet.
Lines marked **(to verify)** have not been checked on the bench or in a part's own manual.

## The 40-pin header

GPIO numbers are BCM numbers. "ALTn" is the pin function that the role uses.

| Pin | GPIO | Role in OneAuto | Alternate functions that matter | Notes |
|---|---|---|---|---|
| 1 | 3.3 V | Sensors' supply (IMU, RTC, ADS1115, DS18B20, GNSS module) | | All parts together draw well under 100 mA. |
| 2 | 5 V | GNSS module with its own regulator, if fitted | | |
| 3 | 2 | **I2C bus 1 SDA**: IMU 0x69, RTC 0x68, ADS1115 0x48 | SDA1 (ALT0) | `dtparam=i2c_arm=on`. 1.8 kΩ pull-ups on the Pi. |
| 4 | 5 V | Hub logic, or the latch board's sense | | |
| 5 | 3 | **I2C bus 1 SCL** | SCL1 (ALT0) | Also the wake-from-halt pin. |
| 6 | GND | | | |
| 7 | 4 | **1-Wire**: DS18B20 probes, with 4.7 kΩ to 3.3 V | GPCLK0, UART3 TXD (ALT4) | `dtoverlay=w1-gpio` (its default pin). This is why UART3 is not used. |
| 8 | 14 | **Canbox UART TX** (later stage) | TXD0 / TXD1 (mini UART, ALT5) | The dev image's serial console. In the car image, the mini UART is free for a canbox. Its baud rate follows the core clock **(to verify with `gpu_freq=750`)**. A USB serial adapter avoids that question. |
| 9 | GND | | | |
| 10 | 15 | **Canbox UART RX** (later stage) | RXD0 / RXD1 | See pin 8. |
| 11 | 17 | **Ignition input** | SPI1 CE1, RTS0 | Pulled down at reset. Use an optocoupler or a divider; never 12 V on the pin. |
| 12 | 18 | **Backlight PWM** | PWM0 (ALT5), PCM CLK, SPI1 CE0 | `dtoverlay=pwm,pin=18,func=2` (an owner option). I2S is not used: sound is USB. |
| 13 | 27 | **Keep-power (latch) output** | SD0 DAT3, JTAG TMS | Pulled down at reset, so the latch board releases if the Pi dies before it is driven. |
| 14 | GND | | | |
| 15 | 22 | **Amplifier remote-on output** | I2C6 SDA (ALT5), SD0 CLK | Through a transistor or relay: the pin gives 3.3 V at a few mA. |
| 16 | 23 | **CAN HAT channel 0 interrupt** (later stage) | I2C6 SCL (ALT5) | Waveshare 2-CH CAN HAT: can0 interrupt 23 **(to verify against the HAT's manual)**. |
| 17 | 3.3 V | | | |
| 18 | 24 | free | | The optional fan's switch ([fan-wiring.md](fan-wiring.md)): leave it unassigned if you fit one. |
| 19 | 10 | **SPI0 MOSI** (CAN HAT) | SPI0 MOSI (ALT0) | |
| 20 | GND | | | |
| 21 | 9 | **SPI0 MISO** (CAN HAT) | SPI0 MISO, UART4 RXD (ALT4) | This is why UART4 is not used. |
| 22 | 25 | **CAN HAT channel 1 interrupt** (later stage) | | can1 interrupt 25 **(to verify)**. |
| 23 | 11 | **SPI0 SCLK** (CAN HAT) | SPI0 SCLK (ALT0) | |
| 24 | 8 | **SPI0 CE0** (CAN HAT channel 0) | SPI0 CE0, UART4 TXD (ALT4) | |
| 25 | GND | | | |
| 26 | 7 | **SPI0 CE1** (CAN HAT channel 1) | SPI0 CE1 | |
| 27 | 0 | reserved: HAT ID EEPROM (I2C0 SDA) | UART2 TXD (ALT4) | Left alone so a HAT's EEPROM can be read. This is why UART2 is not used. |
| 28 | 1 | reserved: HAT ID EEPROM (I2C0 SCL) | UART2 RXD (ALT4) | |
| 29 | 5 | free (the optional **power button**) | GPCLK1, UART3 RXD (ALT4) | Pulled up at reset: a momentary switch to GND needs no resistor ([power-button-wiring.md](power-button-wiring.md)). |
| 30 | GND | | | |
| 31 | 6 | **GNSS PPS** (reserved; not used by the software yet) | GPCLK2 | |
| 32 | 12 | **GNSS UART5 TXD** (to the module's RX) | PWM0 (ALT0), UART5 TXD (ALT4) | Turned on at run time when GNSS is added (below). |
| 33 | 13 | **GNSS UART5 RXD** (from the module's TX) | PWM1 (ALT0), UART5 RXD (ALT4) | |
| 34 | GND | | | |
| 35 | 19 | free (or the power button) | PCM FS, SPI1 MISO, PWM1 (ALT5) | As the power button it needs `gpio=19=pu` in config.txt. |
| 36 | 16 | **Reverse input** | SPI1 CE2 | Pulled down at reset. |
| 37 | 26 | free | | The old `gpio-poweroff` option's pin. The latch above replaces that option. |
| 38 | 20 | **Illumination (lights) input** | PCM DIN, SPI1 MOSI | Pulled down at reset. |
| 39 | GND | | | |
| 40 | 21 | free (or the power button) | PCM DOUT, SPI1 SCLK | As the power button it needs `gpio=21=pu` in config.txt. |

**What the Pi uses itself, off the header.**
- Bluetooth uses the PL011 (UART0) on GPIO 30 to 33.
- Wi-Fi uses SDIO on GPIO 34 to 39.
- The dev image's console is the mini UART on pins 8 and 10.

None of these can be moved to the header, and none needs to be.

**Free after the full plan:** GPIO 5, 19, 21, 24 and 26. The Devices page also offers them for the five GPIO roles.

### Conflicts, and how each is resolved

- **I2C addresses.** An MPU-6050 and a DS3231 both answer at 0x68.
  - The MPU-6050 goes to 0x69: tie its AD0 to 3.3 V.
  - Detect tells the two apart. The IMU answers WHO_AM_I (register 0x75) with 0x68. A clock's first seven registers are a BCD time. If the IMU sits at 0x68, Detect says "move the motion sensor to 0x69 (tie AD0 to 3.3 V)".
  - A ZS-042 DS3231 board also has an AT24C32 EEPROM at 0x57: no clash.
  - The ADS1115 is at 0x48 (ADDR to GND).
  - An I2C touch controller would not clash either (FT5x06 at 0x38, Goodix at 0x5D).
- **The extra UARTs.** Only UART5 is free of clashes.
  - UART2 (GPIO 0, 1) takes the HAT EEPROM's pins.
  - UART3 (GPIO 4, 5) takes the 1-Wire pin.
  - UART4 (GPIO 8, 9) takes SPI0's CE0 and MISO, which the CAN HAT needs.
  - UART5's other functions on GPIO 12 and 13 are PWM0 and PWM1. The backlight takes PWM0 on GPIO 18 instead, which is the same PWM channel routed to another pin.
- **SPI0 and the CAN HAT.** The HAT takes SPI0 (GPIO 7 to 11) and two interrupt pins (23, 25), so nothing else sits there.
- **SPI1 and I2S** are not used. Sound goes to a USB DAC. So GPIO 16 to 21 serve as plain inputs, plus the backlight's PWM on 18.
- **The canbox.**
  - In the car image it goes on the mini UART (pins 8 and 10).
  - In the dev image those pins are the console, so the canbox uses a USB serial adapter there.
- **Pulls.** The Pi's default pulls are up on GPIO 0 to 8 and down on GPIO 9 to 27. sysfs cannot change them, so every input in the plan sits on a pulled-down pin.
  - Signals from the car come through an optocoupler or a divider, active high. "Inputs are on when: low" on the Devices page serves an optocoupler wired the other way.

### How each part is brought up (nothing before the first frame)

| Part | How | When |
|---|---|---|
| I2C bus 1, 1-Wire | `config.txt` lines (enable DT nodes only), drivers are late modules | after ui-up |
| Clock module | root writes `ds3231 0x68` to I2C bus 1's `new_device` (`rtc-ds1307` is a late module) | when added, and at each start |
| GNSS UART5 | root applies `oneauto-uart5.dtbo` through configfs. It turns `uart5` on as `arm,pl011-axi`, because a node turned on at run time becomes a platform device, and only that compatible string binds the PL011 driver to one **(to verify: a ttyAMA appears)**. | when added, and at each start |
| GPIO inputs and outputs | root exports them through sysfs. The inputs are always exported, since reading a pin is harmless. The outputs (keep-power, amplifier) are driven high only when "Ignition and power latch" is added. They go low after a clean power-off. | when added, and at each start |

`config.txt` cannot hold per-device lines: it is the updater's single 512-byte boot sector (with a `tryboot.txt`
twin), and the dev image's is at 511 bytes. Everything above is a run-time step.

## USB

The Pi 4 has four USB-A ports: two USB 3 (blue) and two USB 2 (black). All four sit on one VL805 controller behind a
PCIe Gen 2 ×1 link. The USB-C port is power in (and, on the dev image, a network gadget). **All four USB-A ports
together may draw 1.2 A** (with the official 3 A supply).

| Device | Speed it needs | Typical draw | Where |
|---|---|---|---|
| Phone (wired Android Auto) | USB 2 high speed (480 Mbit/s) | 0.5 A data only; 1.5 to 2 A to charge | Powered hub, on a charging port (BC 1.2 CDP) |
| DAC (S.M.S.L) | USB 2 (isochronous) | 0.1 to 0.3 A | **Pi USB 2 port, directly**: audio gets a root port with no hub's transaction translator |
| Microphone sound card | USB 1.1/2 | 0.05 A | Powered hub (multi-TT) |
| RTL-SDR Blog V4 | USB 2 (bulk, about 5 MB/s at 2.4 MS/s) | 0.27 to 0.3 A | Powered hub, on a short extension, **away from the USB 3 ports and cables**: USB 3's 5 Gbit/s link is broadband noise that desensitises nearby receivers, GNSS too |
| OBD-II adapter (ELM327 USB) | USB 1.1 serial | 0.05 A | Powered hub |
| GNSS receiver (u-blox USB) | USB 1.1/2 | 0.03 to 0.05 A | Powered hub, antenna away from USB 3 |
| Control knob (Pico) | USB 1.1 HID | 0.03 A | Powered hub |
| Drive (SSD or stick) | USB 3 | 0.2 to 0.9 A | **Pi USB 3 port** (an SSD on a powered port or with its own supply) |
| Camera capture stick | USB 2 (UVC, MS2109-type) or USB 3 | 0.2 to 0.5 A | **Pi USB 3 port** (later stage) |
| Touchscreen controller, if USB | USB 1.1 HID | 0.05 A | Pi USB 2 port, or the hub |

**Totals.** That is ten devices for four ports, and about 3 A against the Pi's 1.2 A. A **powered USB 2.0 hub**
(multi-TT, 7 ports, fed from the car's 12 V through its own regulator, with at least one charging port) is required.
- The hub goes on the second USB 2 port.
- The DAC and the touch controller (if USB) take the Pi's own USB 2 ports.
- The drive and the capture stick take the two USB 3 ports.

The hub then carries the phone, the microphone, the RTL-SDR, the OBD adapter, the GNSS receiver and the knob, with one
port to spare.

## HDMI, camera and display connectors

- **HDMI 0** (beside USB-C): the head unit's display. **HDMI 1**: free. A second screen (a cluster) is a later stage.
- **CSI camera connector** (2 lanes): free. A Pi camera is one way to do the reverse camera, besides a USB capture stick
  on a car camera. The reverse camera itself is a later milestone. Its hook, the `body.reverse` channel, is published
  now.
- **DSI display connector**: free (an official 7-inch panel would use it instead of HDMI and USB touch).

## The answer

- **Fits on the header:** I2C (three parts on one bus), 1-Wire, GNSS on UART5 with PPS, the canbox UART (car image),
  the dual CAN HAT on SPI0 with its two interrupts, five GPIO roles, and the backlight PWM, with **five GPIOs free**.
- **Needs a stacking header or a breakout board:** the CAN HAT covers the header. An extra-tall 2×20 stacking header
  (or a GPIO breakout/terminal HAT under it) keeps every other pin reachable for the I2C, 1-Wire, UART5 and GPIO wiring.
- **Needs a powered hub:** USB, for both ports and power. The Pi's four ports and 1.2 A cannot carry the phone's
  charging, the RTL-SDR, the drive and the rest.
- **The first thing to run out:** USB bus power (the phone's charging alone exceeds it), then the USB ports. Pins run
  out last: after the full plan, five remain.
