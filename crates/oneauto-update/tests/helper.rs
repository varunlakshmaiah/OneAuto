// SPDX-License-Identifier: GPL-3.0-or-later
//! The root helper's decisions apart from its I/O: what a request may say, the record it keeps on the data partition
//! across the restart, what it concludes at each start, and the status file OneAuto reads.

mod common;

use common::{release, rng, v};
use oneauto_update::format::Kind;
use oneauto_update::health::Verdict;
use oneauto_update::helper::{Base, MAX_INSTALLS, Outcome, Phase, Record, Request, Start, State, Status, after_trial, may_install, on_start, older_confirmed, parse_request};
use oneauto_update::slots::{Facts, Slot};

#[test]
fn requests_name_a_file_under_the_two_places_only() {
    let ok = |s: &str| parse_request(s.as_bytes());
    assert_eq!(
        ok("install /var/lib/oneauto/download/oneauto.oaupd\n"),
        Some(Request::Install { base: Base::Data, rel: "download/oneauto.oaupd".into(), allow_older: false })
    );
    assert_eq!(
        ok("install-older /run/media/usb-sda1/OneAuto 0.9.oaupd"),
        Some(Request::Install { base: Base::Media, rel: "usb-sda1/OneAuto 0.9.oaupd".into(), allow_older: true })
    );
    assert_eq!(ok("restart\n"), Some(Request::Restart));
    assert_eq!((ok("keep\n"), ok("revert\n"), ok("keep now\n")), (Some(Request::Keep), Some(Request::Revert), None));
    for bad in [
        "install /etc/shadow",
        "install /var/lib/oneauto/../../etc/shadow",
        "install /run/media/../oneauto-update/x",
        "install /run/media//x",
        "install /run/media/dashcam/OneAutoCam/x.oaupd", // the dashcam's drive is oneauto's to write: never an update source
        "install /var/lib/oneauto/",
        "install /var/lib/oneautox/a",
        "install download/x.oaupd",
        "install /run/media/usb/a\0b",
        "install /run/media/usb/a\nrestart",
        "restart now",
        "reboot",
        "",
        "\n",
    ] {
        assert_eq!(parse_request(bad.as_bytes()), None, "{bad:?} accepted");
    }
    assert_eq!(parse_request(format!("install /run/media/{}", "x".repeat(4100)).as_bytes()), None, "over 4 KiB");
    assert_eq!(parse_request(&[0xff, 0xfe]), None);
}

fn rec(phase: Phase, outcome: Option<Outcome>) -> Record {
    Record { phase, slot: Slot::B, version: v("0.10.0"), previous: v("0.9.0"), outcome, reason: String::new(), shown: false }
}

#[test]
fn the_record_reads_back_and_ignores_what_a_newer_version_added() {
    let mut r = rec(Phase::Done, Some(Outcome::RolledBack));
    r.reason = "no picture on the screen within 90 s".into();
    let text = r.render();
    assert_eq!(Record::parse(&text), Some(r.clone()));
    // A rollback runs the older helper on the newer one's record: unknown lines are skipped (design §11).
    assert_eq!(Record::parse(&format!("{text}colour blue\n")), Some(r));
    for bad in ["", "phase maybe\n", "phase done\nslot c\n", "\u{0}"] {
        assert_eq!(Record::parse(bad), None, "{bad:?}");
    }
    let mut x = rng(42);
    for _ in 0..5000 {
        let s: String = (0..(x() % 120)).map(|_| char::from(b" \nphaseslotversiondonetrying0.9AB"[(x() % 33) as usize])).collect();
        let _ = Record::parse(&s);
    }
}

fn facts(committed: Slot, booted: Slot, tryboot: bool) -> Facts {
    Facts { committed, booted, tryboot }
}

#[test]
fn each_start_concludes_what_happened() {
    // A trial boot: the watch runs; the record is left for its verdict.
    assert_eq!(on_start(&facts(Slot::A, Slot::B, true), Some(rec(Phase::Trying, None))), (None, Start::Trial(Slot::B)));
    // Back on A without the flag after "trying B": the trial never confirmed (a power cut, a hang, a crash loop).
    let (r, s) = on_start(&facts(Slot::A, Slot::A, false), Some(rec(Phase::Trying, None)));
    let r = r.unwrap();
    assert_eq!((s, r.phase, r.outcome, r.shown), (Start::Normal, Phase::Done, Some(Outcome::RolledBack), false));
    assert!(r.reason.contains("before"), "{}", r.reason);
    // The trial's own reason, written just before its restart, is kept.
    let mut t = rec(Phase::Trying, None);
    t.reason = "OneAuto stopped and was restarted once".into();
    assert_eq!(on_start(&facts(Slot::A, Slot::A, false), Some(t)).0.unwrap().reason, "OneAuto stopped and was restarted once");
    // B is the default now: the confirm landed, its record didn't (a power cut between the two writes).
    let (r, _) = on_start(&facts(Slot::B, Slot::B, false), Some(rec(Phase::Trying, None)));
    assert_eq!(r.unwrap().outcome, Some(Outcome::Updated));
    // Nothing to conclude.
    assert_eq!(on_start(&facts(Slot::A, Slot::A, false), None), (None, Start::Normal));
    assert_eq!(on_start(&facts(Slot::B, Slot::B, false), Some(rec(Phase::Done, Some(Outcome::Updated)))), (None, Start::Normal));
}

#[test]
fn the_trials_verdict_becomes_the_record() {
    let t = rec(Phase::Trying, None);
    let ok = after_trial(&t, &Verdict::Confirm);
    assert_eq!((ok.phase, ok.outcome, ok.shown), (Phase::Done, Some(Outcome::Updated), false));
    let no = after_trial(&t, &Verdict::RollBack("no picture".into()));
    assert_eq!((no.phase, no.outcome, no.reason.as_str()), (Phase::Done, Some(Outcome::RolledBack), "no picture"));
}

#[test]
fn the_status_file_round_trips_and_is_bounded() {
    let s = Status {
        running: release("0.9.0", Kind::Car, "0.8.0"),
        slot: Some(Slot::A),
        state: State::Installing { target: v("0.10.0"), done: 1234, total: 5678 },
        last: Some(rec(Phase::Done, Some(Outcome::RolledBack))),
        notice: true,
    };
    let text = s.render();
    assert_eq!(Status::parse(&text), Some(s.clone()));
    for state in [
        State::Idle,
        State::Ready { target: v("0.10.0") },
        State::Trial { target: v("0.10.0") },
        State::Failed("the update file is cut short".into()),
        State::Unavailable("config.txt names no slot: flash this version once".into()),
    ] {
        let s = Status { state, last: None, notice: false, ..s.clone() };
        assert_eq!(Status::parse(&s.render()), Some(s));
    }
    // A line break in a reason can't forge a line.
    let mut f = s.clone();
    f.state = State::Failed("bad\nstate ready".into());
    assert!(matches!(Status::parse(&f.render()).unwrap().state, State::Failed(w) if !w.contains('\n')));
    let mut x = rng(7);
    for _ in 0..5000 {
        let t: String = (0..(x() % 200)).map(|_| char::from(b" \nstateversionkindslotlastinstalling0.9A12"[(x() % 41) as usize])).collect();
        let _ = Status::parse(&t);
    }
}

/// L4 (security review 0.10.0): `install-older` comes on OneAuto's FIFO too, so the helper takes it only with root's
/// confirmation for that very file (the root shell's `install PATH --older` writes it where only root can).
#[test]
fn an_older_install_needs_roots_confirmation_of_that_file() {
    assert!(older_confirmed("/var/lib/oneauto/download/old.oaup\n", Base::Data, "download/old.oaup"));
    assert!(!older_confirmed("/var/lib/oneauto/download/old.oaup\n", Base::Data, "download/other.oaup"), "another file");
    assert!(!older_confirmed("/run/media/x/old.oaup", Base::Data, "x/old.oaup"), "another base");
    assert!(!older_confirmed("", Base::Data, "download/old.oaup"), "no confirmation");
}

/// L6: at most three installs a boot, so a looping writer can't wear p1 and keep it mounted.
#[test]
fn installs_are_limited_each_boot() {
    assert_eq!(MAX_INSTALLS, 3);
    assert!((0..MAX_INSTALLS).all(may_install));
    assert!(!may_install(MAX_INSTALLS) && !may_install(u32::MAX));
}
