// SPDX-License-Identifier: GPL-3.0-or-later
//! Control-channel messages the head unit sends unasked.

use aa_proto::ids::MSG_AUDIO_FOCUS_RESPONSE;
use aa_proto::pb::{AudioFocusResponse, AudioFocusState};
use aa_session::message::Message;
use aa_session::session::CH_CONTROL;
use prost::Message as _;

/// R149: the phone loses audio focus, unasked (`08 03 10 01`), so it pauses its music for local music. Flagged as
/// the session's answers to its focus requests are.
pub fn audio_focus_loss_message() -> Message {
    let body = AudioFocusResponse { focus_state: AudioFocusState::AudioFocusLoss as i32, unsolicited: Some(true) };
    Message::new(CH_CONTROL, true, false, MSG_AUDIO_FOCUS_RESPONSE, &body.encode_to_vec())
}
