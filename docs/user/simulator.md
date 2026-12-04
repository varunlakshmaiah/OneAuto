# Desktop UI simulator (PNG-frame mode)

`tools/sim.sh` draws the head unit's screens on a Mac or Linux PC with Docker and no Pi: the same Slint software renderer,
fonts and demo data the Pi uses, written as PNGs to `target-renders/` (and opened on macOS).

- `tools/sim.sh` (or `all`): every screen in both sizes (800x480, 1920x1080), including the navigation, dashcam, climate and
  camera pages and the styled subtitles; same as `tools/ui-preview.sh`.
- `tools/sim.sh cores`: Home, Media, Settings, Apps, Map and Android Auto beside the next-turn card (Split and Strip) in all
  five cores and their colour schemes.
- `tools/sim.sh settings` and `tools/sim.sh update`: those page sets only.

Not built: a live window you can click. That needs a desktop windowing backend for Slint (winit) behind a cargo feature,
and the oneauto crate also needs GStreamer on the host; neither was added, since it could not be tried here. Scripted inputs
are the render tests' (`crates/oneauto/tests/render.rs`); add a screen there and it appears in the output.
