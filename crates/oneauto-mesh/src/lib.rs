// SPDX-License-Identifier: GPL-3.0-or-later
//! OneAuto's off-grid messenger: a client for a Meshtastic LoRa board on USB serial. OneAuto does not implement LoRa.
//!
//! **Load tier 3.** `oneauto-mesh` (src/bin) is a process of its own uid (`mesh`) that alone opens the board's port and
//! speaks the framed protobuf subset ([`proto`]); OneAuto talks to it with the line protocol in [`wire`]. The simulator
//! ([`sim`]) plays a small mesh through the same code.
//! The board is untrusted input: every size is bounded and nothing panics on any bytes (tests/fuzz.rs).

pub mod app;
pub mod link;
pub mod proto;
pub mod session;
pub mod sim;
pub mod wire;
