# Starting and stopping with the ignition

> **To be checked by someone competent in car electrics before use**, like [power-wiring.md](power-wiring.md), which has
> the full circuits, fuses and wire sizes. Nothing here has been tried in a car.

The unit starts when the key goes to accessory (ACC) or on, and shuts down cleanly a delay after the key goes off. Two
separate things do this, and both are needed:

1. **Power**: the keep-power latch (power-wiring.md §1). ACC closes a relay that feeds the Pi from the permanent 12 V, so
   the unit boots by itself. Once OneAuto is up, GPIO 27 holds the relay, so ignition off does not cut power
   in the middle of the shutdown. After the clean shutdown, GPIO 27 goes low and the relay opens: the unit draws nothing
   from the battery. There is no standby: every ignition-on is a cold boot, so the boot time is the wake time.
2. **The ignition sense**: ACC through an opto-isolator to **GPIO 17 (header pin 11)**, power-wiring.md §2.

## The ignition sense

```
 ACC 12 V ──[fuse 1 A]──[4.7 kΩ]──► opto LED (PC817) ──► car ground      (1N4148 reverse across the LED)
 Pi 3.3 V (pin 1) ──[10 kΩ]──┬──► GPIO 17 (pin 11)
                             └──► opto transistor ──► Pi ground (pin 9)   (100 nF GPIO 17 to ground)
```

- **Never connect 12 V, or a plain voltage divider, to a GPIO pin.** A pin takes 3.3 V at most; car 12 V is 14.4 V while
  charging and spikes far higher. The opto keeps the car's electrical noise off the Pi.
- With this circuit ACC on pulls the pin low: on Settings › Vehicle › Devices › **Ignition and power latch**, add the
  device and set "Inputs are on when" to **low**. Watch the level change with the key before relying on it.
- Until the device is added, OneAuto treats the ignition as always on (it never shuts down by itself).

## The shutdown delay

Settings › Power › **After the ignition** › **Grace period**: **0:00, 0:30, 1:00, 2:00, 5:00 (default), 15:00 or 30:00**.
It is the time from the key going off to the clean shutdown.

- The screen dims and a banner counts down; Android Auto stays connected. The key coming back before the end cancels it.
- The key must read off for **3 seconds** before the delay starts: ACC drops while the engine cranks, and that is not
  you leaving. With 0:00 the shutdown starts after those 3 seconds.
- Once the shutdown has begun it is not called off.
- A call, a recording or a software update keeps the unit on past the delay, each for a bounded time. **A software
  update's write is never cut**: the shutdown waits until it ends (or has made no progress for 5 minutes).
- "Stay on" on the banner extends the delay by 30 minutes. **At its end: stay on, dimmed** never powers off by itself
  (bench use).
- The car's battery cut-off (Devices › Ignition and power latch, off by default) shuts down after 30 s below the set
  voltage with the ignition off, and needs a real OBD-II battery reading.
- A ready-made latch board has its own delay: it must be longer than the grace period plus about 10 s.

## Not verified

None of this has run on the car. Check first: that the relay closes on ACC, that GPIO 27 holds it, that the reading
follows the key, and that cranking does not start the delay. An ignition that comes back after the Pi has halted but
before power is cut leaves it off until the next power cycle (power-clock.md, "Edge case").
