# Architecture decision records

Short records of the decisions that shape OneAuto. Code comments often cite the design rulings by number (`R11`,
`R56`, `D7`, ...); the table maps the most important ones to a record here. Numbers that are not listed refer to
smaller implementation rulings whose reasoning is in the comment itself or in the design documents.

| ADR | Decision | Rulings |
|---|---|---|
| [0001](0001-own-android-auto-stack-in-rust.md) | Own Android Auto stack in Rust | R2–R7 |
| [0002](0002-docker-is-the-test-environment.md) | Docker is the canonical test environment | R11 |
| [0003](0003-video-pacing.md) | Video is paced on the display's vblank | R8–R10, R15 |
| [0004](0004-in-process-audio-mixing.md) | Audio is mixed in-process into one ALSA device | R18, R23 |
| [0005](0005-buildroot-read-only-root.md) | A Buildroot image with a read-only root | R55–R61, R57b |
| [0006](0006-dev-and-car-images.md) | Two images: dev and car | R56, R56a |
| [0007](0007-untrusted-input-in-restricted-processes.md) | Untrusted input is parsed in restricted processes | R144, R145, R148, R160 |
| [0008](0008-over-the-air-updates.md) | Over-the-air updates with tryboot and signed bundles | D1–D11 |
| [0009](0009-head-unit-certificate.md) | The head-unit certificate | D12 |
| [0010](0010-lgpl-decode-only-ffmpeg.md) | FFmpeg is built LGPL and decode-only | R140, R162 |
