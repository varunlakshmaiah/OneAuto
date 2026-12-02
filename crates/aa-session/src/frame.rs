// SPDX-License-Identifier: GPL-3.0-or-later
//! Android Auto frame codec.
//!
//! Wire layout: `[channel u8][flags u8][len u16 BE][total u32 BE, only if FIRST && !LAST][payload]`.
//! Everything decoded here comes from the phone and is treated as untrusted.

pub const FLAG_FIRST: u8 = 0x01;
pub const FLAG_LAST: u8 = 0x02;
pub const FLAG_CONTROL: u8 = 0x04;
pub const FLAG_ENCRYPTED: u8 = 0x08;

/// Upper bound for one reassembled message; larger claims from the phone are rejected.
pub const MAX_MESSAGE: u32 = 8 * 1024 * 1024;

const HEADER_LEN: usize = 4;
const TOTAL_LEN_LEN: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub channel: u8,
    pub flags: u8,
    pub total_len: Option<u32>,
    pub payload: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum FrameError {
    #[error("message length {0} exceeds the {MAX_MESSAGE}-byte limit")]
    TooLarge(u32),
    #[error("payload of {0} bytes does not fit in one frame")]
    PayloadTooLarge(usize),
    #[error("flags {0:#04x} are not a complete single frame (FIRST|LAST)")]
    NotSingleFrame(u8),
}

fn carries_total_len(flags: u8) -> bool {
    flags & FLAG_FIRST != 0 && flags & FLAG_LAST == 0
}

/// Decodes one frame from the front of `buf`.
/// `Ok(None)` means more bytes are needed; the `usize` is how many bytes the frame used.
pub fn decode(buf: &[u8]) -> Result<Option<(Frame, usize)>, FrameError> {
    if buf.len() < HEADER_LEN {
        return Ok(None);
    }
    let (channel, flags) = (buf[0], buf[1]);
    let payload_len = usize::from(u16::from_be_bytes([buf[2], buf[3]]));
    let mut offset = HEADER_LEN;
    let total_len = if carries_total_len(flags) {
        let Some(bytes) = buf.get(offset..offset + TOTAL_LEN_LEN) else {
            return Ok(None);
        };
        let total = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        if total > MAX_MESSAGE {
            return Err(FrameError::TooLarge(total));
        }
        offset += TOTAL_LEN_LEN;
        Some(total)
    } else {
        None
    };
    let Some(payload) = buf.get(offset..offset + payload_len) else {
        return Ok(None);
    };
    let frame = Frame { channel, flags, total_len, payload: payload.to_vec() };
    Ok(Some((frame, offset + payload_len)))
}

/// Encodes one complete frame; `flags` must contain both FIRST and LAST.
pub fn encode(channel: u8, flags: u8, payload: &[u8]) -> Result<Vec<u8>, FrameError> {
    if flags & (FLAG_FIRST | FLAG_LAST) != FLAG_FIRST | FLAG_LAST {
        return Err(FrameError::NotSingleFrame(flags));
    }
    let len = u16::try_from(payload.len()).map_err(|_| FrameError::PayloadTooLarge(payload.len()))?;
    let mut out = Vec::with_capacity(HEADER_LEN + payload.len());
    out.extend([channel, flags]);
    out.extend(len.to_be_bytes());
    out.extend(payload);
    Ok(out)
}

/// The message id in the first two payload bytes, big-endian.
pub fn message_id(payload: &[u8]) -> Option<u16> {
    payload.get(..2).map(|b| u16::from_be_bytes([b[0], b[1]]))
}
