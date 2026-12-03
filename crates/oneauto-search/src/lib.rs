// SPDX-License-Identifier: GPL-3.0-or-later
//! The offline place index (docs/design/offline-maps.md): `search.oas`, read with bounded positioned reads and queried
//! by prefix, word, category, distance and coordinates. The reader is std only and is what the image carries; the builder
//! (OSM PBF to `search.oas`) is behind the cargo feature `build`, used by the host-side map tool only.
//!
//! # Kinds
//! Stable strings in [`kinds::KINDS`]: state, district, city, town, suburb, village, neighbourhood, airport,
//! railway_station, bus_station, attraction, park, hospital, college, hotel, shop, restaurant, cafe, fuel, charging,
//! parking, pharmacy, bank, atm, toilets, worship, road, address; and "coordinate" for typed coordinates.
//!
//! # What is indexed
//! Names from `name`, `name:en`, `int_name`, `alt_name`, `old_name`, `official_name`, `loc_name`, `short_name` and any
//! `name:*-Latn` (transliterations), so an English query finds a Kannada-named place that has an English name. Only
//! those names are searchable; the detail line ("street, locality, postcode") is checked, not searched, so "cafe
//! indiranagar" works when "cafe" drives the search. Addresses (housenumber + street) are indexed where mapped, which in
//! India is sparse.

pub mod format;
mod index;
pub mod kinds;
pub mod text;

pub use index::{Hit, Index, parse_coordinate};

#[cfg(feature = "build")]
pub mod build;
#[cfg(feature = "build")]
pub use build::build;
