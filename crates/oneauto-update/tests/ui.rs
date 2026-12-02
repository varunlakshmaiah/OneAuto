// SPDX-License-Identifier: GPL-3.0-or-later
//! The Software update page's model: what it says and offers in each state, the helper's state over OneAuto's own,
//! the result after a restart (a rollback in plain words), the driving gate, and the Home line.

mod common;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use common::{release, v};
use oneauto_update::download::{CheckError, DlError, Want};
use oneauto_update::format::Kind;
use oneauto_update::helper::{Outcome, Phase, Record, State, Status};
use oneauto_update::slots::Slot;
use oneauto_update::ui::{Button, Model, Offer, Source, Stage, Step};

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
    Model { step, helper: Some(helper(state, None, false)), ..Model::default() }
}

#[test]
fn each_state_says_what_happens_and_offers_one_thing() {
    let p = model(Step::Idle, State::Idle).page();
    assert_eq!(p.installed, "OneAuto 0.9.0\ncar image · build 2026-12-01.abc1234\nRunning from slot A");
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
    assert_eq!(p.status, "The update file is cut short. Nothing changed: OneAuto 0.9.0 keeps running.");
    assert_eq!((p.failed, p.title.as_str(), p.stage), (true, "Update file damaged", Stage::Verify));
    let p = model(Step::Idle, State::Unavailable("p1 has no tryboot.txt".into())).page();
    assert!(p.status.contains("can't be installed on this card") && p.button.is_some(), "a check still says what exists");
    let p = model(Step::Nothing("Updates aren't published yet".into()), State::Idle).page();
    assert_eq!((p.status.as_str(), p.button.unwrap().1.as_str()), ("Updates aren't published yet.", "Check again"));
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
    let m = Model { step: Step::Idle, helper: None, ..Model::default() };
    assert!(m.page().installed.contains("the update helper isn't running"), "{}", m.page().installed);
}

#[test]
fn the_stage_follows_the_step_and_the_helper() {
    let stage = |step, state| {
        let p = model(step, state).page();
        (p.stage, p.failed)
    };
    let dl = Step::Downloading { offer: offer(true), done: 1, total: 2 };
    let installing = |done| State::Installing { target: v("0.10.0"), done, total: 4 };
    for (step, state, want) in [
        (Step::Idle, State::Idle, (Stage::Check, false)),
        (Step::Checking, State::Idle, (Stage::Check, false)),
        (Step::Nothing("OneAuto 0.9.0 is the newest".into()), State::Idle, (Stage::Check, false)),
        (Step::Nothing("no internet connection. No USB drive is mounted".into()), State::Idle, (Stage::Check, true)),
        (Step::Found(offer(true)), State::Idle, (Stage::Download, false)),
        (Step::Found(offer(false)), State::Idle, (Stage::Verify, false)),
        (dl, State::Idle, (Stage::Download, false)),
        (Step::Handed(offer(true)), State::Idle, (Stage::Verify, false)),
        (Step::Handed(offer(true)), installing(0), (Stage::Verify, false)),
        (Step::Handed(offer(true)), installing(1), (Stage::Install, false)),
        (Step::Idle, State::Ready { target: v("0.10.0") }, (Stage::Restart, false)),
        (Step::Idle, State::Trial { target: v("0.10.0") }, (Stage::Restart, false)),
        (Step::Failed(DlError::NoRoom { need: 40 << 20, free: 12 << 20 }.to_string()), State::Idle, (Stage::Download, true)),
        (Step::Idle, State::Failed("not signed by a trusted key".into()), (Stage::Verify, true)),
        (Step::Idle, State::Failed("the inactive root partition is too small".into()), (Stage::Install, true)),
    ] {
        assert_eq!(stage(step.clone(), state.clone()), want, "{step:?} {state:?}");
    }
    assert!(model(Step::Idle, State::Idle).page().title.is_empty());
}

#[test]
fn each_failure_has_a_title_and_one_thing_to_do() {
    let card = |why: String| {
        let p = model(Step::Failed(why), State::Idle).page();
        (p.title, p.hint, p.status)
    };
    let (title, hint, status) = card(DlError::NoRoom { need: 40 << 20, free: 12 << 20 }.to_string());
    assert_eq!(title, "Not enough space");
    assert!(hint.contains("USB stick") && hint.contains("music partition"), "both routes in the hint: {hint}");
    assert!(status.starts_with("Not enough room on the card's data partition: 40 MB needed, 12 MB free.") && status.contains("music partition") && status.contains("USB stick"), "{status}");
    for (why, want) in [
        (DlError::Network("timed out".into()).to_string(), "Download failed"),
        (DlError::Refused("HTTP 500".into()).to_string(), "Download failed"),
        (DlError::Hash.to_string(), "Download damaged"),
        (CheckError::Unreachable("dns".into()).to_string(), "Update server not reachable"),
        (CheckError::BadIndex.to_string(), "Signature check failed"),
        (CheckError::NotPublished("HTTP 404".into()).to_string(), "No update published"),
        (oneauto_update::Error::Signature.to_string(), "Signature check failed"),
        (oneauto_update::Error::Truncated.to_string(), "Update file damaged"),
        ("the update helper isn't taking requests".into(), "Update helper not running"),
        ("something new".into(), "Update stopped"),
    ] {
        let (title, hint, _) = card(why.clone());
        assert_eq!(title, want, "{why}");
        assert!(!hint.is_empty() && !hint.contains('\n'), "{why}");
    }
    let p = model(Step::Nothing("no internet connection. No USB drive is mounted (sticks must be exFAT…)".into()), State::Idle).page();
    assert_eq!((p.title.as_str(), p.button.unwrap().1.as_str()), ("No internet", "Check again"));
    // The drive's reason comes first: it says why the stick's file wasn't offered.
    let p = model(Step::Nothing("no internet connection. Checked 1 drive (KINGSTON): oneauto-0.12.1-dev.oaupd is for the dev image, and this is the car image".into()), State::Idle).page();
    assert_eq!(p.title, "Update for another image");
    assert_eq!(p.status, "No internet connection. Checked 1 drive (KINGSTON): oneauto-0.12.1-dev.oaupd is for the dev image, and this is the car image.");
    let p = model(Step::Nothing("no internet connection. Checked 1 drive (KINGSTON): updates/x.oaupd is in a folder: put the file at the top of the drive".into()), State::Idle).page();
    assert_eq!(p.title, "Update file in a folder");
}

#[test]
fn the_download_shows_its_speed_and_time_left() {
    let mut m = model(Step::Found(offer(true)), State::Idle);
    let t0 = Instant::now();
    let o = offer(true);
    m.progress(t0, &o, 0, 36_741_120);
    assert_eq!(m.page().detail, "0 of 37 MB", "no speed before 2 s");
    m.progress(t0 + Duration::from_millis(100), &o, 100_000, 36_741_120);
    assert_eq!(m.samples.len(), 1, "a sample each half second at most");
    // 2 MB/s for 4 s: 8 MB done, 28.7 MB to go: 15 s.
    for i in 1..=8 {
        m.progress(t0 + Duration::from_millis(500 * i), &o, 1_000_000 * i, 36_741_120);
    }
    let p = m.page();
    assert_eq!((p.detail.as_str(), p.percent, p.stage), ("8 of 37 MB · 2.0 MB/s · 15 s left", Some(21), Stage::Download));
    // A minute on, slower: only the last 10 s count.
    for i in 0..=20 {
        m.progress(t0 + Duration::from_secs(60) + Duration::from_millis(500 * i), &o, 8_000_000 + 100_000 * i, 36_741_120);
    }
    assert_eq!(m.page().detail, "10 of 37 MB · 0.2 MB/s · 3 min left");
    // A new download starts the samples again.
    m.step = Step::Found(offer(true));
    m.progress(t0 + Duration::from_secs(90), &o, 0, 36_741_120);
    assert_eq!(m.samples.len(), 1);
}
