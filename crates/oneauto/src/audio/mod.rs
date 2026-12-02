// SPDX-License-Identifier: GPL-3.0-or-later
//! Audio: the session's audio through `AudioSink` to the audio thread (`out`), which mixes it
//! (`mixer`: jitter buffers, ducking, upsampling) and plays it on ALSA. Local music (M6) comes the same way, at the
//! file's own rate while no phone is connected (R150), and the audio thread publishes its clock (`clock`, R151).

pub mod bt;
pub mod btaudio;
pub mod call;
mod clock;
pub mod mic;
pub mod mixer;
pub mod out;
mod sink;

pub use clock::MediaClock;
pub use out::{LOCAL_RATES, OutShared, device_rate};
pub use sink::{AudioMsg, AudioRx, AudioSink};

use aa_channels::{CH_MEDIA_AUDIO, CH_SPEECH_AUDIO, CH_SYSTEM_AUDIO};

/// The three Android Auto audio streams, and a Bluetooth call's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stream {
    Media,
    Speech,
    System,
    /// A Bluetooth call's audio (M5b): 16 kHz mono like speech; it silences media while it plays (RB8).
    Call,
}

impl Stream {
    pub fn from_channel(ch: u8) -> Option<Stream> {
        match ch {
            CH_MEDIA_AUDIO => Some(Stream::Media),
            CH_SPEECH_AUDIO => Some(Stream::Speech),
            CH_SYSTEM_AUDIO => Some(Stream::System),
            _ => None,
        }
    }
}
