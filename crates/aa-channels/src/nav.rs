// SPDX-License-Identifier: GPL-3.0-or-later
use aa_proto::ids::*;
use aa_proto::pb::*;
use aa_session::message::Message;
use aa_session::session::{ChannelHandler, CurrentPosition, Event, Lane, NavUpdate, NextTurn, RouteState, TurnDistance};
use prost::Message as _;

use crate::{CH_NAV, Thin, capped, info_out};

/// 0x8006 and 0x8007 are lists that prost decodes whole before the first entry is kept, at about 25
/// times their wire size. A real one is a few KB.
const MAX_LIST_BODY: usize = 64 * 1024;

/// Channel 12: every message becomes a `NavUpdate`; nothing is ever answered (m3-protocol 3.4).
#[derive(Default)]
pub struct NavChannel {
    log: Thin,
}

impl ChannelHandler for NavChannel {
    fn channel(&self) -> u8 {
        CH_NAV
    }

    /// LIVI's values, the only ones proven (m3-protocol 6, 7).
    fn descriptor(&self) -> ChannelDescriptor {
        let images = NavImageOptions { height: 256, width: 256, colour_depth_bits: 32 };
        let nav = NavStatusChannelDescriptor { minimum_interval_ms: 500, r#type: 1, image_options: Some(images) };
        ChannelDescriptor { id: CH_NAV as i32, navigation_status: Some(nav), ..Default::default() }
    }

    fn on_message(&mut self, msg: &Message) -> (Vec<Message>, Vec<Event>) {
        let Some(id) = msg.id() else { return info_out("nav: message too short for an id".into()) };
        let p = msg.payload();
        if matches!(id, MSG_NAV_STATE | MSG_NAV_CURRENT_POSITION) && p.len() > MAX_LIST_BODY {
            return (vec![], self.log.line("too big", id, || format!("nav: {id:#06x} dropped undecoded: {} bytes, over {MAX_LIST_BODY}", p.len())));
        }
        let (mut events, none) = (vec![], NavUpdate::default);
        let update = match id {
            MSG_NAV_START => Ok(NavUpdate { guidance: Some(true), ..none() }),
            MSG_NAV_STOP => Ok(NavUpdate { guidance: Some(false), ..none() }),
            MSG_NAV_STATUS => NavStatus::decode(p).map(|s| NavUpdate { status: Some(s.status), ..none() }),
            MSG_NAV_NEXT_TURN => NavNextTurn::decode(p).map(|t| {
                if let Some(image) = &t.turn_image {
                    let head = &image[..image.len().min(8)];
                    events.extend(self.log.line("image", id, || format!("nav: turn image, {} bytes, starting {head:02x?}", image.len())));
                }
                let next = NextTurn {
                    road: capped(t.road_name),
                    side: t.turn_side,
                    turn_type: t.turn_type,
                    roundabout_exit: t.roundabout_exit_number,
                    image_len: t.turn_image.map(|i| i.len()),
                };
                NavUpdate { next_turn: Some(next), ..none() }
            }),
            MSG_NAV_NEXT_TURN_DISTANCE => NavNextTurnDistance::decode(p).map(|d| {
                let distance = TurnDistance { distance_m: d.distance_m, time_s: d.time_to_turn_seconds, display_e3: d.display_distance_e3, unit: d.display_distance_unit };
                NavUpdate { turn_distance: Some(distance), ..none() }
            }),
            // The first step and destination only, as LIVI (m3-protocol 3.2). The realme on the Pi (Android Auto 6.2)
            // guides with 0x8003, 0x8006 and 0x8007 alone, never 0x8004 or 0x8005.
            MSG_NAV_STATE => NavState::decode(p).map(|s| {
                // O-4: how many steps the phone sends, and what the first two hold (no names), thinned per step count.
                let n = s.steps.len();
                events.extend(self.log.line("steps", n.min(32) as u16, || {
                    let yes = |b: bool| if b { "yes" } else { "no" };
                    let shown = s.steps.iter().take(2).enumerate().map(|(i, st)| {
                        let m = st.maneuver.as_ref().and_then(|m| m.r#type).map_or("none".into(), |t| t.to_string());
                        let cue = st.cue.as_ref().is_some_and(|c| c.alternate_text.iter().any(|t| !t.trim().is_empty()));
                        format!("step {}: maneuver {m}, road {}, cue {}, {} lanes", i + 1, yes(road_named(st)), yes(cue), st.lanes.len())
                    });
                    std::iter::once(format!("nav: 0x8006 with {n} steps, {} destinations", s.destinations.len())).chain(shown).collect::<Vec<_>>().join("; ")
                }));
                let mut steps = s.steps.into_iter();
                let (step, then) = (steps.next().unwrap_or_default(), steps.next().unwrap_or_default());
                let maneuver = step.maneuver.unwrap_or_default();
                let mut lanes: Vec<Lane> = step
                    .lanes
                    .iter()
                    .take(8)
                    .map(|l| Lane {
                        shapes: l.lane_directions.iter().filter_map(|d| d.shape).take(4).collect(),
                        highlighted: l.lane_directions.iter().any(|d| d.is_highlighted == Some(true)),
                    })
                    .collect();
                // The research (G): which lane numbering the wire uses isn't confirmed (aasdk 0 to 9, Google's library
                // 1 to 10). The raw shapes go to the log; one past 9 means the other numbering: no lane is drawn.
                if !lanes.is_empty() {
                    let raw: Vec<&Vec<i32>> = lanes.iter().map(|l| &l.shapes).collect();
                    let odd = lanes.iter().flat_map(|l| &l.shapes).any(|s| !(0..=9).contains(s));
                    let text = format!("nav: lanes {raw:?}{}", if odd { "; a shape past 9: not drawn" } else { "" });
                    events.extend(self.log.line(if odd { "odd lanes" } else { "lanes" }, id, || text));
                    if odd {
                        lanes.clear();
                    }
                }
                let state = RouteState {
                    maneuver: maneuver.r#type,
                    roundabout_exit: maneuver.roundabout_exit_number,
                    road: road(&step),
                    destination: s.destinations.into_iter().next().and_then(|d| d.address).map(capped),
                    then_maneuver: then.maneuver.as_ref().and_then(|m| m.r#type),
                    then_road: road(&then),
                    lanes,
                };
                NavUpdate { state: Some(state), ..none() }
            }),
            MSG_NAV_CURRENT_POSITION => NavCurrentPosition::decode(p).map(|c| {
                let step = c.step_distance.unwrap_or_default();
                let d = step.distance.unwrap_or_default();
                let to = c.destination_distances.into_iter().next().unwrap_or_default();
                let left = to.distance.unwrap_or_default();
                let position = CurrentPosition {
                    distance_m: d.distance_m,
                    display_distance: d.display_value.map(capped),
                    unit: d.display_unit,
                    time_s: step.time_to_step_seconds,
                    eta: to.estimated_time_of_arrival.map(capped),
                    remaining_m: left.distance_m,
                    remaining_display: left.display_value.map(capped),
                    remaining_unit: left.display_unit,
                    remaining_s: to.time_to_arrival_seconds,
                    current_road: c.current_road.and_then(|r| r.name).filter(|n| !n.trim().is_empty()).map(capped),
                };
                NavUpdate { position: Some(position), ..none() }
            }),
            // 0x8008 and 0x8009 (LIVI only) among them (m3-protocol 1.2).
            _ => return (vec![], self.log.line("ignored", id, || format!("nav: {id:#06x} ({} bytes) ignored", p.len()))),
        };
        match update {
            Ok(u) => {
                events.extend(self.log.line("received", id, || format!("nav: {id:#06x} received")));
                events.push(Event::NavStatus(u));
            }
            Err(e) => events.extend(self.log.line("undecodable", id, || format!("nav: {id:#06x} undecodable: {e}"))),
        }
        (vec![], events)
    }
}

/// A step's road: the name it gives, else its instruction's first text (a step on an unnamed road).
fn road(step: &NavStep) -> Option<String> {
    let name = step.road.as_ref().and_then(|r| r.name.clone()).filter(|_| road_named(step));
    let cue = || step.cue.as_ref().and_then(|c| c.alternate_text.iter().find(|t| !t.trim().is_empty()).cloned());
    name.or_else(cue).map(capped)
}

fn road_named(step: &NavStep) -> bool {
    step.road.as_ref().and_then(|r| r.name.as_deref()).is_some_and(|n| !n.trim().is_empty())
}
