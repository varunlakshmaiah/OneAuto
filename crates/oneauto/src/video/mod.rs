// SPDX-License-Identifier: GPL-3.0-or-later
//! Where the phone's video goes: decoded, paced and shown by the display thread, or captured to a file.

pub mod clock_pacer;
pub mod decode;
pub mod gop;
pub mod local;
pub mod pacer;
mod sink;

pub use sink::{FRAME_ROOM, FileSink, PipelineSink, VideoMsg, VideoRx, VideoSink};
