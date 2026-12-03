# Offline maps and navigation (design, 0.18.0)

Goal: a complete offline map: vector maps, place search, routing, turn guidance and spoken directions, with the map
data **never in the image**. Anyone builds or downloads the region they want and copies it to the unit. Navigation
inside Android Auto stays the phone's; this works with no phone and no data.

## 1. Map packs

A pack is a folder in `maps/` on Internal storage (the music partition, p4, written from a computer) or on a USB drive:

```
maps/<id>/manifest.json   what the pack is (below)
maps/<id>/tiles.pmtiles   the map: vector tiles (Mapbox Vector Tile, Protomaps basemap schema v4) or raster PNG tiles
maps/<id>/route.oar       the road graph for routing (oneauto-route)
maps/<id>/search.oas      the place index (oneauto-search)
```

`tiles.pmtiles` alone is a valid pack; route and search are optional (no routing without `route.oar`). A loose
`maps/*.pmtiles` file (today's layout) keeps working as a tiles-only pack with the file stem as its id.

`manifest.json` (UTF-8, at most 16 KiB, every field validated; unknown fields ignored):

```json
{ "format": 1, "id": "bengaluru", "name": "Bengaluru", "bbox": [77.3, 12.7, 77.9, 13.2],
  "created": "2026-12-03", "source": "OpenStreetMap 2026-12-01",
  "tiles":  { "file": "tiles.pmtiles", "kind": "mvt", "minzoom": 0, "maxzoom": 15, "sha256": "..." },
  "route":  { "file": "route.oar",  "profile": "car", "sha256": "..." },
  "search": { "file": "search.oas", "sha256": "..." },
  "attribution": "© OpenStreetMap contributors (ODbL)" }
```

`kind` is `"mvt"` or `"png"`. `sha256` is checked by `oneauto-mappack verify` on a computer and by the Maps screen's
Check action, never at boot. Reads are always bounds-checked. A pack with a wrong `format`, a bad manifest or a file
outside its folder (no `..`, no links) is listed as unusable with the reason; it never stops the others.

Licence: OpenStreetMap data is ODbL; the attribution line is shown on the map and in About while a pack is in use.

## 2. Crates and who owns what

| Crate | Where | What |
|---|---|---|
| `oneauto-navtypes` | image | `LatLon`, `Bbox`, `Route`, `Maneuver`, `Turn`, `RouteError` (exists) |
| `oneauto-route` | lib; reader in the image, builder host-only | graph file `route.oar`: build from OSM PBF, open, snap, route |
| `oneauto-search` | lib; reader in the image, builder host-only | index file `search.oas`: build from OSM PBF, open, query |
| `oneauto-mapread` | image (exists) | gains the vector renderer: MVT tile to 256x256 RGB, day and night styles |
| `oneauto-maps` | image (exists) | gains pack discovery, manifests, several packs at once |
| `oneauto-mappack` | host only (not in the image) | the laptop tool: `fetch`, `build`, `verify`, `list` |
| `oneauto-navd` | image, restricted process | serves route and search requests from the packs (wave 2) |
| `oneauto-speech` | image | espeak-ng text to PCM in a restricted helper and a speech queue (wave 1) |

Everything that opens a pack file in the image runs in a restricted process (own uid, no network, no exec, no file
written, a memory limit, a watchdog, seccomp), as `oneauto-maps` does. Nothing loads before the Map page, a route
request or a spoken prompt asks for it (the load-tier rule).

## 3. Interfaces (the owners may add, not change)

```rust
// oneauto-route
pub struct Graph;                               // an open route.oar, bounded reads, no unsafe mmap needed
pub fn build(pbf: &Path, out: &Path, bbox: Bbox, progress: &mut dyn FnMut(&str)) -> Result<BuildStats, String>; // host
impl Graph {
    pub fn open(path: &Path) -> Result<Graph, String>;          // validates header, versions, section bounds
    pub fn bbox(&self) -> Bbox;
    pub fn snap(&self, p: LatLon, heading: Option<f64>) -> Option<Snap>;   // nearest drivable road, heading-aware
    pub fn route(&self, from: LatLon, to: LatLon, via: &[LatLon]) -> Result<Route, RouteError>;
}
// oneauto-search
pub struct Index;
pub struct Hit { pub name: String, pub kind: String, pub pos: LatLon, pub detail: Option<String>, pub score: f32 }
pub fn build(pbf: &Path, out: &Path, bbox: Bbox, progress: &mut dyn FnMut(&str)) -> Result<usize, String>; // host
impl Index {
    pub fn open(path: &Path) -> Result<Index, String>;
    pub fn query(&self, text: &str, near: Option<LatLon>, limit: usize) -> Vec<Hit>;   // prefix and word match, near ranks
}
```

Routing quality bars: one-way streets, turn restrictions, access tags (car), `maxspeed` where present and defaults by
road class (India: urban 40 km/h, highway by class), ferries and private roads excluded, roundabout exits counted,
manoeuvres named after the street entered. A route of 400 km over a state-sized graph answers in under 2 s on a Pi 4
(a contraction hierarchy or equivalent); memory use is mapped, not loaded whole.

## 4. Waves

- **Wave 1 (libraries, parallel, no UI):** vector renderer, `oneauto-route`, `oneauto-search`, `oneauto-mappack` with
  pack discovery in `oneauto-maps`, `oneauto-speech`.
- **Wave 2 (integration):** `oneauto-navd`, guidance engine (map matching, next-turn state, rerouting, ETA), the app:
  Maps screen, search, route and guidance screens in every core, spoken prompts, settings and docs.

## 5. Tests without the Pi

Unit tests use small synthetic or hand-built OSM data committed as fixtures (no downloads in CI). A real Bengaluru
extract (BBBike) runs as `#[ignore]` tests and in the pack tool's `--self-check`. Rendering is compared with golden
PNGs rendered by the same code; routes against known distances. All third-party crates are justified in the commit and
kept out of the image unless they must be in it (host-only crates live only in `oneauto-mappack` and the builders).

## 6. Spoken directions (`oneauto-speech`, wave 1)

- **Engine:** espeak-ng 1.52.0 (GPL-3.0+), package `buildroot/package/espeak-ng`: the library only (`libespeak-ng.so.1`, about
  1.4 MB) and the data of the languages in `proto::LANGS` (English `en`/`en-US`, Hindi, Kannada, Tamil, Telugu: about 1.4 MB).
  Built without pcaudiolib, sonic, mbrola, speech-player, klatt and the async mode (so no thread and no audio device).
  Its data is compiled by the espeak-ng program itself, which cannot run in a cross build, so `host-espeak-ng` builds
  natively and the target copies the five languages out of it (`share/espeak-ng-data` in the host tree); the target
  builds `src/libespeak-ng.la` only. Legal files (GPL-3.0, BSD-2, Apache-2.0, Unicode) are hashed for `legal-info`.
- **Why the library, not `espeak-ng --stdout`:** the helper's filter forbids exec and new processes, so a flaw in the
  engine cannot start anything, and a child would need the same limits again. The helper `dlopen`s the library, calls it
  in its synchronous mode (PCM arrives in a callback inside `espeak_Synth`: no device, no thread, no file) and nothing
  links it, so the crates build and test without espeak-ng.
- **Helper `oneauto-speechd`:** uid and gid `speech` (1016), `/run/oneauto-speech` `speech:oneauto 0750`, started by root on
  request byte `v` at the first spoken prompt. Order: bind the socket, set the limits (256 MiB, no file written, 64
  descriptors, no core), load the engine and its data, install the filters (Unix sockets only; no exec, no clone, no file
  made or changed), then serve one request per connection with a 2 s read timeout and a 5 s watchdog (SIGALRM).
- **Protocol (`proto.rs`):** `[lang_len u8][lang][text_len u16][text]` (text at most 200 bytes, no control characters, a
  language from the fixed list) and `[status][rate u32][len u32][PCM]` (at most 2 MiB, rate 8 to 48 kHz), both read with
  their bounds checked before the bytes.
- **Player:** `speaker::Speaker` is one thread started at the first prompt: queue (`queue.rs`: dedupe by key, higher priority
  cuts in, same priority replaces the one waiting, two wait at most), cache (64 phrases, 4 MiB), resample to 16 kHz mono,
  the volume setting, then the audio sink's Speech stream (the phone's own prompts' stream, which the mixer ducks music
  under) in 100 ms chunks never more than 150 ms ahead of the clock (the mixer holds 250 ms).
- **Phrases (`phrases.rs`):** a `Language` impl per language (English first); `Prepare` within about 40 s of the manoeuvre
  (300 m to 1.2 km), `Now` within about 4 s (at least 40 m); distances rounded for the ear in metres and kilometres or
  feet and miles.
