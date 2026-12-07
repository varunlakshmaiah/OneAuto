// SPDX-License-Identifier: GPL-3.0-or-later
//! Offline spoken directions (docs/design/offline-maps.md, wave 1): `proto` is the helper's wire format, `engine` the
//! espeak-ng library loaded at run time, `server` one connection's request and reply (both in the restricted helper
//! `oneauto-speechd`); `phrases` turns manoeuvres into text, `queue` decides what is said when, `speaker` renders
//! through the helper and plays through the audio output the app gives it.

pub mod engine;
pub mod indic;
pub mod phrases;
pub mod proto;
pub mod queue;
pub mod server;
pub mod speaker;

pub const M_PER_FT: f64 = 0.3048;
pub const M_PER_MI: f64 = 1609.344;

/// The manoeuvre types the phrases speak, for callers that hold no navtypes dependency of their own.
pub use oneauto_navtypes as navtypes;
