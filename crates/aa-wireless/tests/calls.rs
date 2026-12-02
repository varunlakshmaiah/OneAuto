// SPDX-License-Identifier: GPL-3.0-or-later
//! M5b over the fake BlueZ (docs/design/bluetooth-calls-and-music.md sections 3, 4 and 6): call state and commands on the HFP link, the
//! SCO listener opened lazily, SCO accepted only from the trusted phone whose HFP link is up, and the codec choice.
//! Linux only, as tests/bluez.rs.
#![cfg(target_os = "linux")]

mod common;
use common::*;

const CALLS: Setup = Setup { devices: &[(A, true, true)], calls: true, ..PLAIN };

fn listening(r: &Rig) {
    r.wait("SCO listener", |r| r.sco_opened.load(Relaxed) == 1);
}

#[test]
fn call_state_and_commands_over_the_hfp_link() {
    let r = rig(CALLS);
    assert!(!r.w.phone().connected);
    r.w.call(Command::Answer); // no HFP link: nothing to send it to, and no panic
    let mut phone = r.connect(HFP_PATH);
    let mut lines = play_ag(&mut phone, 0);
    r.wait("connected", |r| r.w.phone().connected);
    phone.write_all(b"\r\n+CIEV: 2,1\r\n\r\nRING\r\n\r\n+CLIP: \"5551234\",129\r\n").unwrap();
    r.wait("ringing", |r| {
        let c = r.w.phone().call;
        c.setup == CallSetup::Incoming && c.number.as_deref() == Some("5551234")
    });
    r.w.call(Command::Answer);
    assert_eq!(next_command(&mut lines), "ATA");
    phone.write_all(b"\r\nOK\r\n\r\n+CIEV: 1,1\r\n\r\n+CIEV: 2,0\r\n").unwrap();
    r.wait("in a call", |r| r.w.phone().call.active);
    r.w.call(Command::HangUp);
    assert_eq!(next_command(&mut lines), "AT+CHUP");
    drop(lines);
    drop(phone);
    r.wait("disconnected", |r| r.w.phone() == PhoneState::default());
    assert!(!logs().iter().any(|l| l.contains("5551234")), "no phone number in the log");
}

/// Bug audit H2, the maintainer's car: the phone and the tablet both on hands-free, the tablet's link the newer. A call on
/// the phone is the Phone screen's; Answer and Hang up go to the phone; its SCO is accepted; the tablet's link going
/// leaves the call alone; and the tablet's own call is the tablet's.
#[test]
fn a_call_belongs_to_the_device_that_has_it() {
    let r = rig(Setup { devices: &[(A, true, true), (B, true, true)], calls: true, ..PLAIN });
    let mut phone = r.connect_as(&r.fake, HFP_PATH, A);
    let mut phone_lines = play_ag(&mut phone, 0);
    r.wait("the phone on hands-free", |r| r.w.phone().connected);
    let mut tablet = r.connect_as(&r.fake, HFP_PATH, B);
    let tablet_lines = play_ag(&mut tablet, 0); // its SLC is up once it has answered the commands after it
    listening(&r);
    phone.write_all(b"\r\n+CIEV: 2,1\r\n\r\nRING\r\n").unwrap();
    r.wait("ringing", |r| r.w.phone().call.setup == CallSetup::Incoming);
    r.w.call(Command::Answer);
    assert_eq!(next_command(&mut phone_lines), "ATA", "Answer goes to the ringing phone");
    phone.write_all(b"\r\nOK\r\n\r\n+CIEV: 1,1\r\n\r\n+CIEV: 2,0\r\n").unwrap();
    r.wait("in a call", |r| r.w.phone().call.active);
    let (ours, sco) = sco_pair();
    r.sco_offers.lock().unwrap().push_back((A.to_string(), ours));
    r.wait("its SCO answered", |r| r.sco_picks.lock().unwrap().len() == 1);
    assert_eq!(r.sco_picks.lock().unwrap()[0], (A.to_string(), Some(1)), "the phone's call audio plays in the car");
    r.wait("in the car", |r| r.w.phone().audio);
    drop((tablet_lines, tablet));
    sleep(Duration::from_millis(300));
    assert!(r.w.phone().call.active && r.w.phone().audio, "the tablet's link going leaves the phone's call");
    r.w.call(Command::HangUp);
    assert_eq!(next_command(&mut phone_lines), "AT+CHUP");
    phone.write_all(b"\r\nOK\r\n\r\n+CIEV: 1,0\r\n").unwrap();
    drop(sco);
    r.wait("the call over", |r| r.w.phone().call.idle() && !r.w.phone().audio);
    // The tablet again, and a call on it: the tablet's.
    let mut tablet = r.connect_as(&r.fake, HFP_PATH, B);
    let mut tablet_lines = play_ag(&mut tablet, 0);
    tablet.write_all(b"\r\n+CIEV: 2,1\r\n\r\nRING\r\n").unwrap();
    r.wait("the tablet rings", |r| r.w.phone().call.setup == CallSetup::Incoming);
    r.w.call(Command::Answer);
    assert_eq!(next_command(&mut tablet_lines), "ATA", "Answer goes to the ringing tablet");
}

/// The maintainer's O-6: the recents were empty on the Pi, the phone keeping its history to itself. Calls through the car go
/// into its own log, listed when the phone shares nothing (and said so), kept across restarts; Forget takes them.
#[test]
fn calls_through_the_car_are_listed_when_the_phone_shares_none() {
    use aa_wireless::hfp::{DIALLED, MISSED, Recent};
    let r = rig(CALLS);
    let mut phone = r.connect(HFP_PATH);
    let mut lines = play_ag(&mut phone, 0);
    r.wait("connected", |r| r.w.phone().connected);
    phone.write_all(b"\r\n+CIEV: 2,1\r\n\r\nRING\r\n\r\n+CLIP: \"5551234\",129,,,\"Alice\"\r\n").unwrap();
    r.wait("ringing", |r| r.w.phone().call.setup == CallSetup::Incoming);
    phone.write_all(b"\r\n+CIEV: 2,0\r\n").unwrap();
    let alice = Recent { number: "5551234".into(), name: Some("Alice".into()) };
    r.wait("a missed call listed", |r| r.w.phone().recents[MISSED] == std::slice::from_ref(&alice));
    r.w.call(Command::Dial("5550002".into()));
    assert_eq!(next_command(&mut lines), "ATD5550002;");
    phone.write_all(b"\r\nOK\r\n\r\n+CIEV: 2,2\r\n\r\n+CIEV: 2,3\r\n\r\n+CIEV: 1,1\r\n\r\n+CIEV: 2,0\r\n\r\n+CIEV: 1,0\r\n").unwrap();
    let dialled = Recent { number: "5550002".into(), name: None };
    r.wait("a dialled call listed", |r| r.w.phone().recents[DIALLED] == std::slice::from_ref(&dialled));
    // The phone refuses its own lists (access not granted at pairing): said so, the car's calls still listed.
    r.w.call(Command::FetchRecents);
    assert_eq!(next_command(&mut lines), "AT+CPBS=?");
    phone.write_all(b"\r\n+CPBS: (\"ME\",\"SM\",\"DC\",\"RC\",\"MC\")\r\n\r\nOK\r\n").unwrap();
    for store in ["MC", "RC", "DC"] {
        assert_eq!(next_command(&mut lines), format!("AT+CPBS=\"{store}\""));
        phone.write_all(b"\r\nOK\r\n").unwrap();
        assert_eq!(next_command(&mut lines), "AT+CPBR=?");
        phone.write_all(b"\r\n+CPBR: (1-9),30,30\r\n\r\nOK\r\n").unwrap();
        assert_eq!(next_command(&mut lines), "AT+CPBR=1,9");
        phone.write_all(b"\r\n+CME ERROR: 0\r\n").unwrap();
    }
    r.wait("not shared", |r| r.w.phone().history == History::NotShared);
    assert_eq!(r.w.phone().recents[MISSED], std::slice::from_ref(&alice));
    drop((lines, phone));
    // On the data partition, and the next link of the same phone lists them.
    let log = r.dir.join("call-log");
    assert!(std::fs::read_to_string(&log).unwrap().contains("5551234"));
    let mut phone = r.connect(HFP_PATH);
    let _lines = play_ag(&mut phone, 0);
    r.wait("listed again", |r| r.w.phone().recents[DIALLED] == std::slice::from_ref(&dialled));
    r.w.forget(A);
    r.wait("forgotten with the phone", |_| !std::fs::read_to_string(&log).unwrap().contains("5551234"));
    assert!(!logs().iter().any(|l| l.contains("5551234") || l.contains("5550002")), "no phone number in the log");
}

/// Tier 2: one socket at the first HFP link, never before; one for the process.
#[test]
fn sco_listener_opens_at_the_first_slc_only() {
    let r = rig(CALLS);
    sleep(Duration::from_millis(300));
    assert_eq!(r.sco_opened.load(Relaxed), 0, "nothing before an HFP link");
    let mut phone = r.connect(HFP_PATH);
    let lines = play_ag(&mut phone, 0);
    listening(&r);
    drop((lines, phone));
    r.wait("disconnected", |r| !r.w.phone().connected);
    let mut phone = r.connect(HFP_PATH);
    let _lines = play_ag(&mut phone, 0);
    r.wait("connected again", |r| r.w.phone().connected);
    sleep(Duration::from_millis(200));
    assert_eq!(r.sco_opened.load(Relaxed), 1, "one listener for the process");
}

#[test]
fn no_sco_listener_without_call_audio() {
    let r = rig(Setup { devices: &[(A, true, true)], ..PLAIN });
    let mut phone = r.connect(HFP_PATH);
    let _lines = play_ag(&mut phone, 0);
    r.wait("connected", |r| r.w.phone().connected);
    sleep(Duration::from_millis(300));
    assert_eq!(r.sco_opened.load(Relaxed), 0);
}

#[test]
fn sco_from_the_hfp_phone_plays_in_the_car() {
    let r = rig(CALLS);
    let mut phone = r.connect(HFP_PATH);
    let _lines = play_ag(&mut phone, 0);
    listening(&r);
    let (ours, mut sco) = sco_pair();
    r.sco_offers.lock().unwrap().push_back((A.to_string(), ours));
    r.wait("accepted", |r| r.sco_picks.lock().unwrap().len() == 1);
    assert_eq!(r.sco_picks.lock().unwrap()[0], (A.to_string(), Some(1)), "CVSD");
    sco.write_all(&[0x10, 0x00].repeat(24)).unwrap();
    let mut back = [0u8; 255];
    assert_eq!(sco.read(&mut back).unwrap(), 48, "one packet back, the size of the one read");
    r.wait("in the car", |r| r.w.phone().audio);
    r.wait("played at 16 kHz", |r| r.audio.played.lock().unwrap().len() == 48);
    r.w.mute(true);
    r.wait("muted", |r| r.w.phone().muted);
    drop(sco);
    r.wait("audio over", |r| !r.w.phone().audio);
    assert_eq!(*r.audio.log.lock().unwrap(), ["start", "stop"]);
    r.wait("closing line", |_| logs().iter().any(|l| l.contains("call audio: sco closed, 1 packets in, 1 out")));
}

/// RB6: a paired phone that isn't trusted, and a phone with no HFP link, are refused before their link is accepted.
#[test]
fn sco_refused_without_a_trusted_hfp_link() {
    let r = rig(Setup { devices: &[(A, true, false)], calls: true, ..PLAIN });
    let mut phone = r.connect(HFP_PATH);
    let _lines = play_ag(&mut phone, 0);
    listening(&r);
    let mut keep = Vec::new();
    for who in [A, B] {
        let (ours, theirs) = sco_pair();
        keep.push(theirs);
        r.sco_offers.lock().unwrap().push_back((who.to_string(), ours));
    }
    r.wait("both answered", |r| r.sco_picks.lock().unwrap().len() == 2);
    assert_eq!(*r.sco_picks.lock().unwrap(), [(A.to_string(), None), (B.to_string(), None)]);
    assert!(!r.w.phone().audio);
}

/// RB5: mSBC is offered only with the opt-in file and libsbc, in SDP and in AT+BRSF alike.
#[test]
fn msbc_only_with_the_flag_and_libsbc() {
    let r = rig(CALLS);
    let (_, o) = profile(&r, HFP_HF_UUID);
    assert_eq!(opt::<u16>(&o, "Features"), 0x14);
    let mut phone = r.connect(HFP_PATH);
    let mut cmd = [0u8; 11];
    phone.read_exact(&mut cmd).unwrap();
    assert_eq!(&cmd, b"AT+BRSF=52\r");
    let r = rig(Setup { msbc: true, ..CALLS });
    let lib = aa_wireless::sco::LibSbc::new().is_some();
    let (_, o) = profile(&r, HFP_HF_UUID);
    assert_eq!(opt::<u16>(&o, "Features"), if lib { 0x34 } else { 0x14 }, "libsbc here: {lib}");
    let mut phone = r.connect(HFP_PATH);
    let want: &[u8] = if lib { b"AT+BRSF=180\r" } else { b"AT+BRSF=52\r" };
    let mut cmd = vec![0u8; want.len()];
    phone.read_exact(&mut cmd).unwrap();
    assert_eq!(cmd, want);
}

#[test]
fn msbc_link_accepted_with_the_codec_the_phone_selected() {
    if aa_wireless::sco::LibSbc::new().is_none() {
        eprintln!("libsbc.so.1 not here: skipped");
        return;
    }
    let r = rig(Setup { msbc: true, ..CALLS });
    let mut phone = r.connect(HFP_PATH);
    let mut lines = play_ag(&mut phone, 1 << 9); // the AG negotiates codecs
    phone.write_all(b"\r\n+BCS: 2\r\n").unwrap();
    assert_eq!(next_command(&mut lines), "AT+BCS=2");
    phone.write_all(b"\r\nOK\r\n").unwrap();
    r.wait("mSBC selected", |r| r.w.phone().codec == 2);
    let (ours, _sco) = sco_pair();
    r.sco_offers.lock().unwrap().push_back((A.to_string(), ours));
    r.wait("accepted", |r| r.sco_picks.lock().unwrap().len() == 1);
    assert_eq!(r.sco_picks.lock().unwrap()[0], (A.to_string(), Some(2)));
}

/// RB11: a wired session with no HFP link keeps paging, so the phone's calls can reach the car.
#[test]
fn pages_during_a_session_until_an_slc_is_up() {
    let r = rig(Setup { devices: &[(A, true, true)], ..PLAIN });
    r.session.store(true, Relaxed);
    r.wait("paged during a session", |r| !r.pages().is_empty());
    let mut hfp = r.connect(HFP_PATH);
    answer_ok(&mut hfp, 7); // the SLC and the three commands after it
    r.wait("SLC", |r| r.w.phone().connected);
    let n = r.pages().len();
    r.at(100.0);
    sleep(Duration::from_millis(500));
    assert_eq!(r.pages().len(), n, "a session with an HFP link: no pages");
}

/// Bug audit H3: during a session (here the cable's) a tablet's hands-free link, a device without Android Auto, doesn't
/// stop the pages that bring the phone its own; the phone's link does. The tablet, on Bluetooth already, isn't paged.
#[test]
fn a_tablet_on_hands_free_leaves_the_phone_paged_during_a_session() {
    let r = rig(Setup { devices: &[(A, true, true), (B, true, true)], no_aa: &[B], ..PLAIN });
    r.device(B).get_mut().connected = true;
    let mut tablet = r.connect_as(&r.fake, HFP_PATH, B);
    let _tablet = play_ag(&mut tablet, 0);
    r.wired.store(true, Relaxed);
    r.session.store(true, Relaxed);
    sleep(Duration::from_millis(300));
    let (a, b) = (format!("page {A}"), format!("page {B}"));
    let (pages, tablet_pages) = (r.count(&a), r.count(&b));
    for s in 1..=5 {
        r.at(2.0 * s as f64);
        sleep(Duration::from_millis(50));
    }
    r.wait("the phone paged", |r| r.count(&a) > pages);
    assert_eq!(r.count(&b), tablet_pages, "the tablet is on Bluetooth: not paged");
    let mut phone = r.connect_as(&r.fake, HFP_PATH, A);
    let _phone = play_ag(&mut phone, 0);
    r.device(A).get_mut().connected = true;
    sleep(Duration::from_millis(300));
    let pages = r.count("page");
    for s in 6..=40 {
        r.at(2.0 * s as f64);
        sleep(Duration::from_millis(20));
    }
    sleep(Duration::from_millis(300));
    assert_eq!(r.count("page"), pages, "the phone's own link is up: no more pages");
}

/// w1-calls: a fresh page (wireless Android Auto's disconnect of a phone on Bluetooth with no AA link) and Connect's
/// disconnect never cut a call; the fresh page comes once the call is over.
#[test]
fn no_disconnect_during_a_call() {
    let r = rig(Setup { devices: &[(A, true, true)], ap: true, calls: true, ..PLAIN });
    r.wait("listening", |r| !r.listened.lock().unwrap().is_empty());
    let mut phone = r.connect(HFP_PATH);
    let _lines = play_ag(&mut phone, 0);
    r.wait("connected", |r| r.w.phone().connected);
    r.device(A).get_mut().connected = true; // on Bluetooth with no AA link: a fresh page would be due
    phone.write_all(b"\r\n+CIEV: 2,1\r\n").unwrap();
    r.wait("ringing", |r| r.w.phone().call.setup == CallSetup::Incoming);
    let calls = r.calls().len();
    let cut = |r: &Rig| r.calls()[calls..].iter().any(|c| c.starts_with("disconnect"));
    for s in 1..=10 {
        r.at(2.0 * s as f64);
        sleep(Duration::from_millis(20));
    }
    phone.write_all(b"\r\n+CIEV: 1,1\r\n\r\n+CIEV: 2,0\r\n").unwrap();
    r.wait("in a call", |r| r.w.phone().call.active);
    for s in 11..=40 {
        r.at(2.0 * s as f64);
        sleep(Duration::from_millis(20));
    }
    r.w.connect_now(A);
    r.wait("Connect paged it", |r| r.calls()[calls..].iter().any(|c| c.starts_with("page")));
    sleep(Duration::from_millis(300));
    assert!(!cut(&r), "nothing cut the call: {:?}", &r.calls()[calls..]);
    phone.write_all(b"\r\n+CIEV: 1,0\r\n").unwrap();
    r.wait("the call is over", |r| r.w.phone().call.idle());
    r.at(200.0);
    sleep(Duration::from_millis(300));
    r.at(210.0);
    r.wait("a fresh page after the call", cut);
}

/// w1-calls: To phone: the car releases the call's SCO link (HFP's audio transfer to the phone), the call goes on, and
/// a later SCO link from the phone (moved back on the handset) plays in the car again.
#[test]
fn audio_moves_to_the_phone_and_back() {
    let r = rig(CALLS);
    let mut phone = r.connect(HFP_PATH);
    let _lines = play_ag(&mut phone, 0);
    listening(&r);
    phone.write_all(b"\r\n+CIEV: 1,1\r\n").unwrap();
    r.wait("in a call", |r| r.w.phone().call.active);
    r.w.audio_to_phone(); // no audio in the car yet: nothing to move
    let (ours, mut sco) = sco_pair();
    r.sco_offers.lock().unwrap().push_back((A.to_string(), ours));
    sco.write_all(&[0x10, 0x00].repeat(24)).unwrap();
    let mut back = [0u8; 255];
    assert_eq!(sco.read(&mut back).unwrap(), 48);
    r.wait("in the car", |r| r.w.phone().audio);
    r.w.audio_to_phone();
    assert_eq!(sco.read(&mut back).unwrap(), 0, "the car closed its end");
    r.wait("on the phone", |r| !r.w.phone().audio && r.w.phone().call.active);
    let (ours, mut sco) = sco_pair();
    r.sco_offers.lock().unwrap().push_back((A.to_string(), ours));
    sco.write_all(&[0x10, 0x00].repeat(24)).unwrap();
    assert_eq!(sco.read(&mut back).unwrap(), 48, "moved back on the handset: in the car again");
    r.wait("in the car again", |r| r.w.phone().audio);
}

/// Sub-feature 6: wideband where it works, narrowband where it doesn't. The phone selects mSBC, the controller can't
/// set up its transparent link: OneAuto offers CVSD only from then (`AT+BAC=1`), the phone selects it, and the next
/// audio link is accepted as CVSD.
#[test]
fn msbc_falls_back_to_cvsd_when_its_link_fails() {
    if aa_wireless::sco::LibSbc::new().is_none() {
        eprintln!("libsbc.so.1 not here: skipped");
        return;
    }
    let r = rig(Setup { msbc: true, ..CALLS });
    let mut phone = r.connect(HFP_PATH);
    let mut lines = play_ag(&mut phone, 1 << 9);
    phone.write_all(b"\r\n+BCS: 2\r\n").unwrap();
    assert_eq!(next_command(&mut lines), "AT+BCS=2");
    phone.write_all(b"\r\nOK\r\n").unwrap();
    r.wait("mSBC selected", |r| r.w.phone().codec == 2);
    r.sco_no_msbc.store(true, Relaxed);
    let (ours, _sco) = sco_pair();
    r.sco_offers.lock().unwrap().push_back((A.to_string(), ours));
    assert_eq!(next_command(&mut lines), "AT+BAC=1", "CVSD only from now");
    phone.write_all(b"\r\nOK\r\n\r\n+BCS: 1\r\n").unwrap();
    assert_eq!(next_command(&mut lines), "AT+BCS=1");
    phone.write_all(b"\r\nOK\r\n").unwrap();
    r.wait("CVSD selected", |r| r.w.phone().codec == 1);
    let (ours, _sco) = sco_pair();
    r.sco_offers.lock().unwrap().push_back((A.to_string(), ours));
    r.wait("accepted", |r| r.sco_picks.lock().unwrap().len() == 2);
    assert_eq!(r.sco_picks.lock().unwrap()[1], (A.to_string(), Some(1)));
    assert!(logs().iter().any(|l| l.contains("mSBC SCO setup from") && l.contains("CVSD from now on")));
}
