// SPDX-License-Identifier: GPL-3.0-or-later
//! A Bluetooth Low Energy ELM327 (the "BLE" clones, for phones that cannot do the Serial Port profile): the byte
//! stream rides a GATT service, the adapter's replies as notifications and the commands as writes of at most
//! [`CHUNK`] bytes. UNVERIFIED: written from the services these clones are reported to use, never run against one.
//!
//! [`BleLink`] is a [`Link`], so the protocol engine ([`crate::elm::Elm`]) is unchanged. What it needs of GATT is
//! [`Gatt`]; the BlueZ implementation (D-Bus `GattCharacteristic1`: `WriteValue`, `StartNotify`, `Value` changes, in
//! the broker, which would need the system bus beside its Bluetooth socket) is a seam, not written: the broker's
//! `Opener::ble` answers "unsupported" until it is. [`SimGatt`] puts the simulator behind the same interface.

use std::collections::VecDeque;
use std::io;
use std::time::{Duration, Instant};

use crate::Link;

/// The default ATT payload is 20 bytes (MTU 23); a longer write is split.
pub const CHUNK: usize = 20;

/// (service, notify characteristic, write characteristic), 16-bit UUIDs, in the order to prefer: FFF0 with FFF1 to
/// read and FFF2 to write, and FFE0 with the one FFE1 for both.
pub const SERVICES: [(u16, u16, u16); 2] = [(0xFFF0, 0xFFF1, 0xFFF2), (0xFFE0, 0xFFE1, 0xFFE1)];

/// The 128-bit form of a 16-bit UUID, as BlueZ writes it.
pub fn uuid(short: u16) -> String {
    format!("0000{short:04x}-0000-1000-8000-00805f9b34fb")
}

/// The first of [`SERVICES`] that `have` (the 16-bit UUIDs of the device's characteristics under each service, as
/// `(service, characteristic)` pairs) offers whole.
pub fn pick(have: &[(u16, u16)]) -> Option<(u16, u16, u16)> {
    SERVICES.into_iter().find(|&(s, n, w)| have.contains(&(s, n)) && have.contains(&(s, w)))
}

/// A connected adapter's characteristic pair.
pub trait Gatt: Send {
    /// The most bytes of one write: 20 (the default ATT payload), or what a negotiated MTU allows.
    fn chunk(&self) -> usize {
        CHUNK
    }
    /// One write (at most `chunk()` bytes) to the write characteristic.
    fn write(&mut self, chunk: &[u8]) -> io::Result<()>;
    /// The next notification, waiting up to `timeout`; `None` if none came. A lost connection is an error.
    fn notify(&mut self, timeout: Duration) -> io::Result<Option<Vec<u8>>>;
}

pub struct BleLink<G: Gatt> {
    gatt: G,
    spare: VecDeque<u8>,
}

impl<G: Gatt> BleLink<G> {
    pub fn new(gatt: G) -> Self {
        BleLink { gatt, spare: VecDeque::new() }
    }
}

impl<G: Gatt> Link for BleLink<G> {
    fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
        bytes.chunks(self.gatt.chunk().max(1)).try_for_each(|c| self.gatt.write(c))
    }

    fn recv(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize> {
        if self.spare.is_empty() {
            match self.gatt.notify(timeout)? {
                Some(n) => self.spare.extend(n),
                None => return Ok(0),
            }
        }
        let n = buf.len().min(self.spare.len());
        for b in buf.iter_mut().take(n) {
            *b = self.spare.pop_front().unwrap_or(0);
        }
        Ok(n)
    }
}

/// The simulated ELM327 behind GATT: writes go in, its answer comes back in notifications of at most [`CHUNK`].
pub struct SimGatt<L: Link>(pub L, VecDeque<Vec<u8>>);

impl<L: Link> SimGatt<L> {
    pub fn new(l: L) -> Self {
        SimGatt(l, VecDeque::new())
    }
}

impl<L: Link> Gatt for SimGatt<L> {
    fn write(&mut self, chunk: &[u8]) -> io::Result<()> {
        assert!(chunk.len() <= CHUNK, "a GATT write is one ATT payload");
        self.0.send(chunk)
    }

    fn notify(&mut self, timeout: Duration) -> io::Result<Option<Vec<u8>>> {
        if self.1.is_empty() {
            let end = Instant::now() + timeout;
            let mut b = [0u8; 256];
            loop {
                let n = self.0.recv(&mut b, end.saturating_duration_since(Instant::now()))?;
                self.1.extend(b[..n].chunks(CHUNK).map(<[u8]>::to_vec));
                if n == 0 || !self.1.is_empty() {
                    break;
                }
            }
        }
        Ok(self.1.pop_front())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::elm::Elm;
    use crate::sim::SimLink;

    #[test]
    fn engine_runs_unchanged_over_gatt() {
        let mut elm = Elm::connect(BleLink::new(SimGatt::new(SimLink::new()))).unwrap();
        assert!(elm.version().starts_with("ELM"), "{}", elm.version());
        elm.discover().unwrap();
        assert_eq!(elm.pid(0x0D).unwrap().len(), 1, "speed over notifications split at {CHUNK} bytes");
    }

    #[test]
    fn services() {
        assert_eq!(uuid(0xFFF0), "0000fff0-0000-1000-8000-00805f9b34fb");
        assert_eq!(pick(&[(0xFFE0, 0xFFE1)]), Some((0xFFE0, 0xFFE1, 0xFFE1)));
        assert_eq!(pick(&[(0xFFF0, 0xFFF1), (0xFFE0, 0xFFE1)]), Some((0xFFE0, 0xFFE1, 0xFFE1)), "FFF0 needs its write characteristic");
        assert_eq!(pick(&[(0xFFF0, 0xFFF1), (0xFFF0, 0xFFF2), (0xFFE0, 0xFFE1)]), Some((0xFFF0, 0xFFF1, 0xFFF2)));
        assert_eq!(pick(&[]), None);
    }
}
