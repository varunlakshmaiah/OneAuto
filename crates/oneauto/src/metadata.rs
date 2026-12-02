// SPDX-License-Identifier: GPL-3.0-or-later
//! The latest navigation and now-playing values from the phone (m3-protocol 3, 4), for the
//! diagnostics page. Only the latest of each is kept, so memory stays the same however many arrive.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use aa_channels::{ArtBytes, MediaUpdate, NavUpdate};

use crate::ui::Art;

/// What the diagnostics page shows.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MetadataView {
    pub nav: NavUpdate,
    pub media: MediaUpdate,
    /// The phone's make and model from its service discovery (empty: not said), for the status bar and Phone card.
    pub phone: String,
    /// The session runs over TCP (wireless Android Auto), not the cable: its link's own `wireless()`.
    pub wireless: bool,
    /// The track's album art, decoded (round 2); none until it is, or with none sent.
    pub art: Option<Arc<Art>>,
    /// The phone's battery from control message 23: the raw level and whether it is critical (round 2, G). Kept past
    /// the session's end for a reconnect of the same phone (bug audit L4): the phone sends it only now and then.
    pub battery: Option<(u32, bool)>,
    /// Whose `battery` is: the `phone` it came from.
    pub battery_of: String,
}

/// The art decoder's state: the art last asked for, the one waiting, whether a decoder thread runs, and a generation
/// that a newer track or the session's end moves on, so a late decode never shows on the wrong track.
#[derive(Default)]
struct ArtJob {
    last: Option<ArtBytes>,
    pending: Option<(u64, ArtBytes)>,
    busy: bool,
    generation: u64,
}

/// Shared by the session, which applies the phone's updates and clears them when it ends, and
/// the diagnostics page, which reads snapshots.
#[derive(Clone, Default)]
pub struct Metadata(Arc<Mutex<MetadataView>>, Arc<Mutex<ArtJob>>);

/// Each field the newer update carries replaces the older one; for nav and media a field is a whole
/// group. The destructuring names every field, so one added to the struct and not listed here fails
/// to compile.
macro_rules! newer {
    ($old:expr, $ty:ident $new:expr; $($f:ident),+) => {{
        let $ty { $($f),+ } = $new;
        $(if $f.is_some() { $old.$f = $f; })+
    }};
}

impl Metadata {
    pub fn new() -> Self {
        Self::default()
    }

    /// Each message replaces the last of its kind whole. A stop ends the route, so it clears the rest,
    /// as LIVI does.
    pub fn apply_nav(&self, u: NavUpdate) {
        let nav = &mut self.lock().nav;
        if u.guidance == Some(false) {
            *nav = u;
            return;
        }
        newer!(nav, NavUpdate u; guidance, status, next_turn, turn_distance, state, position);
    }

    /// A status replaces the last status and a metadata message the last metadata (m3-protocol 4.2). A track's new art
    /// is decoded on a thread of its own (one at a time, the newest waiting), never on the session's.
    pub fn apply_media(&self, u: MediaUpdate) {
        let art = u.track.as_ref().map(|t| t.art.clone());
        {
            let media = &mut self.lock().media;
            newer!(media, MediaUpdate u; playback, track);
        }
        let Some(art) = art else { return };
        let mut job = self.1.lock().unwrap_or_else(PoisonError::into_inner);
        if job.last == art {
            return; // the same track's metadata again
        }
        job.generation += 1;
        job.last = art.clone();
        self.lock().art = None;
        let Some(bytes) = art else { return };
        job.pending = Some((job.generation, bytes));
        if !std::mem::replace(&mut job.busy, true) {
            let m = self.clone();
            if std::thread::Builder::new().name("art".into()).spawn(move || m.decode_art()).is_err() {
                job.busy = false;
            }
        }
    }

    /// The art thread: decodes what waits until nothing does; a result for an older track or a finished session is
    /// dropped.
    fn decode_art(&self) {
        loop {
            let (generation, bytes) = {
                let mut job = self.1.lock().unwrap_or_else(PoisonError::into_inner);
                match job.pending.take() {
                    Some(p) => p,
                    None => {
                        job.busy = false;
                        return;
                    }
                }
            };
            let art = crate::art::decode(&bytes.0).map(Arc::new);
            if art.is_none() {
                log::info!("media status: album art ({} bytes) not shown: not a PNG or JPEG this head unit takes", bytes.0.len());
            }
            let job = self.1.lock().unwrap_or_else(PoisonError::into_inner);
            if job.generation == generation {
                self.lock().art = art;
            }
        }
    }

    /// The session's phone: a battery kept from another phone's session goes.
    pub fn set_phone(&self, name: String) {
        let mut v = self.lock();
        if v.battery_of != name {
            if !v.battery_of.is_empty() {
                v.battery = None;
            }
            v.battery_of.clone_from(&name);
        }
        v.phone = name;
    }

    pub fn set_battery(&self, level: u32, critical: bool) {
        let mut v = self.lock();
        v.battery = Some((level, critical));
        v.battery_of = v.phone.clone();
    }

    pub fn set_wireless(&self, on: bool) {
        self.lock().wireless = on;
    }

    pub fn snapshot(&self) -> MetadataView {
        self.lock().clone()
    }

    /// The session's end: everything goes but the battery and whose it is (bug audit L4).
    pub fn clear(&self) {
        let mut job = self.1.lock().unwrap_or_else(PoisonError::into_inner);
        (job.generation, job.last, job.pending) = (job.generation + 1, None, None);
        let mut v = self.lock();
        let (battery, battery_of) = (v.battery, if v.battery.is_some() { std::mem::take(&mut v.battery_of) } else { String::new() });
        *v = MetadataView { battery, battery_of, ..MetadataView::default() };
    }

    fn lock(&self) -> MutexGuard<'_, MetadataView> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aa_channels::{CH_NAV, MediaStatusChannel, NavChannel};
    use aa_proto::ids::{MSG_MEDIA_METADATA, MSG_NAV_NEXT_TURN, MSG_NAV_STATE};
    use aa_proto::pb::{MediaMetadata, NavNextTurn};
    use aa_session::message::Message;
    use aa_session::session::{ChannelHandler, Event};
    use prost::Message as _;

    /// One message through `h`, its updates applied to `m` as the session does; returns the log lines.
    fn feed(m: &Metadata, h: &mut dyn ChannelHandler, id: u16, p: &[u8]) -> Vec<String> {
        let (replies, events) = h.on_message(&Message::new(h.channel(), true, false, id, p));
        assert!(replies.is_empty(), "{id:#06x} got a reply");
        let apply = |e| match e {
            Event::NavStatus(u) => m.apply_nav(u),
            Event::MediaStatus(u) => m.apply_media(u),
            e => panic!("{e:?}"),
        };
        let (lines, updates): (Vec<_>, Vec<_>) = events.into_iter().partition(|e| matches!(e, Event::Info(_)));
        updates.into_iter().for_each(apply);
        lines.into_iter().map(|e| if let Event::Info(t) = e { t } else { unreachable!() }).collect()
    }

    #[test]
    fn metadata_survives_hostile_payloads() {
        let m = Metadata::new();
        // 5 MiB of album art: its length is kept, never its bytes (`Track` has nowhere to keep them).
        let art = MediaMetadata { song: Some("S".into()), album_art: Some(vec![0x89; 5 << 20]), ..Default::default() };
        assert_eq!(feed(&m, &mut MediaStatusChannel::default(), MSG_MEDIA_METADATA, &art.encode_to_vec()), ["media status: 0x8003 received (#1)"]);
        assert_eq!(m.snapshot().media.track.map(|t| t.art_len), Some(5 << 20));

        // 10 000 turns with 1.2 KB road names: only the latest is kept, cut to 256 bytes at a char boundary.
        let turn = |i: i32| NavNextTurn { road_name: format!("{i:05}{}", "€".repeat(400)), turn_type: Some(i), ..Default::default() }.encode_to_vec();
        let mut nav = NavChannel::default();
        let logged: usize = (0..10_000).map(|i| feed(&m, &mut nav, MSG_NAV_NEXT_TURN, &turn(i)).len()).sum();
        assert_eq!(logged, 14, "received lines at the 1st, 2nd, 4th ... 8192nd only");
        let last = Metadata::new();
        feed(&last, &mut NavChannel::default(), MSG_NAV_NEXT_TURN, &turn(9_999));
        assert_eq!(m.snapshot().nav, last.snapshot().nav, "nothing of the 9 999 turns before it is kept");
        let road = m.lock().nav.next_turn.as_ref().map(|t| (t.road.len(), t.road.capacity(), t.road.starts_with("09999€")));
        assert_eq!(road, Some((254, 254, true)), "5 + 83 × 3 bytes: the 84th € would cross 256");

        // Invalid UTF-8: the whole message is dropped with a log line; what was there stays (m3-protocol 4.4).
        let before = m.snapshot();
        let lines = feed(&m, &mut NavChannel::default(), MSG_NAV_NEXT_TURN, &[0x0a, 0x02, 0xc3, 0x28]);
        assert!(matches!(&lines[..], [l] if l.contains("undecodable")), "{lines:?}");
        let lines = feed(&m, &mut MediaStatusChannel::default(), MSG_MEDIA_METADATA, &[0x0a, 0x01, 0x53, 0x12, 0x01, 0xff]);
        assert!(matches!(&lines[..], [l] if l.contains("undecodable")), "{lines:?}");
        assert_eq!(m.snapshot(), before);

        // Empty, truncated and junk bodies on every id, and a message too short for an id: no panic.
        for id in 0x8000..=0x800a {
            for p in [&[][..], &[0x0a, 0x05, 0x41], &[0x08], &[0xff; 3]] {
                feed(&m, &mut NavChannel::default(), id, p);
                feed(&m, &mut MediaStatusChannel::default(), id, p);
            }
        }
        let short = Message { channel: CH_NAV, encrypted: true, control: false, body: vec![0x80] };
        NavChannel::default().on_message(&short);
        MediaStatusChannel::default().on_message(&short);
    }

    /// A value the newer message of a kind leaves out is gone: it means "none for this turn", not "unchanged".
    /// Bug audit L4: the phone's battery (message 23, sent only now and then) is kept across its session's end, so a
    /// reconnect of the same phone shows it at once; another phone's session forgets it.
    #[test]
    fn the_battery_outlives_a_reconnect_of_the_same_phone() {
        let m = Metadata::new();
        m.set_phone("realme RMX3393".into());
        m.set_battery(82, false);
        m.clear();
        assert_eq!(m.snapshot().phone, "", "the rest goes with the session");
        assert_eq!(m.snapshot().battery, Some((82, false)), "kept for a reconnect");
        m.set_phone("realme RMX3393".into());
        assert_eq!(m.snapshot().battery, Some((82, false)), "the same phone: shown at once");
        m.clear();
        m.set_phone("Pixel 8".into());
        assert_eq!(m.snapshot().battery, None, "another phone: not its battery");
        m.clear();
        assert_eq!(m.snapshot(), MetadataView::default(), "no battery known: nothing kept");
    }

    #[test]
    fn nav_messages_replace_their_group_whole() {
        let (m, mut nav) = (Metadata::new(), NavChannel::default());
        let turn = |exit| NavNextTurn { road_name: "A".into(), roundabout_exit_number: exit, ..Default::default() }.encode_to_vec();
        feed(&m, &mut nav, MSG_NAV_NEXT_TURN, &turn(Some(3)));
        feed(&m, &mut nav, MSG_NAV_NEXT_TURN, &turn(None));
        assert_eq!(m.snapshot().nav.next_turn.and_then(|t| t.roundabout_exit), None);
        // a step with road "B", then one without a road: no road in the state group, the turn's road untouched
        feed(&m, &mut nav, MSG_NAV_STATE, &[0x0a, 0x05, 0x12, 0x03, 0x0a, 0x01, 0x42]);
        assert_eq!(m.snapshot().nav.state.and_then(|s| s.road).as_deref(), Some("B"));
        feed(&m, &mut nav, MSG_NAV_STATE, &[0x0a, 0x04, 0x0a, 0x02, 0x08, 0x07]);
        let v = m.snapshot().nav;
        assert_eq!(v.state.as_ref().map(|s| (s.road.as_deref(), s.maneuver)), Some((None, Some(7))));
        assert_eq!(v.next_turn.map(|t| t.road).as_deref(), Some("A"));
        // a stop clears every group
        feed(&m, &mut nav, 0x8002, &[]);
        assert_eq!(m.snapshot().nav, NavUpdate { guidance: Some(false), ..Default::default() });
    }

    /// Round 2 (E): the phone's album art is decoded off the session's thread and shown with its track; a newer track's
    /// art, or none, replaces it; the session's end clears it, and a decode finishing late never brings it back.
    #[test]
    fn album_art_is_decoded_for_its_track() {
        let m = Metadata::new();
        let png = |w: u32, h: u32| {
            let mut out = Vec::new();
            let mut e = png::Encoder::new(&mut out, w, h);
            e.set_color(png::ColorType::Rgb);
            e.set_depth(png::BitDepth::Eight);
            e.write_header().unwrap().write_image_data(&vec![0x40; (w * h * 3) as usize]).unwrap();
            out
        };
        let track = |song: &str, art: Option<Vec<u8>>| MediaMetadata { song: Some(song.into()), album_art: art, ..Default::default() }.encode_to_vec();
        let wait = |m: &Metadata, want: Option<(u32, u32)>| {
            let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while m.snapshot().art.map(|a| (a.width, a.height)) != want {
                assert!(std::time::Instant::now() < end, "art never became {want:?}");
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        };
        let mut ch = MediaStatusChannel::default();
        feed(&m, &mut ch, MSG_MEDIA_METADATA, &track("A", Some(png(400, 300))));
        wait(&m, Some((300, 225)));
        feed(&m, &mut ch, MSG_MEDIA_METADATA, &track("B", Some(png(80, 80))));
        wait(&m, Some((80, 80)));
        feed(&m, &mut ch, MSG_MEDIA_METADATA, &track("C", None));
        assert!(m.snapshot().art.is_none(), "a track without art shows none");
        feed(&m, &mut ch, MSG_MEDIA_METADATA, &track("D", Some(b"not a picture".to_vec())));
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(m.snapshot().art.is_none());
        feed(&m, &mut ch, MSG_MEDIA_METADATA, &track("E", Some(png(2000, 2000))));
        m.clear(); // the session ends while it decodes
        std::thread::sleep(std::time::Duration::from_millis(1500));
        assert!(m.snapshot().art.is_none(), "a late decode never shows after the session");
    }
}
