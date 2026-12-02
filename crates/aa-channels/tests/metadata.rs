// SPDX-License-Identifier: GPL-3.0-or-later
//! Navigation status (12) and media playback status (13), docs/protocol/sensors-navigation-and-media.md sections 3, 4 and 6:
//! the byte-exact offers, every message turned into an update, and never a reply (3.4, 4.3).
use aa_channels::*;
use aa_proto::pb::{ChannelDescriptor, NavNextTurn};
use aa_session::message::Message;
use aa_session::session::{ChannelHandler, Event};
use prost::Message as _;

/// The events `p` gives on `h`'s channel; it must never answer.
fn on(h: &mut dyn ChannelHandler, id: u16, p: &[u8]) -> Vec<Event> {
    let (replies, events) = h.on_message(&Message::new(h.channel(), true, false, id, p));
    assert!(replies.is_empty(), "{id:#06x} got a reply: {replies:?}");
    events
}

fn nav(id: u16, p: &[u8]) -> NavUpdate {
    let events = on(&mut NavChannel::default(), id, p);
    events.into_iter().find_map(|e| if let Event::NavStatus(u) = e { Some(u) } else { None }).unwrap_or_else(|| panic!("{id:#06x}: no update"))
}

fn media(id: u16, p: &[u8]) -> MediaUpdate {
    let events = on(&mut MediaStatusChannel::default(), id, p);
    events.into_iter().find_map(|e| if let Event::MediaStatus(u) = e { Some(u) } else { None }).unwrap_or_else(|| panic!("{id:#06x}: no update"))
}

fn info_only(e: &[Event]) -> bool {
    matches!(e, [Event::Info(_)])
}

/// The log lines `p` gives on `h`, and whether it gave an update.
fn lines(h: &mut dyn ChannelHandler, id: u16, p: &[u8]) -> (Vec<String>, bool) {
    let events = on(h, id, p);
    let updated = events.iter().any(|e| matches!(e, Event::NavStatus(_) | Event::MediaStatus(_)));
    (events.into_iter().filter_map(|e| if let Event::Info(t) = e { Some(t) } else { None }).collect(), updated)
}

#[test]
fn discovery_offers_nav_and_media_status() {
    let ds: Vec<ChannelDescriptor> = handlers(&HeadUnitConfig::default()).iter().map(|h| h.descriptor()).collect();
    let mut ids: Vec<i32> = ds.iter().map(|d| d.id).collect();
    ids.sort();
    assert_eq!(ids, [1, 3, 4, 5, 6, 8, 9, 12, 13]);
    let bytes = |id| ds.iter().find(|d| d.id == id).unwrap().encode_to_vec();
    // §6, as encoded there: 500 ms, type 1 (images), 256 × 256 × 32, height first
    assert_eq!(bytes(12), [0x08, 0x0c, 0x42, 0x0f, 0x08, 0xf4, 0x03, 0x10, 0x01, 0x1a, 0x08, 0x08, 0x80, 0x02, 0x10, 0x80, 0x02, 0x18, 0x20]);
    // §4.1: empty, but present
    assert_eq!(bytes(13), [0x08, 0x0d, 0x4a, 0x00]);
    assert_eq!([CH_NAV, CH_MEDIA_STATUS], [12, 13]);
}

#[test]
fn nav_messages_decode() {
    let none = NavUpdate::default;
    // 0x8001 start, 0x8002 stop: empty (§3.2)
    assert_eq!(nav(0x8001, &[]), NavUpdate { guidance: Some(true), ..none() });
    assert_eq!(nav(0x8002, &[]), NavUpdate { guidance: Some(false), ..none() });
    // 0x8003 status: 3 rerouting; an unknown value stays its number (§3.3)
    assert_eq!(nav(0x8003, &[0x08, 0x03]), NavUpdate { status: Some(3), ..none() });
    assert_eq!(nav(0x8003, &[0x08, 0x07]), NavUpdate { status: Some(7), ..none() });

    // 0x8004 next turn: road "A1", side 2 right, type 4 turn, a 3-byte image, exit 2; field 6 (angle 90) is not read
    let turn = [0x0a, 0x02, 0x41, 0x31, 0x10, 0x02, 0x18, 0x04, 0x22, 0x03, 0x89, 0x50, 0x4e, 0x28, 0x02, 0x30, 0x5a];
    let next = NextTurn { road: "A1".into(), side: Some(2), turn_type: Some(4), roundabout_exit: Some(2), image_len: Some(3) };
    let want = NavUpdate { next_turn: Some(next), ..none() };
    assert_eq!(nav(0x8004, &turn), want);
    // the image is logged by size and first bytes (§3.2, §9.4)
    let events = on(&mut NavChannel::default(), 0x8004, &turn);
    assert!(events.iter().any(|e| matches!(e, Event::Info(t) if t.contains("3 bytes") && t.contains("[89, 50, 4e]"))), "{events:?}");

    // 0x8005 next-turn distance: 250 m, 20 s, display 250, unit 1 metres
    let want = NavUpdate { turn_distance: Some(TurnDistance { distance_m: 250, time_s: 20, display_e3: Some(250), unit: Some(1) }), ..none() };
    assert_eq!(nav(0x8005, &[0x08, 0xfa, 0x01, 0x10, 0x14, 0x18, 0xfa, 0x01, 0x20, 0x01]), want);

    // 0x8006 state: the first step {maneuver {type 43, exit 3}, road "B", lanes, cue "C"}, a second step,
    // destinations "Home" then "Work". Only the first step and destination are read (§3.2).
    let step1 = [&[0x0a, 0x04, 0x08, 0x2b, 0x10, 0x03][..], &[0x12, 0x03, 0x0a, 0x01, 0x42], &[0x1a, 0x06, 0x0a, 0x04, 0x08, 0x01, 0x10, 0x01], &[0x22, 0x03, 0x0a, 0x01, 0x43]].concat();
    let state = [
        &[0x0a, step1.len() as u8][..],
        &step1,
        &[0x0a, 0x04, 0x0a, 0x02, 0x08, 0x07],
        &[0x12, 0x06, 0x0a, 0x04, b'H', b'o', b'm', b'e'],
        &[0x12, 0x06, 0x0a, 0x04, b'W', b'o', b'r', b'k'],
    ]
    .concat();
    // Round 2 (F): the step after it (maneuver 7, no road) and the first step's lanes (one lane: straight, highlighted).
    let route = RouteState {
        maneuver: Some(43),
        roundabout_exit: Some(3),
        road: Some("B".into()),
        destination: Some("Home".into()),
        then_maneuver: Some(7),
        then_road: None,
        lanes: vec![Lane { shapes: vec![1], highlighted: true }],
    };
    assert_eq!(nav(0x8006, &state), NavUpdate { state: Some(route), ..none() });
    // Lanes are bounded: at most 8, each with at most 4 shapes.
    use aa_proto::pb::{NavLane, NavLaneDirection, NavState, NavStep};
    let dir = |shape| NavLaneDirection { shape: Some(shape), is_highlighted: None };
    let lane = NavLane { lane_directions: (1..=6).map(dir).collect() };
    let step = NavStep { lanes: vec![lane; 20], ..Default::default() };
    let got = nav(0x8006, &NavState { steps: vec![step], destinations: vec![] }.encode_to_vec()).state.unwrap().lanes;
    assert_eq!(got.len(), 8);
    assert_eq!(got[0], Lane { shapes: vec![1, 2, 3, 4], highlighted: false });
    // The research (G): the wire's lane numbering isn't confirmed. Shapes are logged raw; a shape past aasdk's 0 to 9
    // means another numbering, and no lane is drawn rather than a wrong arrow.
    let odd = NavStep { lanes: vec![NavLane { lane_directions: vec![dir(1), dir(10)] }], ..Default::default() };
    let (lines_seen, updated) = lines(&mut NavChannel::default(), 0x8006, &NavState { steps: vec![odd], destinations: vec![] }.encode_to_vec());
    assert!(updated);
    assert!(lines_seen.iter().any(|l| l.contains("lanes [[1, 10]]") && l.contains("not drawn")), "{lines_seen:?}");
    assert!(nav(0x8006, &NavState { steps: vec![NavStep { lanes: vec![NavLane { lane_directions: vec![dir(10)] }], ..Default::default() }], destinations: vec![] }.encode_to_vec()).state.unwrap().lanes.is_empty());
    let (seen, _) = lines(&mut NavChannel::default(), 0x8006, &NavState { steps: vec![NavStep { lanes: vec![NavLane { lane_directions: vec![dir(4), dir(1)] }], ..Default::default() }], destinations: vec![] }.encode_to_vec());
    assert!(seen.iter().any(|l| l == "nav: lanes [[4, 1]] (#1)"), "the raw shapes, for the hardware log: {seen:?}");
    // The maintainer's Pi: a step with no road name gives its cue's first text instead ("Turn left").
    let cue_only = [&[0x0a, 0x0d, 0x0a, 0x02, 0x08, 0x07][..], &[0x22, 0x07, 0x0a, 0x05], b"Left!"].concat();
    assert_eq!(nav(0x8006, &cue_only).state.unwrap().road.as_deref(), Some("Left!"));
    // §8: 30 and 31 (aasdk) and 43 to 50 (LIVI) are accepted as they are
    for t in [30, 31, 43, 44, 45, 46, 47, 48, 49, 50] {
        assert_eq!(nav(0x8006, &[0x0a, 0x04, 0x0a, 0x02, 0x08, t]).state.unwrap().maneuver, Some(i32::from(t)));
    }

    // 0x8007 current position: step {distance {300 m, "300 m", unit 1}, 25 s}; destination {5000 m, ETA "21:58", 600 s};
    // current road "D" (not read)
    let pos = [
        &[0x0a, 0x10, 0x0a, 0x0c, 0x08, 0xac, 0x02, 0x12, 0x05][..],
        b"300 m",
        &[0x18, 0x01, 0x10, 0x19],
        &[0x12, 0x0f, 0x0a, 0x03, 0x08, 0x88, 0x27, 0x12, 0x05],
        b"21:58",
        &[0x18, 0xd8, 0x04],
        &[0x1a, 0x03, 0x0a, 0x01, 0x44],
    ]
    .concat();
    let at = CurrentPosition {
        distance_m: Some(300),
        display_distance: Some("300 m".into()),
        unit: Some(1),
        time_s: Some(25),
        eta: Some("21:58".into()),
        remaining_m: Some(5000),
        remaining_display: None,
        remaining_unit: None,
        remaining_s: Some(600),
        current_road: Some("D".into()),
    };
    assert_eq!(nav(0x8007, &pos), NavUpdate { position: Some(at), ..none() });

    // 0x8008, 0x8009 (LIVI only) and unknown ids: a log line, nothing else (§1.2, §7)
    let mut h = NavChannel::default();
    for id in [0x8008, 0x8009, 0x8100, 0x0001] {
        assert!(info_only(&on(&mut NavChannel::default(), id, &[0x0a, 0x01, 0x00])), "{id:#06x}");
    }
    // a flood of them is thinned: lines at the 1st, 2nd, 4th ... 64th
    let lines: usize = (0..100).map(|_| on(&mut h, 0x8008, &[]).len()).sum();
    assert_eq!(lines, 7);
}

#[test]
fn media_status_and_metadata_decode() {
    // 0x8001: LIVI's status vector (§4.2): playing, "M", 10 s, shuffle on, repeat off, repeat-one on
    let want = Playback { state: Some(2), source: Some("M".into()), position_s: Some(10), shuffle: Some(true), repeat: Some(false), repeat_one: Some(true) };
    let u = media(0x8001, &[0x08, 0x02, 0x12, 0x01, 0x4d, 0x18, 0x0a, 0x20, 0x01, 0x28, 0x00, 0x30, 0x01]);
    assert_eq!(u, MediaUpdate { playback: Some(want), track: None });
    // 0x8003: LIVI's metadata vector: song "S", art 01 02 (kept as its length), duration 180, rating 5
    let want = Track { song: Some("S".into()), art_len: 2, art: Some(ArtBytes(vec![1, 2].into())), duration_s: Some(180), rating: Some(5), ..Default::default() };
    let u = media(0x8003, &[0x0a, 0x01, 0x53, 0x22, 0x02, 0x01, 0x02, 0x30, 0xb4, 0x01, 0x38, 0x05]);
    assert_eq!(u, MediaUpdate { playback: None, track: Some(want) });
    // fields 2, 3 and 5: artist, album, playlist (§8: not LIVI's proto names)
    let t = media(0x8003, &[0x12, 0x01, 0x41, 0x1a, 0x01, 0x42, 0x2a, 0x01, 0x50]).track.unwrap();
    assert_eq!((t.artist.as_deref(), t.album.as_deref(), t.playlist.as_deref(), t.art_len), (Some("A"), Some("B"), Some("P"), 0));
    // 0x8002 instrument-cluster input, and an unknown id: logged and dropped
    assert!(info_only(&on(&mut MediaStatusChannel::default(), 0x8002, &[0x08, 0x01])));
    assert!(info_only(&on(&mut MediaStatusChannel::default(), 0x8004, &[])));
}

/// Each (kind, id) is thinned on its own: a flood of one never hides the first of another (m3-protocol 7, 9.7).
#[test]
fn logs_thin_per_id() {
    let mut h = NavChannel::default();
    let flood: usize = (0..10).map(|_| lines(&mut h, 0x8008, &[]).0.len()).sum();
    assert_eq!(flood, 4, "the 1st, 2nd, 4th and 8th");
    assert_eq!(lines(&mut h, 0x8009, &[]).0, ["nav: 0x8009 (0 bytes) ignored (#1)"]);
    assert_eq!(lines(&mut h, 0x8100, &[0x00]).0, ["nav: 0x8100 (1 bytes) ignored (#1)"]);
    let (bad, updated) = lines(&mut h, 0x8004, &[0x0a, 0x01, 0xff]);
    assert!(matches!(&bad[..], [l] if l.starts_with("nav: 0x8004 undecodable: ") && l.ends_with("(#1)")) && !updated, "{bad:?}");
    let mut m = MediaStatusChannel::default();
    (0..10).for_each(|_| drop(lines(&mut m, 0x8002, &[])));
    let (bad, _) = lines(&mut m, 0x8003, &[0x0a, 0x01, 0xff]);
    assert!(matches!(&bad[..], [l] if l.starts_with("media status: 0x8003 undecodable: ")), "{bad:?}");
}

/// Which ids arrive and how often (m3-protocol 9.4, 9.5): a line per decoded id, thinned per id, with its count.
#[test]
fn decoded_ids_are_logged_with_their_count() {
    let mut h = NavChannel::default();
    let received: Vec<String> = (0..8).flat_map(|_| lines(&mut h, 0x8006, &[]).0).filter(|l| l.contains("received")).collect();
    assert_eq!(received, ["nav: 0x8006 received (#1)", "nav: 0x8006 received (#2)", "nav: 0x8006 received (#4)", "nav: 0x8006 received (#8)"]);
    assert_eq!(lines(&mut h, 0x8001, &[]).0, ["nav: 0x8001 received (#1)"]);
    let mut m = MediaStatusChannel::default();
    assert_eq!(lines(&mut m, 0x8003, &[]).0, ["media status: 0x8003 received (#1)"]);
    assert_eq!(lines(&mut m, 0x8001, &[]).0, ["media status: 0x8001 received (#1)"]);
}

/// O-4: how many steps each 0x8006 carries, and what the first two hold, at info, thinned per step count: the hardware
/// log says whether the phone sends the step after the next one at all. No road name is logged, only whether one came.
#[test]
fn nav_state_shape_is_logged_per_step_count() {
    use aa_proto::pb::{NavCue, NavDestination, NavManeuver, NavRoad, NavState, NavStep};
    let step = |m, road: bool, cue: bool| NavStep {
        maneuver: Some(NavManeuver { r#type: Some(m), roundabout_exit_number: None }),
        road: road.then(|| NavRoad { name: Some("MG Road".into()) }),
        cue: cue.then(|| NavCue { alternate_text: vec!["Turn left".into()] }),
        lanes: vec![],
    };
    let home = || vec![NavDestination { address: Some("Home".into()) }];
    let one = NavState { steps: vec![step(8, true, false)], destinations: home() }.encode_to_vec();
    let two = NavState { steps: vec![step(8, true, false), step(7, false, true), step(36, true, true)], destinations: home() }.encode_to_vec();
    let mut h = NavChannel::default();
    let shape = |l: &String| l.contains("steps");
    let seen: Vec<String> = (0..3).flat_map(|_| lines(&mut h, 0x8006, &one).0).filter(shape).collect();
    let first = "nav: 0x8006 with 1 steps, 1 destinations; step 1: maneuver 8, road yes, cue no, 0 lanes";
    assert_eq!(seen, [format!("{first} (#1)"), format!("{first} (#2)")]);
    let seen: Vec<String> = lines(&mut h, 0x8006, &two).0.into_iter().filter(shape).collect();
    assert_eq!(seen, ["nav: 0x8006 with 3 steps, 1 destinations; step 1: maneuver 8, road yes, cue no, 0 lanes; step 2: maneuver 7, road no, cue yes, 0 lanes (#1)"]);
    assert!(!lines(&mut h, 0x8006, &two).0.iter().any(|l| l.contains("MG Road") || l.contains("Home")), "no place names in the log");
}

/// 0x8006 and 0x8007 are lists that prost decodes whole, ~25 times their wire size: over 64 KiB, they are
/// dropped before decoding, with a log line.
#[test]
fn big_nav_lists_are_dropped_before_decoding() {
    let steps = |bytes: usize| [0x0a, 0x00].repeat(bytes / 2); // empty steps: valid, so a decode would update
    for id in [0x8006, 0x8007] {
        let (l, updated) = lines(&mut NavChannel::default(), id, &steps(1 << 20));
        assert_eq!(l, [format!("nav: {id:#06x} dropped undecoded: 1048576 bytes, over 65536 (#1)")]);
        assert!(!updated);
        assert!(lines(&mut NavChannel::default(), id, &steps(64 << 10)).1, "{id:#06x}: 64 KiB still decodes");
    }
    // A turn's image may be a raw 256 × 256 × 32 bitmap (m3-protocol 3.1): no list in it, so it is not capped.
    let turn = NavNextTurn { road_name: "A".into(), turn_image: Some(vec![0; 256 * 256 * 4]), ..Default::default() };
    assert!(lines(&mut NavChannel::default(), 0x8004, &turn.encode_to_vec()).1);
}
