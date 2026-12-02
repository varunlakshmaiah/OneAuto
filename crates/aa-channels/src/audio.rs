// SPDX-License-Identifier: GPL-3.0-or-later
use aa_proto::ids::*;
use aa_proto::pb::*;
use aa_session::message::Message;
use aa_session::session::{ChannelHandler, Event};
use prost::Message as _;

use crate::{CH_MEDIA_AUDIO, CH_SPEECH_AUDIO, CH_SYSTEM_AUDIO, HeadUnitConfig, info_out};

/// One audio sink: media (4), speech (5) or system (6). M2 notes section 2.
pub struct AudioChannel {
    channel: u8,
    /// (stream type, sample rate, channel count), from M2 notes 2.4.
    format: (i32, u32, u32),
    /// Phones below 5.0 get one ack per media message (M2 notes 2.7).
    acks: bool,
    /// The last start's session id, for acks.
    session: i32,
    /// Media messages logged so far: the first 3 are, for their size and timestamp (M2 notes 10.8).
    logged: u8,
}

impl AudioChannel {
    pub fn new(channel: u8, cfg: &HeadUnitConfig) -> Self {
        let format = match channel {
            CH_MEDIA_AUDIO => (3, 48000, 2),
            CH_SPEECH_AUDIO => (1, 16000, 1),
            CH_SYSTEM_AUDIO => (2, 16000, 1),
            _ => panic!("channel {channel} is not an audio sink"),
        };
        Self { channel, format, acks: cfg.phone_major < 5, session: 0, logged: 0 }
    }
}

pub(crate) fn out(ch: u8, id: u16, m: &impl prost::Message) -> Message {
    Message::new(ch, true, false, id, &m.encode_to_vec())
}

/// {ready, max_unacked 1, [0]}: the same answer on 4, 5, 6 and 9 (M2 notes 2.6, 4.2).
pub(crate) fn setup_ready(ch: u8) -> Message {
    out(ch, MSG_AV_SETUP_RESPONSE, &AvSetupResponse {
        status: AvSetupStatus::AvSetupReady as i32,
        max_unacked: Some(1),
        config_indices: vec![0],
    })
}

impl ChannelHandler for AudioChannel {
    fn channel(&self) -> u8 {
        self.channel
    }

    fn descriptor(&self) -> ChannelDescriptor {
        let (stream, sample_rate, channel_count) = self.format;
        ChannelDescriptor {
            id: self.channel as i32,
            av: Some(AvChannelDescriptor {
                codec: Some(MediaCodec::CodecAudioPcm as i32),
                audio_stream_type: Some(stream),
                audio_configs: vec![AudioConfiguration { sample_rate, bits_per_sample: 16, channel_count }],
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn on_message(&mut self, msg: &Message) -> (Vec<Message>, Vec<Event>) {
        let Some(id) = msg.id() else { return info_out("audio message too short".into()) };
        let (ch, p) = (self.channel, msg.payload());
        match id {
            MSG_AV_SETUP_REQUEST => match AvSetupRequest::decode(p) {
                Ok(_) => (vec![setup_ready(ch)], vec![]),
                Err(e) => info_out(format!("ch {ch}: undecodable AvSetupRequest: {e}")),
            },
            // Like LIVI: the stream starts even if the indication does not decode.
            MSG_AV_START_INDICATION => {
                let mut events = vec![Event::AudioStart { channel: ch }];
                events.push(Event::Info(match AvStartIndication::decode(p) {
                    Ok(s) => {
                        self.session = s.session_id;
                        format!("audio ch {ch} start, session {}", s.session_id)
                    }
                    Err(e) => format!("audio ch {ch} start, undecodable: {e}"),
                }));
                (vec![], events)
            }
            MSG_AV_STOP_INDICATION => (vec![], vec![Event::AudioStop { channel: ch }, Event::Info(format!("audio ch {ch} stop"))]),
            MSG_AV_MEDIA_WITH_TIMESTAMP | MSG_AV_MEDIA => {
                // Id 0 starts with a u64 timestamp, not needed for playback (M2 notes 2.5).
                let pcm = if id == MSG_AV_MEDIA { p } else { p.get(8..).unwrap_or_default() };
                let pcm = &pcm[..pcm.len() & !1]; // whole S16 samples only
                let ack = AvMediaAck { session_id: self.session, value: Some(1), receive_times_ns: vec![] };
                // Every media message is acked, even an empty one, so an old phone's window never stalls.
                let replies = if self.acks { vec![out(ch, MSG_AV_MEDIA_ACK, &ack)] } else { vec![] };
                let mut events = if pcm.is_empty() { vec![] } else { vec![Event::AudioData { channel: ch, pcm: pcm.to_vec() }] };
                if self.logged < 3 {
                    self.logged += 1;
                    let ts = if id == MSG_AV_MEDIA { None } else { p.first_chunk::<8>().map(|t| u64::from_be_bytes(*t)) };
                    let ts = ts.map_or("none".into(), |t| t.to_string());
                    events.push(Event::Info(format!("audio ch {ch} media {}: {} bytes of PCM, timestamp {ts}", self.logged, pcm.len())));
                }
                (replies, events)
            }
            _ => info_out(format!("ch {ch}: unknown audio message {id:#06x}")),
        }
    }
}
