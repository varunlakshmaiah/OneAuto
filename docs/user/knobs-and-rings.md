# A second knob, an LED ring and a fan (software complete, simulated; untested on hardware)

This page is the wiring and the numbers for three optional parts. The decoders, the SPI byte stream and the fan curve
are in `crates/oneauto-ctl` and are unit-tested with synthetic input. The runtime that reads the pins and the Devices
entries are **not wired yet** (see the end).

## Second knob (EC11 encoder with push switch) on GPIO

Wire A, B and the switch each to a free GPIO and the common pins to ground (no resistors needed; enable the Pi's
pull-ups). A closed contact reads low. Debounce is 1 ms on A and B and 25 ms on the switch; a detent is 4 transitions
(2 for half-cycle encoders); a push under 40 ms is ignored; held 800 ms it is a long press (Back). Push is Select.

What a turn does depends on the page (`knobmap`, one table of five rows):

| Page | Default turn |
|---|---|
| Media, Android Auto | Volume |
| Map, navigation | Zoom |
| Lists, settings | Scroll |
| Radio | Tune |
| Climate | Temperature |

The table is stored as `media=volume,map=zoom,list=scroll,radio=tune,climate=temp`; a turn that does not fit a page
(zoom on the radio) is refused.

## WS2812 ring (12 to 64 LEDs) on SPI0

Data from **GPIO 10 (MOSI, pin 19)** through a 3.3 V to 5 V level shifter (74AHCT125) to the ring's DIN; ring 5 V and
GND from the supply (about 20 mA a LED at full white; the code stops at 100 %, default brightness is lower). A
1000 uF capacitor across the ring's supply and 330 ohm in series with DIN are good practice. Add `dtparam=spi=on` to
`config.txt` (this is not in the image: it adds a module to boot) and keep `core_freq` fixed, because the SPI clock
is derived from it. The stream is 2.4 MHz, three SPI bits per WS2812 bit (0 is `100`, 1 is `110`), green first,
followed by 90 zero bytes of reset; one frame is 9 bytes a LED, at most 64 LEDs (one spidev write).

Colours: ignition soft white, night dim amber (a quarter brightness), speeding orange, call green breathing, alert red
blinking four times a second. Priority: alert, call, speeding, night, ignition.

## Fan

`docs/user/fan-wiring.md` has the MOSFET wiring. The curve (`oneauto_ctl::fan`): off below 55 C (default), ramp from
35 % to 100 % at 75 C, a 3 C hysteresis so it does not chatter, 25 kHz PWM through `/sys/class/pwm` or on/off through
a GPIO's sysfs `value`. **Safe default: if the CPU temperature cannot be read the fan runs at 100 %**; if the output
cannot be written the status says "cannot be driven".

## Not done

- The runtime that reads the knob's pins (needs root to export them: a second hw file in `oneauto-power`, and a 1 ms
  thread in the sensor process), the ring and fan threads, the settings rows and the Devices-page entries.
- Context mapping in the UI (`UiInput` for the dial).
