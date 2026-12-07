// SPDX-License-Identifier: GPL-3.0-or-later
//! The screen: direct KMS with the video under the UI (spec 7.2), and the thread that drives it.

pub mod geometry;
mod kms;
pub mod mode;
pub mod run;
pub mod second;

pub use kms::{CommitError, Display, SecondCtx, SecondOutput, PlaneCaps, VBLANK_TIMEOUT, arrow_argb, copy_i420_to_nv12, cursor_plane};
pub(crate) use kms::poll_readable;
