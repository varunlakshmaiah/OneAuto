// SPDX-License-Identifier: GPL-3.0-or-later
//! OneAuto's vehicle telemetry over OBD-II, through an ELM327 adapter or the simulator.
//!
//! **Load tier 3.** Nothing here runs by itself: the oneauto crate's `vehicle` module starts [`run::run`] on a
//! low-priority thread once the Vehicle screen is first opened (or with "connect at start" on), and never before
//! `/run/oneauto/ui-up`.
//!
//! Pure std: the serial and Bluetooth transports are the oneauto crate's; they and [`sim::SimLink`] meet the
//! dialogue through [`Link`].
//!
//! The adapter is untrusted input: replies are read into a buffer of at most [`elm::MAX_REPLY`] bytes and every
//! parser returns an error or nothing on bad input, never a panic (tests/elm.rs has the random-bytes test).
//!
//! S-H2: on the Pi the adapter is held by `oneauto-obd`, a process of its own uid, and OneAuto reaches it only through
//! [`broker`]'s closed set of requests; the simulator stays in OneAuto.
//!
//! Only standard OBD requests go to the car: mode 01, 02 (freeze frame), 03 and 07 reads, UDS 0x22 reads of exactly
//! the maintainer's table's identifiers ([`did`]), and mode 04 (clear codes) only on the user's explicit action. Never mode 08 and never a raw CAN frame (no ATSH, ATCRA, ATMA or monitor commands): [`elm::Elm`]
//! has no way to send anything else.

use std::io;
use std::time::Duration;

pub mod ble;
#[cfg(target_os = "linux")]
pub mod bluez_gatt;
pub mod btdev;
#[cfg(unix)]
pub mod broker;
pub mod did;
pub mod elm;
pub mod pid;
pub mod reply;
pub mod run;
pub mod sched;
pub mod sim;
pub mod store;
pub mod telemetry;
#[cfg(target_os = "linux")]
pub mod transport;

/// A byte stream to an ELM327: a USB serial port, a Bluetooth RFCOMM socket, or the simulator.
pub trait Link: Send {
    /// Writes all of `bytes`.
    fn send(&mut self, bytes: &[u8]) -> io::Result<()>;
    /// Reads what has arrived into `buf`, waiting up to `timeout` for the first byte. `Ok(0)` means nothing came in
    /// that time; a closed stream (an unplugged adapter) is an error.
    fn recv(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize>;
}

impl Link for Box<dyn Link> {
    fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
        (**self).send(bytes)
    }
    fn recv(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize> {
        (**self).recv(buf, timeout)
    }
}
