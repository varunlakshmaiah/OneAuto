// SPDX-License-Identifier: GPL-3.0-or-later
//! OneAuto's offline map (tier 3: nothing here runs until the Map page is first opened). Raster tiles from PMTiles
//! files in a `maps` folder on Internal storage or a USB drive; no network, ever. A moving map with layers: turn-by-turn
//! navigation stays Android Auto's.
//!
//! - [`tiles`]: the files found, the thread that asks the map reader for their tiles, the tiles in memory within a
//!   byte budget. The reader (`oneauto-maps`, crates/oneauto-mapread) is its own restricted process: it alone opens,
//!   parses and decodes the map files (untrusted input from any USB drive); nothing in this crate reads one.
//! - [`proto`]: the reader's protocol, and OneAuto's bounds checks on its replies.
//! - [`merc`]: Web-Mercator maths, distances and bearings, the scale bar, coordinates as text.
//! - [`view`]: the map's centre, zoom and turn, and its picture made from the tiles.
//! - [`layers`]: the layers' targets (aircraft, vessels, mesh nodes): the contract with f-radio and f-mesh, a simulator.
//! - [`places`]: saved places and the drive's breadcrumb track on the data partition, bounded; GPX.
//! - [`synth`]: synthetic tiles (no map file yet, the demo).

pub mod layers;
pub mod merc;
pub mod packs;
pub mod places;
pub mod proto;
pub mod synth;
pub mod tiles;
pub mod view;
