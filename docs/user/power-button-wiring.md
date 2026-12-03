<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
# A power button

> **Not tried on a Pi or in a car.** The press logic is tested on a recorded timeline only; the wiring, the pull-up and
> the wake-up below are from the pin plan and the Pi's documentation, not from the bench. Check it with a multimeter
> before relying on it, as with [ignition-wiring.md](ignition-wiring.md) and [power-wiring.md](power-wiring.md).

An optional button on the dash or the unit's case:

| Press | What it does |
|---|---|
| **Tap** (under 2 s) | Screen off, or on again. Audio goes on playing. During the ignition's grace period it is "Stay on" instead. |
| **Hold for 2 s** | Power off: the same clean shutdown as Settings › Power › **Power off**. A software update's write finishes first, and the banner says so. |
| Hold longer | Nothing more: the shutdown has begun and is not called off. |

"Screen off" is the backlight at its floor (5 %), never fully black: the unit never leaves a screen you could not find
again in the dark. A touch on the dim screen still reaches what is under it.

## The circuit

A momentary switch (normally open) between the pin and ground. Nothing else.

```
 GPIO 5 (pin 29) ───┤ momentary switch ├─── GND (pin 30, next to it)
```

- **Never put 12 V, or any voltage, on the pin.** The switch only joins the pin to ground. A button with a lamp or an
  LED ring needs its own supply and its own two contacts.
- The pull-up is the Pi's own: **GPIO 5 is pulled up at reset** ([pi4-pin-plan.md](pi4-pin-plan.md)), so it needs no
  resistor. Pressed reads low. For a long wire (over about 2 m) or a noisy car, add 100 nF across the switch and a 1 kΩ in series with the
  pin.
- GPIO 19 (pin 35) and 21 (pin 40) are pulled down at reset. To use one, add `gpio=19=pu` (or 21) to `config.txt` on the
  boot partition first **(the line's syntax is from the Pi's config.txt documentation; not tried)**. GPIO 5 needs nothing.

## Setting it up

Settings › Power › Restart or power off › **Power button**: Off, **GPIO 5 (pin 29)**, GPIO 19 or GPIO 21. Off is the
default. A pin another role has (the ignition 17, keep-power 27, amplifier 22, reverse 16, lights 20 or, on the Devices
page, one you moved them to) is not offered, and a pin taken from it later turns the button off. The pin is read by root's
`oneauto-power` and the sensor process like the ignition's, so it takes effect after the first frame, and a
changed pin after the next start.

The pin map around it: 24 is the fan's switch ([fan-wiring.md](fan-wiring.md)), 18 the backlight's PWM, 26 the optional
power-off signal; none of those can be chosen. The sensor line in Diagnostics lists `button GPIO 5 high` released, `low` pressed.

## Behaviour worth knowing

- **Bounce**: a contact flicker under 30 ms neither ends a press nor starts one, and a press under 50 ms is ignored.
- **Held at start-up, or stuck closed**: ignored until the button has been seen open. A button that sticks shut does not
  shut the unit down at every boot; it does nothing. A press held 2 s while running does power off, as a hold should.
- **The sensor process away** (restarting): the button reads as unknown and a press during that time is lost.
- **After a power-off with the ignition on**: the Pi is halted but still powered, as for any Power off in a car with the
  keep-power latch. Cycle the key; or, on the bench, power it again. Waking a halted Pi 4 by a pin is the Pi's own
  facility (GPIO 3 to ground, header pin 5, which the pin plan notes) and the RUN pads (GLOBAL_EN) restart one; neither is wired
  or used by OneAuto.

## Why not `dtoverlay=gpio-shutdown`

The Pi's own overlay for a power button works in the kernel alone: it cannot tell a tap from a hold and does not go through
OneAuto's shutdown (audio faded, the clock saved, an update's write finished). That is from the overlay's purpose, not
checked against its README, which is not in this repository. If you add it anyway, use a different pin.
