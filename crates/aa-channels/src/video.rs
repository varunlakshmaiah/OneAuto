// SPDX-License-Identifier: GPL-3.0-or-later
use aa_proto::ids::*;
use aa_proto::pb::*;
use aa_session::message::Message;
use aa_session::session::{ChannelHandler, Event};
use prost::Message as _;

use crate::{CH_VIDEO, HeadUnitConfig, Projection, info_out};

pub struct VideoChannel {
    cfg: HeadUnitConfig,
    session: i32,
}

impl VideoChannel {
    pub fn new(cfg: &HeadUnitConfig) -> Self {
        Self { cfg: cfg.clone(), session: 0 }
    }

    /// The frame rate offered: 30 if asked for, otherwise 60.
    fn fps(&self) -> u32 {
        if self.cfg.fps == 30 { 30 } else { 60 }
    }
}

fn out(id: u16, m: &impl prost::Message) -> Message {
    Message::new(CH_VIDEO, true, false, id, &m.encode_to_vec())
}

fn focus(mode: VideoFocusMode, unrequested: bool) -> Message {
    out(MSG_VIDEO_FOCUS_INDICATION, &VideoFocusIndication { mode: Some(mode as i32), unrequested: Some(unrequested) })
}

/// The Android Auto button's: the screen given back to the phone unasked, `08 01 10 01` (m1-protocol 5.16, R45).
pub fn focus_projected_message() -> Message {
    focus(VideoFocusMode::FocusProjected, true)
}

/// F2's: the screen taken from the phone unasked, `08 02 10 01` (R50).
pub fn focus_native_message() -> Message {
    focus(VideoFocusMode::FocusNative, true)
}

impl ChannelHandler for VideoChannel {
    fn channel(&self) -> u8 {
        CH_VIDEO
    }

    fn descriptor(&self) -> ChannelDescriptor {
        let Projection { tier, margins: (mw, mh), .. } = self.cfg.projection();
        let res = match tier {
            (800, _) => VideoResolution::Res800x480,
            (1280, _) => VideoResolution::Res1280x720,
            _ => VideoResolution::Res1920x1080,
        };
        let rate = if self.fps() == 30 { VideoFrameRate::Fps30 } else { VideoFrameRate::Fps60 };
        ChannelDescriptor {
            id: CH_VIDEO as i32,
            av: Some(AvChannelDescriptor {
                codec: Some(MediaCodec::CodecVideoH264Bp as i32),
                video_configs: vec![VideoConfig {
                    resolution: Some(res as i32),
                    frame_rate: Some(rate as i32),
                    margin_width: Some(mw),
                    margin_height: Some(mh),
                    density_dpi: Some(self.cfg.dpi),
                    pixel_aspect_ratio_e4: Some(10000),
                    codec: Some(MediaCodec::CodecVideoH264Bp as i32),
                    ..Default::default()
                }],
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn on_message(&mut self, msg: &Message) -> (Vec<Message>, Vec<Event>) {
        let Some(id) = msg.id() else { return info_out("video message too short".into()) };
        let p = msg.payload();
        let ack = |s: &Self| out(MSG_AV_MEDIA_ACK, &AvMediaAck { session_id: s.session, value: Some(1), receive_times_ns: vec![] });
        let acks = self.cfg.phone_major < 6;
        match id {
            MSG_AV_SETUP_REQUEST => match AvSetupRequest::decode(p) {
                Ok(_) => (
                    vec![
                        out(MSG_AV_SETUP_RESPONSE, &AvSetupResponse {
                            status: AvSetupStatus::AvSetupReady as i32,
                            max_unacked: Some(1),
                            config_indices: vec![0],
                        }),
                        focus(VideoFocusMode::FocusProjected, false),
                    ],
                    vec![],
                ),
                Err(e) => info_out(format!("undecodable AvSetupRequest: {e}")),
            },
            MSG_AV_START_INDICATION => match AvStartIndication::decode(p) {
                Ok(s) => {
                    self.session = s.session_id;
                    let (w, h) = self.cfg.projection().tier;
                    let accepted = format!("phone accepted video config {}: H.264 {w}x{h}@{}", s.config_index, self.fps());
                    (vec![], vec![Event::VideoStart { session: s.session_id }, Event::Info(accepted)])
                }
                Err(e) => info_out(format!("undecodable AvStartIndication: {e}")),
            },
            MSG_AV_STOP_INDICATION => match AvStopIndication::decode(p) {
                Ok(_) => (vec![], vec![Event::VideoStop]),
                Err(e) => info_out(format!("undecodable AvStopIndication: {e}")),
            },
            MSG_AV_MEDIA_WITH_TIMESTAMP => match p.split_first_chunk::<8>() {
                Some((ts, data)) => (
                    if acks { vec![ack(self)] } else { vec![] },
                    vec![Event::VideoFrame { pts_us: u64::from_be_bytes(*ts), data: data.to_vec() }],
                ),
                None => info_out("AvMediaWithTimestamp shorter than 8 bytes".into()),
            },
            MSG_AV_MEDIA => (if acks { vec![ack(self)] } else { vec![] }, vec![Event::VideoConfig(p.to_vec())]),
            MSG_VIDEO_FOCUS_REQUEST => match VideoFocusRequest::decode(p) {
                // Native (2) or native transient (3) is answered native (R45); anything else projected, as in M1.
                // With native focus on, a projected (1) request also ends a Home the phone did not ask for (R50).
                Ok(r) => {
                    let native = self.cfg.native_focus && matches!(r.mode(), VideoFocusMode::FocusNative | VideoFocusMode::FocusNativeTransient);
                    let projected = self.cfg.native_focus && r.mode == Some(VideoFocusMode::FocusProjected as i32);
                    let (mode, answer) = if native { (VideoFocusMode::FocusNative, "native") } else { (VideoFocusMode::FocusProjected, "projected") };
                    let line = Event::Info(format!("video focus request: mode {:?}, reason {:?}; answered {answer}", r.mode, r.reason));
                    let event = [native.then_some(Event::NativeFocus), projected.then_some(Event::ProjectedFocus)];
                    (vec![focus(mode, false)], event.into_iter().flatten().chain([line]).collect())
                }
                Err(e) => info_out(format!("undecodable VideoFocusRequest: {e}")),
            },
            _ => info_out(format!("unknown video message {id:#06x}")),
        }
    }
}
