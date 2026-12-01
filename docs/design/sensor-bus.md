# The sensor bus: OneAuto's own small CAN network

The maintainer wants "our own small network": a private CAN bus, **physically separate from the car's**, on which small
sensor nodes publish data, "so we can add any number of sensors without programming much". A node says what it is and
what it measures (it *announces* itself); OneAuto lists it on Settings › Vehicle › Devices › Sensor bus nodes and
publishes its values as channels, which the Drive views show. Adding a sensor means flashing the reference firmware
with a different list of values; OneAuto needs no change.

Status: protocol, OneAuto's side and a simulator are written and tested in software
(`crates/oneauto-can/src/bus.rs`, `sim.rs`). The reference node firmware (`hardware/sensor-node/`) is **untested**.

## Wiring

```
 Pi 4 + dual CAN HAT                  node 1              node 2                 node n
 ┌──────────────┐                  ┌─────────┐         ┌─────────┐            ┌─────────┐
 │ can1 CANH ───┼──────────────────┼─ CANH ──┼─────────┼─ CANH ──┼── ... ─────┼─ CANH   │
 │ can1 CANL ───┼──────────────────┼─ CANL ──┼─────────┼─ CANL ──┼── ... ─────┼─ CANL   │
 │ 120 Ω ON     │  twisted pair    └─────────┘         └─────────┘            │ 120 Ω   │
 └──────────────┘                                                             └─────────┘
       switched, fused 12 V ──────── each node: its own regulator (12 V to 5 V or 3.3 V) ────────
```

- **Never joined to the car's bus.** The sensor bus has its own two wires from the HAT's second channel (`can1`). It
  shares only the ground with the car. No wire of it goes to the OBD port or any of the car's modules.
- **Twisted pair** for CANH and CANL (a pair from Cat5 cable is fine), one line from end to end, short stubs
  (under 30 cm) to each node: a line, not a star.
- **Two 120 Ω terminators**, one at each end of the line: the HAT's own jumper on `can1` (switched on for the
  sensor bus; it stays **off** on `can0`, the car's channel, because the car's bus is already terminated) and one
  at the far node. Measured between CANH and CANL with everything off: about 60 Ω.
- **Power**: a switched (ignition) 12 V feed with its own fuse (2 A is plenty for a dozen nodes), and a regulator
  in each node (a small buck converter to 5 V or 3.3 V; a linear regulator wastes heat at 12 V in). Nodes and the Pi
  share the ground.
- **Bit rate**: 500 kbit/s. At that rate a 40 m line is the limit; a car needs a few metres.
- **Transceivers**: 3.3 V ones (SN65HVD230, TJA1051T/3) with an ESP32; an MCP2515 module (with a TJA1050, 5 V) with a
  board that has no CAN controller of its own.

**Marking the sensor bus (a step on a computer, never from the screen).** Which interface may ever transmit is root's
decision, not OneAuto's (security review 0.12.0, C1): nothing OneAuto does, even a compromised OneAuto, can turn
listen-only off on the car's bus. To mark `can1` as the sensor bus:

1. Power the unit off and put its card in a computer.
2. On the card's boot partition (the small FAT one the computer shows), make a text file named `oneauto-canbus.txt`
   holding one line: `can1` (or `can0`, `can2`, `can3`: the HAT channel wired to the sensor bus, **never** the one
   wired to the car).
3. Put the card back and power on. Root reads the file once a boot, read-only; the kernel log says
   `oneauto-canup: the sensor bus (may send): can1`.

Without that file (the default), every CAN interface comes up listen-only and nothing is ever sent, whatever the
Devices page says. Then, on the Devices page, make `can1` the sensor bus: Settings › Vehicle › Devices › CAN interfaces,
tap "can1: the car's bus" twice (the second tap confirms: "only if wired to the sensor bus"). An interface the file
doesn't name stays listen-only even if the page calls it the bus, and the page says it was refused. To undo the mark,
delete the file (or empty it) on a computer.

## Protocol (version 1)

Classic CAN, 11-bit identifiers, 500 kbit/s. An identifier is `kind << 6 | node`:

| Kind | Identifier | From | Data |
|---|---|---|---|
| 1 HOST | 0x040 + node | OneAuto | `[0x01]`: announce again. Node 63 is every node. |
| 2 VALUE | 0x080 + node | node | `[index, raw (i32, little-endian, 4 bytes), flags]`: value = raw × 10^exp; flags bit 0 = sensor fault (no value) |
| 4 HEARTBEAT | 0x100 + node | node | `[state, uptime s (u16 LE), values, uid (u32 LE)]`, once a second |
| 6 ANNOUNCE | 0x180 + node | node | the node's description in parts, below |

Node identifiers are **1 to 62** (0 is OneAuto, 63 means every node). A lower identifier wins arbitration, so values
go before heartbeats and announces.

**Announce parts**, each one frame `[part, ...]`, sent at power-up and whenever OneAuto asks:

| Part | Data | Meaning |
|---|---|---|
| 0x00 | `[values, fw major, fw minor, uid (u32 LE)]` | the node |
| 0x01–0x03 | 7 characters each | the node's name (up to 21 characters, ASCII) |
| 0x10 + i | `[unit, exp (i8), period ms (u16 LE), flags]` | value i (0 to 7) |
| 0x20 + 2i + k | 7 characters each | value i's name (up to 14 characters) |
| 0x30 + 4i + k | 7 characters each | value i's suggested channel (up to 28 characters; none: no part) |
| 0x7F | `[parts before it, sum of their bytes mod 256]` | the end |

A name or channel shorter than its parts simply sends fewer parts. OneAuto keeps an announce only if the end frame's
count and sum match; otherwise it asks again.

**Units** (the unit byte): 0 none, 1 °C, 2 bar, 3 kPa, 4 V, 5 A, 6 %, 7 rpm, 8 km/h, 9 L, 10 L/h, 11 degrees, 12 g,
13 lux, 14 ppm, 15 Pa.

**Suggested channels** are OneAuto's channel names (`oneauto_sensors::chan::CHANS`): for example
`engine.oil_temp_c`, `engine.oil_press_bar`, `engine.egt_c`, `cabin.temp_c`, `ambient.temp_c`, `fuel.level_pct`.
On the Devices page the maintainer keeps the suggestion, picks another channel with the same unit, or turns the value off.

**Timing**: a heartbeat every second; each value at its own period. OneAuto shows a node offline 3 s after its last
heartbeat; a value goes stale on the Drive views by its channel's own timeout.

**Identifiers without collisions.** Each node has a fixed 32-bit uid (from its chip: the ESP32's MAC, the Pico's
flash id). Its node identifier is set by the maintainer (the firmware's serial console: `id 21`, kept in flash); out of
the box it is derived from the uid (1 to 62), so most nodes start different. Two nodes with one identifier both
send the same CAN identifiers with different data: their frames collide (bit errors, retries), and OneAuto, hearing
two uids on one identifier, marks the node **conflict** on the Devices page with both uids: set another identifier
on one of them.

**What OneAuto sends.** Only the announce request (HOST 0x01), only on the interface root marked as the sensor bus (above),
only once the bus has settled (three heartbeats over two seconds at least), and never on an interface where any frame
that isn't the sensor bus's was ever heard, the very first included (it might be the car's): one such frame stops all
sending until the next start. It never speaks first.

**Load**: 60 nodes, each with two values at 10 Hz and a heartbeat, is about 1300 frames a second, about 28 % of
500 kbit/s.

## Adding a sensor

1. Flash the reference firmware (`hardware/sensor-node/`) with its values list edited: a name, a unit, an exponent,
   a period and a suggested channel each.
2. Wire it to the bus (CANH, CANL, ground, switched 12 V through its regulator).
3. Settings › Vehicle › Devices › Sensor bus nodes: it appears with its values; keep the suggestions or change them.

## Simulator

Settings › Vehicle › Devices › CAN interfaces › Simulator: on. `sim1` carries three fake nodes: an oil sender (12:
temperature and pressure), an EGT probe (20) and a cabin node (33: temperature and a humidity with no channel
suggested). Their values reach the Drive views' Engine tiles.
