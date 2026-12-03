// SPDX-License-Identifier: GPL-3.0-or-later
//! The OneAuto map pack tool, as a library (the binary is src/main.rs). Runs on the owner's computer only; it is not
//! built into the image. The pack format is docs/design/offline-maps.md section 1, the user guide docs/user/offline-maps.md.

pub mod builders;
pub mod fetch;
pub mod http;
pub mod pack;
pub mod pmtiles;
pub mod regions;
pub mod sha256;

/// The manifest reader the image uses, included here by path so the tool and the image check with the same code (it is
/// std only; `oneauto-maps` itself has sockets that don't build everywhere).
#[path = "../../oneauto-maps/src/packs.rs"]
#[allow(dead_code)]
pub mod packs;
