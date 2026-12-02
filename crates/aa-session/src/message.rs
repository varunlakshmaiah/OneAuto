// SPDX-License-Identifier: GPL-3.0-or-later
//! Per-channel reassembly of decrypted frames into session messages.

use std::collections::HashMap;

use crate::frame::{message_id, Frame, FrameError, FLAG_CONTROL, FLAG_ENCRYPTED, FLAG_FIRST, FLAG_LAST, MAX_MESSAGE};

/// Largest plaintext carried by one outgoing frame.
pub const MAX_FRAME_PLAINTEXT: usize = 16 * 1024;

/// One session message; `body` is the message id (big-endian) followed by the payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub channel: u8,
    pub encrypted: bool,
    pub control: bool,
    pub body: Vec<u8>,
}

impl Message {
    pub fn new(channel: u8, encrypted: bool, control: bool, id: u16, payload: &[u8]) -> Self {
        let mut body = id.to_be_bytes().to_vec();
        body.extend(payload);
        Self { channel, encrypted, control, body }
    }

    pub fn id(&self) -> Option<u16> {
        message_id(&self.body)
    }

    pub fn payload(&self) -> &[u8] {
        self.body.get(2..).unwrap_or(&[])
    }
}

/// Frame flags for sending `m` as a single frame.
pub fn frame_flags(m: &Message) -> u8 {
    let mut flags = FLAG_FIRST | FLAG_LAST;
    if m.encrypted {
        flags |= FLAG_ENCRYPTED;
    }
    if m.control {
        flags |= FLAG_CONTROL;
    }
    flags
}

#[derive(Default)]
pub struct Reassembler {
    partial: HashMap<u8, Message>,
}

impl Reassembler {
    /// Feeds one frame whose payload has already been decrypted into `plaintext`.
    pub fn push(&mut self, frame: &Frame, plaintext: Vec<u8>) -> Result<Option<Message>, FrameError> {
        let ch = frame.channel;
        let mut msg = if frame.flags & FLAG_FIRST != 0 {
            self.partial.remove(&ch);
            Message {
                channel: ch,
                encrypted: frame.flags & FLAG_ENCRYPTED != 0,
                control: frame.flags & FLAG_CONTROL != 0,
                body: Vec::new(),
            }
        } else if let Some(m) = self.partial.remove(&ch) {
            m
        } else {
            return Ok(None); // continuation with no FIRST: drop
        };
        msg.body.extend(plaintext);
        // This channel's old partial is already removed, so `held` is every other channel's bytes.
        let held: usize = self.partial.values().map(|m| m.body.len()).sum();
        let total = held + msg.body.len();
        if msg.body.len() > MAX_MESSAGE as usize || total > MAX_MESSAGE as usize {
            return Err(FrameError::TooLarge(u32::try_from(total).unwrap_or(u32::MAX)));
        }
        if frame.flags & FLAG_LAST != 0 {
            return Ok(Some(msg));
        }
        self.partial.insert(ch, msg);
        Ok(None)
    }
}
