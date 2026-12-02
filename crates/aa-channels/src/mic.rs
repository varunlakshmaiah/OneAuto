// SPDX-License-Identifier: GPL-3.0-or-later
use aa_proto::ids::*;
use aa_proto::pb::*;
use aa_session::message::Message;
use aa_session::session::{ChannelHandler, Event};
use prost::Message as _;

use crate::audio::{out, setup_ready};
use crate::{CH_MIC, HeadUnitConfig, info_out};

/// LIVI uses session 1 for every open (M2 notes 4.2).
const MIC_SESSION: i32 = 1;

/// The microphone source (channel 9). M2 notes section 4.
pub struct MicChannel {
    open: bool,
    /// The phone's acks since the open, and the messages they ack, for the log at the close (M2 notes 4.5).
    acks: (u32, u64),
}

impl MicChannel {
    pub fn new(_cfg: &HeadUnitConfig) -> Self {
        Self { open: false, acks: (0, 0) }
    }

    /// The mic is closed; the line says how the phone acked what it got.
    fn close(&mut self) -> Event {
        self.open = false;
        Event::Info(format!("mic: {} acks from the phone since the open, for {} messages", self.acks.0, self.acks.1))
    }
}

/// One mic data message: a u64 big-endian timestamp in µs, then S16LE mono PCM (M2 notes 4.4).
/// Flags 0x0b, FIRST|LAST|ENCRYPTED without CONTROL (R27).
pub fn mic_message(timestamp_us: u64, pcm: &[u8]) -> Message {
    Message::new(CH_MIC, true, false, MSG_AV_MEDIA_WITH_TIMESTAMP, &[&timestamp_us.to_be_bytes()[..], pcm].concat())
}

impl ChannelHandler for MicChannel {
    fn channel(&self) -> u8 {
        CH_MIC
    }

    fn descriptor(&self) -> ChannelDescriptor {
        ChannelDescriptor {
            id: CH_MIC as i32,
            av_input: Some(AvInputChannelDescriptor {
                codec: Some(MediaCodec::CodecAudioPcm as i32),
                audio_config: Some(AudioConfiguration { sample_rate: 16000, bits_per_sample: 16, channel_count: 1 }),
            }),
            ..Default::default()
        }
    }

    fn on_message(&mut self, msg: &Message) -> (Vec<Message>, Vec<Event>) {
        let Some(id) = msg.id() else { return info_out("mic message too short".into()) };
        let p = msg.payload();
        match id {
            MSG_AV_SETUP_REQUEST => match AvSetupRequest::decode(p) {
                Ok(_) => (vec![setup_ready(CH_MIC)], vec![]),
                Err(e) => info_out(format!("mic: undecodable AvSetupRequest: {e}")),
            },
            MSG_AV_INPUT_OPEN_REQUEST => match AvInputOpenRequest::decode(p) {
                Ok(r) => {
                    let response = AvInputOpenResponse { status: MessageStatus::StatusOk as i32, session_id: Some(MIC_SESSION) };
                    let mut replies = vec![out(CH_MIC, MSG_AV_INPUT_OPEN_RESPONSE, &response)];
                    let mut events = vec![Event::Info(format!(
                        "mic open {} (anc {:?}, ec {:?}, max_unacked {:?})",
                        r.open, r.anc_enabled, r.ec_enabled, r.max_unacked
                    ))];
                    if r.open && !self.open {
                        // The head unit, not the phone, starts the mic stream (M2 notes 4.2 step 3).
                        replies.push(out(CH_MIC, MSG_AV_START_INDICATION, &AvStartIndication {
                            session_id: MIC_SESSION,
                            config_index: 0,
                            ack_mode: None,
                        }));
                        events.push(Event::MicOpen);
                        (self.open, self.acks) = (true, (0, 0));
                    } else if !r.open && self.open {
                        events.extend([Event::MicClose, self.close()]);
                    }
                    (replies, events)
                }
                Err(e) => info_out(format!("mic: undecodable AvInputOpenRequest: {e}")),
            },
            // LIVI treats the phone's stop as a close (M2 notes 4.2 step 5, section 9).
            MSG_AV_STOP_INDICATION if self.open => (vec![], vec![Event::MicClose, self.close()]),
            MSG_AV_STOP_INDICATION => (vec![], vec![]),
            // Acks for our mic data: counted for the log, otherwise ignored, as LIVI does (M2 notes 4.5).
            MSG_AV_MEDIA_ACK => {
                self.acks.0 += 1;
                self.acks.1 += AvMediaAck::decode(p).ok().and_then(|a| a.value).map_or(0, u64::from);
                (vec![], vec![])
            }
            _ => info_out(format!("mic: unknown message {id:#06x}")),
        }
    }
}
