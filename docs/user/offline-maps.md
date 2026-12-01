# Offline maps: making a map file for your region

OneAuto's Map page works with no internet at all. It draws **raster map tiles** (pictures of the map, already
drawn) from a **PMTiles** file: one file holding every tile of a region at several zoom levels. You make or download
that file once, on another computer with internet, and copy it onto a USB drive or OneAuto's Internal storage.

Turn-by-turn navigation stays Android Auto's job. The Map page is a moving map: where you are, your track, saved
places, and the aircraft, vessel and mesh-radio layers.

## What OneAuto reads

- A file ending in `.pmtiles`, PMTiles version 3.
- Raster tiles: PNG, JPEG or WebP, 256 px (512 px tiles also work, drawn at half their detail).
- Its directories gzip-compressed or not compressed (gzip is what the `pmtiles` tool writes by default; brotli and
  zstd are refused, with that reason on the page).
- **Not** vector tiles. The free Protomaps basemaps and most "OpenMapTiles"/MapLibre downloads are vector tiles
  (the page says "a vector map" and skips the file). They need a renderer on the Pi, which OneAuto does not have.

## Where to put it

Make a folder named `maps` at the top of a USB drive (or of Internal storage), and put the file in it:

```
USB drive
└── maps
    ├── india-z0-11.pmtiles        the whole country, little detail
    └── home-district-z12-16.pmtiles   close detail where you drive
```

OneAuto opens every `.pmtiles` file in every `maps` folder (at most 16) each time the Map page opens. For each tile
it uses the most detailed file that has it, and past a file's deepest zoom it enlarges that file's tiles. So a
small country-wide file plus a detailed file for your own area is the best way to keep the size down.

**File size limit:** a drive formatted FAT32 cannot hold a file over 4 GB. Keep each file under 4 GB (split by
area or by zoom, as above), or use a drive format OneAuto's storage helper mounts that has no such limit (to verify
which formats it mounts besides FAT32).

## How big a map is

Every zoom level has four times the tiles of the one before. Rough figures for India's land (about 3.3 million km²)
with tiles of 10–30 KB each (estimates, not measured; sea tiles are all alike and PMTiles stores identical tiles once):

| Zoom | What you see | Tiles | Size |
|---|---|---|---|
| 0–8 | country, states, main roads | about 200 | a few MB |
| 0–11 | districts, towns, highways | about 13,000 | 130–400 MB |
| 12 | villages, main local roads | about 39,000 more | 0.4–1.2 GB more |
| 13 | most roads | about 155,000 more | 1.5–4.5 GB more |
| 14 | every road, streets in towns | about 620,000 more | 6–18 GB more |

So: the whole country to zoom 12, and zoom 13–16 only for the districts you drive in.

## Making a file (on another computer)

### The `pmtiles` command-line tool

Protomaps' `pmtiles` tool (github.com/protomaps/go-pmtiles, a single program for Windows, macOS and Linux on its
Releases page) converts and inspects PMTiles files:

```
pmtiles convert region.mbtiles region.pmtiles     # MBTiles (a common raster tile file) to PMTiles
pmtiles show region.pmtiles                       # check: tile type must be png, jpg or webp
```

`pmtiles extract` cuts an area and zoom range out of a larger PMTiles file, also one on the web, without
downloading all of it, e.g. `pmtiles extract <big file or URL> mine.pmtiles --bbox=<W,S,E,N> --maxzoom=14`
(to verify: the exact flags with `pmtiles extract --help`).

### Getting raster tiles of your region

1. **Render them yourself with QGIS** (free, qgis.org). Load the map data you want (for example OpenStreetMap data
   for your state from Geofabrik's India extracts, download.geofabrik.de/asia/india.html, which QGIS opens as layers;
   or your own GPS tracks and places), style it, then run Processing Toolbox › Raster tools › **Generate XYZ tiles
   (MBTiles)** for your area and zoom range. Convert the result with `pmtiles convert`.
2. **From a georeferenced image** you may use (a scanned Survey of India sheet, a satellite or drone image):
   GDAL writes MBTiles: `gdal_translate -of MBTILES image.tif map.mbtiles`, then `gdaladdo -r average map.mbtiles 2 4 8 16`
   for the smaller zoom levels, then `pmtiles convert`.
3. **A ready-made raster PMTiles or MBTiles file** from a provider: check that its licence allows offline use in a
   vehicle, and that it is raster (`pmtiles show`). To verify: which providers offer raster files for India.

**Do not bulk-download tiles from openstreetmap.org's own tile servers** (tile.openstreetmap.org) or from Google,
Bing and similar: their terms forbid downloading tiles for offline use, and such tools get blocked.

## The attribution the map shows

OpenStreetMap's data is free under the Open Database Licence, which requires the credit **"© OpenStreetMap
contributors"** wherever the map is shown. OneAuto shows each file's own attribution text (from the file's
metadata, its `attribution` field) along the map's foot; if a file has none, it shows "© OpenStreetMap
contributors". When you make a file from other data (a Survey of India sheet, satellite images), put that source's
required credit in the file's attribution (QGIS and GDAL keep MBTiles metadata; to verify that `pmtiles convert`
carries the `attribution` field across).

## Checking it on OneAuto

Open Apps › Map. With no file it shows a plain grid and says "No map file". A file it can't read is named with the
reason (a vector map, an unsupported compression, cut short while copying). The map opens at your position when
the GNSS receiver has a fix, else at the file's own centre.
