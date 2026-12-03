// SPDX-License-Identifier: GPL-3.0-or-later
//! Routes across neighbouring packs (a chain of three, a pack that fails, packs that overlap without a shared road) and
//! requests answered between the chunks of a Check, on synthetic packs.

mod common;

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::rc::Rc;

use common::*;
use oneauto_navd::proto::{self, ErrKind, Reply, Request};
use oneauto_navd::server::{Conn, Server};
use oneauto_navtypes::{LatLon, Turn};

fn one(s: &mut Server, q: Request) -> Reply {
    let (mut a, mut b) = UnixStream::pair().unwrap();
    proto::write_request(&mut a, &q).unwrap();
    s.serve(&mut b, &mut || {}).unwrap();
    drop(b);
    proto::read_reply(&mut a).unwrap()
}

fn err(r: Reply) -> (ErrKind, String) {
    match r {
        Reply::Error(e) => (e.kind, e.msg),
        other => panic!("not an error: {other:?}"),
    }
}

fn chain_media() -> PathBuf {
    let m = temp("chain");
    strip_pack(&m, "a", 0, 10);
    strip_pack(&m, "b", 8, 20);
    strip_pack(&m, "c", 18, 30);
    m
}

#[test]
fn a_route_crosses_three_packs_with_one_depart_and_one_arrive() {
    let mut s = Server::new(chain_media());
    let (from, to) = (grid_point(BLR, 1, 1), grid_point(BLR, 6, 29));
    let t0 = std::time::Instant::now();
    let Reply::Route(r) = one(&mut s, Request::Route { from, to, via: vec![] }) else { panic!() };
    println!("three packs through the server (graphs opened): {:?}", t0.elapsed());
    let t0 = std::time::Instant::now();
    let Reply::Route(again) = one(&mut s, Request::Route { from, to, via: vec![] }) else { panic!() };
    println!("again (graphs kept open): {:?}", t0.elapsed());
    assert_eq!(r, again);
    let turns: Vec<_> = r.maneuvers.iter().map(|m| m.turn).collect();
    assert_eq!((turns.first(), turns.last()), (Some(&Turn::Depart), Some(&Turn::Arrive)), "{turns:?}");
    assert_eq!(turns.iter().filter(|t| matches!(t, Turn::Depart | Turn::Arrive)).count(), 2, "{:?}", r.maneuvers);
    assert!(from.distance_m(r.points[0]) < 30.0 && to.distance_m(*r.points.last().unwrap()) < 30.0);
    // 28 columns and 5 rows of 111 m blocks: the grid's shortest way.
    assert!((r.length_m - 33.0 * 111.2).abs() < 150.0, "{}", r.length_m);
    assert!(r.maneuvers.iter().all(|m| m.street.is_some()), "every manoeuvre has its street: {:?}", r.maneuvers);
    // A stop in the middle pack: legs joined the same way.
    let Reply::Route(v) = one(&mut s, Request::Route { from, to, via: vec![grid_point(BLR, 3, 14)] }) else { panic!() };
    assert!(v.length_m >= r.length_m - 1.0);
    assert_eq!(v.maneuvers.iter().filter(|m| matches!(m.turn, Turn::Depart | Turn::Arrive)).count(), 2, "{:?}", v.maneuvers);
}

#[test]
fn a_pack_with_a_bad_road_graph_is_left_out_and_named_when_it_matters() {
    let m = chain_media();
    // A smaller pack inside b's box that wins the precedence but whose road graph is garbage.
    let bad = strip_pack(&m, "bad", 9, 19);
    std::fs::write(bad.join("route.oar"), vec![0u8; 4096]).unwrap();
    let mut s = Server::new(m.clone());
    let (from, to) = (grid_point(BLR, 1, 1), grid_point(BLR, 6, 29));
    let Reply::Route(r) = one(&mut s, Request::Route { from, to, via: vec![] }) else { panic!("b still connects a and c") };
    assert!(r.length_m > 3000.0);
    // Without b the bad pack is all that is left in the middle: the answer says which pack was left out.
    std::fs::remove_dir_all(m.join("internal/maps/b")).unwrap();
    let (k, msg) = err(one(&mut s, Request::Route { from, to, via: vec![] }));
    assert_eq!(k, ErrKind::Damaged);
    assert!(msg.contains("bad") && msg.contains("left out"), "{msg}");
}

#[test]
fn packs_that_overlap_without_a_shared_road_say_they_do_not_connect() {
    let m = temp("offset");
    strip_pack(&m, "a", 0, 10);
    let shifted = LatLon::new(BLR.lat + 0.0005, BLR.lon + 0.0005);
    let (g, bbox) = strip(shifted, 8, 20);
    pack(&m, "internal", "off", bbox, Files { tiles: b"x", route: Some(&g), search: None });
    let mut s = Server::new(m);
    let (k, msg) = err(one(&mut s, Request::Route { from: grid_point(BLR, 1, 1), to: grid_point(shifted, 3, 19), via: vec![] }));
    assert_eq!(k, ErrKind::NoRoute);
    assert!(msg.contains("packs do not connect here"), "{msg}");
}

#[test]
fn requests_are_answered_between_the_chunks_of_a_check() {
    let m = chain_media();
    std::fs::write(m.join("internal/maps/a/tiles.pmtiles"), vec![5u8; 24 << 20]).unwrap();
    // Three requests wait on their own connections; each is handed over at a chunk of the check.
    let mut waiting: VecDeque<Box<dyn Conn>> = VecDeque::new();
    let mut clients = Vec::new();
    let (from, to) = (grid_point(BLR, 1, 1), grid_point(BLR, 6, 29));
    for q in [Request::Route { from, to, via: vec![] }, Request::Snap { pos: from, heading: None }, Request::Check { pack: "b".into() }] {
        let (mut a, b) = UnixStream::pair().unwrap();
        proto::write_request(&mut a, &q).unwrap();
        clients.push(a);
        waiting.push_back(Box::new(b));
    }
    let ticks = Rc::new(Cell::new(0u32));
    let served_at = Rc::new(RefCell::new(Vec::new()));
    let side = {
        let (ticks, served_at) = (ticks.clone(), served_at.clone());
        Box::new(move || {
            let c = waiting.pop_front()?;
            served_at.borrow_mut().push(ticks.get());
            Some(c)
        })
    };
    let mut s = Server::new(m).with_side(side);
    let (mut a, mut b) = UnixStream::pair().unwrap();
    proto::write_request(&mut a, &Request::Check { pack: "a".into() }).unwrap();
    let t = ticks.clone();
    s.serve(&mut b, &mut || t.set(t.get() + 1)).unwrap();
    drop(b);
    let total = ticks.get();
    let at = served_at.borrow().clone();
    assert!(total >= 24 && at.len() == 3, "{total} {at:?}");
    assert!(at.iter().all(|&x| x > 0 && x < total), "served while the check ran: {at:?} of {total}");
    let mut replies = Vec::new();
    for c in &mut clients {
        loop {
            let r = proto::read_reply(c).unwrap();
            if r.is_final() {
                replies.push(r);
                break;
            }
        }
    }
    assert!(matches!(replies[0], Reply::Route(_)), "{:?}", replies[0]);
    assert!(matches!(replies[1], Reply::Snap(Some(_))), "{:?}", replies[1]);
    assert_eq!(err(replies.remove(2)).0, ErrKind::Refused, "one check at a time");
    // The Check itself still ends with its report.
    let mut last = None;
    while let Ok(r) = proto::read_reply(&mut a) {
        last = Some(r);
    }
    assert!(matches!(last, Some(Reply::Checked(_))), "{last:?}");
}
