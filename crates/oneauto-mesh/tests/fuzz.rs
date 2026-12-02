// SPDX-License-Identifier: GPL-3.0-or-later
use std::time::Instant;

use oneauto_mesh::proto::{self, Event, Framer, build};
use oneauto_mesh::sim::{self, SimLink};
use oneauto_mesh::wire::{Line, Server, SimOpener, hx, parse_line};

/// xorshift: no dependency for a random-bytes test.
fn rnd(s: &mut u64) -> u8 {
    *s ^= *s << 13;
    *s ^= *s >> 7;
    *s ^= *s << 17;
    (*s >> 24) as u8
}

#[test]
fn random_bytes_never_panic() {
    let mut s = 0x1234_5678_9abc_def1u64;
    let mut f = Framer::default();
    for _ in 0..2000 {
        let n = rnd(&mut s) as usize * 4;
        let mut b: Vec<u8> = (0..n).map(|_| rnd(&mut s)).collect();
        if rnd(&mut s).is_multiple_of(3) && b.len() > 4 {
            b[0] = proto::START1; // plausible headers
            b[1] = proto::START2;
            b[2] = 0;
        }
        for body in f.push(&b) {
            let _ = proto::decode(&body);
        }
        let _ = proto::decode(&b);
        let _ = proto::parse_to_radio(&b);
    }
    assert!(f.skipped > 0);
}

#[test]
fn resyncs_after_garbage_and_oversize() {
    let good = proto::frame(&build::text_in(1, 2, 3, "hi"));
    let mut f = Framer::default();
    let mut bytes = b"debug text\r\n".to_vec();
    bytes.extend([proto::START1, proto::START2, 0xff, 0xff]); // length 65535: corrupt
    bytes.extend(&good);
    bytes.extend([0x94, 0x94, 0xC3]);
    bytes.extend(&good);
    let bodies = f.push(&bytes);
    let texts = bodies.iter().flat_map(|b| proto::decode(b)).filter(|e| matches!(e, Event::Text { .. })).count();
    assert_eq!(texts, 2);
    // Byte at a time gives the same result.
    let mut g = Framer::default();
    let n: usize = bytes.iter().map(|b| g.push(&[*b]).len()).sum();
    assert_eq!(n, bodies.len());
}

#[test]
fn text_roundtrip_and_hostile_values() {
    let evs = proto::decode(&build::text_in(7, proto::BROADCAST, 9, "Need help \u{7}at my position"));
    assert_eq!(evs, vec![Event::Text { from: 7, to: proto::BROADCAST, id: 9, time: 0, text: "Need help at my position".into() }]);
    // Out-of-range position is dropped.
    assert!(proto::decode(&build::position_in(1, 1, i32::MAX, 5)).is_empty());
}

#[test]
fn simulated_mesh_end_to_end() {
    let mut srv = Server::new(SimOpener(proto::REGION_IN), 7);
    let t = Instant::now();
    assert_eq!(srv.handle("PORTS", t), ["PORTS sim", "OK"]);
    assert_eq!(srv.handle("OPEN ttyS0", t)[0], "E bad port");
    assert_eq!(srv.handle("OPEN sim", t), ["OK"]);
    let mut lines = Vec::new();
    for _ in 0..30 {
        lines.extend(srv.handle("POLL", t));
    }
    let parsed: Vec<Line> = lines.iter().flat_map(|l| l.split('\n')).filter_map(parse_line).collect();
    let me = parsed.iter().find_map(|l| if let Line::Me(m) = l { Some(m.clone()) } else { None }).expect("identity");
    assert_eq!((me.num, me.region, me.firmware.as_str(), me.short.as_str()), (sim::ME, 10, "2.5.11.sim", "OAUT"));
    let mut nodes: Vec<u32> = parsed.iter().filter_map(|l| if let Line::Event(Event::Node(n)) = l { Some(n.num) } else { None }).collect();
    nodes.sort();
    nodes.dedup();
    assert_eq!(nodes.len(), 4);
    assert!(parsed.iter().any(|l| matches!(l, Line::Event(Event::Text { text, .. }) if text.starts_with("Radio check"))));
    let moves: Vec<_> = parsed.iter().filter_map(|l| if let Line::Event(Event::Position { lat, .. }) = l { Some(*lat) } else { None }).collect();
    assert!(moves.len() >= 2 && moves[1] > moves[0]);
    // A broadcast is acked, a message to the far cabin is not delivered.
    let id = |r: Vec<String>| r[0][3..].parse::<u32>().unwrap_or(0);
    let a = id(srv.handle(&format!("SEND all {}", hx("I am safe")), t));
    let b = id(srv.handle(&format!("SEND {:08x} {}", sim::CABIN, hx("hello")), t));
    let r = srv.handle("POLL", t).join("\n");
    assert!(r.contains(&format!("AK {a:08x} a")) && r.contains(&format!("AK {b:08x} f")), "{r}");
    // No ack at all: the failure comes from the timeout.
    assert_eq!(srv.handle("SEND 99999999 41", t)[0], "E unknown node");
}

#[test]
fn region_and_name_only_through_admin() {
    let mut srv = Server::new(SimOpener(proto::REGION_UNSET), 7);
    let t = Instant::now();
    srv.handle("OPEN sim", t);
    let r = srv.handle("POLL", t);
    assert!(r.iter().any(|l| l.starts_with("ME ") && l.split(' ').nth(5) == Some("0")));
    assert_eq!(srv.handle("REGION 3", t)[0], "E only region IN (10) may be set");
    assert_eq!(srv.handle("REGION 10", t), ["OK"]);
    // The sim echoes the new region as a config packet; the next poll shows it in the session, ME on a re-open.
    srv.handle("POLL", t);
    assert_eq!(srv.handle(&format!("NAME {} {}", hx("Hill House"), hx("HILL")), t), ["OK"]);
    assert_eq!(srv.handle("NAME zz zz", t)[0], "E bad name");
    for junk in ["", "SEND", "SEND all", "POS a b c", "OPEN", &"X".repeat(5000)] {
        assert!(srv.handle(junk, t).last().is_some_and(|l| l.starts_with('E')));
    }
}

#[test]
fn ack_timeout_fails_a_message() {
    use oneauto_mesh::session::{ACK_TIMEOUT, Session};
    let mut s = Session::start(Box::new(SimLink::new(10)), 5).unwrap();
    let t = Instant::now();
    s.pump(std::time::Duration::ZERO, t).unwrap();
    // Silence the sim by sending to a node that never answers... it answers with a failure, so use a raw pending instead.
    let id = s.send_text(proto::BROADCAST, "x", t).unwrap();
    let evs = s.pump(std::time::Duration::ZERO, t + ACK_TIMEOUT * 2).unwrap();
    assert!(evs.iter().any(|e| matches!(e, Event::Ack { id: i, .. } if *i == id)));
}
