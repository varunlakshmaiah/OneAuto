# Bluetooth OBD-II adapters, BLE tyre sensors and the Climate profile (simulated; untested on hardware)

## Bluetooth OBD-II adapters

- **Classic ELM327 clones** (Serial Port profile, RFCOMM channel 1, as before) and **BLE clones** (GATT service FFF0
  with FFF1 to notify and FFF2 to write, or FFE0 with the single FFE1). The broker (`oneauto-obd`) opens either; the
  BLE link follows the negotiated MTU (writes of MTU-3 bytes, 20 by default) and writes without response when the
  characteristic offers it. The engine is unchanged: it talks to a `Link`.
- `oneauto_obd::btdev` has the scan list (names containing OBDII, OBD2, ELM327, VEEPEAK, VGATE, ICAR, OBDLINK, VLINK,
  VIECAR, KONNWEI, CHX, FIXD, OBDCHECK first, then any BLE serial or SPP device that is not a phone), the PIN walk
  (1234, 0000, 6789, 1111; BLE needs none), the reconnect backoff (2, 4 ... 60 s) and the plain-words status lines.
- The recorded conversation `crates/oneauto-obd/tests/fixtures/elm327-clone.txt` (echo, NULs, `?`, SEARCHING...,
  UNABLE TO CONNECT, BUS INIT: ERROR, NO DATA) is replayed over both transports' shapes. It is hand-written from the
  behaviour of these clones, not captured from a device.

## BLE tyre sensors

Decoded in `oneauto_sensors::ble::decode`; the reading becomes the same `Line::Tpms` as the 433 MHz path, so the Tyres
pairing page, units and alerts apply unchanged.

| Family | Source | Status |
|---|---|---|
| Generic "TPMS" (18 bytes: id, pressure u32 LE thousandths kPa, temp u32 LE hundredths C, battery, alarm) | Theengs Decoder `TPMS_json.h` | Positions read from the decoder's text; no hardware |
| "BR" (name starts with BR; 7 bytes: volts x10, temp, pressure u16 BE in tenths of psi absolute) | Theengs Decoder `TPMSBR_json.h` | Positions from the decoder; byte length and signed temperature are my reading: **best-effort** |

Input is bounded (data at most 64 bytes, name 32) and a 20 000-case mutation test checks it never panics or yields an
out-of-range value. Other families are not implemented.

## Climate profile

`crates/oneauto-can/fixtures/climate.profile` documents the format (**example, not a real vehicle**). `show` lines bind
DBC signals to `climate.*` channels through the normal DBC mapping; `send` lines name the signals a change is written
to, and `Profile::frame` builds a frame carrying only that signal. The car's own bus stays listen-only: sending is
meant only for an interface set to the `bus` role. Not wired yet: the engine command, the process loading `*.profile`
files, and the Climate page.
