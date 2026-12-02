// SPDX-License-Identifier: GPL-3.0-or-later
//! Every socket from outside is read so it cannot spin, per kind: BlueZ hands each RFCOMM link (WPP and HFP) over
//! non-blocking, where SO_RCVTIMEO does nothing (the maintainer's Pi: two cores at 100 %), and an SCO link may come so too.
//! Its own test binary, so no other test's link threads are counted. Linux only (/proc), as tests/bluez.rs.
#![cfg(target_os = "linux")]

mod common;
use common::*;

/// A link thread reading a quiet link once per 100 ms tick uses a few ms of CPU a second; a spinning one, about 1000.
const QUIET_MS: u64 = 150;

#[test]
fn rfcomm_links_never_spin() {
    let r = rig(Setup { devices: &[(A, true, true)], ap: true, ..PLAIN });
    let mut aa = r.connect(AA_PATH);
    assert_eq!(read_frame(&mut aa).0, WPP_VERSION_REQUEST, "the WPP link runs");
    let mut hfp = r.connect(HFP_PATH);
    let _lines = play_ag(&mut hfp, 0);
    r.wait("the HFP link is up", |r| r.w.phone().connected);
    let (wpp, slc) = (cpu_over_a_second("bt-wpp"), cpu_over_a_second("bt-slc"));
    assert!(wpp < QUIET_MS && slc < QUIET_MS, "a quiet second: bt-wpp {wpp} ms, bt-slc {slc} ms of CPU");
}

#[test]
fn sco_links_never_spin() {
    let r = rig(Setup { devices: &[(A, true, true)], calls: true, ..PLAIN });
    let mut hfp = r.connect(HFP_PATH);
    let _lines = play_ag(&mut hfp, 0);
    r.wait("SCO listener", |r| r.sco_opened.load(Relaxed) == 1);
    let (ours, mut sco) = sco_pair();
    r.sco_offers.lock().unwrap().push_back((A.to_string(), ours));
    r.wait("accepted", |r| r.sco_picks.lock().unwrap().len() == 1);
    sco.write_all(&[0x10, 0x00].repeat(24)).unwrap();
    let mut back = [0u8; 255];
    assert_eq!(sco.read(&mut back).unwrap(), 48, "the call's audio runs");
    let ms = cpu_over_a_second("bt-sco");
    assert!(ms < QUIET_MS, "a quiet second of a call: bt-sco {ms} ms of CPU");
}
