# Hardware guide: what unlocks what, and how to fit it

OneAuto runs on a bare Raspberry Pi 4 with a screen. Every other feature is switched on by adding one piece of
hardware. This guide maps each feature to the part that unlocks it, shows where it connects, and gives the steps
to integrate it. Exact part choices and what the code expects of each are in [hardware-list.md](hardware-list.md);
pin details are in [pi4-pin-plan.md](pi4-pin-plan.md).

Status labels follow the README: **verified** means seen working on a Pi 4 with the dev image; **software only**
means written and tested against simulators, fixtures or the emulator, not yet on that hardware.

## 1. The base kit (required)

| Part | Why | Notes |
|---|---|---|
| Raspberry Pi 4 (2 GB or more) | Runs everything | A fan or heatsink case is recommended in a car; for a fan that comes on only when warm, see [fan-wiring.md](fan-wiring.md) |
| microSD card, 8 GB or more | System, data and media partitions | An endurance or industrial card is safer against power cuts |
| HDMI display + USB touchscreen | The interface | Any mode; OneAuto picks the panel's native 60 Hz mode. Touch calibration is built in |
| USB audio output (a DAC, or a USB sound card) | Sound | The Pi's own headphone jack is not used. Bit-perfect output when the DSP is off |
| 5 V supply, 3 A (bench) or a 12 V → 5 V 5 A automotive converter (car) | Power | See [power-wiring.md](power-wiring.md) for the car |
| A phone with Android Auto | Projection | USB cable for wired; Bluetooth + Wi-Fi for wireless |

With only this kit you get: **wired and wireless Android Auto, calls (with a microphone, below), local music and
video, the media library, over-the-air updates, Wi-Fi internet, Bluetooth music** (verified, except Bluetooth
music's playback, which is software only).

## 2. Feature unlock map

| Feature | Hardware that unlocks it | Connects to | Where you turn it on | Status |
|---|---|---|---|---|
| Hands-free calls, voice assistant | USB sound card (CM108 type) + car microphone | USB | Automatic; Settings › Sound picks the devices | verified |
| Wireless Android Auto | Built into the Pi 4 (Bluetooth + 5 GHz Wi-Fi) | — | Connect page: pair the phone over Bluetooth | verified |
| Bluetooth music (A2DP, AVRCP) | Built in | — | Phone page › *Use for music* for that phone | software only |
| Reverse camera with guide lines | 12 V reverse camera + USB capture stick (UVC, USBTV007, EM28xx or STK1160 chip), or a USB camera | USB | Devices › Reverse camera | software only |
| Auto-switch to the camera in reverse | Reverse signal through an opto-isolator | GPIO 16 | Devices › Reverse and lights inputs | software only |
| Clean shutdown when the ignition goes off | Opto-isolator (ignition) + relay (keep-power latch) | GPIO 17 in, GPIO 27 out | Devices › Ignition and power latch; optional root backstop file `oneauto-ignition.txt` on the boot partition | software only |
| Amplifier switch-on | Relay or transistor | GPIO 22 | Devices › Ignition and power latch | software only |
| Night mode from the headlights | Lights signal through an opto-isolator | GPIO 20 | Devices › Reverse and lights inputs | software only |
| Engine data, fault codes, fuel estimate, gear | USB OBD-II adapter (ELM327-compatible) | USB, to the OBD port | Devices › OBD-II adapter | software only |
| G-force, pitch, roll, Track day view | MPU-6050 (GY-521) | I2C, address 0x69 (AD0 tied high) | Devices › Motion sensor | software only |
| True speed, position, heading, lap timer, map "follow me" | USB GNSS receiver (u-blox) | USB | Devices › GNSS receiver | software only |
| Outside / cabin temperature | DS18B20 probe + 4.7 kΩ pull-up | 1-Wire, GPIO 4 | Devices › Temperature probes | software only |
| Correct time without network or GNSS | DS3231 clock module | I2C, 0x68 | Devices › Clock module | software only |
| Oil pressure, fuel level and other analogue senders | ADS1115 | I2C, 0x48 | Devices › Analogue inputs | software only |
| FM with RDS, AM, shortwave, spectrum view | RTL-SDR Blog V3, V4 or V4L | USB (on an extension lead) | Media › Radio | software only |
| Tyre pressure and temperature | RTL-SDR + 433.92 MHz tyre sensors that `rtl_433` decodes | Radio | Devices › Tyre sensors (pair each wheel) | software only |
| Emergency page, aircraft and ship targets on the map | RTL-SDR (+ a suitable antenna) | USB | Apps › Emergency; Map › Layers | software only |
| Off-grid messages, positions, SOS | Meshtastic LoRa board (ESP32 or nRF52) for your region's band | USB | Devices › Mesh radio; Apps › Messages | software only |
| Steering-wheel keys, doors, reverse from the car | Canbox (Raise or HiWorld protocol) | Serial: Pi UART (GPIO 14/15) or a USB serial adapter | Devices › Canbox; teach keys in Settings › Vehicle › Controls | software only |
| Car CAN data (listen-only) and a private sensor bus | Waveshare 2-CH CAN HAT (MCP2515, not the CAN FD version) | SPI0 + GPIO 23/25 | Devices › CAN interfaces; a DBC file for your car | software only |
| Physical control knob | Raspberry Pi Pico + EC11 encoders + buttons ([firmware](../../hardware/knob-pico/)) | USB | Settings › Vehicle › Controls | software only |
| Offline map | No hardware: a `.pmtiles` file in a `maps` folder on a USB drive or internal storage | — | Apps › Map ([offline-maps.md](offline-maps.md)) | software only |

Bluetooth parts (0.17.0, none verified, not connected in this build): BLE "external cap" tyre sensors that advertise the
18-byte format in `docs/user/drive-sensors.md`, and BLE ELM327 clones with an FFF0 or FFE0 serial service. Classic
Bluetooth ELM327 adapters (Serial Port profile) are the ones that work today. Check a product's advertisement before
buying: we do not know which cheap sensors use this format.

### Serial devices on USB

OBD adapters, mesh boards and canbox adapters all appear as USB serial ports. OneAuto guesses each port's role from
its USB chip. When it guesses wrong (for example a mesh board with a CH340 chip, which looks like an OBD adapter),
set the port's role by hand: Devices › the port's row › **Automatic / Mesh radio / OBD-II**. The choice is saved.

### HDMI monitors that dim and turn off over the cable (optional)

OneAuto can set a monitor's own brightness over **DDC/CI** and switch it off and on with **CEC** (Devices › HDMI display
control; the setting is off until you add it). It uses the HDMI cable alone, no wiring. Most desktop and TV-style
monitors answer; **small HDMI touch panels often do not**: their scaler boards (Realtek RTD2660 and similar) usually
ignore DDC/CI and do not pass CEC, and a cheap HDMI splitter, capture card or USB-C dock may hide both. Then Detect says
*Not supported* and nothing changes: Night mode keeps dimming the picture in software, and the screen stays on with the
ignition (use the panel's own button, a PWM backlight, or a switched power feed). Leave **Turn the screen off with the ignition** off for a monitor that wakes slowly or shows "no signal"
messages.

## 3. The default pin map

All GPIO numbers are BCM numbers. Never put 12 V on a Pi pin: car signals go through an opto-isolator board.

```
 3.3V  [ 1] [ 2]  5V                      I2C bus 1 (pins 3, 5):
 SDA   [ 3] [ 4]  5V                        MPU-6050 0x69 · DS3231 0x68 · ADS1115 0x48
 SCL   [ 5] [ 6]  GND
 1-Wire GPIO4 [ 7] [ 8]  GPIO14 canbox TX   1-Wire (pin 7): DS18B20 probes, 4.7 kΩ to 3.3 V
 GND   [ 9] [10]  GPIO15 canbox RX
 ignition IN GPIO17 [11] [12] GPIO18 backlight PWM
 keep-power OUT GPIO27 [13] [14] GND
 amplifier OUT GPIO22 [15] [16] GPIO23 CAN0 interrupt
 3.3V  [17] [18]  GPIO24 free
 SPI0 MOSI [19] [20] GND                   SPI0 (pins 19, 21, 23, 24, 26): CAN HAT
 SPI0 MISO [21] [22] GPIO25 CAN1 interrupt
 SPI0 SCLK [23] [24] SPI0 CE0
 GND   [25] [26]  SPI0 CE1
 (HAT EEPROM) [27] [28] (HAT EEPROM)
 GPIO5 free [29] [30] GND
 GPIO6 GNSS PPS [31] [32] GPIO12 GNSS UART5 TX (serial GNSS only)
 GPIO13 GNSS UART5 RX [33] [34] GND
 GPIO19 free [35] [36] GPIO16 reverse IN
 GPIO26 free [37] [38] GPIO20 lights IN
 GND   [39] [40]  GPIO21 free
```

The input and output pins can be moved on the Devices page if your wiring differs; root's power helper checks
every pin it is asked to drive.

## 4. Integration steps

Fit hardware in stages and check each one before the next. Everything below is done on the **dev image** (it has SSH
for diagnosis); switch to the car image when the install is final.

**Stage 1: on the bench.**
1. Flash the image ([install.md](install.md)), connect the display, audio and touch, and power the Pi from a 3 A supply.
2. Plug in the phone: wired Android Auto should start. Pair it over Bluetooth for wireless (the Connect page).
3. Add the microphone and make a call.

**Stage 2: sensors (bench).**
1. Wire the I2C and 1-Wire parts (pin map above, [drive-sensors.md](drive-sensors.md)); plug in the GNSS receiver.
2. Settings › Vehicle › Devices › **Detect hardware**, then **Add all found**. Detection only reads; nothing is sent.
3. Check each device's panel for live values; open Vehicle › Drive to see the tiles.

**Stage 3: radio.**
1. Plug the RTL-SDR into a USB extension lead, away from the Pi's USB 3 ports, with an antenna.
2. Open Media › Radio; run Calibrate once on a strong station.
3. For tyres: Devices › Tyre sensors, then pair each wheel as its panel describes.

**Stage 4: power and signals in the car.**
1. Wire the 12 V converter, the ignition and reverse inputs through the opto-isolator, and the keep-power relay
   ([power-wiring.md](power-wiring.md)). Fuse everything.
2. On Devices › Ignition and power latch, and Reverse and lights inputs, watch the level change with the key, the
   gear lever and the headlights, then press **Add** (these are never added automatically).
3. Optional: put `oneauto-ignition.txt` (for example `17 high`) on the card's boot partition from a computer. The
   system then powers off by itself 2 hours after the ignition goes off, even if the app has stopped.
4. Turn the key off and check that the Pi shuts down cleanly and the latch releases.

**Stage 5: camera, OBD, keys.**
1. Reverse camera: Devices › Reverse camera, pick the capture device, set mirror and the guide lines.
2. OBD-II adapter on an extension lead from the OBD port: Devices › OBD-II adapter; check live engine values.
3. Canbox or steering-wheel keys: Devices › Canbox, then Settings › Vehicle › Controls › Teach, and confirm with
   **Key test** before driving.

**Stage 6: CAN and mesh (advanced).**
1. CAN HAT: every interface is listen-only. Add your car's DBC file and check the sniffer before relying on any value.
   To let OneAuto send on your own sensor bus (never the car's), name that interface in `oneauto-canbus.txt` on the
   boot partition ([sensor-bus.md](../design/sensor-bus.md)).
2. Mesh: flash the Meshtastic firmware for your region ([mesh.md](mesh.md)), plug in the board, Devices › Mesh radio.

**Before driving:** run [first-run-checklist.md](first-run-checklist.md). Never interact with the unit while driving.

## 5. Power budget

The Pi's four USB ports share about 1.2 A. A DAC, a sound card, an RTL-SDR, a GNSS receiver and an OBD adapter
together exceed that: use a **powered USB hub with its own 3 A supply**, and keep the RTL-SDR on its own short
extension lead to reduce interference.
