// SPDX-License-Identifier: GPL-3.0-or-later
//! OneAuto's cheap sensors (load tier 3: nothing here runs before ui-up, and only when a Drive view, the demo or a
//! sensor asks).
//!
//! - [`chan`]: the normalised channels and the store the Drive views read; also the sensor process's line protocol.
//! - [`sim`]: the synthetic drive (OneAuto's demo mode, and the sensors' simulator).
//! - [`ble`]: Bluetooth Low Energy tyre sensors (parser and simulator; the BlueZ scan is a seam).
//! - [`imu`], [`nmea`], [`w1`], [`tpms`]: each sensor's decoding, pure and bounded (`tpms` parses rtl_433's lines for
//!   oneauto-radio, which owns the RTL-SDR since FM arrived).
//!
//! The hardware is reached only by `oneauto-sensors` (src/bin), a process of its own uid (`sensors`) that root starts
//! after ui-up when a sensor is present or enabled; OneAuto never opens an I2C, GPIO, 1-Wire or radio device itself.
//! The radio (the tyres' RTL-SDR) is oneauto-radio's process.

pub mod ble;
pub mod chan;
pub mod ident;
pub mod imu;
pub mod nmea;
pub mod sim;
pub mod tpms;
pub mod w1;
