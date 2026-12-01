# Power wiring: the latch, the ignition input, the amplifier and the fuses

> **To be checked by someone competent in car electrics before use.** This is a design written without the car or
> the parts at hand: no value here has been measured, and nothing has been built. A mistake on a car's 12 V can start
> a fire or flatten the battery. Have a qualified auto electrician check the circuit, the wire gauges and the fuses
> against the actual car (the reference car, a 2016 compact sedan) before anything is connected.

The pins are those of `docs/user/pi4-pin-plan.md` and `settings::DEFAULT_PINS`; the Devices page can move each role to
another free pin. What the software does with them is `docs/design/power-clock.md` and `crates/oneauto/src/power/`.

| Role | GPIO (BCM) | Header pin | Direction | Software |
|---|---|---|---|---|
| Ignition sense | 17 | 11 | input | `body.ignition`, through the sensor process; debounced 3 s (cranking) |
| Keep-power (latch) | 27 | 13 | output | high once "Ignition and power latch" is added; low after a clean power-off (root's `release`) |
| Amplifier remote-on | 22 | 15 | output | high 250 ms after the audio device opens, low 150 ms before it closes (`power::amp`) |
| Reverse sense | 16 | 36 | input | `body.reverse`: the reverse camera |
| Illumination sense | 20 | 38 | input | `body.lights`: night brightness |
| Ground | — | 6, 9, 14 … | | one ground point, at the Pi's supply |

All three inputs are on pins the Pi pulls down at reset, and every output pin is pulled down at reset too: a Pi that
has not started (or has died) drives nothing, so the latch lets go and the amplifier stays off.

## 1. The supply and the latch

The car's three feeds (ISO connector, as on the reference car's harness adaptor **(to verify against the adaptor's pin-out)**):
- **Permanent 12 V** (battery, "B+", usually yellow): powers the unit through the latch.
- **Switched 12 V** (accessory/ignition, "ACC", usually red): only senses the ignition and starts the unit.
- **Ground** (black).

```
 Permanent 12 V ──[F1 5 A]──► relay contact (NO, ≥ 10 A) ──► latched 12 V ──► car-rated 12 V → 5.1 V buck (≥ 4 A) ──► Pi USB-C

 Permanent 12 V ──[F2 1 A]──► relay coil (12 V; flyback diode D3 across it) ──► collector of Q1 (NPN, BC337)
                                                                               emitter of Q1 ──► ground

 Q1's base, an OR of two drives, with 47 kΩ from the base to ground:
   ACC 12 V ──[F4 1 A]──[10 kΩ]──►|── D1 (1N4148) ──► base      (the ignition closes the relay by itself)
   GPIO 27 ──[1 kΩ]─────────────►|── D2 (1N4148) ──► base      (the Pi holds it once OneAuto is up)
```

In words: either the ignition (ACC) or the Pi's keep-power pin turns Q1 on, and Q1 closes the relay that feeds the
converter from the permanent 12 V. With ACC off and GPIO 27 low, Q1 is off and the relay opens.

How it behaves:
1. **Ignition on:** ACC turns Q1 on through D1 and the relay closes; the converter starts and the Pi boots.
2. **OneAuto up:** once "Ignition and power latch" is added on the Devices page, root's `oneauto-power` drives
   GPIO 27 high: Q1 holds the relay closed by itself.
3. **Ignition off:** ACC drops, the relay stays closed through GPIO 27 and Q1; OneAuto's grace period runs (dimmed screen),
   longer if a call, an update or a recording holds it, or "Stay on" was tapped.
4. **Shutdown:** OneAuto shuts down cleanly, root powers off, and init's `release` drives GPIO 27 low after the data
   partition is read-only: the relay opens and the unit draws nothing from the battery.
5. **Pi dead or never started:** GPIO 27 is pulled down at reset, so the relay opens as soon as ACC is off.

Design notes:
- A **P-channel MOSFET high-side switch** (e.g. a logic-level P-MOSFET rated ≥ 30 V, ≥ 10 A, with an NPN driving its
  gate through a 10 kΩ / 100 kΩ divider from 12 V, Q1 pulling the gate down) can replace the relay: silent and no coil current (the relay coil
  draws about 30 to 70 mA while the unit runs). Either way the switch must carry the converter's input current with
  margin (4 A at 5 V is about 2 A at 12 V; more with the hub and the display on the same feed).
- The **buck converter** must be a car-rated one (load-dump and reverse-polarity protected, or add a TVS diode, e.g.
  SMBJ24A, across its input and a series Schottky): a car's 12 V reaches 14.4 V charging and spikes far above that.
- A ready-made **"Pi car power" latch board** (a timer relay with ignition sense) does the same: then GPIO 27 is its
  "keep on" input and its own delay must exceed OneAuto's grace period.

## 2. The ignition input (opto-isolated)

```
 ACC 12 V ──[F4]──[4.7 kΩ, ¼ W]──┬──► anode  ┐
                                 │           │ PC817 (or similar) optocoupler LED
                       1N4148 reverse ◄──────┘ cathode ──► car ground
                       across the LED (protects it from reverse voltage)

 Pi 3.3 V (pin 1) ──[10 kΩ]──┬──► GPIO 17 (pin 11)
                             │
                   opto transistor collector
                   opto transistor emitter ──► Pi ground

 With the LED lit (ACC on) the transistor pulls GPIO 17 low: set "Inputs are on when: low" on the Devices page.
 Or put the opto's transistor between 3.3 V and the pin with a 10 kΩ pull-down: then the input is on when high.
```

- The LED current is (12 V − 1.2 V) / 4.7 kΩ ≈ 2.3 mA (about 3 mA at 14.4 V): enough for a PC817 with CTR ≥ 50 % at the
  Pi side's 0.33 mA. A 100 nF capacitor from GPIO 17 to ground filters spikes; the software debounces too.
- The opto keeps the car's ground noise and spikes off the Pi entirely. **Never** put 12 V, or a plain divider without
  a clamp, on a GPIO pin: the pins take 3.3 V at most and are not 5 V tolerant.
- The reverse (GPIO 16) and illumination (GPIO 20) senses are the same circuit, fed from the reverse lamp's and the
  dash illumination's wires (their own 1 A fuses, F5 and F6). The illumination wire may be PWM-dimmed by the car: the
  100 nF capacitor and the software's level reading take its average.

## 3. The amplifier's remote-on

```
 GPIO 22 (pin 15) ──1 kΩ──► base of Q3 (NPN, BC337) ; emitter ── ground
 relay coil (12 V, flyback diode across it) from the latched 12 V to Q3's collector
 relay contact: latched 12 V ──[fuse F3 1 A]──► amplifier's REM input
```
- The amplifier's REM input draws little, but through a relay (or a small high-side switch) the Pi's pin never sees
  12 V. OneAuto switches it on 250 ms after the audio device opens and off 150 ms before the device closes for the
  shutdown, so neither the DAC's open nor its close is heard (root's `a` and `m` requests).
- The amplifier's own power comes straight from the battery through its own fuse (its manual's rating, at the battery
  end): not through the latch.

## 4. Fuses and wire

| Fuse | Where | Rating | Protects |
|---|---|---|---|
| F1 | permanent 12 V, at the feed | 5 A (blade, mini) | the latch, the converter, the hub's supply |
| F2 | permanent 12 V, the relay coil | 1 A | the coil and Q1 |
| F4 | ACC, at the feed | 1 A | Q1's ACC drive and the ignition opto |
| F3 | amplifier REM | 1 A | the REM wire |
| F5, F6 | reverse and illumination senses | 1 A each | the opto inputs |
| amplifier | at the battery | the amplifier's own rating | its power wire |

- Fuses go as close to where the feed is taken as possible. Wire: 1.0 mm² for the 5 A feed, 0.5 mm² for sense and
  REM wires; automotive-grade (FLRY) insulation.
- Every ground to one point (the converter's input ground, bonded to the chassis near the head unit): no ground loops
  between the Pi, the DAC and the amplifier, which would hum.

## 5. What the software checks, and what it cannot

- The cranking brown-out: ACC drops for a second or two while the engine cranks; OneAuto waits 3 s of "off" before
  its grace period starts, and the Pi's own under-voltage flag must last a minute before a shutdown.
- The car's battery: with a battery voltage channel (`elec.batt_volts`, from a real OBD-II adapter: never the simulator's)
  and the cut-off set (Devices › Ignition and power latch, off by default), 30 s below it with the ignition off shuts
  down even in "stay on" mode. Not during an update's write.
- It cannot see the latch itself: if GPIO 27 does not hold the relay, the unit simply loses power at ignition off.
  Check that first (hardware check in CHANGELOG.md).
