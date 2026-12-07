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

## In OneAuto (settings and screens)

- Settings > Vehicle > **Knob and ring**: second knob on or off, what a turn does (three tables), the ring on or off and its brightness. The pins, the LED count and the fan's two temperatures are on Settings > Vehicle > Devices > Control knob and > Fan and LED ring, and the fan's on Settings > Power > Cooling fan. All are in the `[parts]` table of `settings.toml`.
- Turning something on writes OneAuto's `parts` file and asks root (`oneauto-power`, request `i`) to export the pins: inputs for the knob, an output for the fan (GPIO 24, high above the curve), each only from the free pins (5, 19, 21, 24, 26). The knob's pull-ups are config.txt's `gpio=19,21,26=pu` (commented in the default image: remove the `#`). The knob is read from sysfs every millisecond by one thread; with no pins it says so on Devices.
- The ring needs `dtparam=spi=on` in `config.txt` (commented in the default image) and `oneauto-modules` loads `spidev` at boot only if the ring was on at the last start, so **switch the ring on, restart, then it lights**. SPI0 is the CAN HAT's bus: use one or the other (and a ring needs `/dev/spidev0.0`, which a SPI CAN HAT overlay replaces).
- Turn table presets: Default, Scroll everywhere, Volume first; a table of your own can be typed into `knob_map`. A turn on Climate is the temperature, on the map the zoom, on the radio a seek.

## Not done / simulated

- Nothing has met the real parts. The fan uses on and off only (the PWM output of `oneauto-ctl` is not wired); the ring's speeding colour follows the map's speed-limit sign only while guiding.
