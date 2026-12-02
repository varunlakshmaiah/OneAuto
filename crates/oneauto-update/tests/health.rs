// SPDX-License-Identifier: GPL-3.0-or-later
//! The trial's rule (docs/design/ota-design.md D11): confirmed only after the first frame, OneAuto's own healthy report and
//! 30 s with no restart; a restart, no picture, or no report rolls back.

use std::cell::Cell;
use std::time::Duration;

use oneauto_update::health::{HealthSample, HealthSource, Rule, Verdict, watch};

const S: fn(u64) -> Duration = Duration::from_secs;

fn sample(ui_up: Option<u64>, healthy: bool, exits: u64) -> HealthSample {
    HealthSample { ui_up: ui_up.map(S), healthy, exits }
}

#[test]
fn confirmed_after_the_picture_the_report_and_thirty_seconds() {
    let r = Rule::default();
    assert_eq!((r.healthy_for, r.first_frame_by, r.report_by), (S(30), S(90), S(90)));
    assert_eq!(r.decide(S(2), &sample(None, false, 0)), Verdict::Wait, "nothing before the first frame");
    assert_eq!(r.decide(S(5), &sample(Some(4), true, 0)), Verdict::Wait);
    assert_eq!(r.decide(S(33), &sample(Some(4), true, 0)), Verdict::Wait);
    assert_eq!(r.decide(S(34), &sample(Some(4), true, 0)), Verdict::Confirm);
    assert_eq!(r.decide(S(60), &sample(Some(4), false, 0)), Verdict::Wait, "the report is needed too");
}

#[test]
fn a_restart_no_picture_or_no_report_rolls_back() {
    let r = Rule::default();
    let why = |v: Verdict| match v {
        Verdict::RollBack(w) => w,
        v => panic!("{v:?}"),
    };
    assert!(why(r.decide(S(10), &sample(Some(4), true, 1))).contains("restarted"), "a crash, even once healthy");
    assert!(why(r.decide(S(200), &sample(Some(4), true, 2))).contains("2 times"));
    assert_eq!(r.decide(S(89), &sample(None, false, 0)), Verdict::Wait);
    assert!(why(r.decide(S(90), &sample(None, false, 0))).contains("no picture"));
    assert_eq!(r.decide(S(93), &sample(Some(4), false, 0)), Verdict::Wait);
    assert!(why(r.decide(S(94), &sample(Some(4), false, 0))).contains("healthy"));
}

struct Script(Vec<HealthSample>, Cell<usize>);

impl HealthSource for Script {
    fn sample(&mut self) -> HealthSample {
        let i = self.1.get().min(self.0.len() - 1);
        self.1.set(i + 1);
        self.0[i].clone()
    }
}

#[test]
fn watch_polls_once_a_second_until_a_verdict() {
    let now = Cell::new(S(3));
    let mut src = Script(vec![sample(None, false, 0), sample(Some(4), false, 0), sample(Some(4), true, 0)], Cell::new(0));
    let mut sleeps = 0;
    let v = watch(&Rule::default(), &mut src, || now.get(), |d| {
        assert_eq!(d, S(1));
        sleeps += 1;
        now.set(now.get() + d);
    });
    assert_eq!(v, Verdict::Confirm);
    assert_eq!((now.get(), sleeps), (S(34), 31));
}
