// SPDX-License-Identifier: GPL-3.0-or-later
//! Route and place search, the app's side: `Nav` is the typed client of the navigation helper (crate `oneauto-navd`,
//! root starts it on the first request, `Request::StartNav`). The API is documented at the top of
//! `crates/oneauto-navd/src/client.rs` (`packs`, `search`, `route`, `snap`, `check`, each a non-blocking `Pending`).
//! `real()` is the image's helper, `Nav::demo()` a simulated city for tests and the demo drive.

use std::path::Path;

pub use oneauto_navd::client::*;
pub use oneauto_navd::navtypes::{LatLon, Maneuver, Route, Turn};
pub use oneauto_navd::Hit;

/// The image's helper; nothing starts until the first call.
pub fn real() -> Nav {
    Nav::real(Box::new(|| {
        let _ = crate::power::request(Path::new(crate::power::REQUEST_PATH), crate::power::Request::StartNav);
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_real_client_starts_nothing_before_a_call() {
        // Made and dropped without a call: no thread, no root request (the FIFO path does not exist in a test).
        drop(super::real());
    }
}
