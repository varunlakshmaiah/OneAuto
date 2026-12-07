// SPDX-License-Identifier: GPL-3.0-or-later
//! Speed limits, speeding and several stops, on synthetic routes.
mod common;

use common::*;
use oneauto_guidance::*;
use oneauto_navtypes::{LimitSpan, Turn};

const V: f64 = 13.9;

fn leg(path: &[(f64, f64)]) -> oneauto_navtypes::Route {
    route(&[path[0], path[1]], &[(0, Turn::Depart, "A Rd"), (1, Turn::Arrive, "")])
}

fn drive(nav: &mut Navigator, path: &[(f64, f64)], t0: f64) -> Vec<(Fix, Output)> {
    let fx = fixes(&walk(path, |_| V), 0.0, 1);
    fx.into_iter().map(|mut f| { f.t += t0; (f, nav.fix(&f)) }).collect()
}

fn last_t(o: &[(Fix, Output)]) -> f64 {
    o.last().unwrap().0.t
}

#[test]
fn limit_and_speeding_with_hysteresis() {
    let mut r = l_route();
    r.limits = vec![LimitSpan { at: 0, kmh: Some(50) }, LimitSpan { at: 60, kmh: None }];
    assert_eq!(r.limit_at(0), Some(50));
    assert_eq!(r.limit_at(59), Some(50));
    assert_eq!(r.limit_at(60), None);
    let mut nav = Navigator::new();
    nav.set_speed_alert(true);
    assert!(nav.set_route(r, 0.0));
    // 50 km/h limit: threshold 53 km/h (3 beats 5% = 2.5), clears at 51
    let mut speeding = vec![];
    let mut said = 0;
    for (i, kmh) in [48.0, 52.9, 53.5, 52.0, 51.5, 50.9, 53.5].iter().enumerate() {
        let mut f = fixes(&walk(&L_PATH, |_| V), 0.0, 1)[i + 1];
        f.speed_mps = kmh / 3.6;
        let o = nav.fix(&f);
        let Guidance::OnRoute(r) = &o.guidance else { panic!("{:?}", o.guidance) };
        assert_eq!(r.speed_limit_kmh, Some(50));
        speeding.push(r.speeding);
        said += o.prompts.iter().filter(|p| matches!(p, Prompt::Speeding { limit_kmh: 50 })).count();
    }
    assert_eq!(speeding, [false, false, true, true, true, false, true]);
    assert_eq!(said, 2, "once per excursion");
}

#[test]
fn no_limit_no_speeding_and_alert_off_by_default() {
    let mut nav = Navigator::new();
    nav.set_route(l_route(), 0.0);
    let o = nav.fix(&fixes(&walk(&L_PATH, |_| 40.0), 0.0, 1)[1]);
    let Guidance::OnRoute(r) = &o.guidance else { panic!() };
    assert_eq!((r.speed_limit_kmh, r.speeding), (None, false));
    let mut r = l_route();
    r.limits = vec![LimitSpan { at: 0, kmh: Some(30) }];
    nav.set_route(r, 1.0);
    let o = nav.fix(&Fix { t: 100.0, ..fixes(&walk(&L_PATH, |_| 20.0), 0.0, 1)[2] });
    let Guidance::OnRoute(r) = &o.guidance else { panic!("{:?}", o.guidance) };
    assert!(r.speeding);
    assert!(o.prompts.iter().all(|p| !matches!(p, Prompt::Speeding { .. })), "voice alert is off unless set");
}

#[test]
fn three_stops_with_dwell_and_move_on() {
    let (a, b, c, d) = ((0.0, 0.0), (0.0, 400.0), (400.0, 400.0), (400.0, 800.0));
    let mut nav = Navigator::new();
    assert!(!nav.set_stops(&[]));
    assert!(!nav.set_stops(&[ll(0.0, 1.0); 6]));
    assert!(nav.set_stops(&[ll(b.0, b.1), ll(c.0, c.1), ll(d.0, d.1)]));
    assert_eq!(nav.target(), Some(ll(b.0, b.1)));
    assert!(nav.set_route(leg(&[a, b]), 0.0));
    let o = drive(&mut nav, &[a, b], 0.0);
    let ps: Vec<_> = o.iter().flat_map(|(_, o)| o.prompts.clone()).collect();
    assert_eq!(ps.iter().filter(|p| **p == Prompt::StopReached { index: 0 }).count(), 1);
    assert!(!ps.contains(&Prompt::Arrived));
    let end = &o.last().unwrap().1;
    assert_eq!(end.guidance, Guidance::AtStop { index: 0, of: 3 });
    assert!(end.reroute.is_none(), "dwelling");
    // standing still: after the dwell the next leg is asked for, to the next stop, repeating every 5 s until answered
    let at = last_t(&o);
    let mut f = o.last().unwrap().0;
    f.speed_mps = 0.0;
    f.t = at + STOP_DWELL_S;
    let r = nav.fix(&f).reroute.expect("leg request");
    assert_eq!(r.target, Some(ll(c.0, c.1)));
    f.t += 1.0;
    assert!(nav.fix(&f).reroute.is_none());
    f.t += 5.0;
    assert!(nav.fix(&f).reroute.is_some());
    // the answer: leg 2, then the stop 2, and the move-on trigger at once
    assert!(nav.set_route(leg(&[b, c]), f.t));
    let o = drive(&mut nav, &[b, c], f.t + 1.0);
    assert!(o.iter().any(|(_, o)| o.prompts.contains(&Prompt::StopReached { index: 1 })));
    assert_eq!(o.last().unwrap().1.guidance, Guidance::AtStop { index: 1, of: 3 });
    let mut f = o.last().unwrap().0;
    f.t += 1.0;
    f.speed_mps = 6.0;
    f.pos = ll(c.0 + 40.0, c.1);
    assert_eq!(nav.fix(&f).reroute.expect("moved on").target, Some(ll(d.0, d.1)));
    // last leg ends in the normal arrival
    assert!(nav.set_route(leg(&[c, d]), f.t));
    let o = drive(&mut nav, &[c, d], f.t + 1.0);
    assert_eq!(o.last().unwrap().1.guidance, Guidance::Arrived);
    assert!(o.iter().any(|(_, o)| o.prompts.contains(&Prompt::Arrived)));
    assert!(nav.stops().len() == 1);
}

#[test]
fn reroute_keeps_stops_and_skip_drops_one() {
    let (a, b, c) = ((0.0, 0.0), (0.0, 500.0), (500.0, 500.0));
    let mut nav = Navigator::new();
    nav.set_stops(&[ll(b.0, b.1), ll(c.0, c.1)]);
    nav.set_route(leg(&[a, b]), 0.0);
    // far off the route for long enough: a reroute whose target is the next stop
    let mut got = None;
    for t in 1..20 {
        let f = Fix { t: t as f64, pos: ll(300.0, 100.0), speed_mps: 0.0, heading_deg: None, accuracy_m: 5.0 };
        if let Some(r) = nav.fix(&f).reroute {
            got = Some(r);
            break;
        }
    }
    assert_eq!(got.expect("reroute").target, Some(ll(b.0, b.1)));
    assert_eq!(nav.stops().len(), 2);
    nav.set_route(leg(&[(300.0, 100.0), b]), 30.0);
    assert_eq!(nav.stops().len(), 2, "new route keeps the stops");
    // skip the via stop: the next fix asks for a route to the destination
    assert!(nav.skip_stop());
    assert!(!nav.skip_stop(), "the destination is never skipped");
    let o = nav.fix(&Fix { t: 31.0, pos: ll(300.0, 100.0), speed_mps: 0.0, heading_deg: None, accuracy_m: 5.0 });
    assert_eq!(o.reroute.expect("skip reroute").target, Some(ll(c.0, c.1)));
}
