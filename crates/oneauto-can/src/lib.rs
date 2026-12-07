// SPDX-License-Identifier: GPL-3.0-or-later
//! OneAuto's vehicle networks (load tier 3: nothing here runs before ui-up, and only once a CAN interface, the sensor
//! bus, the canbox or the simulator is added on the Devices page).
//!
//! - [`frame`]: a CAN frame, the candump log format, and the recorded-log player.
//! - [`sock`] (Linux): SocketCAN raw sockets; a car interface opens as a `Listener`, which cannot send.
//! - [`iface`]: an interface's counters (frames, errors, bus-offs, the controller's state, the load).
//! - [`proto`]: the line protocol to OneAuto: decoded channels only, never the car's raw frames (but for the sniffer).
//! - [`dbc`]: the signal database: a bounded DBC parser, the mapping to channels, the decoder.
//! - [`engine`]: the process's core, pure, which the tests drive with the simulator ([`sim`]).
//! - [`sniff`]: the live sniffer and its "mark an event" ranking (read-only by construction).
//! - [`bus`]: the private sensor bus; [`canbox`]: the canbox reader.
//!
//! The devices are reached only by `oneauto-can` (src/bin), a process of its own uid (`can`) that root starts on
//! OneAuto's request after ui-up; OneAuto never opens a CAN socket or the canbox's UART itself. The maintainer's rule for the
//! car's own networks: nothing OneAuto builds ever transmits on them.

pub mod bus;
pub mod canbox;
pub mod climate;
pub mod dbc;
pub mod engine;
pub mod frame;
pub mod iface;
pub mod mark;
pub mod proto;
pub mod sim;
pub mod sniff;
#[cfg(target_os = "linux")]
pub mod sock;
