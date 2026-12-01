//! The Software update page's model: what it says and offers in each state, the helper's state over OneAuto's own,
//! the result after a restart (a rollback in plain words), the driving gate, and the Home line.

mod common;

use std::path::PathBuf;

use common::{release, v};
use oneauto_update::download::Want;
use oneauto_update::format::Kind;
use oneauto_update::helper::{Outcome, Phase, Record, State, Status};
use oneauto_update::slots::Slot;
use oneauto_update::ui::{Button, Model, Offer, Source, Step};

fn helper(state: State, last: Option<Record>, notice: bool) -> Status {
    Status { running: release("0.9.0", Kind::Car, "0.8.0"), slot: Some(Slot::A), state, last, notice }
}

fn offer(online: bool) -> Offer {
    let source = if online {
        Source::Online(Want { url: "https://x/b.oaupd".into(), size: 36_741_120, sha256: [0; 32] })
    } else {
        Source::Drive(PathBuf::from("/run/media/usb-sda1/oneauto-0.10.0-car.oaupd"))
    };
    Offer { release: release("0.10.0", Kind::Car, "0.9.0"), source, notes: vec!["Over-the-air updates.".into(), "Fixes.".into()], size: 36_741_120 }
}

fn model(step: Step, state: State) -> Model {
    Model { step, helper: Some(helper(state, None, false)), auto: false, moving: false }
}

#[test]
fn each_state_says_what_happens_and_offers_one_thing() {
    let p = model(Step::Idle, State::Idle).page();
    assert_eq!(p.installed, "OneAuto 0.9.0 · car image · build 2026-12-01.abc1234\nRunning from slot A");
    assert_eq!(p.button.as_ref().map(|b| (b.0, b.1.as_str())), Some((Button::Check, "Check for update")));
    assert_eq!(p.auto, "Off");

    let p = model(Step::Checking, State::Idle).page();
    assert!(p.status.starts_with("Looking for an update") && p.button.is_none());

    let p = model(Step::Found(offer(true)), State::Idle).page();
    assert_eq!(p.status, "OneAuto 0.10.0 is available online: 37 MB to download.");
    assert_eq!(p.notes, "Over-the-air updates.\nFixes.");
    assert_eq!(p.button.unwrap().1, "Install 0.10.0");
    assert_eq!(model(Step::Found(offer(false)), State::Idle).page().status, "OneAuto 0.10.0 is on a drive (37 MB).");

    let p = model(Step::Downloading { offer: offer(true), done: 18_370_560, total: 36_741_120 }, State::Idle).page();
    assert_eq!((p.percent, p.button.unwrap().0), (Some(50), Button::Stop));
    assert!(p.status.starts_with("Downloading 0.10.0"), "{}", p.status);

    // The helper's state comes first: it is root's view of the card.
    let p = model(Step::Found(offer(true)), State::Installing { target: v("0.10.0"), done: 1, total: 4 }).page();
    assert_eq!((p.percent, p.button.is_none()), (Some(25), true));
    let p = model(Step::Idle, State::Ready { target: v("0.10.0") }).page();
    assert_eq!(p.button.as_ref().map(|b| (b.0, b.1.as_str(), b.2)), Some((Button::Restart, "Restart to finish", true)));
    assert!(p.status.contains("goes back to 0.9.0 by itself"), "{}", p.status);
    let p = model(Step::Idle, State::Trial { target: v("0.10.0") }).page();
    assert!(p.status.contains("runs properly") && p.button.is_none(), "{}", p.status);
    let p = model(Step::Idle, State::Failed("the update file is cut short".into())).page();
    assert_eq!(p.status, "The update stopped: the update file is cut short. Nothing changed: OneAuto 0.9.0 keeps running.");
    let p = model(Step::Idle, State::Unavailable("p1 has no tryboot.txt".into())).page();
    assert!(p.status.contains("can't be installed on this card") && p.button.is_some(), "a check still says what exists");
    let p = model(Step::Nothing("Updates aren't published yet".into()), State::Idle).page();
    assert_eq!((p.status.as_str(), p.button.unwrap().1.as_str()), ("Updates aren't published yet", "Check again"));
}

#[test]
fn install_and_restart_wait_while_the_car_moves() {
    let mut m = model(Step::Idle, State::Ready { target: v("0.10.0") });
    m.moving = true;
    let b = m.page().button.unwrap();
    assert_eq!((b.0, b.1.as_str(), b.2), (Button::Restart, "Stop the car to restart", false));
    let mut m = model(Step::Found(offer(true)), State::Idle);
    m.moving = true;
    let b = m.page().button.unwrap();
    assert_eq!((b.0, b.1.as_str(), b.2), (Button::Install, "Stop the car to install", false));
}

#[test]
fn the_last_update_in_plain_words_and_once_on_home() {
    let rec = |outcome, reason: &str| Record {
        phase: Phase::Done,
        slot: Slot::B,
        version: v("0.10.0"),
        previous: v("0.9.0"),
        outcome: Some(outcome),
        reason: reason.into(),
        shown: false,
    };
    let mut m = model(Step::Idle, State::Idle);
    m.helper = Some(helper(State::Idle, Some(rec(Outcome::RolledBack, "no picture on the screen within 90 s")), true));
    assert_eq!(
        m.page().result,
        "0.10.0 didn't start properly (no picture on the screen within 90 s), so OneAuto went back to 0.9.0 by itself. Nothing was lost."
    );
    assert_eq!(m.home_line().as_deref(), Some("0.10.0 failed to start: 0.9.0 runs"));
    m.helper = Some(helper(State::Idle, Some(rec(Outcome::Updated, "")), true));
    assert_eq!(m.page().result, "Updated to 0.10.0.");
    assert_eq!(m.home_line().as_deref(), Some("Updated to 0.10.0"));
    m.helper = Some(helper(State::Idle, Some(rec(Outcome::Updated, "")), false));
    assert_eq!(m.home_line(), None, "once");
    // "Check when online" found one: the line says so, nothing more.
    m.step = Step::Found(offer(true));
    m.auto = true;
    assert_eq!(m.home_line().as_deref(), Some("Update 0.10.0 available"));
    assert_eq!(m.page().auto, "On: only tells you");
}

#[test]
fn notes_are_plain_text_and_bounded() {
    let mut o = offer(true);
    o.notes = (0..24).map(|i| format!("{i:02} {}", "x".repeat(150))).collect();
    let p = model(Step::Found(o), State::Idle).page();
    assert!(p.notes.chars().count() <= 1200, "{}", p.notes.len());
    assert!(p.notes.ends_with('…'));
    // Without the helper (an image from before it, or a crash): the build's own version, and why nothing installs.
    let m = Model { step: Step::Idle, helper: None, auto: false, moving: false };
    assert!(m.page().installed.contains("the update helper isn't running"), "{}", m.page().installed);
}
