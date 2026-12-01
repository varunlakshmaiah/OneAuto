# First run of the car image: the check list

For the first start of a newly flashed car image in the car (or on the bench with the car's parts). Each step says
what to look at on the screen and what it means. Nothing here needs SSH or a computer: if a step fails, save a
support bundle (step 12) and take it off the card's boot partition later.

Tick each line as you go.

## Before power

- [ ] The card is the car image (not the dev image): its boot partition has no `oneauto-dev` file.
- [ ] The wiring is the one in `docs/user/power-wiring.md`, checked by someone competent in car electrics: fuses in, the
      latch's relay or MOSFET, the ignition input through its optocoupler, never 12 V on a GPIO pin.
- [ ] The display, the USB DAC (or the amplifier's input), the hub and the phone's cable are plugged in.

## First start (ignition on)

1. [ ] **The splash within about 6 s** of the ignition, then Home. Slower: note the time (it is in the support
       bundle's boot times).
2. [ ] **Settings › Display:** the display's mode is the panel's own (or choose it: it asks "Keep this display
       mode?" for 10 s, and goes back by itself if the picture is gone). Brightness by day and by night.
3. [ ] **Touch:** tap the rail's keys at the four corners of the screen. Off or mirrored: Settings › Vehicle ›
       Devices › Display and touch › Calibrate (four crosses).
4. [ ] **Sound:** Settings › Sound › Output and microphone shows the DAC; play a song from Media. With an amplifier
       on the remote-on wire: no pop at the start.
5. [ ] **Phone:** connect the phone by cable: Android Auto within a few seconds. Then pair it for wireless (Settings ›
       Phone and wireless › Pair phone) and check it reconnects without the cable.
6. [ ] **Settings › Vehicle › Devices › Detect hardware:** each part fitted is found; Add all found. The Ignition and
       power latch, Reverse and lights inputs and the Reverse camera need their own panel (watch the level change with
       the key, the gear lever, the lights switch; choose the camera and check its picture).
7. [ ] **Reverse:** select reverse with Android Auto on screen: the camera within a moment, the guide lines where a
       tape measure behind the car says (Devices › Reverse camera: width and reach). Out of reverse: Android Auto back.
8. [ ] **Steering keys and the knob:** Settings › Vehicle › Controls › Key test: press each key and see what it does;
       teach any that do nothing (a press, a hold or a double press).
9. [ ] **Ignition off:** the screen dims and the banner counts down ("tap to stay on 30 min"); ignition on again
       within it: the screen is back at once. Off for good: the unit shuts down after the grace period and draws
       nothing afterwards (the latch released).
10. [ ] **Crank the engine** with the unit on: no dimming, no restart (the 3 s debounce).
11. [ ] **Clock:** the status bar's time is right (or marked unverified until GNSS, an RTC or your confirmation:
        Devices › Clock module).
12. [ ] **Support bundle:** Settings › System › About › Save a support bundle. It is on the card's boot partition in
        `ONEAUTO-SUPPORT/` (and on the data partition): read it on a computer. No network names, passphrases, phone
        or sensor identifiers or positions are in it.

## Afterwards

- [ ] Drive a week with the unit as is before changing more than one thing at a time.
- [ ] Any problem: a support bundle the same day, and a note of what was on screen.
