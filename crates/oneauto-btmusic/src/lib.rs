// SPDX-License-Identifier: GPL-3.0-or-later
//! Bluetooth music (the maintainer's O-3: a phone or tablet without Android Auto plays as a Bluetooth audio device).
//!
//! - [`sbc`]: A2DP's mandatory codec, decoded in safe Rust (A2DP 1.3, appendix B): no C library parses the phone's bytes.
//! - [`caps`]: the codec capabilities OneAuto's sink endpoints offer BlueZ, and the configuration it picks from a phone's.
//! - [`rtp`]: the media packets on the transport's socket, and [`Receiver`], which decodes them into a [`Feed`].
//! - [`feed`]: the jitter buffer between the phone's clock and the sound card's: adaptive resampling steered by its
//!   fill, with underrun, overrun and loss counters. No allocation once a stream runs.
//!
//! Tier 3: none of it exists until a phone starts streaming. BlueZ's side (the endpoint, the transport, AVRCP) is in
//! aa-wireless; the mixer that plays the feed is OneAuto's.

pub mod caps;
pub mod feed;
pub mod rtp;
pub mod sbc;

pub use feed::{Feed, FeedStats};
pub use rtp::{PcmOut, Receiver};

/// A codec's decoder: one RTP payload in, interleaved stereo S16 at the stream's rate out, in one or more chunks.
pub trait Codec: Send {
    /// `out` gets each chunk decoded from `payload`; a payload that won't decode gives none (and counts an error).
    fn decode(&mut self, payload: &[u8], out: &mut dyn FnMut(&[i16]));
    /// Payloads (or frames) that didn't decode.
    fn errors(&self) -> u64;
    /// For Now Playing's format line: "SBC", "AAC".
    fn name(&self) -> &'static str;
}
