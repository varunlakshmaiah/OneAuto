// SPDX-License-Identifier: GPL-3.0-or-later
use aa_proto::ids::*;
use aa_proto::pb::*;
use aa_session::message::Message;
use aa_session::session::{ArtBytes, ChannelHandler, Event, MAX_ART, MediaUpdate, Playback, Track};
use prost::Message as _;

use crate::{CH_MEDIA_STATUS, Thin, capped, info_out};

/// Channel 13: status and metadata become `MediaUpdate`s; nothing is ever answered (m3-protocol 4.3).
/// No size cap below the 8 MiB message cap: no list in these bodies, and album art is often many KB (4.2).
#[derive(Default)]
pub struct MediaStatusChannel {
    log: Thin,
}

impl ChannelHandler for MediaStatusChannel {
    fn channel(&self) -> u8 {
        CH_MEDIA_STATUS
    }

    fn descriptor(&self) -> ChannelDescriptor {
        ChannelDescriptor { id: CH_MEDIA_STATUS as i32, media_playback: Some(MediaPlaybackChannelDescriptor {}), ..Default::default() }
    }

    fn on_message(&mut self, msg: &Message) -> (Vec<Message>, Vec<Event>) {
        let Some(id) = msg.id() else { return info_out("media status: message too short for an id".into()) };
        let p = msg.payload();
        let update = match id {
            MSG_MEDIA_STATUS => MediaPlaybackStatus::decode(p).map(|s| MediaUpdate {
                playback: Some(Playback {
                    state: s.state,
                    source: s.media_source.map(capped),
                    position_s: s.playback_seconds,
                    shuffle: s.shuffle,
                    repeat: s.repeat,
                    repeat_one: s.repeat_one,
                }),
                track: None,
            }),
            MSG_MEDIA_METADATA => MediaMetadata::decode(p).map(|m| MediaUpdate {
                playback: None,
                track: Some(Track {
                    song: m.song.map(capped),
                    artist: m.artist.map(capped),
                    album: m.album.map(capped),
                    art_len: m.album_art.as_ref().map_or(0, Vec::len),
                    art: m.album_art.filter(|a| !a.is_empty() && a.len() <= MAX_ART).map(|a| ArtBytes(a.into())),
                    playlist: m.playlist.map(capped),
                    duration_s: m.duration_seconds,
                    rating: m.rating,
                }),
            }),
            // MSG_MEDIA_INPUT (instrument-cluster input) among them: LIVI ignores it too (m3-protocol 4.2).
            _ => return (vec![], self.log.line("ignored", id, || format!("media status: {id:#06x} ({} bytes) ignored", p.len()))),
        };
        match update {
            Ok(u) => {
                let mut events = self.log.line("received", id, || format!("media status: {id:#06x} received"));
                events.push(Event::MediaStatus(u));
                (vec![], events)
            }
            Err(e) => (vec![], self.log.line("undecodable", id, || format!("media status: {id:#06x} undecodable: {e}"))),
        }
    }
}
