// SPDX-License-Identifier: GPL-3.0-or-later
//! Version exchange: the first plaintext messages on channel 0.
//! Version numbers confirmed against LIVI; see docs/protocol/checked-values.md and docs/protocol/transport-and-session.md.

use crate::frame::{encode, message_id};

pub const MSG_VERSION_REQUEST: u16 = 0x0001;
pub const MSG_VERSION_RESPONSE: u16 = 0x0002;
pub const PROTOCOL_VERSION: (u16, u16) = (6, 1);
pub const VERSION_REQUEST_FLAGS: u8 = 0x03;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VersionResponse {
    pub major: u16,
    pub minor: u16,
    pub status: u16,
}

/// The complete version-request frame for channel 0.
pub fn version_request() -> Vec<u8> {
    let (major, minor) = PROTOCOL_VERSION;
    let mut payload = Vec::with_capacity(6);
    payload.extend(MSG_VERSION_REQUEST.to_be_bytes());
    payload.extend(major.to_be_bytes());
    payload.extend(minor.to_be_bytes());
    encode(0, VERSION_REQUEST_FLAGS, &payload).expect("six-byte payload always fits one frame")
}

/// Parses a version-response payload (including its message id).
pub fn parse_version_response(payload: &[u8]) -> Option<VersionResponse> {
    if message_id(payload)? != MSG_VERSION_RESPONSE || payload.len() < 8 {
        return None;
    }
    let word = |i: usize| u16::from_be_bytes([payload[i], payload[i + 1]]);
    Some(VersionResponse { major: word(2), minor: word(4), status: word(6) })
}
