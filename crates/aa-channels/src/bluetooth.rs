// SPDX-License-Identifier: GPL-3.0-or-later
use aa_proto::ids::*;
use aa_proto::pb::*;
use aa_session::message::Message;
use aa_session::session::{ChannelHandler, Event};
use prost::Message as _;

use crate::{CH_BLUETOOTH, HeadUnitConfig, Thin, capped};

/// Numeric comparison, the only method BlueZ's DisplayYesNo agent does (m5-protocol 5, R124).
const NUMERIC_COMPARISON: i32 = 2;

/// Channel 10, offered only when the adapter's address is known (R124): a pairing request is
/// answered OK, with `already_paired` from BlueZ's bonds; pairing itself happens over Bluetooth.
pub struct BluetoothChannel {
    car_address: String,
    bonded: fn(&str) -> bool,
    log: Thin,
}

impl BluetoothChannel {
    pub fn new(cfg: &HeadUnitConfig) -> Self {
        Self { car_address: cfg.bt_address.clone().unwrap_or_default(), bonded: cfg.bt_bonded, log: Thin::default() }
    }
}

impl ChannelHandler for BluetoothChannel {
    fn channel(&self) -> u8 {
        CH_BLUETOOTH
    }

    fn descriptor(&self) -> ChannelDescriptor {
        let bluetooth = BluetoothChannelDescriptor { car_address: self.car_address.clone(), pairing_methods: vec![NUMERIC_COMPARISON] };
        ChannelDescriptor { id: CH_BLUETOOTH as i32, bluetooth: Some(bluetooth), ..Default::default() }
    }

    fn on_message(&mut self, msg: &Message) -> (Vec<Message>, Vec<Event>) {
        let Some(id) = msg.id() else { return crate::info_out("bluetooth: message too short for an id".into()) };
        if id != MSG_BT_PAIRING_REQUEST {
            return (vec![], self.log.line("ignored", id, || format!("bluetooth: {id:#06x} ({} bytes) ignored", msg.payload().len())));
        }
        let req = match BluetoothPairingRequest::decode(msg.payload()) {
            Ok(r) => r,
            Err(e) => return (vec![], self.log.line("undecodable", id, || format!("bluetooth: pairing request undecodable: {e}"))),
        };
        let already_paired = (self.bonded)(&capped(req.phone_address));
        let reply = BluetoothPairingResponse { status: 0, already_paired };
        let events = self.log.line("pairing", id, || format!("bluetooth: pairing request (method {}), already paired {already_paired}", req.method));
        (vec![Message::new(CH_BLUETOOTH, true, false, MSG_BT_PAIRING_RESPONSE, &reply.encode_to_vec())], events)
    }
}
