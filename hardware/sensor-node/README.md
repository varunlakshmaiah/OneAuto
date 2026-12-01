# OneAuto sensor-bus node (ESP32 + SN65HVD230)

A reference node for OneAuto's own sensor bus (`docs/design/sensor-bus.md`): one DS18B20 temperature probe and one analogue
input, the announce, the heartbeat and the values, as the protocol says.

**Untested.** Written without the hardware. It uses the ESP32's own CAN controller (TWAI) through the ESP-IDF driver
that the Arduino-ESP32 core includes, so the only extra part is a 3.3 V transceiver. Try it on a desk first: two
nodes and the Pi's `can1` (made the sensor bus on the Devices page) on a short twisted pair with both terminators,
then `candump can1` on the Pi shows the heartbeats (`10C#...` for node 12) once a second.

## Parts

- An ESP32 board (any with the classic ESP32, S3 or C3; check the pins).
- An SN65HVD230 (or TJA1051T/3) transceiver board: 3.3 V, CANH and CANL out.
- A DS18B20 with a 4.7 kΩ pull-up from its data to 3.3 V.
- A buck converter, 12 V to 5 V (into the board's 5 V pin), fed from the bus's switched, fused 12 V.
- A 120 Ω resistor between CANH and CANL **only on the node at the far end** of the bus.

## Wiring

| ESP32 | To |
|---|---|
| GPIO 5 | transceiver D (TXD) |
| GPIO 4 | transceiver R (RXD) |
| 3.3 V, GND | transceiver VCC, GND; DS18B20 VDD, GND |
| GPIO 15 | DS18B20 data (4.7 kΩ to 3.3 V) |
| GPIO 34 | the analogue input (0 to 3.1 V; a divider for more) |
| 5 V, GND | the buck converter's output |

## Build

Arduino IDE or `arduino-cli`: board "ESP32 Dev Module", libraries **OneWire** and **DallasTemperature**. Open
`sensor-node.ino`, set `NAME` and the `VALUES` list, upload.

## Its identifier

Out of the box the node's identifier (1 to 62) comes from the chip, so two nodes rarely clash. To set it: open the
serial monitor at 115200 baud, type `id 21` and Enter; it is kept in flash and the node restarts. If two nodes share
one, the Devices page shows the node as **conflict** with both uids.

## Another sensor

Edit `VALUES` (a name, a unit, an exponent, a period and a suggested OneAuto channel each, up to 8) and `read()`.
OneAuto lists the new values by themselves.
