# Offline maps: making a map pack for your region

OneAuto's map works with no internet at all. The map data is never in OneAuto's image: you make or download the
region you want once, on a computer with internet, and copy it onto OneAuto's Internal storage or a USB drive.

Navigation inside Android Auto stays the phone's. The offline map, place search and routing (0.18.0) work with no
phone and no data.

**Status:** the pack tool below is tried against Protomaps' live builds (a Bengaluru extract was fetched, built,
verified and installed), and its road-graph and place-index builders are in it (tested on a small synthetic city, not
yet on a real region's OpenStreetMap file). The unit's side (the Map page reading packs, the route and search helper,
Settings > Connections > Maps) is written and tested in Docker and under QEMU-free unit tests only: **nothing here has
been run on a Pi or in a car**, and the tool has been run on Linux only. The search, route preview and guidance screens
(Map page > **Navigate**) are in 0.18.0 too, again tested only on the desktop simulator: how to use them is in
`docs/user/user-guide.md`, section "Navigate (offline, 0.18.0)".

## What a pack is

A pack is one folder inside a folder named `maps`:

```
maps/bengaluru/manifest.json    what the pack is: name, area, source, checksums, credit
maps/bengaluru/tiles.pmtiles    the map drawing: vector tiles (or raster picture tiles)
maps/bengaluru/route.oar        the road network, for routing        (optional)
maps/bengaluru/search.oas       the place names, for search          (optional)
```

Only `tiles.pmtiles` is needed for a map. Routing needs `route.oar`, place search needs `search.oas`. You can keep
several packs at once (a state and the city you live in, say): where they overlap OneAuto prefers the pack with the
smaller area, then the newer one. A pack OneAuto can't use (wrong version, damaged manifest, a file missing) is shown
with the reason and does not stop the others.

A loose file `maps/anything.pmtiles` (the older way) still works as a map with no routing or search.

## Choosing a region

`oneauto-mappack list-regions` prints the built-in list: every state and union territory of India, a dozen Indian
cities, and some countries, each with a bounding box (west, south, east, north in degrees). For anything else use
`--bbox W,S,E,N`, for instance read off from openstreetmap.org's Export page. A box is a rectangle and takes in some
of the neighbours; that is intended.

How big, roughly (zoom 0 to 15, vector tiles; the Bengaluru figure was measured, the others are estimates from it
and from the size of the whole-world file, about 138 GB):

| Region | Size of `tiles.pmtiles` |
|---|---|
| a city (Bengaluru, 60 x 55 km) | about 40 MB (measured: 39 MB) |
| a small state or union territory | 50 to 300 MB |
| a large state (Karnataka, Maharashtra) | 0.5 to 2 GB |
| India | 3 to 8 GB |

Route and place files add to this: tens of MB for a city, up to a few hundred MB for a state (a guess; the builders
are not measured yet). A USB drive formatted FAT32 can't hold a file of 4 GB or more: use a smaller region or format
the drive exFAT or ext4 (the tool warns). To keep a country pack small, choose `--maxzoom 13` or 14.

## What you need on the computer

- The tool, built once: install Rust (rustup.rs), get OneAuto's source, then
  `cargo build --release -p oneauto-mappack`. The program is `target/release/oneauto-mappack`
  (`oneauto-mappack.exe` on Windows). It is never part of the image.
- `curl`, which macOS, Linux and Windows 10 and later already have (the tool uses it for every download).
- Free disk space: the map, plus the OpenStreetMap extract for routing and search (India's is about 2 GB, a country
  or zone less; it is kept in a cache folder and reused for every later pack).

## Step by step

The commands are the same on macOS, Linux and Windows. On Windows use PowerShell, write paths as
`C:\maps\work`, and run `.\oneauto-mappack.exe` instead of `oneauto-mappack`. (Windows has not been tried.)

1. See the choices: `oneauto-mappack list-regions`

2. Fetch the region:

   ```
   oneauto-mappack fetch --region Bengaluru --out work/bengaluru --accept-terms
   ```

   `--accept-terms` says you have read the credit and licence terms below. The tool finds the newest daily map from
   Protomaps (`https://build.protomaps.com/YYYYMMDD.pmtiles`, tried from yesterday back a week) and cuts your
   region out of it with range requests: only your tiles are downloaded, not the 138 GB world. It then downloads the
   OpenStreetMap extract to the cache folder (macOS `~/Library/Caches/oneauto-mappack`, Linux `~/.cache/oneauto-mappack`,
   Windows `%LOCALAPPDATA%\oneauto-mappack`; change it with `--cache DIR`). A stopped download resumes when you run the
   same command again. Useful options: `--maxzoom 14` (smaller), `--date 20261201` (a particular build),
   `--tiles-only` (no OpenStreetMap download, so no routing or search), `--bbox W,S,E,N` instead of `--region`,
   `--margin KM` (grow the box by KM kilometres on every side, 0 to 100, so a neighbouring pack built the same way
   overlaps this one and a route can cross from one to the other; give `build` the same `--margin` as `fetch`, or the
   expanded `--bbox` that `fetch` prints; 5 to 10 km is plenty),
   `--pbf-url URL` (use another OpenStreetMap extract). When it ends it prints the `build` command to run next.

3. Build the pack:

   ```
   oneauto-mappack build --tiles work/bengaluru/tiles.pmtiles --pbf ~/.cache/oneauto-mappack/india-latest.osm.pbf \
       --out work/pack-bengaluru --id bengaluru --name "Bengaluru" --bbox 77.3,12.7,77.9,13.2
   ```

   This copies the tiles, builds the road graph and the place index, and writes `manifest.json` with a SHA-256 of every
   file. The id is lowercase letters, digits, `-` and `_`.

4. Check it: `oneauto-mappack verify work/pack-bengaluru` prints `ok` or what is wrong (a changed file, a wrong
   checksum, a damaged PMTiles header, a file missing).

5. Copy it to OneAuto's card or a USB drive:

   ```
   oneauto-mappack install --pack work/pack-bengaluru --to /Volumes/MUSIC/maps
   ```

   `--to` is the `maps` folder of the drive (made if missing): `/Volumes/NAME/maps` on macOS, `/media/you/NAME/maps` on
   Linux, `E:\maps` on Windows. A progress bar shows the copy; afterwards the tool reads every file back and checks it
   against the manifest. An older pack with the same id is replaced only with `--force`. Eject the drive properly
   (macOS Eject, Windows "Safely remove", Linux `umount`) before pulling it out; an unfinished copy is the usual cause
   of a pack that OneAuto lists as unusable.

   For Internal storage, put the card's music partition in the computer (or use the usual way you copy music to
   OneAuto) and give its `maps` folder as `--to`.

6. Put the drive in OneAuto (or restart with the card). The map lists what it found; a pack it can't use is named with
   the reason.

## On the unit

- **The Map page** draws every usable pack, the smallest region first, vector packs in the day or the night style
  (it follows Night mode) and raster packs as they are. A loose `.pmtiles` file still works. While a pack is in use
  the credit line from its manifest is shown on the map ("(C) OpenStreetMap contributors (ODbL)...").
- **Settings > Connections > Offline maps > Maps** lists each pack found: name, size, area, date, the drive it is on,
  whether it has routes and search, and **usable or why not** (a wrong version, a damaged manifest, a missing file).
  Under it: the free space of the drives that hold packs, and the credit lines.
- **Check files** reads every file of each usable pack and compares it with the checksum in its manifest, one pack
  after the other, showing the file and the percent; the result names any file that is damaged or changed. It takes
  about as long as copying the pack (a minute or two for a large pack on a USB drive), and the map keeps drawing from
  its own helper meanwhile; route and search wait for it. Nothing is checked at boot.
- Route and place search run in a separate restricted helper (`oneauto-navd`) that starts the first time they are
  needed and has no network, no way to write a file and a memory limit. If it stops, it is started again; if it keeps
  stopping on the same request (a damaged pack file) it is left alone for 30 seconds and the screen says so.
- A route needs a pack with `route.oar` that covers every point, or a chain of up to four packs that **overlap**
  (for instance two neighbouring states built with `--margin 10`, below): the route crosses from one to the next
  where both hold the same road, with no stop or "arrive" at the join. The messages say which point no pack covers,
  that a pack has no road graph, that a pack's road graph is damaged and was left out, or that "the map packs do not
  connect here" (the packs do not overlap, or no road runs through the overlap in both). Packs that only touch at an
  edge cannot be joined: rebuild one with a margin.
- Checking a pack (Maps screen) takes about as long as copying it, but you can search and route meanwhile.

## What the tool does today

- `list-regions`, `fetch`, `build` (tiles), `verify`, `install` all work and are tested; `fetch` was run against the
  live Protomaps and Geofabrik servers (tiles: yes, a Bengaluru extract; the large OpenStreetMap download: not run).
- `build` makes `route.oar` and `search.oas` when given `--pbf` (the tool's `with-route-search` feature, on by default;
  built without it, or without `--pbf`, `build` says so and writes a tiles-only pack). It never writes a half pack.
  Tested end to end on a hand-made city of a few streets; a real region's build time and memory are not measured.
- States and union territories of India have no OpenStreetMap download of their own on Geofabrik, only six large zones;
  the tool uses the whole of India for them (about 2 GB, downloaded once). A region outside the table needs
  `--pbf-url`, or an extract ordered from BBBike (https://extract.bbbike.org, free, needs an email address and takes
  a while; download the `.osm.pbf` and pass it with `--pbf`). The Overpass API gives XML, not the PBF the builders need,
  so it is not used.
- The `pmtiles` command-line tool (github.com/protomaps/go-pmtiles) can also make a `tiles.pmtiles` (`pmtiles extract
  URL OUT --bbox=W,S,E,N`); pass its output to `build --tiles`. The tool here does the same job itself and does not need it.
- Raster maps: `build --tiles` takes a PNG-tile PMTiles file (made with QGIS or GDAL and `pmtiles convert`) as well; the
  pack is then raster (`kind: png`).

## Speed limits and stops along the way

Packs built from 0.19.0 on carry the speed limits OpenStreetMap has for each road (many Indian roads have none, and
then nothing is shown). The navigation screen can show the limit and mark when you are over it; a spoken warning is
off unless you turn on `speed_alert` in the `[navigation]` section of the settings. A route can have up to five stops,
the last being the destination: at each stop OneAuto says "Stop reached" and carries on to the next one when you drive
off or after a short wait; you can skip a stop. Older packs still work, they just show no limits. Lane guidance is not
available.

## Names on the map

The map draws place names, road names and (zoomed in) points of interest. Latin, Devanagari (Hindi), Kannada, Tamil, Telugu
and Bengali names are drawn, shaped properly; a script with no font on the device (Gujarati, Malayalam, ...) is left off
rather than drawn as boxes, and the English `name:en` is shown instead where the map has one. Which name wins where a
place has several is **Settings > Connections > Offline maps > Map label language**: see
[languages.md](languages.md).

## Credit and licence

The vector tiles come from Protomaps' public daily builds of OpenStreetMap data. Road and place data come from
OpenStreetMap through Geofabrik. OpenStreetMap data is free under the Open Database Licence (ODbL) and requires the
credit **"© OpenStreetMap contributors"** wherever the map is shown; OneAuto is to show each pack's attribution line on the
map and in About while the pack is in use (design, not yet wired), and `build` writes "© OpenStreetMap contributors (ODbL); map tiles ©
Protomaps". Keep that line if you edit a manifest. Protomaps' own terms (protomaps.com) and Geofabrik's apply to the
downloads: do not run the tool in a loop against their servers, and do not republish packs without the credit.
**Do not bulk-download tiles from tile.openstreetmap.org, Google or Bing:** their terms forbid it.

## Borders on the map: your responsibility

OpenStreetMap shows borders the way its contributors have mapped them, and the Protomaps basemap draws what is in
that data. Some countries, **India among them**, have laws about how the country's borders and disputed territory
may be shown on a map (including penalties for maps that show them differently from the official position). OneAuto
does not edit, hide or add borders. **You are responsible for complying with the law that applies to you on how
borders are displayed, in a pack you make, use or give to anyone else.** This has not been checked for you, and it
needs checking (with the Survey of India's guidance and a lawyer) before packs are shared or the project's map is
published or sold. The bounding boxes in `list-regions` are only rectangles to cut data with; they are not
statements about any border, and the boxes for Jammu and Kashmir and Ladakh in particular are not authoritative.

## If something goes wrong

- `curl` not found: install it (Windows 10 and later, macOS and Linux have it).
- "the source archive has no tiles in this region": the box is wrong (check west, south, east, north order and signs).
- "has too many tiles": choose a smaller region or `--maxzoom 13`.
- `verify` says a checksum differs: the file was damaged or changed; fetch or copy again.
- OneAuto lists the pack as unusable: the reason is shown. Run `oneauto-mappack verify` on the copy on the drive.
