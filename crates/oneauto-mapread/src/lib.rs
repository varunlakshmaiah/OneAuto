// SPDX-License-Identifier: GPL-3.0-or-later
//! OneAuto's map reader (tier 3: started when the Map page first finds a map file). The process `oneauto-maps`
//! (src/bin) is the only one that opens, parses or decodes the offline map's files: PMTiles from any USB drive are
//! untrusted input (security review M5's pattern, L1), and OneAuto holds the screen, the audio and the phone. It runs
//! as its own uid, with no network, no exec, no file written, a memory limit and a watchdog; OneAuto gets plain 256×256
//! RGB pixels over oneauto_maps::proto and checks their length, nothing more.
//!
//! - [`pmtiles`]: the archive reader, bounded.
//! - [`mvt`], [`style`], [`render`]: vector tiles (Mapbox Vector Tile, Protomaps schema v4): the bounded decoder, the
//!   day and night styles as data, and the software rasteriser (docs/design/offline-maps.md).
//! - [`server`]: the protocol's reader side: the path checked and opened without links, the tiles read and decoded.
//! - [`fixture`]: a PMTiles writer for the tests (OneAuto's too) and the raw pieces of crafted files.

pub mod fixture;
pub mod mvt;
pub mod pmtiles;
pub mod render;
pub mod server;
pub mod style;
