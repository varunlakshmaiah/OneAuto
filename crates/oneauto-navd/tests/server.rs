// SPDX-License-Identifier: GPL-3.0-or-later
//! The helper's request handling on synthetic packs: which pack answers, typed errors, damaged files, checks, hostile
//! frames. No process (tests/process.rs has the real one).

mod common;

use std::io::Write;
use std::os::unix::net::UnixStream;
use std::path::Path;

use common::*;
use oneauto_navd::proto::{self, ErrKind, Reply, Request};
use oneauto_navd::server::Server;
use oneauto_navtypes::{LatLon, Turn};

/// All the replies to `q`, the last final.
fn ask(s: &mut Server, q: Request) -> Vec<Reply> {
    let (mut a, mut b) = UnixStream::pair().unwrap();
    proto::write_request(&mut a, &q).unwrap();
    s.serve(&mut b, &mut || {}).unwrap();
    drop(b);
    let mut v = Vec::new();
    loop {
        let r = proto::read_reply(&mut a).unwrap();
        let last = r.is_final();
        v.push(r);
        if last {
            return v;
        }
    }
}

fn one(s: &mut Server, q: Request) -> Reply {
    let mut v = ask(s, q);
    assert_eq!(v.len(), 1, "{v:?}");
    v.remove(0)
}

fn err(r: Reply) -> (ErrKind, String) {
    match r {
        Reply::Error(e) => (e.kind, e.msg),
        other => panic!("not an error: {other:?}"),
    }
}

fn server() -> (Server, std::path::PathBuf) {
    let m = media();
    (Server::new(m.clone()), m)
}

#[test]
fn packs_are_listed_with_what_they_hold_and_why_one_is_unusable() {
    let (mut s, _) = server();
    let Reply::Packs(p) = one(&mut s, Request::Packs) else { panic!() };
    let by = |id: &str| p.iter().find(|x| x.id == id).unwrap_or_else(|| panic!("no {id} in {p:?}"));
    assert_eq!(p.len(), 4);
    let blr = by("blr");
    assert_eq!((blr.volume.as_str(), blr.has_route, blr.has_search, blr.vector, blr.unusable.is_none()), ("internal", true, true, true, true));
    assert_eq!((blr.min_zoom, blr.max_zoom, blr.created.as_str()), (0, 15, "2026-12-01"));
    assert!(blr.size > 1000 && blr.attribution.contains("OpenStreetMap"));
    let hills = by("hills");
    assert_eq!((hills.volume.as_str(), hills.has_route, hills.has_search), ("usb-1", false, false));
    assert!(by("broken").unusable.is_some());
    assert_eq!(p.last().map(|x| x.id.as_str()), Some("broken"), "unusable last");
}

#[test]
fn a_route_is_answered_by_the_pack_that_covers_its_points() {
    let (mut s, _) = server();
    let (a, b) = (grid_point(BLR, 1, 1), grid_point(BLR, 6, 5));
    let Reply::Route(r) = one(&mut s, Request::Route { from: a, to: b, via: vec![] }) else { panic!() };
    assert!(a.distance_m(r.points[0]) < 30.0 && b.distance_m(*r.points.last().unwrap()) < 30.0);
    assert!(r.length_m > 900.0 && r.length_m < 1500.0, "{}", r.length_m);
    assert_eq!(r.maneuvers.first().map(|m| m.turn), Some(Turn::Depart));
    assert_eq!(r.maneuvers.last().map(|m| m.turn), Some(Turn::Arrive));
    assert!(r.maneuvers.iter().any(|m| m.street.as_deref().is_some_and(|n| n.ends_with("Road"))), "{:?}", r.maneuvers);
    // The other city is another pack's graph: its route lies there.
    let (c, d) = (grid_point(MYS, 0, 0), grid_point(MYS, 4, 4));
    let Reply::Route(r) = one(&mut s, Request::Route { from: c, to: d, via: vec![grid_point(MYS, 2, 6)] }) else { panic!() };
    assert!(r.points.iter().all(|p| p.distance_m(MYS) < 2000.0), "a Mysuru route");
    assert!(r.points.iter().any(|p| p.distance_m(grid_point(MYS, 2, 6)) < 30.0), "through the stop");
}

#[test]
fn routes_that_no_pack_can_answer_say_why() {
    let (mut s, _) = server();
    let inside = grid_point(BLR, 2, 2);
    let nowhere = LatLon::new(28.6, 77.2);
    let (k, m) = err(one(&mut s, Request::Route { from: inside, to: nowhere, via: vec![] }));
    assert_eq!(k, ErrKind::NoPack);
    assert!(m.contains("the destination"), "{m}");
    let (k, m) = err(one(&mut s, Request::Route { from: nowhere, to: inside, via: vec![] }));
    assert_eq!((k, m.contains("the start")), (ErrKind::NoPack, true));
    let (_, m) = err(one(&mut s, Request::Route { from: inside, to: inside, via: vec![nowhere] }));
    assert!(m.contains("stop 1"), "{m}");
    // Both ends covered, by different packs.
    let (k, m) = err(one(&mut s, Request::Route { from: inside, to: grid_point(MYS, 2, 2), via: vec![] }));
    assert_eq!(k, ErrKind::NoPack);
    assert!(m.contains("no single map pack"), "{m}");
    // A pack that covers the points but has no road graph.
    let hills = LatLon::new(14.0, 77.0);
    let (k, m) = err(one(&mut s, Request::Route { from: hills, to: LatLon::new(14.01, 77.01), via: vec![] }));
    assert_eq!(k, ErrKind::NoRouteFile);
    assert!(m.contains("Pack hills") && m.contains("route.oar"), "{m}");
    // Inside the pack's box, far from any road.
    let (k, _) = err(one(&mut s, Request::Route { from: LatLon::new(BLR.lat + 0.025, BLR.lon + 0.025), to: inside, via: vec![] }));
    assert_eq!(k, ErrKind::NoRoadNear);
}

#[test]
fn snap_finds_the_road_or_says_there_is_none() {
    let (mut s, _) = server();
    let p = LatLon::new(grid_point(BLR, 3, 3).lat + 0.00005, grid_point(BLR, 3, 3).lon + 0.0002);
    let Reply::Snap(Some(x)) = one(&mut s, Request::Snap { pos: p, heading: Some(90.0) }) else { panic!() };
    assert!(x.dist_m < 10.0 && x.point.distance_m(p) < 10.0 && x.street.is_some(), "{x:?}");
    let far = LatLon::new(BLR.lat + 0.025, BLR.lon + 0.025);
    assert_eq!(one(&mut s, Request::Snap { pos: far, heading: None }), Reply::Snap(None));
    assert_eq!(err(one(&mut s, Request::Snap { pos: LatLon::new(0.0, 0.0), heading: None })).0, ErrKind::NoPack);
    assert_eq!(err(one(&mut s, Request::Snap { pos: LatLon::new(14.0, 77.0), heading: None })).0, ErrKind::NoRouteFile);
}

#[test]
fn search_asks_every_index_and_puts_the_packs_near_the_position_first() {
    let (mut s, _) = server();
    let hits = |s: &mut Server, text: &str, near: Option<LatLon>| match one(s, Request::Search { text: text.into(), near, limit: 10 }) {
        Reply::Hits(h) => h,
        other => panic!("{other:?}"),
    };
    let names = |h: &[oneauto_navd::Hit]| h.iter().map(|x| x.name.clone()).collect::<Vec<_>>();
    let near_blr = hits(&mut s, "coffee", Some(grid_point(BLR, 0, 0)));
    assert_eq!(names(&near_blr), ["Bengaluru Coffee House"]);
    let all = hits(&mut s, "cafe", Some(grid_point(MYS, 0, 0)));
    assert_eq!(all.len(), 4, "{:?}", names(&all));
    assert!(all[0].name.starts_with("Mysuru") && all[1].name.starts_with("Mysuru"), "the pack that covers the position first: {:?}", names(&all));
    assert!(names(&hits(&mut s, "layout", None)).contains(&"Mysuru Layout".to_string()));
    assert_eq!(hits(&mut s, "cafe", None).len(), 4);
    assert_eq!(hits(&mut s, "nothing like this", None), vec![]);
    let two = match one(&mut s, Request::Search { text: "cafe".into(), near: None, limit: 2 }) {
        Reply::Hits(h) => h,
        other => panic!("{other:?}"),
    };
    assert_eq!(two.len(), 2, "the limit holds across packs");
    // A typed coordinate is one hit though both indexes answer it.
    let c = hits(&mut s, "12.9, 77.5", None);
    assert_eq!((c.len(), c[0].kind.as_str()), (1, "coordinate"));
}

#[test]
fn search_with_no_index_anywhere_is_a_typed_error() {
    let m = temp("noindex");
    pack(&m, "internal", "plain", box_of(BLR), Files { tiles: b"x", route: None, search: None });
    let mut s = Server::new(m);
    assert_eq!(err(one(&mut s, Request::Search { text: "a".into(), near: None, limit: 3 })).0, ErrKind::NoSearchFiles);
    let empty = Server::new(temp("empty"));
    let mut empty = empty;
    assert_eq!(err(one(&mut empty, Request::Search { text: "a".into(), near: None, limit: 3 })).0, ErrKind::NoSearchFiles);
    let Reply::Packs(p) = one(&mut empty, Request::Packs) else { panic!() };
    assert!(p.is_empty());
}

fn flip(path: &Path, at: usize) {
    let mut b = std::fs::read(path).unwrap();
    b[at] ^= 0xff;
    std::fs::write(path, b).unwrap();
}

#[test]
fn a_damaged_file_is_a_typed_error_and_the_other_packs_still_answer() {
    let (mut s, m) = server();
    let (a, b) = (grid_point(BLR, 1, 1), grid_point(BLR, 5, 5));
    assert!(matches!(one(&mut s, Request::Route { from: a, to: b, via: vec![] }), Reply::Route(_)));
    // The graph is cut short: the file is looked at again (its size changed), the route refused as damaged.
    let g = m.join("internal/maps/blr/route.oar");
    let bytes = std::fs::read(&g).unwrap();
    std::fs::write(&g, &bytes[..bytes.len() / 2]).unwrap();
    let (k, msg) = err(one(&mut s, Request::Route { from: a, to: b, via: vec![] }));
    assert_eq!(k, ErrKind::Damaged);
    assert!(msg.contains("Pack blr"), "{msg}");
    // Another pack is unaffected; and garbage with the right size is caught by the header checksum or on reading.
    let (c, d) = (grid_point(MYS, 1, 1), grid_point(MYS, 5, 5));
    assert!(matches!(one(&mut s, Request::Route { from: c, to: d, via: vec![] }), Reply::Route(_)));
    std::fs::write(&g, vec![0xAB; bytes.len()]).unwrap();
    assert_eq!(err(one(&mut s, Request::Route { from: a, to: b, via: vec![] })).0, ErrKind::Damaged);
    // The place index of one pack damaged: the other still finds; and when every index is damaged, a typed error.
    std::fs::write(m.join("usb-1/maps/mys/search.oas"), b"garbage that is no index at all, long enough to have a header, not a valid one though....").unwrap();
    let Reply::Hits(h) = one(&mut s, Request::Search { text: "coffee".into(), near: None, limit: 5 }) else { panic!() };
    assert_eq!(h.len(), 1);
    std::fs::write(m.join("internal/maps/blr/search.oas"), b"x").unwrap();
    let (k, msg) = err(one(&mut s, Request::Search { text: "coffee".into(), near: None, limit: 5 }));
    assert_eq!(k, ErrKind::Damaged);
    assert!(msg.contains("Pack blr") && msg.contains("Pack mys"), "{msg}");
}

#[test]
fn a_replaced_file_is_read_afresh() {
    let (mut s, m) = server();
    let (a, b) = (grid_point(BLR, 1, 1), grid_point(BLR, 5, 5));
    let first = one(&mut s, Request::Route { from: a, to: b, via: vec![] });
    // The pack rebuilt with another grid origin 0.001 degrees further north: the same request now lands elsewhere.
    let moved = graph_bytes(LatLon::new(BLR.lat + 0.0005, BLR.lon));
    std::fs::write(m.join("internal/maps/blr/route.oar"), moved).unwrap();
    let second = one(&mut s, Request::Route { from: a, to: b, via: vec![] });
    assert_ne!(first, second);
}

fn progress_of(v: &[Reply]) -> Vec<(String, u64, u64)> {
    v.iter().filter_map(|r| if let Reply::Progress(p) = r { Some((p.file.clone(), p.done, p.total)) } else { None }).collect()
}

#[test]
fn check_streams_progress_and_names_the_damaged_file() {
    let (mut s, m) = server();
    let v = ask(&mut s, Request::Check { pack: "blr".into() });
    let Some(Reply::Checked(rep)) = v.last() else { panic!("{v:?}") };
    assert!(rep.ok(), "{rep:?}");
    assert_eq!(rep.files.iter().map(|f| f.0.as_str()).collect::<Vec<_>>(), ["tiles.pmtiles", "route.oar", "search.oas"]);
    let p = progress_of(&v);
    assert!(p.len() >= 6 && p.iter().all(|x| x.1 <= x.2), "{p:?}");
    assert_eq!(p.iter().filter(|x| x.1 == x.2).map(|x| x.0.as_str()).collect::<Vec<_>>(), ["tiles.pmtiles", "route.oar", "search.oas"], "each file ends complete");
    assert_eq!(ask(&mut s, Request::Check { pack: "hills".into() }).len() >= 2, true);
    // A flipped byte inside the road graph: the checksum differs, the others are sound.
    flip(&m.join("internal/maps/blr/route.oar"), 5_000);
    let Some(Reply::Checked(rep)) = ask(&mut s, Request::Check { pack: "blr".into() }).pop() else { panic!() };
    assert!(!rep.ok());
    let bad: Vec<_> = rep.files.iter().filter(|f| f.1.is_some()).collect();
    assert_eq!(bad.len(), 1);
    assert_eq!(bad[0].0, "route.oar");
    assert!(bad[0].1.as_deref().unwrap().contains("differs from the manifest"));
    // Unknown, unusable, and a manifest without a checksum.
    assert_eq!(err(one(&mut s, Request::Check { pack: "nope".into() })).0, ErrKind::UnknownPack);
    let (k, why) = err(one(&mut s, Request::Check { pack: "broken".into() }));
    assert_eq!(k, ErrKind::Damaged);
    assert!(why.contains("can't be read"), "{why}");
    let mf = m.join("usb-1/maps/hills/manifest.json");
    let text = std::fs::read_to_string(&mf).unwrap();
    let cut = text.find(",\"sha256\"").unwrap();
    std::fs::write(&mf, format!("{}{}", &text[..cut], &text[text.find('}').unwrap()..])).unwrap();
    let Some(Reply::Checked(rep)) = ask(&mut s, Request::Check { pack: "hills".into() }).pop() else { panic!() };
    assert!(rep.files[0].1.as_deref().unwrap().contains("no checksum"), "{rep:?}");
}

#[test]
fn a_big_file_check_reports_progress_in_steps() {
    let m = temp("big");
    let tiles = vec![7u8; 10 << 20];
    pack(&m, "internal", "big", box_of(BLR), Files { tiles: &tiles, route: None, search: None });
    let mut ticks = 0;
    let mut s = Server::new(m);
    let (mut a, mut b) = UnixStream::pair().unwrap();
    proto::write_request(&mut a, &Request::Check { pack: "big".into() }).unwrap();
    // Progress frames are about 30 bytes: they fit the socket buffer, so serving first then reading is safe.
    s.serve(&mut b, &mut || ticks += 1).unwrap();
    drop(b);
    let mut p = Vec::new();
    while let Ok(r) = proto::read_reply(&mut a) {
        p.push(r);
    }
    let steps = progress_of(&p);
    assert!(steps.len() >= 4 && steps.windows(2).all(|w| w[0].1 <= w[1].1), "{steps:?}");
    assert!(ticks >= 10, "the watchdog is re-armed each megabyte: {ticks}");
}

#[test]
fn hostile_frames_are_refused_and_the_next_request_is_served() {
    let (mut s, _) = server();
    let mut big = vec![3u8];
    big.extend_from_slice(&u32::MAX.to_le_bytes());
    let mut hostile: Vec<Vec<u8>> = vec![vec![], vec![0xff; 64], vec![9, 0, 0, 0, 0], b"GET / HTTP/1.1\r\n\r\n".to_vec(), big];
    hostile.push(vec![2, 3, 0, 0, 0, 5, 0, b'x']); // search with no near flag byte layout error
    hostile.push({
        let mut v = vec![3u8, 40, 0, 0, 0, 0];
        v.extend_from_slice(&[0xff; 40]);
        v
    });
    for h in hostile {
        let (mut a, mut b) = UnixStream::pair().unwrap();
        a.write_all(&h).unwrap();
        a.shutdown(std::net::Shutdown::Write).unwrap();
        assert!(s.serve(&mut b, &mut || {}).is_err(), "{h:?}");
        drop(b);
        // It answered with a refusal when it could, never with data.
        if let Ok(r) = proto::read_reply(&mut a) {
            assert_eq!(err(r).0, ErrKind::Refused);
        }
    }
    let Reply::Packs(p) = one(&mut s, Request::Packs) else { panic!() };
    assert_eq!(p.len(), 4);
}

#[test]
fn a_client_that_goes_away_during_a_check_ends_it() {
    let m = temp("gone");
    let tiles = vec![1u8; 20 << 20];
    pack(&m, "internal", "big", box_of(BLR), Files { tiles: &tiles, route: None, search: None });
    let mut s = Server::new(m);
    let (mut a, mut b) = UnixStream::pair().unwrap();
    proto::write_request(&mut a, &Request::Check { pack: "big".into() }).unwrap();
    drop(a);
    assert!(s.serve(&mut b, &mut || {}).is_err(), "the writes fail and the check stops");
}
