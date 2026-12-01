# OneAuto hardware list: what to buy, matched to the code

Written 2026-12-01, for the code on branch `int` (0.12.0-pre1). Each row says what the part connects by, what it
brings, and what the code expects, so the right part can be ordered.

Read this first:
- Every "what the code expects" entry comes from code tested against simulators only. A part that matches this
  list is the right part to buy; that is not proof it will work first time.
- No prices or shop links are given here.
- Wiring for the sensors is in `docs/user/drive-sensors.md`; the pin assignments are in `docs/user/pi4-pin-plan.md`.

## A. Safe to order now: the code is written for exactly these

| Part (exact) | Connects by | Features it brings | What the code expects |
|---|---|---|---|
| **GY-521 board (MPU-6050)** | 4 wires to the Pi header, plus the AD0 pin tied to 3.3 V | G-force, pitch, roll, rotation; Track day view | MPU-6050 only. AD0 must be tied high, so it doesn't clash with the clock module |
| **USB GNSS receiver with a u-blox chip** (the VK-172 "G-Mouse" type) | USB | Position, true speed, heading, altitude, time; lap timer; the map's "follow me"; position for the messenger | A USB receiver works with no settings. **Buy the USB type, not a bare serial module** |
| **DS18B20 waterproof probe + one 4.7 kΩ resistor** | 3 wires to the Pi header (data on GPIO 4) | Outside or cabin temperature tile | DS18B20 only |
| **DS3231 clock module** (the small Pi type, with battery) | I2C on the Pi header | Correct time with no network or GNSS | **DS3231 only.** Don't buy a DS1307 |
| **ADS1115 board** (16-bit, 4 inputs) | I2C on the Pi header | Lets analogue senders be added later (oil pressure, fuel level) with no new code | ADS1115 at its default address |
| **RTL-SDR Blog V4L** (the maintainer's choice) | USB | Tyre sensors, FM with station names, AM and shortwave, spectrum view, Emergency page, aircraft and ships | The driver in the image supports the V3, V4 and V4L |
| **Raspberry Pi Pico** (with headers), **two EC11 rotary encoders with push**, **5 push buttons** | The Pico plugs in by USB | Control knob: turn, press, Back, Home, Mute | Firmware is in `hardware/knob-pico/`. Untested |
| **USB sound card (CM108 type) + a car microphone** | USB | Microphone for calls and voice, separate from the SMSL | Any standard USB audio device |
| **Opto-isolator input board, PC817, 4 channel** | Pi header | Ignition sensing, reverse, lights inputs | Plain on/off inputs |
| **5 V relay module, 1 channel** | Pi header | Power latch (clean shutdown), amplifier remote-on | Plain on/off output |
| **12 V to 5 V converter, 5 A, USB-C,** automotive type | Fuse box | Powers the Pi in the car | — |
| **Powered USB hub** with its own supply of **3 A or more** | USB | Enough ports and power for everything above | The Pi alone can't power all of it |
| **Jumper wires (female to female), a 40-pin screw-terminal breakout for the Pi 4, two short USB extension leads** | — | Clean wiring; keeps the RTL-SDR away from USB interference | — |

## B. Order only after one check

| Part | Connects by | Features it brings | What the code expects, and the check first |
|---|---|---|---|
| **Four tyre sensors, 433.92 MHz** | Radio, received by the RTL-SDR | Tyre pressure and temperature tiles, alerts | **No set is confirmed to work yet.** They must be 433 MHz radio, not Bluetooth, and a type the `rtl_433` decoder lists. Buy one returnable set after the RTL-SDR arrives, and test before committing |
| **OBD adapter, USB, ELM327-compatible** (the vLinker FS was the earlier pick) | USB, on an extension lead from the OBD port | Engine data, fault codes, fuel estimate, gear | Its USB chip matters. An adapter with a **CP210x** chip would be mistaken for the mesh radio. Choose one with an FTDI or CH340 chip; which chip the vLinker FS uses is not confirmed |
| **LoRa mesh board for the Meshtastic firmware, 865–867 MHz, with antenna** | USB | Off-grid messages, positions, SOS | It must have a **CP210x USB chip or native USB** (the Heltec V3 and RAK WisBlock kinds). **Avoid boards with a CH340-family chip:** the code treats those as OBD adapters. Confirm the band version before buying |
| **433 MHz magnetic whip antenna, a VHF/UHF duplexer, an antenna adapter to SMA** | Coax to the RTL-SDR | Better tyre and aircraft reception; FM from the roof mast | Check which antenna plug is behind the radio, and that the lead carries no voltage |

## C. Hold: code exists, but wait

| Part | Connects by | Features it brings | What the code expects, and why to wait |
|---|---|---|---|
| **Waveshare 2-CH CAN HAT** (the MCP2515 version) | The Pi's 40-pin header (SPI) | Reading the car's CAN bus; the private sensor network | The code is written for the **MCP2515** version. **Do not buy the "CAN FD" version,** which uses a different chip. It also needs the car's signal file, which doesn't exist yet. Security findings C1 and H1 are fixed on `int` (fit it only once an image with them has run): every channel listens only, and the car side can never send; to let the private sensor bus send, put `oneauto-canbus.txt` (one line, e.g. `can1`) on the card's boot partition from a computer (`docs/design/sensor-bus.md`) |
| **ESP32 boards + SN65HVD230 transceivers, two 120 Ω resistors** | A twisted pair to the CAN HAT's second channel | Sensor nodes for the private network | Reference firmware in `hardware/sensor-node/`, untested. Only worth it once sensors move away from the Pi |
| **Ford canbox (Raise protocol)** | Serial (the Pi header's UART, or a USB serial adapter) | Steering-wheel buttons, reverse, doors | Raise and HiWorld protocols at 38,400 baud. Whether a Raise box fits the reference car (a 2016 compact sedan) is unconfirmed. Measure the steering-key wires at the radio first; one may not be needed |
| **Reverse camera (12 V, composite video) + a USB video capture stick** | USB | Reverse camera view with guide lines | Supported capture chips: UVC, USBTV007, EM28xx, STK1160. Cheap sticks vary, so buy one that names its chip |
| **In-dash display** | HDMI and USB touch | — | Any HDMI display; touch calibration is built in. Depends on the dashboard plan |
| **Endurance or industrial SD card** | — | Safer against power cuts | For the car install |

## Already owned, and supported
Raspberry Pi 4, HDMI screen, SMSL PO100, the Nakamichi amplifier, phone and tablet, the Fosi DAC.

## No hardware needed
Bluetooth music, the offline map (it needs a map file on a drive: `docs/user/offline-maps.md`), Wi-Fi internet,
over-the-air updates.

## Order of purchase
1. Everything in table A. Each part matches the code exactly.
2. The RTL-SDR first among those: tyres and every radio feature wait on it.
3. Table B after its checks.
4. Table C when its stage comes.
