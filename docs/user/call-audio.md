# Call audio: echo, noise and the microphone's own tone

Settings > Sound > **Phone calls > Call clean-up** (on by default) removes the speakers' echo from your voice (an adaptive
filter that listens to what the phone sends to the speakers, and stops adapting while you talk over it), the steady road and
fan noise (a minimum-statistics noise suppressor), and rumble below 100 Hz. All of it is plain Rust in `oneauto-dsp`
(`callclean.rs`), no model and no extra package. Tested on synthetic echo (more than 15 dB of echo removed after a few
seconds, speech kept within 3 dB during double talk) and synthetic noise (about 8 dB less); the settings need a real car.

## Microphone auto-EQ

A cheap or badly placed microphone can sound dull or boomy. `call_mic_eq` in settings.toml holds seven whole-dB
corrections for the 125 Hz to 8 kHz octave bands (for example `"0,-3,2,0,4,0,0"`; empty is flat; at most 9 dB per band; bands
too near half the call's sample rate are left alone). The corrections run before everything else on the call's microphone.

The numbers come from `oneauto_dsp::mic_eq_measure` and `mic_eq_design`: capture two seconds or more of a person talking, or
of pink noise played near the microphone (`MicEqTarget::Pink`), and the design returns the corrections that bring the
octave-band shape toward the target without changing the overall level. A capture that is too short, too quiet or clipped is
refused with a plain reason. Tested on synthetic pink noise through a dull, bumpy microphone (the spread between bands
drops by more than 40 %).

### Calibrate microphone (tap and talk)

Settings > Sound > Phone calls > **Calibrate microphone** opens the guided page. Press **Start**, then talk in your normal voice
for 8 seconds, as on a call (read a few lines aloud; sit as you drive, music off). The level bar shows your voice (it should
get past a third of the bar without reaching the end) and the time bar fills. At the end the corrections are measured and saved
at once; the page lists them ("4 kHz -3 dB, ..."), or says "No correction needed". **Cancel** (or Back) throws the capture away.
**Reset** puts the setting back to none. The page records the raw microphone, before any earlier correction or the call
clean-up, so calibrating again starts from the real microphone.

The page refuses, and changes nothing, when the capture is too short, too quiet ("speak up or move closer"), or clipped
("speak softer or further away"); it says "No microphone" when no sound card can record (plug in a USB sound card or
microphone), and "A call is on" while a call holds the microphone. The correction is applied to calls whether or not **Call
clean-up** is on.

Software complete, tested on synthetic captures and rendered in the simulator; not tried on a real microphone. The speech
target is an approximate long-term speech shape, good to a few dB; judge it on a real microphone.
