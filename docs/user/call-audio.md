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

**Not built yet:** the guided "tap and talk" screen in Settings. The measuring and the design are done and tested, and the
setting is applied during calls, but nothing yet records the capture or writes the setting, so for now it is edited by hand.
The speech target is an approximate long-term speech shape, good to a few dB; judge it on a real microphone.
