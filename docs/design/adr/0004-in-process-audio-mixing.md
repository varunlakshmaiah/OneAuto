# ADR 0004: Audio is mixed in-process into one ALSA device

Status: accepted. Rulings: R18, R23.

## Context

Android Auto sends media, guidance, system and call audio as separate streams that must duck each other.

## Decision

OneAuto mixes all streams itself into a single ALSA playback PCM (no `dmix`, no sound server). Ducking ramps take
100 ms down and 1 s up; jitter buffers start a stream at 40 ms and cap it at 250 ms.

## Consequences

Exact ducking, one ALSA client, nothing to configure in the image, and a mixer that is unit-tested in the
container. An external DSP profile and the call path are stages of the same mixer.
