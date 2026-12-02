// SPDX-License-Identifier: GPL-3.0-or-later
use aa_proto::ids::*;
use aa_proto::pb::*;
use aa_session::message::Message;
use aa_session::session::{ChannelHandler, Event};
use prost::Message as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

use crate::{CH_SENSOR, HeadUnitConfig, info_out};

const DRIVING: i32 = 31;
const PARKED: i32 = 0;

/// The values the start reply reads and the session's pushes update: one source (m3-protocol 2.5).
#[derive(Clone, Debug)]
pub struct SensorLive {
    night: Arc<AtomicBool>,
    restrictions: Arc<AtomicI32>,
}

impl Default for SensorLive {
    fn default() -> Self {
        Self { night: Arc::default(), restrictions: Arc::new(AtomicI32::new(DRIVING)) }
    }
}

impl SensorLive {
    pub fn set(&self, night: bool, bench: bool) {
        self.night.store(night, Ordering::Relaxed);
        self.restrictions.store(if bench { PARKED } else { DRIVING }, Ordering::Relaxed);
    }
}

pub struct SensorChannel {
    live: SensorLive,
}

impl SensorChannel {
    /// Starts `cfg.live` from `cfg.night` and `cfg.bench_mode`; later changes go through `cfg.live.set`.
    pub fn new(cfg: &HeadUnitConfig) -> Self {
        cfg.live.set(cfg.night, cfg.bench_mode);
        Self { live: cfg.live.clone() }
    }
}

/// One sensor per batch (m3-protocol 2.5): the night value or the driving restrictions.
pub fn sensor_batch(night: Option<bool>, restrictions: Option<i32>) -> Message {
    let mut ev = SensorEvent::default();
    ev.night_mode.extend(night.map(|n| NightModeData { night_mode: Some(n) }));
    ev.driving_status.extend(restrictions.map(|r| DrivingStatus { restrictions: r }));
    out(MSG_SENSOR_EVENT, &ev)
}

fn out(id: u16, m: &impl prost::Message) -> Message {
    Message::new(CH_SENSOR, true, false, id, &m.encode_to_vec())
}

impl ChannelHandler for SensorChannel {
    fn channel(&self) -> u8 {
        CH_SENSOR
    }

    fn descriptor(&self) -> ChannelDescriptor {
        let s = |t: SensorType| SupportedSensor { sensor_type: t as i32 };
        ChannelDescriptor {
            id: CH_SENSOR as i32,
            sensor: Some(SensorChannelDescriptor {
                sensors: vec![s(SensorType::SensorDrivingStatus), s(SensorType::SensorNightMode)],
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn on_message(&mut self, msg: &Message) -> (Vec<Message>, Vec<Event>) {
        if msg.id() != Some(MSG_SENSOR_START_REQUEST) {
            return info_out(format!("sensor message {:?} ignored", msg.id()));
        }
        let mut replies = vec![out(MSG_SENSOR_START_RESPONSE, &SensorStartResponse { status: MessageStatus::StatusOk as i32 })];
        // As LIVI does (m3-protocol §0): an undecodable request still gets the OK, and no batch.
        let req = match SensorStartRequest::decode(msg.payload()) {
            Ok(r) => r,
            Err(e) => return (replies, vec![Event::Info(format!("undecodable SensorStartRequest: {e}"))]),
        };
        match SensorType::try_from(req.sensor_type) {
            Ok(SensorType::SensorDrivingStatus) => replies.push(sensor_batch(None, Some(self.live.restrictions.load(Ordering::Relaxed)))),
            Ok(SensorType::SensorNightMode) => replies.push(sensor_batch(Some(self.live.night.load(Ordering::Relaxed)), None)),
            _ => {}
        }
        (replies, vec![])
    }
}
