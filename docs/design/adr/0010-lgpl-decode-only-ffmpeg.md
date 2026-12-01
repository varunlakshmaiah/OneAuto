# ADR 0010: FFmpeg is built LGPL and decode-only

Status: accepted. Rulings: R140, R162.

## Context

Local media playback needs many codecs; OneAuto is GPL-3.0-or-later and images are redistributed.

## Decision

Use GStreamer with gst-libav on FFmpeg, built decode-only with no GPL or non-free components, no programs and no
devices. Hardware decoders handle H.264 and HEVC; DRM radio (xHE-AAC) is not built because of its licensing.

## Consequences

The image stays small and its licences compatible; `tools/br.sh release` ships the corresponding source with
every release.
