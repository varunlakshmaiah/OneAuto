// SPDX-License-Identifier: GPL-3.0-or-later
//! OneAuto's small hardware controls, all pure and driven by tests with synthetic input:
//! [`encoder`] (a second rotary knob on GPIO pins), [`knobmap`] (what a turn means on each page), [`ring`] (a WS2812
//! LED ring over SPI) and [`fan`] (a fan that follows the CPU temperature).
//! Nothing here runs by itself: the oneauto crate starts each one lazily after the first frame, and only when its
//! Devices-page entry is added.

pub mod encoder;
pub mod fan;
pub mod knobmap;
pub mod ring;
