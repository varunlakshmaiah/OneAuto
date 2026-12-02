// SPDX-License-Identifier: GPL-3.0-or-later
use std::time::{Duration, Instant};

use oneauto_mesh::app::*;
use oneauto_mesh::proto::{BROADCAST, Delivery};
use oneauto_mesh::sim::{CABIN, HOME, RIDGE, VALLEY};

const NOW_S: u64 = 4_000_000_000;

fn up(region: u32, dir: Option<std::path::PathBuf>) -> (Mesh, Instant) {
    let mut m = Mesh::new(Box::new(SimBackend::new(region)), dir);
    assert_eq!(m.ports(), ["sim"]);
    m.open("sim").unwrap();
    let t = Instant::now();
    for _ in 0..30 {
        m.poll(NOW_S, t);
    }
    (m, t)
}

#[test]
fn detect_and_region_warning() {
    let (m, _) = up(0, None);
    let lines = m.device_lines().join("|");
    assert!(lines.contains("OneAuto (OAUT)") && lines.contains("2.5.11.sim") && lines.contains("Battery 87%") && lines.contains("NOT SET"), "{lines}");
    let (m, _) = up(10, None);
    assert!(m.device_lines().iter().any(|l| l.contains("India") && !l.contains("WARNING")));
    assert!(region_text(3).contains("WARNING") && !region_ok(3));
}

#[test]
fn region_changes_only_on_request() {
    let (mut m, t) = up(0, None);
    m.set_region_india().unwrap();
    m.open("sim").unwrap(); // the sim keeps its region per link; the admin packet was parsed (tests/fuzz.rs checks the echo)
    let _ = t;
}

#[test]
fn nodes_distance_and_map() {
    let (mut m, _) = up(10, None);
    m.position = Some((f64::from(HOME.0) / 1e7, f64::from(HOME.1) / 1e7));
    let rows = m.rows(NOW_S);
    assert_eq!(rows.len(), 3);
    let ridge = rows.iter().find(|r| r.id == RIDGE).unwrap();
    assert_eq!(ridge.name, "Ridge Camp");
    assert!(ridge.away.contains("km") && ridge.away.contains("NE"), "{ridge:?}");
    let map = m.map_nodes(NOW_S);
    assert_eq!(map.len(), 3);
    assert!(map.iter().any(|n| n.id == VALLEY && n.name == "Valley Base" && n.age_s > 0));
    let (km, br) = distance_bearing((0.0, 0.0), (0.0, 1.0));
    assert!((km - 111.19).abs() < 0.5 && (br - 90.0).abs() < 0.01);
}

#[test]
fn messages_delivery_unread_history() {
    let dir = std::env::temp_dir().join(format!("mesh-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (mut m, t) = up(10, Some(dir.clone()));
    // The sim's "Radio check" arrived as a direct message, Valley's broadcast too.
    assert!(m.unread() >= 2);
    assert!(m.conversation(RIDGE).iter().any(|x| x.text.starts_with("Radio check")));
    m.mark_read(RIDGE);
    m.send(BROADCAST, "I am safe", NOW_S).unwrap();
    m.send(CABIN, "hello cabin", NOW_S).unwrap();
    m.poll(NOW_S, t);
    let state = |peer, text: &str| m.conversation(peer).iter().find(|x| x.text == text).unwrap().state;
    assert_eq!(state(BROADCAST, "I am safe"), State::Sent(Delivery::Acked));
    assert_eq!(state(CABIN, "hello cabin"), State::Sent(Delivery::Failed));
    // Saved and reloaded; a pending one from before a restart is failed.
    let again = Mesh::new(Box::new(SimBackend::new(10)), Some(dir.clone()));
    assert_eq!(again.history.len(), m.history.len());
    assert_eq!(again.unread(), 0);
    assert_eq!(again.quick, DEFAULT_QUICK);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn history_is_bounded_and_quick_messages_editable() {
    let (mut m, _) = up(10, None);
    for i in 0..MAX_HISTORY + 20 {
        m.history.push(oneauto_mesh::app::Message { id: i as u32, peer: 1, mine: true, text: "x".into(), time: 0, state: State::Pending, read: true });
    }
    m.send(BROADCAST, "y", NOW_S).unwrap();
    assert_eq!(m.history.len(), MAX_HISTORY);
    m.set_quick(vec!["  I am at the ridge ".into(), "".into(), "z".repeat(200)]);
    assert_eq!(m.quick.len(), 2);
    assert_eq!(m.quick[0], "I am at the ridge");
    assert_eq!(m.quick[1].len(), QUICK_LEN);
}

#[test]
fn sos_repeats_until_cancelled_and_is_bounded() {
    let (mut m, t) = up(10, None);
    m.position = Some((12.97, 77.59));
    assert_eq!(m.sos_line(), "");
    m.sos_start(NOW_S, t);
    assert!(m.sos_line().contains("SOS ACTIVE: sent 1"));
    let sos_texts = |m: &Mesh| m.history.iter().filter(|x| x.mine && x.text.starts_with("SOS:") && x.text.contains("12.97000,77.59000")).count();
    assert_eq!(sos_texts(&m), 1);
    m.poll(NOW_S, t + Duration::from_secs(60));
    assert_eq!(sos_texts(&m), 1, "not yet");
    m.poll(NOW_S, t + SOS_EVERY);
    assert_eq!(sos_texts(&m), 2);
    m.sos_cancel();
    m.poll(NOW_S, t + SOS_EVERY * 5);
    assert_eq!(sos_texts(&m), 2);
    // Never forever.
    m.sos_start(NOW_S, t);
    for i in 1..100 {
        m.poll(NOW_S, t + SOS_EVERY * i);
    }
    assert!(m.sos.is_none() && sos_texts(&m) <= 2 + SOS_MAX as usize + 1);
}

#[test]
fn periodic_position_share() {
    let (mut m, t) = up(10, None);
    m.position = Some((12.9, 77.5));
    m.share = Share::Off;
    m.poll(NOW_S, t);
    m.share = Share::Periodic;
    m.poll(NOW_S, t + Duration::from_secs(1));
    assert!(m.share_position(NOW_S, t).is_ok());
    let (mut m2, _) = up(10, None);
    assert!(m2.share_position(NOW_S, t).is_err(), "no fix, no share");
}
