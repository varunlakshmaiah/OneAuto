// SPDX-License-Identifier: GPL-3.0-or-later
//! Offline route and place search (docs/design/offline-maps.md, wave 2). `proto` is the helper's wire format, `server`
//! one request answered from the map packs (in the restricted helper `oneauto-navd`), `client` what the app codes
//! against (start with its header), `fake` a simulated helper for tests and the demo drive.

pub mod client;
pub mod fake;
pub mod proto;
pub mod server;

#[path = "../../oneauto-mappack/src/sha256.rs"]
#[allow(dead_code)]
mod sha256;

pub use oneauto_navtypes as navtypes;
pub use oneauto_search::Hit;
