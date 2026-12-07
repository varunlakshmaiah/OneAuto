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

Rules the reader (`oneauto-maps::packs`, tested) applies, and the host tool's `verify` applies through the same code:
`format` must be 1; `id` 1 to 40 of `a-z 0-9 - _`, unique across all volumes (the first in folder order wins, a later
duplicate is unusable); `name` 1 to 100 bytes; `bbox` four finite numbers inside the world, west below east, south below
north; `created` (optional) `YYYY-MM-DD`; `tiles` is required, `route` and `search` optional; each `file` is a bare name
(no `/`, `\`, no leading dot), a regular file inside the pack's folder (a link, a folder or a missing, empty or over-1-TiB
file makes the pack unusable), `sha256` (optional to the reader, required by `verify`) 64 hex digits; `route.profile`,
if given, is `"car"`; `tiles.minzoom`/`maxzoom` whole numbers 0 to 22. JSON is read by a bounded reader of our own
(nesting 8, 16 KiB, strict syntax). A pack folder, manifest or data file whose name starts with `.` is ignored (so the
installer's `.<id>.part` folder, macOS's `._` files and `.Trashes` are never packs). At most 16 packs and 256 entries per
`maps` folder are looked at.

Precedence when packs overlap: usable packs only; the smaller bbox area first, then the newer `created`, then the id; a
loose `.pmtiles` file has no bbox, covers everywhere and comes last. `Packs::covering(point, zoom)` lists the packs with
tiles that contain the point (a zoom above a pack's `maxzoom` is covered, drawn enlarged; below `minzoom` it is not),
`route_file(point)` is the route graph of the best covering pack that has one, `search_files()` every place index in the
same order, `tile_files()` every tile file.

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
| `oneauto-mappack` | host only (not in the image) | the laptop tool: `list-regions`, `fetch`, `build`, `verify`, `install` (never installed in the image: the image build names its packages one by one) |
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

## 6. The vector renderer (`oneauto-mapread`, built)

Tiles are Mapbox Vector Tiles in the **Protomaps basemap schema v4** (layers `earth`, `water`, `landuse`, `natural`,
`roads` with `kind` highway, major_road, medium_road, minor_road, other, path, rail, `buildings`, `boundaries`, `places`;
`pois` and `transit` are decoded but not drawn), gzip or uncompressed inside PMTiles (header tile type 1; type 6, MLT,
is refused with a reason). Nothing here changes raster maps: PNG, JPEG and WebP tiles decode as before, byte for byte.

- `mvt.rs`: the decoder and its own protobuf reader. Caps: 32 layers, 250 000 features, 4 M points, 4096 keys and
  250 000 values a layer, strings of 1 KiB and 8 MiB together, extent at most 65 536; a length is checked against the
  bytes left; a tile past a cap or malformed is an error, so the file is closed with the reason (like any bad tile).
- `style.rs`: `DAY` and `NIGHT` palettes as constants (earth, water, parks, buildings, boundary, rail, and a fill and a
  casing for each road class) and the per-zoom width and visibility of each class (thick roads, few small things:
  highways from z4, major from z6, medium from z9, minor from z12, service roads from z15, paths from z16;
  buildings from z14; country borders from z1, regions from z5).
- `render.rs`: 256x256 RGB. Polygons are filled with 4 sub-scanlines a pixel row and exact horizontal coverage (even-odd,
  so holes work); lines are distance fields with round joins and round or butt caps; one coverage mask a colour class,
  composited once; roads drawn lowest class first, each with its casing. Overzoom: a tile up to 6 levels deeper than the
  archive's deepest is drawn from the ancestor's data (`View::child`) with the requested zoom's widths.
- **Labels** (`render/text.rs`): names come from the schema's `name` (or `name:en` when the local name has characters the
  font lacks). Font: Barlow Condensed Bold (SIL OFL, `crates/oneauto/ui/fonts/race`), read with skrifa (already in the
  lock), outlines flattened once per character and cached, filled with the same rasteriser (antialiased, rotatable), a
  halo (`Palette::halo`) grown from the text and painted before it in `Palette::text`, both per palette (day, night).
  Latin and Latin Extended only: Devanagari, Kannada and Tamil need shaping and their own fonts, so those characters are
  skipped (never boxes) and a name with nothing drawable is dropped (`name:en` is the fallback). Order and collision:
  places (city, town, village, hamlet and neighbourhoods by zoom), then roads (minor and up, class then length; straight
  stretches only, text rotated upright along the road, at most 2 labels per name per tile), then POI names from z16
  (at most 16); a label touching an earlier one's glyph boxes is dropped. Tile edges: a label belongs to the tile
  holding its anchor and is drawn whole or not at all (a place is slid inward; a road label must fit inside with 2 px
  to spare), so nothing is cut and no neighbour repeats it, at the price of fewer labels near edges. `render::labels`
  still returns the place names and positions. Cost on a dense tile (41 named roads, 40 places), dev machine, release:
  about 2 ms on top of 4.7 ms.
- Protocol: `tile z x y` is unchanged (day); `tile z x y day|night` (`Req::Styled`) picks the style. The style is
  ignored for raster maps. `Info` is unchanged: the client sends the style it wants and never needs the file's kind.
- Looking at it: `tools/render-tile.sh FILE.pmtiles Z X Y [day|night] out.png`, or `--fixture out.png`; the tests write
  PNGs to `$ONEAUTO_RENDER_DIR`. The golden check is a hash of the fixture's pixels (`render/tests.rs`).
- Speed: a dense tile (1 685 features, 58 KB) decodes in 0.3 ms and draws in about 5 ms on the Mac's arm64 Docker VM
  (release); a Pi 4 is not measured and is expected several times slower, still well inside the reader's 3 s watchdog.

## 7. Spoken directions (`oneauto-speech`, wave 1)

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

## 8. The navigation helper (`oneauto-navd`, wave 2a)

- **Process:** uid `navd` (1017) with primary group `oneauto`: the media volumes are mounted read-only for owner `maps`, group
  `oneauto`, modes 0640/0750, so group access is how it reads packs (the map reader is the owner). `/run/oneauto-navd`
  `navd:oneauto 0750`, started by root on request byte `q` at the first request. Order: bind the socket, set the limits
  (512 MiB, no file written, 64 descriptors, no core), install the filters (no socket may be created, so no network and no
  connection to another helper; no exec, clone, file made or changed), then one connection and one request at a time
  (during a Check, others are answered between its megabytes, below), 10 s watchdog (SIGALRM), re-armed for each megabyte a Check reads.
- **Protocol (`proto.rs`):** frames `[kind u8][len u32][payload]`, requests at most 4 KiB, replies at most 4 MiB; Packs,
  Search{text<=100 bytes, near, limit<=50}, Route{from, to, via<=8}, Snap{pos, heading}, Check{pack id}. Replies: Packs, Hits,
  Route, Snap, Progress (Check, not final), Checked, Error{kind, msg} (NoPack, NoRouteFile, NoSearchFiles, NoRoadNear,
  NoRoute, Damaged, UnknownPack, Refused). Counts are checked against the bytes left before anything is allocated.
- **Which pack answers:** packs are scanned for every request; a route or snap uses the first usable pack (smaller area first)
  whose box covers every point and that has `route.oar` (else a chain of overlapping packs, below); a search asks every `search.oas`, those covering `near` first, same
  place in two packs once. Road graphs and indexes are opened at first use and kept until the file changes.
- **Routes across packs (0.19):** a route whose stops no one pack covers is routed through a chain of at most 4 packs
  with road graphs whose boxes overlap (`Packs::route_chain`, shortest chain, smaller area first). Chosen: transfer
  points in the overlap (leg by leg), not a merged or virtual graph. Both graphs stay open read-only as today (no extra RAM,
  no new file format, and the contraction hierarchies stay valid, which a stitched graph would invalidate). A **crossing** is a
  point on a road in both graphs (within 4 m, within 25 degrees of the same direction: a bridge over a street is no crossing),
  found by snapping a 10x10 grid of the overlap plus 13 points on the straight line, keeping the 8 with least detour at
  least 250 m apart. Per boundary the best partial route to each crossing is kept (a step of dynamic programming; the next
  leg starts at the crossing in the direction the last one arrived, so no U-turn), so cost is about N+N+N*N routes per
  middle pack (about 4 ms and 11 ms for two and three small packs). `oneauto_route::join_routes` drops the inner Arrive
  and Depart, adds a manoeuvre only if the street name changes at the join, and recomputes distances. Exact among the
  candidates only; a crossing needs both packs to hold the road, hence the pack tool's `--margin KM`. Errors: a pack whose
  graph does not open is left out (`Damaged`, naming it, only if nothing else connects); no chain or no crossing is
  `RouteError::PacksDoNotConnect` (kind `NoRoute`, "the map packs do not connect here"). Via points: each leg is routed
  separately and joined.
- **Check does not block (0.19):** the helper may not create a thread, so while a Check hashes, between its 1 MiB reads, it
  polls its listener (zero timeout), accepts one waiting connection and answers that request completely (a second Check is
  refused with `Refused`), then re-arms the watchdog; a request waits at most one chunk plus the previous request's time.
  The client gives Checks their own worker and connection. Protocol, limits and filters are unchanged.
- **Client:** `oneauto::nav::Nav` (API in the header of `crates/oneauto-navd/src/client.rs`), `Nav::demo()` simulated city.

## 9. The navigation screens (wave 2b)

- **State:** `ui/navigate.rs` is a state machine with no Slint (`Guide`): Idle, Planning (route asked), Preview, Guiding,
  Arrived. It owns the Search page's model, one `oneauto_guidance::Navigator`, the pending helper answers and the voice.
  `Ui::set_map_fix` feeds it the GNSS fix on every page (so a route keeps running under Media); in the demo drive the guide
  makes its own fixes along the route (the demo car otherwise drives a circuit of its own).
- **Screens:** Search is a page (`Screen::NavSearch`: field, six category chips, the results as a list). The route preview,
  the guidance banner and the arrival are the Map page's own states (`MapData.nav-mode`): the card at its foot, the banner
  over its top, the route line (accent over a dark casing), the destination's flag and the next manoeuvre's point ringed. The
  preview fits the route between the top controls and the card; Start follows the car heading up at zoom 16.
- **One banner for every core:** guidance fills the same `Live.nav-*` properties Android Auto's next-turn data fills (the same
  `NavView`), so Home's turn card in all five cores, the Drive page's Touring view and the Map page's banner show it with no
  new per-core layout; the Map banner and the strip (over the status bar's row on other pages, below the alert strip) take
  their look from `Theme.core` (Race and Cockpit compact, Editorial type on hairlines, Mosaic a solid accent tile).
- **Precedence:** while Android Auto's guidance is active (`nav_view().active`) OneAuto's banner, route and prompts are
  hidden and silent (the phone's own prompts speak); a call also silences prompts. Ours resumes after, still on its route.
- **Reroute:** `NeedReroute` asks `Nav::route` from the fix; the Navigator rate-limits (at once, 5 s, doubling to 60 s), the
  banner says Recalculating, a failed request shows why (busy helper and so on) until the next try.
- **Not done:** lane guidance, traffic, a second language (road and place names on the map and the Home entry came in
  0.19.0, §10).
- **0.19.0 additions.** *Stops:* `Guide` keeps the ordered `Dest` list (last = destination, at most `MAX_STOPS` = 5);
  the preview asks one `Route` per leg (position to stop 1, stop 1 to stop 2, ...) and draws and totals them all, Start
  hands the navigator `set_stops` and the first leg, and later legs and reroutes come back as `NeedReroute.target`.
  `Add stop` sets `adding`, so the next chosen search row is appended (`add_stop`) instead of replacing the trip;
  `Screen::NavStops` lists the stops with a Remove key each (five rows of one touch target fit at 800x480; the card
  itself could not hold them). While guiding the banner's third line says "Stop k of n" and the stop's name, `Skip stop`
  calls `skip_stop`. `Prompt::StopReached` and `Prompt::Speeding` go to `Voice` (the limit is spoken in the user's speed
  unit). *Speed limit:* `NavView.limit` (the number in the user's unit) and `speeding` fill `Live.nav-limit` and
  `nav-speeding`; `LimitSign` (guide.slint, white face and red ring, warning face and heavier ring over the limit, one
  round shape in every core, thicker ring in Race) is drawn on the Map page's guidance state and on the Drive page's
  Touring dial. `[navigation] speed_alert` is Settings > Connections > Offline maps > Speed limit alert and reaches
  `Navigator::set_speed_alert` from `set_settings`. *Home:* `Live.nav-offline` (a folder scan of `maps` for a usable
  pack with a road graph, made when Home opens; no helper is started) turns the idle turn card's wording into "Navigate
  here, or start on Android Auto" and adds a Navigate key (`ButtonId::NavGo`) to the card in all five cores. *Problems:*
  a `NoRoute` whose message says the packs do not connect maps to `Problem::NoConnect` ("The map packs do not connect
  here ..."), with the Maps settings link. *Labels:* the map's `Palette` colours for names (`text`, `halo`) belong to the
  two map styles (day, night), not to the cores, so every core and scheme shows names the same way; Latin script only.
  *Not done:* reordering stops, a stop-by-stop flag on the map (only the destination is flagged), speed limits in the
  simulated city, and Home's Back from the search page goes to the Map page, not back to Home.


## 10. Speed limits and several stops (0.19.0, wave 3, simulator and unit tests only)

- **Speed limits.** `route.oar` version 2 keeps the posted `maxspeed` in the last byte of each 24-byte segment record
  (it was padding; 0 = none posted, so version 1 files open unchanged with no limits and file size does not grow). The
  builder reads `maxspeed` in km/h, mph, knots and `walk`, takes the lowest of a `;` list, ignores country defaults
  (`IN:urban`) and `none`; the router's own speed estimate (which still falls back to class defaults) is separate from the
  posted limit. `maxspeed:forward/backward` is not read (one limit per segment, both ways). `Route::limits` is a list of
  `LimitSpan{at, kmh}` (from route point `at` on; `None` = not posted; `Route::limit_at(i)`), `Snap::limit_kmh` the limit of
  the snapped road, and navd's Route and Snap replies carry them (appended fields, same requests). Guidance reports
  `OnRoute::speed_limit_kmh` and `OnRoute::speeding` (over max(limit + 3 km/h, limit + 5%); clears 2 km/h lower).
  Voice: `Navigator::set_speed_alert(true)` (config `[navigation] speed_alert`, default `false`) adds `Prompt::Speeding`
  once per excursion, spoken as "Speed limit 50" (`phrases::speeding`).
- **Several stops.** `Navigator::set_stops(&[via.., destination])` (1 to 5 points). The client routes one leg at a time
  with the unchanged `Route` request: first the leg from the position to `target()`, then each time `Output::reroute`
  arrives with `target` set (a reroute off the route or the next leg). At an intermediate stop guidance says
  `Guidance::AtStop{index, of}` and `Prompt::StopReached` ("Stop reached", `phrases::stop_reached`) once, and asks for the
  next leg after 15 s or as soon as the car drives off (30 m at 3 m/s), repeating every 5 s until `set_route` answers.
  `skip_stop()` drops the next stop. Reordering is not done.
- **Lane hints: not done.** OSM `turn:lanes` is rare in India and mapping each junction's lanes onto the maneuvers
  needs per-edge strings and a junction-to-way mapping that is not reliable at the shipped data quality; shipping a
  guess would mislead, so no `Maneuver::lanes` exists.
