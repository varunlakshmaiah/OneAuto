// SPDX-License-Identifier: GPL-3.0-or-later
//! Replays of synthetic drives against synthetic routes.
mod common;

use std::collections::HashSet;

use common::*;
use oneauto_guidance::*;
use oneauto_maps::places::Track;
use oneauto_navtypes::Turn;

const V: f64 = 13.9; // 50 km/h

fn on(o: &Output) -> &OnRoute {
    match &o.guidance {
        Guidance::OnRoute(r) => r,
        g => panic!("not on route: {g:?}"),
    }
}

/// Feeds every fix, returns each with its output.
fn run(nav: &mut Navigator, fx: &[Fix]) -> Vec<(Fix, Output)> {
    fx.iter().map(|f| (*f, nav.fix(f))).collect()
}

fn prompts(outs: &[(Fix, Output)]) -> Vec<Prompt> {
    outs.iter().flat_map(|(_, o)| o.prompts.clone()).collect()
}

/// Each (maneuver, stage) at most once, Recalculating and Arrived at most once.
fn assert_once(ps: &[Prompt]) {
    let mut seen = HashSet::new();
    for p in ps {
        let key = match p {
            Prompt::Maneuver { index, stage, .. } => format!("{index}{stage:?}"),
            other => format!("{other:?}"),
        };
        assert!(seen.insert(key.clone()), "{key} twice: {ps:?}");
    }
}

fn assert_monotonic(outs: &[(Fix, Output)]) {
    let mut last = 0.0;
    for (_, o) in outs {
        if let Guidance::OnRoute(r) = &o.guidance {
            assert!(r.distance_along_m >= last - 1e-9, "went back {last} -> {}", r.distance_along_m);
            last = r.distance_along_m;
        }
    }
}

fn started(route: oneauto_navtypes::Route) -> Navigator {
    let mut n = Navigator::new();
    assert!(n.set_route(route, 0.0));
    n
}

fn expect_l_prompts(ps: &[Prompt]) {
    let got: Vec<(usize, Stage)> = ps.iter().filter_map(|p| if let Prompt::Maneuver { index, stage, .. } = p { Some((*index, *stage)) } else { None }).collect();
    assert_eq!(got, [(1, Stage::Prepare), (1, Stage::Now), (2, Stage::Prepare), (2, Stage::Now), (3, Stage::Prepare)], "{ps:?}");
    assert_eq!(ps.last(), Some(&Prompt::Arrived));
    assert!(!ps.contains(&Prompt::Recalculating));
}

#[test]
fn clean_drive() {
    let mut nav = started(l_route());
    let outs = run(&mut nav, &fixes(&walk(&L_PATH, |_| V), 0.0, 1));
    assert!(outs.iter().all(|(_, o)| o.reroute.is_none()));
    assert_monotonic(&outs);
    assert_once(&prompts(&outs));
    expect_l_prompts(&prompts(&outs));
    assert_eq!(outs.last().unwrap().1.guidance, Guidance::Arrived);
    // Mid first leg: 500 m along, the right turn 500 m ahead, the left turn after it.
    let (_, o) = outs.iter().find(|(f, _)| f.t >= 36.0).unwrap();
    let r = on(o);
    assert!(r.distance_along_m > 480.0 && r.distance_along_m < 520.0, "{}", r.distance_along_m);
    let n = r.next.as_ref().unwrap();
    assert_eq!((n.index, n.turn, n.stage), (1, Turn::Right, Stage::Prepare));
    assert!((n.distance_to_m - 500.0).abs() < 25.0);
    assert_eq!(r.then.as_ref().unwrap().turn, Turn::Left);
    assert_eq!(r.street.as_deref(), Some("Start Rd"));
    assert_eq!(r.speed_limit_kmh, None);
    assert!((r.remaining_m - 2300.0).abs() < 30.0);
    // ETA: 2300 m at 50 km/h is 165.6 s; driving at the route's speed keeps it there.
    assert!((r.remaining_s - 165.6).abs() < 12.0, "{}", r.remaining_s);
    // After the turn the street is the one entered.
    let (_, o) = outs.iter().find(|(f, _)| f.t >= 90.0).unwrap();
    assert_eq!(on(o).street.as_deref(), Some("East Rd"));
}

#[test]
fn noisy_drive_5m_for_many_seeds() {
    for seed in 1..=30 {
        let mut nav = started(l_route());
        let outs = run(&mut nav, &fixes(&walk(&L_PATH, |_| V), 5.0, seed));
        assert!(outs.iter().all(|(_, o)| o.reroute.is_none() && !matches!(o.guidance, Guidance::OffRoute { .. } | Guidance::Rerouting)), "seed {seed}");
        assert_monotonic(&outs);
        assert_once(&prompts(&outs));
        expect_l_prompts(&prompts(&outs));
    }
}

#[test]
fn tunnel_dead_reckons_then_recovers() {
    let truth = walk(&L_PATH, |_| V);
    let fx = fixes(&truth, 3.0, 7);
    let mut nav = started(l_route());
    let mut worst: f64 = 0.0;
    let mut saw_dr = false;
    let mut outs = vec![];
    for (f, tr) in fx.iter().zip(&truth) {
        let o = if (20.0..32.0).contains(&f.t) { nav.tick(f.t) } else { nav.fix(f) };
        if let Guidance::OnRoute(r) = &o.guidance
            && (22.0..32.0).contains(&f.t)
        {
            saw_dr = true;
            assert!(r.dead_reckoned);
            worst = worst.max(r.matched.pos.distance_m(ll(tr.x, tr.y)));
        }
        assert!(o.reroute.is_none());
        outs.push((*f, o));
    }
    assert!(saw_dr && worst < 25.0, "worst {worst}");
    assert_monotonic(&outs);
    assert_once(&prompts(&outs));
    expect_l_prompts(&prompts(&outs));
}

#[test]
fn long_outage_is_lost_and_recovers() {
    let truth = walk(&L_PATH, |_| V);
    let fx = fixes(&truth, 3.0, 3);
    let mut nav = started(l_route());
    let mut lost = false;
    for (f, _) in fx.iter().zip(&truth) {
        let o = if (20.0..70.0).contains(&f.t) { nav.tick(f.t) } else { nav.fix(f) };
        lost |= o.guidance == Guidance::Lost;
        if f.t >= 71.0 && f.t < 90.0 {
            assert!(matches!(o.guidance, Guidance::OnRoute(_)), "t {} {:?}", f.t, o.guidance);
        }
    }
    assert!(lost);
}

#[test]
fn wrong_turn_is_rerouted_and_rematched() {
    // Straight on at the first corner instead of turning right.
    let path = [(0.0, 0.0), (0.0, 1800.0)];
    let mut nav = started(l_route());
    let fx = fixes(&walk(&path, |_| V), 4.0, 5);
    let mut outs = vec![];
    let mut asked = None;
    for f in &fx {
        let o = nav.fix(f);
        if let Some(r) = o.reroute {
            asked.get_or_insert((f.t, r));
            // The router answers at once with a route from here on (the way the car is going).
            let y = f.t * V;
            let new = route(&[(0.0, y), (0.0, 1800.0)], &[(0, Turn::Depart, "Ring Rd"), (1, Turn::Arrive, "")]);
            nav.set_route(new, f.t);
        }
        outs.push((*f, o));
    }
    let (t, r) = asked.expect("no reroute asked");
    let t_corner = 1000.0 / V;
    assert!(t > t_corner + 5.0 && t < t_corner + 12.0, "asked at {t}, corner at {t_corner}");
    assert!(r.from.distance_m(ll(0.0, t * V)) < 15.0);
    assert!((r.heading_deg.unwrap() - 0.0).abs() < 1.0 || r.heading_deg.unwrap() > 359.0);
    assert_eq!(prompts(&outs).iter().filter(|p| **p == Prompt::Recalculating).count(), 1);
    // The new route is matched on the very next fix.
    let (_, o) = outs.iter().find(|(f, _)| f.t > t).unwrap();
    assert!(matches!(o.guidance, Guidance::OnRoute(_)), "{:?}", o.guidance);
    assert!(on(o).distance_along_m < 40.0);
}

#[test]
fn reroute_requests_are_rate_limited_with_backoff() {
    let path = [(0.0, 0.0), (0.0, 1000.0), (0.0, 3000.0)];
    let mut nav = started(l_route());
    // Straight on, the router never answers.
    let outs = run(&mut nav, &fixes(&walk(&path, |_| V), 0.0, 1));
    let ts: Vec<f64> = outs.iter().filter(|(_, o)| o.reroute.is_some()).map(|(f, _)| f.t).collect();
    assert!(ts.len() >= 4, "{ts:?}");
    let gaps: Vec<f64> = ts.windows(2).map(|w| w[1] - w[0]).collect();
    assert!(gaps[0] >= 5.0 && gaps.windows(2).all(|g| g[1] >= g[0]) && gaps.iter().all(|g| *g <= 61.0), "{gaps:?}");
    assert!(outs.iter().skip_while(|(f, _)| f.t < ts[0] + 1.0).all(|(_, o)| o.guidance == Guidance::Rerouting));
    assert_eq!(prompts(&outs).iter().filter(|p| **p == Prompt::Recalculating).count(), 1);
}

#[test]
fn u_turn_goes_off_route_then_reroutes() {
    let path = [(0.0, 0.0), (0.0, 500.0), (0.0, 0.0)];
    let mut nav = started(l_route());
    let outs = run(&mut nav, &fixes(&walk(&path, |_| V), 3.0, 9));
    assert_monotonic(&outs);
    let t_turn = 500.0 / V;
    let (t, _) = outs.iter().find(|(_, o)| o.reroute.is_some()).map(|(f, o)| (f.t, o)).expect("no reroute");
    assert!(t > t_turn && t < t_turn + 8.0, "{t} vs {t_turn}");
}

#[test]
fn parallel_road_trap_does_not_jump_to_the_return_leg() {
    // Out along x=0 and back 20 m beside it (a dual carriageway), heading differs by 180 degrees.
    let wps = [(0.0, 0.0), (0.0, 1000.0), (20.0, 1000.0), (20.0, 0.0)];
    let r = route(&wps, &[(0, Turn::Depart, "A"), (1, Turn::Right, ""), (2, Turn::Right, "B"), (3, Turn::Arrive, "")]);
    for seed in 1..=10 {
        let mut nav = started(r.clone());
        let truth = walk(&wps[..2], |_| V);
        let outs = run(&mut nav, &fixes(&truth, 8.0, seed));
        for ((f, o), tr) in outs.iter().zip(&truth) {
            if let Guidance::OnRoute(r) = &o.guidance {
                assert!(r.distance_along_m < tr.y + 40.0, "seed {seed} t {} snapped to {} at y {}", f.t, r.distance_along_m, tr.y);
            }
            assert!(o.reroute.is_none());
        }
    }
    // And on the return leg it is matched on the return leg.
    let mut nav = started(r);
    let truth = walk(&wps, |_| V);
    let outs = run(&mut nav, &fixes(&truth, 5.0, 4));
    assert_eq!(outs.last().unwrap().1.guidance, Guidance::Arrived);
    assert_monotonic(&outs);
}

#[test]
fn a_parallel_road_beyond_the_threshold_is_off_route() {
    let mut nav = started(l_route());
    let outs = run(&mut nav, &fixes(&walk(&[(45.0, 0.0), (45.0, 900.0)], |_| V), 3.0, 2));
    assert!(outs.iter().any(|(_, o)| o.reroute.is_some()));
}

#[test]
fn stopped_at_lights_keeps_position_and_eta() {
    let speed = |t: f64| if (30.0..80.0).contains(&t) { 0.0 } else { V };
    let truth = walk(&L_PATH, speed);
    let mut nav = started(l_route());
    let outs = run(&mut nav, &fixes(&truth, 3.0, 11));
    let stopped: Vec<&OnRoute> = outs.iter().filter(|(f, _)| (32.0..80.0).contains(&f.t)).map(|(_, o)| on(o)).collect();
    let (a, b) = (stopped.first().unwrap(), stopped.last().unwrap());
    assert!((a.remaining_s - b.remaining_s).abs() < 2.0, "{} {}", a.remaining_s, b.remaining_s);
    assert!(b.distance_along_m - a.distance_along_m < 12.0, "crept {}", b.distance_along_m - a.distance_along_m);
    assert!(outs.iter().all(|(_, o)| o.reroute.is_none()));
    assert_once(&prompts(&outs));
    expect_l_prompts(&prompts(&outs));
}

#[test]
fn slow_driving_stays_on_route_with_bounded_eta() {
    let truth = walk(&L_PATH, |_| 3.0);
    let mut nav = started(l_route());
    let outs = run(&mut nav, &fixes(&truth, 3.0, 12));
    assert!(outs.iter().all(|(_, o)| o.reroute.is_none()));
    assert_once(&prompts(&outs));
    expect_l_prompts(&prompts(&outs));
    let route_s = l_route().time_s;
    for (_, o) in &outs {
        if let Guidance::OnRoute(r) = &o.guidance {
            assert!(r.remaining_s <= 1.5 * route_s * r.remaining_m / 2800.0 + 1.0);
        }
    }
    // Crawling is slower than the route's speed: the ETA moved up from the plain figure.
    let (_, o) = outs.iter().find(|(f, _)| f.t >= 300.0).unwrap();
    let r = on(o);
    assert!(r.remaining_s > 1.2 * route_s * r.remaining_m / 2800.0);
}

#[test]
fn arrival_by_stopping_short_and_after() {
    let mut nav = started(l_route());
    // Stops 20 m short of the end.
    let outs = run(&mut nav, &fixes(&walk(&[(0.0, 0.0), (0.0, 1000.0), (800.0, 1000.0), (800.0, 1980.0)], |_| V), 2.0, 1));
    assert_eq!(outs.last().unwrap().1.guidance, Guidance::Arrived);
    assert_eq!(prompts(&outs).iter().filter(|p| **p == Prompt::Arrived).count(), 1);
    // Later fixes change nothing and say nothing.
    let o = nav.fix(&Fix { t: 9999.0, pos: ll(800.0, 1980.0), speed_mps: 0.0, heading_deg: None, accuracy_m: 3.0 });
    assert_eq!(o.guidance, Guidance::Arrived);
    assert!(o.prompts.is_empty() && o.reroute.is_none());
}

#[test]
fn fixes_out_of_order_or_inaccurate_are_ignored() {
    let truth = walk(&L_PATH, |_| V);
    let fx = fixes(&truth, 0.0, 1);
    let mut nav = started(l_route());
    let a = nav.fix(&fx[10]);
    let b = nav.fix(&fx[5]); // older
    assert!(matches!(b.guidance, Guidance::OnRoute(_)) && b.prompts.is_empty());
    let mut bad = fx[11];
    bad.accuracy_m = 500.0;
    bad.pos = ll(5000.0, 5000.0);
    let c = nav.fix(&bad);
    assert!(c.reroute.is_none() && matches!(c.guidance, Guidance::OnRoute(_)));
    assert!(on(&a).distance_along_m <= on(&c).distance_along_m + 1.0);
}

#[test]
fn no_route_is_idle_and_bad_routes_are_refused() {
    let mut nav = Navigator::new();
    let f = fixes(&walk(&L_PATH, |_| V), 0.0, 1)[3];
    assert_eq!(nav.fix(&f).guidance, Guidance::Idle);
    assert_eq!(nav.tick(5.0).guidance, Guidance::Idle);
    let mut r = l_route();
    r.points.truncate(1);
    assert!(!nav.set_route(r, 0.0));
    nav.set_route(l_route(), 0.0);
    assert!(matches!(nav.fix(&f).guidance, Guidance::OnRoute(_)));
    nav.clear();
    assert_eq!(nav.tick(6.0).guidance, Guidance::Idle);
}

#[test]
fn prompts_agree_with_the_speech_phrases() {
    use oneauto_speech::phrases::{self, English, Units};
    let mut nav = started(l_route());
    let outs = run(&mut nav, &fixes(&walk(&L_PATH, |_| V), 0.0, 1));
    let route = l_route();
    let mut n = 0;
    for p in prompts(&outs) {
        if let Prompt::Maneuver { index, stage, distance_m, speed_mps } = p {
            let s = phrases::for_maneuver(&English, &route.maneuvers[index], distance_m, speed_mps, Units::Metric).expect("speakable");
            assert_eq!(s.stage == phrases::Stage::Now, stage == Stage::Now, "{s:?}");
            n += 1;
        }
    }
    assert_eq!(n, 5);
}

#[test]
fn recorded_gpx_drive_replays_to_arrival() {
    // A noisy drive written as GPX by the app's own track writer and read back.
    let truth = walk(&L_PATH, |_| V);
    let mut track = Track::new(None);
    for f in fixes(&truth, 4.0, 21) {
        track.points.push((f.pos.lat, f.pos.lon, 1_785_000_000 + f.t as i64));
    }
    let pts = parse_gpx(&track.gpx("test"));
    assert_eq!(pts.len(), truth.len());
    let mut nav = started(l_route());
    let outs = run(&mut nav, &fixes_from_track(&pts));
    assert!(outs.iter().all(|(_, o)| o.reroute.is_none()));
    assert_monotonic(&outs);
    assert_eq!(outs.last().unwrap().1.guidance, Guidance::Arrived);
}

#[test]
fn property_progress_monotonic_and_prompts_once_over_random_drives() {
    let mut rng = Rng(99);
    for seed in 0..40 {
        let noise = 1.0 + 9.0 * (rng.next() * 0.5 + 0.5);
        let sp = 4.0 + 20.0 * (rng.next() * 0.5 + 0.5);
        let stop = (rng.next() * 0.5 + 0.5) * 60.0;
        let truth = walk(&L_PATH, move |t| if (40.0..40.0 + stop).contains(&t) { 0.0 } else { sp });
        let mut nav = started(l_route());
        let outs = run(&mut nav, &fixes(&truth, noise, seed + 1000));
        assert_monotonic(&outs);
        assert_once(&prompts(&outs));
        assert!(outs.iter().all(|(_, o)| o.reroute.is_none()), "seed {seed} noise {noise} speed {sp}");
        assert_eq!(outs.last().unwrap().1.guidance, Guidance::Arrived, "seed {seed}");
    }
}
