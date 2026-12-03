# Drive displays and their sensors (0.11.0)

The Drive page (Vehicle › Drive, or Apps › Drive) has seven views: Main, Touring, Engine, Diagnostics, Track day,
Night and Sensors. A swipe or the strip's two keys change the view. Settings › Vehicle › Drive displays has the demo
drive, the alert thresholds, a test alert, and a link to the Sensors view.

Every value goes through one store of named channels (`crates/oneauto-sensors/src/chan.rs`). A channel is fresh,
stale (older than its own timeout, shown dimmed with its age) or absent (never seen, or five timeouts old). An absent
signal is never shown as a zero: its tile collapses, or a substitute takes its place with the reason.

## Devices: detect and add (0.11.0)

Settings › Vehicle › Devices (also the Devices key on the Drive Sensors view) is the one place for the hardware.
Plug a part in, press **Detect hardware**, then **Add all found**.
- Detect asks the sensor process to probe every device once, by reads alone. It reads WHO_AM_I and the clock's and
  the ADC's registers, lists the 1-Wire probes, listens for NMEA, looks for the RTL-SDR on USB, and reads the GPIO
  inputs. Nothing is written to an address until its device is added, and nothing is sent to the car.
- Add all found skips the GPIO roles: a pin always reads something, so the maintainer watches the level change with the key
  first, then presses Add on the panel.
- What is added starts by itself at every start, after the first frame. A device added but absent blocks nothing.

Root's oneauto-power brings up what needs root from `/var/lib/oneauto/hw`, a line OneAuto writes. Root reads it as
oneauto and accepts digits only. It does this after the first frame, and again at each `d` request:
- **The clock module:** `ds3231 0x68` into I2C bus 1's `new_device`.
- **The GNSS UART5:** a configfs overlay that turns `uart5` on as `arm,pl011-axi` (see docs/user/pi4-pin-plan.md).
- **The GPIO pins:** sysfs. The inputs are always set up. The keep-power and amplifier outputs are driven high only
  once the latch is added, and released after a clean power-off.

**The radio arbiter** in the sensor process is the RTL-SDR's one owner. It follows the radio design's §4
(`docs/design/rtl-sdr-v4l-headunit-architecture.md`, branch m4b): one worker at a time, and every change of mode the same
sequence:
1. Say "switching".
2. SIGTERM, then up to 500 ms for the worker to exit.
3. SIGKILL and reap, if it has not.
4. 200 ms for the USB side to settle.
5. The new mode's profile and worker, then "active".

Its modes today are Off and Tyres: rtl_433 at 433.92 MHz (or 315 MHz, a setting), 250 kS/s, manual gain 32.8 dB with
AGC off. Each corner's last reading is kept on the data partition, at most once a minute, and shown as "last known"
until a fresh one comes.

Removing one of these takes effect at the next start. The pins are in `docs/user/pi4-pin-plan.md`.

## Bluetooth tyre sensors and OBD adapters (0.17.0, UNVERIFIED)

Nothing here has run against a real sensor or adapter, and the radio side is not connected yet: the decoder
(`oneauto_sensors::ble`) and its simulator exist and are tested on byte vectors built from the format below, but the
BlueZ scan that feeds them is a marked seam (`ble::Scanner`), so no BLE sensor is heard on a car in this build.

- **Format decoded** (the generic "TPMS" cap sensor, as Theengs Decoder's `TPMS_json.h` documents it): the
  advertisement's manufacturer data is 18 bytes with the company id first (`00 0N`), then the sensor's address (6),
  the pressure (u32 little-endian, thousandths of a kPa), the temperature (i32 little-endian, hundredths of a degree
  C), the battery percent and an alarm bit. The address must match the sender's. Values outside 0 to 700 kPa, -40 to
  150 C or a battery above 100 are dropped. The sensor's own alarm and battery are decoded but not yet shown.
- **Not decoded:** the shorter "BR" 7-byte sensors, and any other cap sensor: no reliable specification was found.
  Which cheap parts send this format is not known to us: UNVERIFIED for every product.
- A heard sensor appears as `BLE-<address>` on the same tyre pairing panel as the 433 MHz ones, gets a corner the same
  way, and uses the same pressure unit and "Warn below" setting.
- **Bluetooth OBD-II adapters:** a classic (Serial Port profile) adapter works through the broker as before. A BLE
  clone is tried over GATT service FFF0 (notify FFF1, write FFF2) or FFE0 (FFE1 for both) by `oneauto_obd::ble`,
  which carries the same ELM327 dialogue; its BlueZ connection is a seam, so such an adapter is found but not yet
  connected. Tested only with the simulator behind a 20-byte GATT.

## The sensor process

`oneauto-sensors` is the only process that opens the sensors' hardware. Root starts it (oneauto-power's `s`) when a
Drive view is first opened after ui-up. It runs as uid and gid `sensors`, with no new privileges, no capabilities, and
oneauto-data's system-call filter (only Unix and netlink sockets). mdev gives it these nodes and nothing else:
`/dev/i2c-1`, `/dev/ttyAMA1` to `ttyAMA5`, a u-blox USB receiver's `ttyACM` (oneauto-ttyperm checks USB vendor 1546),
and an RTL2832U stick (0bda:2838). OneAuto itself still opens no I2C, GPIO, 1-Wire or radio device.

The process looks for each sensor every 10 s, so a sensor plugged in later works with no setting. The Sensors view
and Settings › System › Diagnostics show each sensor's state: detected, data arriving, or why not.

Kernel modules: `i2c-dev`, `wire`, `w1-gpio` and `w1_therm` load in oneauto-modules' late pass after ui-up, before
module loading is locked. `config.txt` adds `dtparam=i2c_arm=on` and `dtoverlay=w1-gpio`. Both only enable device-tree
nodes, and their drivers are modules, so nothing new runs before the first frame.

## Wiring (Pi 4 header; all at 3.3 V)

| Sensor | Part to buy | Wires | Notes |
|---|---|---|---|
| IMU | GY-521 board (MPU-6050) | VCC to pin 1 (3.3 V), GND to pin 6, SDA to pin 3 (GPIO 2), SCL to pin 5 (GPIO 3), **AD0 to 3.3 V** | AD0 high puts it at 0x69: an RTC module on the same bus takes 0x68. Fix it rigidly to the body (not the dash trim), any way round. Park level, press Calibrate level, then drive straight and accelerate briskly for a second (or press Forward axis to choose the axis by hand). |
| GNSS, USB | A u-blox 7, M8 or M9 USB receiver (for example a VK-162) | Any USB port | Works with no setting. Put the antenna where it sees the sky. |
| GNSS, UART | NEO-M8N or NEO-M9N board, with an active antenna | VCC to pin 1 (3.3 V; or pin 2, 5 V, if the board has a regulator), GND to pin 9, module TX to pin 33 (GPIO 13, RXD5), module RX to pin 32 (GPIO 12, TXD5) | Add GNSS on the Devices page: root turns UART5 on at run time (no config.txt line). Any of 9600, 38400 or 115200 baud is found. At 38400 or faster, OneAuto asks for 10 fixes a second (UBX-CFG-RATE). |
| Temperature | DS18B20 waterproof probe and a 4.7 kΩ resistor | Red to pin 1 (3.3 V), black to pin 9, yellow (data) to pin 7 (GPIO 4), and the resistor between data and 3.3 V | For outside air, put it behind the grille, away from the radiator. It can also go in the cabin. |
| Tyres | RTL-SDR Blog V4 (owned), and four 433.92 MHz TPMS sensors that rtl_433 decodes (for example Toyota/PMV-107J, Schrader EG53MA4, Jansite, or Abarth-type valve sensors) | USB (on the hub, away from the USB 3 ports) | Add the tyre sensors on the Devices page. Their panel lists each sensor heard, with its protocol, pressure and age. A tap gives it the next corner. |
| Clock | DS3231 module (ZS-042) | VCC pin 1, GND pin 9, SDA pin 3, SCL pin 5 | At 0x68: the motion sensor must be at 0x69. Add it on the Devices page. |
| Ignition, latch | An optocoupler or divider for ignition (12 V never on a pin), and a latching power board | Ignition to GPIO 17 (pin 11), keep-power from GPIO 27 (pin 13), amplifier remote-on from GPIO 22 (pin 15) | Watch the level change with the key on the panel, then Add. |
| Reverse, lights | Optocouplers or dividers | GPIO 16 (pin 36), GPIO 20 (pin 38) | `body.reverse` and `body.lights`. The lights can switch night brightness. |
| Analogue | ADS1115 board, ADDR to GND | I2C bus 1 (0x48), 3.3 V | Name, unit, scale and zero per input on its panel. Named inputs show on the Engine view. |

The power draw is well under 50 mA, all from the Pi's 3.3 V rail.

## What is not in this build

- The V4 itself is unverified: the fork builds and is pinned (`pins.mk`, `patches/librtlsdr/librtlsdr.hash`), but no
  V4 has been tried on this image.
- Freeze-frame data (mode 02) and readiness monitors: the OBD broker's closed set has no mode 02 yet.
- Learning the gear ratios while driving. The table is a setting (`[drive] gears` in settings.toml, km/h per
  1000 rpm). Its defaults come from the five-speed's published ratios, and still need calibrating on the car.
- A sky plot of each satellite (GSV): the GNSS panel shows the fix and the satellites in use.
