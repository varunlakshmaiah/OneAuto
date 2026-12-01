# ADR 0003: Video is paced on the display's vblank

Status: accepted. Rulings: R8–R10, R15.

## Context

Phones send H.264 frames in bursts with jitter. Showing each frame as soon as it is decoded gives visible judder;
a fixed two-frame queue anchored on the first frame drifts and can freeze under clock drift.

## Decision

Decoded frames go into a small queue drained once per vblank. Playback starts at a fixed depth, or with one frame
after a short prebuffer timeout. When the queue's minimum depth over the last two seconds stays above the start depth,
the oldest frame is dropped once, so latency returns to about two frames instead of only ever growing.

## Consequences

Smooth motion with latency near 33 ms at 60 Hz and a bounded touch-to-photon delay. Late and dropped frames are
counted and shown in the diagnostics.
