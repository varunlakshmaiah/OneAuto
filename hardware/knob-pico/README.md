# OneAuto control knob (Raspberry Pi Pico, CircuitPython)

A Raspberry Pi Pico in a box: two rotary encoders with push buttons and five keys. To the car it is a standard USB
keyboard with media keys, so OneAuto uses it the moment it is plugged in, with no driver and no setting.

**Untested.** This was written without the hardware. It uses only CircuitPython's own `rotaryio`, `keypad` and
`usb_hid` and Adafruit's `adafruit_hid` library. Try it on a desk first: plug it into a computer and watch the keys
arrive.

Reviewed (f-install) against CircuitPython 9's HID API: code.py now waits for the USB host before making its HID
devices (in the car the Pico powers up before the Pi enumerates it, and `adafruit_hid` raises when no host is there),
and drops a report rather than stopping when the host goes away (the Pi rebooting). Still untested on hardware.
OneAuto's Settings › Vehicle › Controls can give any of its keys a hold or a double-press action besides its press,
and its Key test shows what each key does.

## What each control does in OneAuto

| Control | Sends | OneAuto |
|---|---|---|
| Encoder 1, turn | Down arrow (clockwise), Up arrow | Moves the focus down or up |
| Encoder 1, push | Enter | Select. Hold it for Back (or Home: Settings › Vehicle › Controls) |
| Encoder 2, turn | Volume up, Volume down (media keys) | Volume |
| Encoder 2, push | Play/Pause (media key) | Play or pause |
| Key: Left, Right | Left arrow, Right arrow | Moves the focus left or right, or changes a held setting |
| Key: Back | Escape | Back |
| Key: Home | Home | Home |
| Key: Mute | Mute (media key) | Mute |

Any of these can be taught to do something else in Settings › Vehicle › Controls (for example, encoder 1's turn as
the knob's "Turn: next" and "Turn: previous"). Settings › Vehicle › Devices › Control knob lists it once a key has been
pressed.

## Parts

- A Raspberry Pi Pico (or Pico W, or any RP2040 board that CircuitPython supports; the pins below are the Pico's).
- Two EC11 rotary encoders with push switches (the 5-pin type).
- Five momentary push buttons.
- Wire, and a micro-USB cable to the car's USB hub (docs/user/pi4-pin-plan.md).

No resistors are needed: the Pico's internal pull-ups are used, and every switch closes to GND.

## Wiring

| Part | Its pin | Pico pin (GP) | Pico physical pin |
|---|---|---|---|
| Encoder 1 | A | GP2 | 4 |
| Encoder 1 | B | GP3 | 5 |
| Encoder 1 | C (middle of the three) | GND | 3 |
| Encoder 1 | switch, one side | GP4 | 6 |
| Encoder 1 | switch, other side | GND | 8 |
| Encoder 2 | A | GP6 | 9 |
| Encoder 2 | B | GP7 | 10 |
| Encoder 2 | C | GND | 8 |
| Encoder 2 | switch | GP8 and GND | 11, 13 |
| Left key | | GP10 and GND | 14, 13 |
| Right key | | GP11 and GND | 15, 18 |
| Back key | | GP12 and GND | 16, 18 |
| Home key | | GP13 and GND | 17, 18 |
| Mute key | | GP14 and GND | 19, 23 |

The GND pins (3, 8, 13, 18, 23, 28, 33, 38) are all the same. Use whichever is closest. If an encoder turns the wrong
way, swap its A and B wires.

## Flashing (drag and drop, about five minutes)

1. Download CircuitPython 9 for the Raspberry Pi Pico from circuitpython.org (a `.uf2` file).
2. Hold the Pico's BOOTSEL button while plugging it into a computer. A drive named `RPI-RP2` appears. Drop the `.uf2` file
   on it. The Pico restarts as a drive named `CIRCUITPY`.
3. Download the Adafruit CircuitPython Library Bundle for version 9 from circuitpython.org/libraries. Copy its
   `lib/adafruit_hid` folder into `CIRCUITPY/lib/`.
4. Copy `code.py` and `boot.py` from this folder to `CIRCUITPY/`.
5. Unplug it and plug it in again: it is now a keyboard.

`boot.py` hides the `CIRCUITPY` drive and the serial console, so OneAuto sees only a keyboard (no USB drive appears in
Media). To change the code later, **hold Back while plugging it in**: the drive comes back.
