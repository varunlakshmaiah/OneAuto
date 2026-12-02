// SPDX-License-Identifier: GPL-3.0-or-later
use aa_proto::ids::*;
use aa_proto::pb::*;
use aa_session::message::Message;
use aa_session::session::{ChannelHandler, Event};
use prost::Message as _;

use crate::audio::out;
use crate::{CH_INPUT, HeadUnitConfig, info_out};

pub struct InputChannel {
    /// The content area's size in tier pixels (M2 notes 5.4), not the display's.
    size: (u32, u32),
}

/// `TouchEvent.action` (M2 notes 5.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerAction {
    Down = 0,
    Up = 1,
    Moved = 2,
    PointerDown = 5,
    PointerUp = 6,
}

/// One touch report: every pointer down as (x, y, pointer id) in content pixels, and the action of
/// the one at `action_index` in `pointers` (M2 notes 5.2, 5.3). Flags 0x0b, like mic data.
pub fn touch_message(timestamp_us: u64, pointers: &[(u32, u32, u32)], action: PointerAction, action_index: u32) -> Message {
    let pointers = pointers.iter().map(|&(x, y, pointer_id)| PointerData { x, y, pointer_id }).collect();
    let touch = TouchEvent { pointers, action_index: Some(action_index), action: Some(action as i32) };
    let report = InputReport { timestamp: timestamp_us, touch_event: Some(touch), ..Default::default() };
    Message::new(CH_INPUT, true, false, MSG_INPUT_REPORT, &report.encode_to_vec())
}

/// One key report: an Android `keycode` going down or up, metastate 0 and longpress false, as LIVI
/// sends (M2 notes 5.5). A click is a down report, then an up report.
pub fn key_message(timestamp_us: u64, keycode: u32, down: bool) -> Message {
    let key = Key { keycode, down, metastate: 0, longpress: Some(false) };
    let report = InputReport { timestamp: timestamp_us, key_event: Some(KeyEvent { keys: vec![key] }), ..Default::default() };
    Message::new(CH_INPUT, true, false, MSG_INPUT_REPORT, &report.encode_to_vec())
}

/// The rotary's keycode (offered in discovery): a turn is a relative event of it.
pub const KEYCODE_ROTARY: u32 = 65536;

/// O-14: a turn of the rotary, `delta` detents (clockwise positive), as LIVI sends it (M2 notes 5.5).
pub fn rotary_message(timestamp_us: u64, delta: i32) -> Message {
    let turn = RelativeEvent { data: vec![RelativeInput { keycode: KEYCODE_ROTARY, delta }] };
    let report = InputReport { timestamp: timestamp_us, relative_event: Some(turn), ..Default::default() };
    Message::new(CH_INPUT, true, false, MSG_INPUT_REPORT, &report.encode_to_vec())
}

/// R42: the minimal list from M2 notes 5.5, and 65536, the rotary (sent since O-14); O-15: the rest of
/// the media keys (86 stop, 89 rewind, 90 fast forward, 126 play, 127 pause).
const KEYCODES: [i32; 17] = [3, 4, 19, 20, 21, 22, 23, 84, 85, 86, 87, 88, 89, 90, 126, 127, 65536];

impl InputChannel {
    pub fn new(cfg: &HeadUnitConfig) -> Self {
        let c = cfg.projection().content;
        Self { size: (c.w, c.h) }
    }
}

impl ChannelHandler for InputChannel {
    fn channel(&self) -> u8 {
        CH_INPUT
    }

    fn descriptor(&self) -> ChannelDescriptor {
        ChannelDescriptor {
            id: CH_INPUT as i32,
            input: Some(InputChannelDescriptor {
                keycodes: KEYCODES.to_vec(),
                touchscreens: vec![Touchscreen { width: self.size.0 as i32, height: self.size.1 as i32, r#type: None }],
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn on_message(&mut self, msg: &Message) -> (Vec<Message>, Vec<Event>) {
        match msg.id() {
            // Status 0 whatever it asks, even undecodable (R34): the phone may ask with no keycodes.
            Some(MSG_INPUT_BINDING_REQUEST) => {
                // The first 16 keycodes only: the phone decides how many there are, and so how long the line is.
                let shown = |k: &[i32]| if k.len() > 16 { format!("{:?}... of {} keycodes", &k[..16], k.len()) } else { format!("{k:?}") };
                let keys = BindingRequest::decode(msg.payload()).map_or_else(|e| format!("undecodable: {e}"), |r| shown(&r.keycodes));
                let reply = out(CH_INPUT, MSG_INPUT_BINDING_RESPONSE, &BindingResponse { status: 0 });
                (vec![reply], vec![Event::Info(format!("input: key binding request ({keys}) answered with status 0"))])
            }
            Some(MSG_INPUT_FEEDBACK) => info_out(format!("input feedback ({} bytes) ignored", msg.payload().len())),
            id => info_out(format!("input message {id:04x?} ignored")),
        }
    }
}
