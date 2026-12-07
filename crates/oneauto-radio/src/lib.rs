// SPDX-License-Identifier: GPL-3.0-or-later
//! OneAuto's radio (docs/design/radio-design.md): one RTL-SDR, many jobs (load tier 3: nothing here runs before ui-up, and
//! only when the tyres are added or a radio page is opened).
//!
//! - [`arbiter`]: the modes, their profiles and workers, the hand-over, and §5's priorities (pure, tested).
//! - [`engine`]: the arbiter carried out over a [`engine::Dongle`]: the real one ([`dongle`]) or the simulator's
//!   ([`sim`]).
//! - [`proto`]: the line protocol between the radio process and OneAuto.
//! - [`targets`]: aircraft (ADS-B) and vessels (AIS) from the external decoders, in a cache with ages.
//! - [`bands`], [`spectrum`]: the band plans, the FFT and the scans' and seeks' station finding.
//! - [`rx`]: the in-process receivers: [`fm`] (stereo, de-emphasis, 48 kHz) and [`am`] (synchronous, automatic gain),
//!   on [`dsp`]'s filters; [`general`], the general-coverage receiver (narrow FM, SSB, AM, a squelch), and
//!   [`emergency`], the Emergency page's channel groups.
//! - [`synth`], [`rds`]: the synthetic transmitters (FM stereo with RDS, AM, narrow FM, SSB, a tone) and RDS's code.
//!
//! The hardware is reached only by `oneauto-radio` (src/bin), a process of its own uid (`radio`); OneAuto never opens
//! the dongle. OneAuto may run the engine itself with the simulator's dongle (it touches no hardware).

pub mod am;
pub mod aprs;
pub mod arbiter;
pub mod bands;
pub mod dongle;
pub mod drm;
pub mod dsp;
pub mod emergency;
pub mod engine;
pub mod fm;
pub mod general;
pub mod proto;
pub mod rds;
pub mod rx;
pub mod sat;
pub mod sim;
pub mod sonde;
pub mod spectrum;
pub mod synth;
pub mod targets;
