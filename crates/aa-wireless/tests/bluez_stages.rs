// SPDX-License-Identifier: GPL-3.0-or-later
//! R128's stage lines, in a process of its own so no other test's lines can satisfy it.
#![cfg(target_os = "linux")]

mod common;
use common::*;

#[test]
fn stage_lines_logged() {
    let r = rig(Setup { devices: &[(A, true, true)], ap: true, ..PLAIN });
    r.wait("paged", |r| !r.pages().is_empty());
    let mut hfp = r.connect(HFP_PATH);
    answer_ok(&mut hfp, 4); // BRSF, CIND=?, CIND?, CMER
    r.wait("listening", |r| !r.listened.lock().unwrap().is_empty());
    let mut phone = r.connect(AA_PATH);
    play_phone(&r, &mut phone);
    let end = Instant::now() + Duration::from_secs(5);
    for stage in ["hci0", "paged", "SLC", "RFCOMM", "start-request", "info-response", "joined"] {
        let found = |l: &String| l.strip_prefix(&format!("wireless: {stage} ")).is_some_and(|t| t.ends_with('s'));
        while !logs().iter().any(found) {
            assert!(Instant::now() < end, "no `wireless: {stage} <uptime>s` line (R128)");
            sleep(Duration::from_millis(20));
        }
    }
}
