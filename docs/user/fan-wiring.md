# An optional temperature-controlled fan

OneAuto does not run a fan by itself. A **plain 5 V fan** wired to the header's 5 V and ground pins just spins all the
time at one speed, and no software can change that: it has no control pin. If you want a fan that comes on only when the
Pi is warm, switch it from a spare GPIO with a small transistor, and let the kernel's `gpio-fan` driver turn it on and
off by temperature. This is optional; the base kit needs none of it.

The Pi is overclocked in this image (2 GHz) and sits in a car, so a fan or a heatsink case is recommended anyway
([hardware-guide.md](hardware-guide.md)). A fan that runs only above 60 °C is quieter and lasts longer.

## What you need

| Part | Notes |
|---|---|
| Logic-level N-channel MOSFET | **AO3400** (small, surface mount, fine for a fan up to about 1 A) or **IRLZ44N** (through-hole, 5 V gate drive is plenty). It must turn on fully at 3.3 V on the gate: an ordinary IRF-type MOSFET does not |
| 100 Ω resistor | Between GPIO 24 and the gate: limits the pulse when the gate charges |
| 10 kΩ resistor | From the gate to ground (pull-down): keeps the fan off while the Pi boots and the pin floats |
| Diode, e.g. 1N5819 or 1N4001 | Across the fan, the flyback diode: a fan is a coil, and switching it off makes a voltage spike that can damage the MOSFET |
| Your 5 V fan | Two wires (red, black); a three- or four-wire PC fan works too if you use only its red and black wires |

## Wiring

GPIO 24 is **pin 18** on the header ([pi4-pin-plan.md](pi4-pin-plan.md): free). The MOSFET switches the fan's ground side
(a "low-side switch"):

```
 Pi pin 2 or 4 (5 V) ───────────────┬───────────── fan red (+)
                                    │
                                 ┌──┴──┐
                                 │ fan │   diode across the fan:
                                 └──┬──┘   cathode (the stripe) to +5 V,
                                    │      anode to the MOSFET's drain
                                    ├────── drain (D)
 Pi pin 18 (GPIO 24) ─[100 Ω]──┬────────── gate (G)      MOSFET
                               │                         source (S)
                           [10 kΩ]                          │
                               │                            │
 Pi pin 6 or 9 (GND) ──────────┴────────────────────────────┘
```

1. Remove the fan's black wire from the ground pin: the fan's black wire now goes to the MOSFET's **drain**.
2. The MOSFET's **source** goes to a ground pin (pin 6, 9, 14, 20, 25, 30, 34 or 39).
3. GPIO 24 (pin 18) goes through the **100 Ω** resistor to the **gate**; the **10 kΩ** resistor joins the gate to ground.
4. The **diode** goes across the fan's two wires, the stripe (cathode) on the +5 V side.
5. The fan's red wire stays on a 5 V pin (pin 2 or 4).

Check the MOSFET's pin order in its datasheet (gate, drain and source differ between the AO3400 and the IRLZ44N) before
you power it. The GPIO only carries a few milliamps into the gate; the fan's current goes through the MOSFET and never
through the Pi's GPIO. Keep the fan's current within what the 5 V pins and your 5 V supply can give (a small 5 V fan
takes 0.1 to 0.3 A).

## The `config.txt` line

Add this line to `config.txt` on the card's boot partition (the FAT volume you also use for `headunit.crt`; on a Mac it
shows up as `NO NAME`):

```
dtoverlay=gpio-fan,gpiopin=24,temp=60000
```

- `gpiopin=24` is the GPIO the fan's MOSFET is on (BCM number 24, header pin 18).
- `temp=60000` is the temperature at which the fan comes on, in thousandths of a degree Celsius: 60000 is 60 °C. The
  overlay's default hysteresis switches it off again a few degrees lower.

The `gpio-fan` overlay is part of the firmware's overlay set, so it is already in the image, and its driver
(`CONFIG_SENSORS_GPIO_FAN`) is a module that OneAuto loads after the first frame with the sensor drivers. Both were added
for this document; the line is commented out in the image's `config.txt` until you fit the parts. Use the exact
parameter names above: the overlay ignores a wrong one and the fan then never switches. After a reboot, `cat
/sys/class/hwmon/hwmon*/name` (on the dev image) lists `gpio_fan` when the driver bound.

Give the GPIO to nothing else: leave GPIO 24 unassigned under Settings › Vehicle › Devices (it is on the list of pins the
GPIO roles may take).

## Not verified

This wiring and the overlay's parameter names have not been tried on the maintainer's Pi (software only so far). Test the
circuit first on the bench with the fan connected: warm the Pi (a stress run, or set `temp=40000` for the test) and the
fan should come on and go off by itself; a fan that is always on means the MOSFET is wired the wrong way or the gate
pull-down is missing.
