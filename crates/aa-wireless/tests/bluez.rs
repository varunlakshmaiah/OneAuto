// SPDX-License-Identifier: GPL-3.0-or-later
//! BlueZ over D-Bus (docs/protocol/wireless.md section 2, R115, R125, R131) against a fake `org.bluez`
//! on a private dbus-daemon. Linux only: ci.sh's Docker image has dbus-daemon.
#![cfg(target_os = "linux")]

mod common;
use common::*;

#[test]
fn registers_aa_profile_uuid_channel_8() {
    let r = rig(PLAIN);
    let (path, o) = profile(&r, "4de17a00-52cb-11e6-bdf4-0800200c9a66");
    assert_eq!(path, AA_PATH);
    assert_eq!(opt::<String>(&o, "Role"), "server");
    assert_eq!(opt::<u16>(&o, "Channel"), 8);
    assert_eq!(opt::<String>(&o, "Name"), "Android Auto Wireless");
}

#[test]
fn registers_hfp_hf_client_version_0108() {
    let r = rig(PLAIN);
    let (path, o) = profile(&r, "0000111e-0000-1000-8000-00805f9b34fb");
    assert_eq!(path, HFP_PATH);
    assert_eq!(opt::<String>(&o, "Role"), "client");
    assert_eq!(opt::<u16>(&o, "Version"), 0x0108);
    assert_eq!(opt::<u16>(&o, "Features"), 0x14, "SDP SupportedFeatures: CLI and remote volume, as AT+BRSF (RB3)");
}

#[test]
fn profiles_require_authentication() {
    let r = rig(PLAIN);
    for uuid in [AA_UUID, HFP_HF_UUID] {
        let (_, o) = profile(&r, uuid);
        assert!(opt::<bool>(&o, "RequireAuthentication"), "{uuid}");
        assert!(!opt::<bool>(&o, "RequireAuthorization"), "{uuid}");
    }
}

#[test]
fn agent_display_yes_no_and_default() {
    let r = rig(PLAIN);
    let rec = r.rec.lock().unwrap();
    assert_eq!(rec.agent, Some((AGENT_PATH.to_string(), "DisplayYesNo".to_string())));
    assert_eq!(rec.default_agent.as_deref(), Some(AGENT_PATH));
}

#[test]
fn agent_rejects_outside_window() {
    let r = rig(PLAIN);
    assert!(rejected(r.confirm_request(123456).join().unwrap()));
    let dev = OwnedObjectPath::try_from(dev_path(A)).unwrap();
    assert!(rejected(r.call(AGENT_PATH, "org.bluez.Agent1", "RequestAuthorization", &(dev.clone(),))));
    assert!(rejected(r.call(AGENT_PATH, "org.bluez.Agent1", "AuthorizeService", &(dev, AA_UUID))));
    assert_eq!(r.status.get(), WirelessState::Ready);
}

fn shown(address: &str, code: u32) -> Confirmation {
    Confirmation { device: dev_path(address), code }
}

/// The request on screen, once it is there.
fn showing(r: &Rig, c: &Confirmation) {
    r.wait("code shown", |r| matches!(r.status.get(), WirelessState::Pairing { request: Some(ref q), .. } if q == c));
}

#[test]
fn confirmation_waits_for_user() {
    let r = rig(PLAIN);
    r.w.pair_window();
    r.wait("window open", |r| r.adapter().1);
    let call = r.confirm_request(4821);
    showing(&r, &shown(A, 4821));
    assert_eq!(shown(A, 4821).address(), A, "the UI can name the phone asking (M7)");
    sleep(Duration::from_millis(300));
    assert!(!call.is_finished(), "RequestConfirmation answered before the user did");
    r.w.confirm(&shown(A, 4821), true);
    assert!(call.join().unwrap().is_ok());
    r.wait("code cleared", |r| matches!(r.status.get(), WirelessState::Pairing { request: None, .. }));
    let call = r.confirm_request(111111);
    showing(&r, &shown(A, 111111));
    r.w.confirm(&shown(A, 111111), false);
    assert!(rejected(call.join().unwrap()));
}

/// I1: a yes counts only for the request the user saw; a second request can't take over the first.
#[test]
fn confirmation_bound_to_the_request_shown() {
    let r = rig(PLAIN);
    r.w.pair_window();
    r.wait("window open", |r| r.adapter().1);
    let first = r.confirm_request(4821);
    showing(&r, &shown(A, 4821));
    assert!(rejected(r.confirm_request_from(B, 999999).join().unwrap()), "one pending request at a time");
    showing(&r, &shown(A, 4821));
    r.w.confirm(&shown(B, 4821), true);
    assert!(rejected(first.join().unwrap()), "a yes for another device rejects the pending one");
    let second = r.confirm_request(5555);
    showing(&r, &shown(A, 5555));
    r.w.confirm(&shown(A, 4821), true);
    assert!(rejected(second.join().unwrap()), "a stale code rejects the pending one");
    let third = r.confirm_request(6666);
    showing(&r, &shown(A, 6666));
    r.w.confirm(&shown(A, 6666), true);
    assert!(third.join().unwrap().is_ok());
}

/// I4: inside the window too, only numeric comparison: Just Works, PINs and passkeys are rejected.
#[test]
fn agent_rejects_just_works_pin_passkey_in_window() {
    let r = rig(PLAIN);
    r.w.pair_window();
    r.wait("window open", |r| r.adapter().1);
    let dev = OwnedObjectPath::try_from(dev_path(A)).unwrap();
    for method in ["RequestAuthorization", "RequestPinCode", "RequestPasskey"] {
        assert!(rejected(r.call(AGENT_PATH, "org.bluez.Agent1", method, &(dev.clone(),))), "{method}");
    }
    assert!(rejected(r.call(AGENT_PATH, "org.bluez.Agent1", "DisplayPasskey", &(dev.clone(), 123456u32, 0u16))));
    assert!(rejected(r.call(AGENT_PATH, "org.bluez.Agent1", "DisplayPinCode", &(dev, "0000"))));
    assert!(r.adapter().1, "the window stays open");
}

#[test]
fn window_closes_after_120s() {
    let r = rig(PLAIN);
    r.w.pair_window();
    r.wait("window open", |r| r.adapter() == (true, true, true));
    r.wait("countdown", |r| r.status.get() == WirelessState::Pairing { secs_left: 120, request: None });
    let call = r.confirm_request(4821);
    showing(&r, &shown(A, 4821));
    r.at(119.0);
    r.wait("1 s left", |r| r.status.get() == WirelessState::Pairing { secs_left: 1, request: Some(shown(A, 4821)) });
    assert_eq!(r.adapter(), (true, true, true));
    r.at(120.0);
    r.wait("window closed", |r| r.adapter() == (true, false, false));
    assert!(rejected(call.join().unwrap()), "the pending confirmation ends with the window");
    r.wait("ready", |r| r.status.get() == WirelessState::Ready);
}

/// The maintainer's Pi: a pairing started by mistake held the panel for 120 s. Cancel closes the window at once, a pending
/// code included; closing it when it is not open does nothing.
#[test]
fn window_closes_on_cancel() {
    let r = rig(PLAIN);
    r.w.close_pair_window();
    sleep(Duration::from_millis(300));
    assert_eq!((r.adapter(), r.status.get()), ((true, false, false), WirelessState::Ready), "nothing to close");
    r.w.pair_window();
    r.wait("window open", |r| r.adapter() == (true, true, true));
    let call = r.confirm_request(4821);
    showing(&r, &shown(A, 4821));
    r.w.close_pair_window();
    r.wait("window closed", |r| r.adapter() == (true, false, false));
    assert!(rejected(call.join().unwrap()), "the pending confirmation ends with the window");
    r.wait("ready", |r| r.status.get() == WirelessState::Ready);
}

/// The maintainer: several phones, and a choice among the paired ones. Both bonded phones are listed, newest first, with
/// their names and which is connected; Connect next puts one first in the paging order and pages it at once; Forget
/// removes its bond (BlueZ's RemoveDevice) and its place in the order.
#[test]
fn paired_phones_listed_switched_and_forgotten() {
    let r = rig(Setup { devices: &[(A, true, true), (B, true, true), ("CC:CC:CC:CC:CC:03", false, false)], recent: "AA:AA:AA:AA:AA:01\n", ..PLAIN });
    r.device(A).get_mut().connected = true;
    r.wait("listed", |r| r.w.phones().len() == 2);
    let listed = |r: &Rig| r.w.phones().iter().map(|p| (p.address.clone(), p.name.clone(), p.connected)).collect::<Vec<_>>();
    assert_eq!(listed(&r), [(A.to_string(), "Phone 01".to_string(), true), (B.to_string(), "Phone 02".to_string(), false)], "bonded only, newest first");
    r.wait("the first pages", |r| r.pages().iter().any(|(a, _)| a == B));
    let before = r.pages().iter().filter(|(a, _)| a == B).count();
    r.w.connect_now(B);
    r.wait("paged at once", |r| r.pages().iter().filter(|(a, _)| a == B).count() > before);
    r.wait("first in the order", |r| std::fs::read_to_string(r.dir.join("phones")).unwrap() == format!("{B}\n{A}\n"));
    r.wait("listed first", |r| r.w.phones().first().is_some_and(|p| p.address == B));
    r.w.forget(A);
    r.wait("forgotten", |r| listed(r).len() == 1 && listed(r)[0].0 == B);
    r.wait("out of the order", |r| std::fs::read_to_string(r.dir.join("phones")).unwrap() == format!("{B}\n"));
    assert!(r.fake.object_server().interface::<_, Device>(dev_path(A)).is_err(), "BlueZ removed its bond");
}

/// The maintainer (round 2): Connect, the phone the user chose, now. On Bluetooth without an Android Auto link it gets a
/// fresh page (disconnect, page); the list shows the progress (Bluetooth, then Android Auto when its link comes, which
/// marks it as the phone running Android Auto), and the reason when nothing comes within 20 s.
#[test]
fn connect_now_pages_and_reports_progress_or_why() {
    let r = rig(Setup { devices: &[(A, true, true), (B, true, true)], ap: true, ..PLAIN });
    r.wait("listening", |r| !r.listened.lock().unwrap().is_empty());
    r.device(B).get_mut().connected = true;
    r.wait("listed", |r| r.w.phones().len() == 2);
    let progress = |r: &Rig, a: &str| r.w.phones().iter().find(|p| p.address == a).map(|p| (p.progress.clone(), p.aa)).unwrap();
    let calls = r.calls().len();
    r.w.connect_now(B);
    r.wait("a fresh page", |r| {
        let c = r.calls();
        c[calls..].contains(&format!("disconnect {B}")) && c[calls..].contains(&format!("page {B}"))
    });
    r.wait("progress", |r| progress(r, B).0.contains("Bluetooth"));
    r.wait("first in the order", |r| std::fs::read_to_string(r.dir.join("phones")).unwrap().starts_with(B));
    let mut phone = r.connect_as(&r.fake, AA_PATH, B);
    assert_eq!(read_frame(&mut phone).0, WPP_VERSION_REQUEST);
    r.wait("its Android Auto link", |r| progress(r, B) == ("Connecting: Android Auto".to_string(), true));
    assert!(!progress(&r, A).1, "the other phone runs nothing");
    drop(phone);
    r.wait("the link gone", |r| !progress(r, B).1);
    r.at(25.0);
    r.wait("why", |r| progress(r, B).0.starts_with("Couldn't connect"));
}

/// Connect while a session runs (the cable's, or another phone's): nothing is paged, and the list says why.
#[test]
fn connect_now_during_a_session_says_why() {
    let r = rig(Setup { devices: &[(A, true, true)], ..PLAIN });
    r.session.store(true, Relaxed);
    r.wait("listed", |r| r.w.phones().len() == 1);
    // The paging thread's first look pages A for its hands-free link (RB11) just after listing it; the clock stays
    // at 0, so no other look comes. Counted from after that page, not from a moment that may fall between the two.
    r.wait("the hands-free page", |r| r.pages().len() == 1);
    r.w.connect_now(A);
    r.wait("why", |r| r.w.phones()[0].progress.starts_with("Couldn't connect"));
    assert_eq!(r.pages().len(), 1, "Connect pages nothing while a session runs");
}

/// Pairing a second phone keeps the first one's bond and trust, second in the paging order.
#[test]
fn pairing_a_second_phone_keeps_the_first() {
    let r = rig(Setup { devices: &[(A, true, true), (B, false, false)], recent: "AA:AA:AA:AA:AA:01\n", ..PLAIN });
    r.w.pair_window();
    r.wait("window open", |r| r.adapter().1);
    let call = r.confirm_request_from(B, 4821);
    showing(&r, &shown(B, 4821));
    r.w.confirm(&shown(B, 4821), true);
    assert!(call.join().unwrap().is_ok());
    r.device(B).get_mut().paired = true;
    r.wait("trusted", |r| r.device(B).get().trusted);
    r.wait("newest first", |r| std::fs::read_to_string(r.dir.join("phones")).unwrap() == format!("{B}\n{A}\n"));
    let a = r.device(A);
    assert!(a.get().paired && a.get().trusted, "the first phone's bond is kept");
    r.wait("both listed", |r| r.w.phones().len() == 2);
}

#[test]
fn paired_device_set_trusted() {
    // B is a leftover: paired but never trusted (a power cut before the Trusted call, say).
    let r = rig(Setup { devices: &[(A, false, false), (B, true, false)], ..PLAIN });
    r.w.pair_window();
    r.wait("window open", |r| r.adapter().1);
    sleep(Duration::from_millis(300));
    assert!(r.adapter().1 && !r.device(B).get().trusted, "only the confirmed phone is trusted (M6)");
    let call = r.confirm_request(4821);
    showing(&r, &shown(A, 4821));
    r.w.confirm(&shown(A, 4821), true);
    assert!(call.join().unwrap().is_ok());
    r.device(A).get_mut().paired = true;
    r.wait("trusted", |r| r.device(A).get().trusted);
    r.wait("newest in the paging order", |r| std::fs::read_to_string(r.dir.join("phones")).unwrap() == format!("{A}\n"));
    r.wait("window closed on pairing", |r| r.adapter() == (true, false, false));
    assert!(!r.device(B).get().trusted);
}

/// I3: outside the window the adapter itself is neither pairable nor discoverable, whatever BlueZ restored.
#[test]
fn adapter_closed_at_start() {
    let r = rig(Setup { open: true, ..PLAIN });
    r.wait("closed after registering", |r| r.adapter() == (true, false, false));
}

/// I2: a bluetoothd restart drops every registration; OneAuto registers again and closes the adapter.
#[test]
fn reregisters_after_bluetoothd_restart() {
    let mut r = rig(PLAIN);
    r.restart_bluez();
    r.wait("registered again", |r| {
        let rec = r.rec.lock().unwrap();
        rec.profiles.len() == 2 && rec.default_agent.is_some()
    });
    r.wait("ready", |r| r.status.get() == WirelessState::Ready);
    r.wait("closed", |r| r.adapter() == (true, false, false));
}

/// I2: a failed registration is retried, with a backoff, and the status says so meanwhile.
#[test]
fn failed_registration_retried_with_backoff() {
    let r = rig(Setup { fail: 1, ..PLAIN });
    r.wait("unavailable", |r| r.status.get() == WirelessState::Unavailable);
    sleep(Duration::from_millis(400));
    assert!(r.rec.lock().unwrap().default_agent.is_none(), "not before the 1 s backoff");
    r.at(1.0);
    r.wait("registered on retry", |r| r.rec.lock().unwrap().default_agent.is_some());
    r.wait("ready", |r| r.status.get() == WirelessState::Ready);
}

#[test]
fn pages_bonded_newest_first_on_hfp_ag() {
    let devices = &[(A, true, true), (B, true, true), ("CC:CC:CC:CC:CC:03", true, false), ("DD:DD:DD:DD:DD:04", false, false)];
    let r = rig(Setup { devices, recent: "BB:BB:BB:BB:BB:02\nAA:AA:AA:AA:AA:01\n", ..PLAIN });
    let rounds = |r: &Rig| r.pages().len() / 2;
    r.wait("first round", |r| rounds(r) == 1);
    let hfp_ag = "0000111f-0000-1000-8000-00805f9b34fb".to_string();
    assert_eq!(r.pages(), [(B.to_string(), hfp_ag.clone()), (A.to_string(), hfp_ag)], "newest first, bonded and trusted only");
    r.at(1.0);
    sleep(Duration::from_millis(300));
    assert_eq!(rounds(&r), 1, "not before 2 s");
    for n in 1..=15 {
        r.at(2.0 * n as f64);
        r.wait("a fast page", |r| rounds(r) == n + 1);
    }
    r.at(59.0);
    sleep(Duration::from_millis(300));
    assert_eq!(rounds(&r), 16, "every 30 s after the first 30 s");
    r.at(60.0);
    r.wait("a slow page", |r| rounds(r) == 17);
    // RB11: a session stops paging once an HFP link is up (tests/calls.rs pages during a session without one).
    let mut hfp = r.connect(HFP_PATH);
    answer_ok(&mut hfp, 7); // the SLC and the three commands after it
    r.wait("SLC", |r| r.w.phone().connected);
    r.session.store(true, Relaxed);
    sleep(Duration::from_millis(300));
    r.at(200.0);
    sleep(Duration::from_millis(500));
    assert_eq!(rounds(&r), 17, "a running session with an HFP link stops paging");
    r.session.store(false, Relaxed);
    r.wait("paging again after the session", |r| rounds(r) == 18);
}

#[test]
fn no_adapter_logs_once() {
    let r = rig(Setup { adapter: false, ..PLAIN });
    r.wait("no adapter", |r| r.status.get() == WirelessState::NoAdapter);
    sleep(Duration::from_millis(2500));
    let n = logs().iter().filter(|l| l.contains("no Bluetooth adapter")).count();
    assert_eq!(n, 1, "one line, however long it waits");
    r.fake.object_server().at(ADAPTER, adapter()).unwrap(); // InterfacesAdded
    r.wait("registered once hci0 appears", |r| r.rec.lock().unwrap().default_agent.is_some());
    r.wait("ready", |r| r.status.get() == WirelessState::Ready);
}

#[test]
fn power_off_sets_powered_false() {
    let r = rig(PLAIN);
    r.w.power(false);
    r.wait("powered off", |r| !r.adapter().0);
    r.wait("off", |r| r.status.get() == WirelessState::Off);
    r.w.power(true);
    r.wait("powered on", |r| r.adapter().0);
    r.wait("ready", |r| r.status.get() == WirelessState::Ready);
}



#[test]
fn new_connection_fd_runs_wpp() {
    let r = rig(Setup { devices: &[(A, true, true)], ap: true, ..PLAIN });
    r.wait("listening", |r| !r.listened.lock().unwrap().is_empty());
    assert_eq!(r.listened.lock().unwrap()[0], "127.0.0.1:5277".parse().unwrap(), "the AP's address from ap-ready");
    let mut phone = r.connect(AA_PATH);
    play_phone(&r, &mut phone);
    assert!(!logs().iter().any(|l| l.contains(PSK)), "the psk is never logged");
    assert_eq!(std::fs::read_to_string(r.dir.join("phones")).unwrap(), format!("{A}\n"), "the phone that connected is newest");
}

/// The maintainer's Pi: while a cable phone is there (oneauto holds the wired flag between its sessions too), the wireless
/// side pages no phone and disconnects none for a fresh page; once it is gone, paging starts again.
#[test]
fn no_paging_while_a_cable_phone_is_there() {
    let r = rig(Setup { devices: &[(A, true, true)], ap: true, ..PLAIN });
    r.w.after_cable(false); // "reconnect wirelessly": after the cable, paging resumes (the default waits for Connect)
    r.wired.store(true, Relaxed);
    sleep(Duration::from_millis(300)); // a look already under way ends
    let (pages, calls) = (r.pages().len(), r.calls().len());
    r.device(A).get_mut().connected = true; // on Bluetooth with no AA link: a fresh page would be due
    for s in 1..=40 {
        r.at(2.0 * s as f64);
        sleep(Duration::from_millis(20));
    }
    sleep(Duration::from_millis(300));
    assert_eq!((r.pages().len(), r.calls().len()), (pages, calls), "{:?}", r.calls());
    r.wired.store(false, Relaxed);
    r.at(100.0);
    sleep(Duration::from_millis(300));
    r.at(110.0);
    r.wait("a fresh page once the cable is gone", |r| r.calls().len() > calls);
}

/// The maintainer's Pi (round 2): a wireless session ended and the phone kept its Android Auto link open, pinging; with that
/// link counted alive no fresh page ever came. The link now closes when its session ends, and the phone, still on
/// Bluetooth with no Android Auto link, gets its fresh page.
#[test]
fn a_finished_wireless_session_frees_the_phone() {
    let r = rig(Setup { devices: &[(A, true, true)], ap: true, ..PLAIN });
    r.wait("listening", |r| !r.listened.lock().unwrap().is_empty());
    let mut phone = r.connect(AA_PATH);
    play_phone(&r, &mut phone);
    r.session.store(true, Relaxed);
    sleep(Duration::from_millis(300));
    phone.write_all(&frame(WPP_PING_REQUEST, &[])).unwrap();
    assert_eq!(read_frame(&mut phone).0, WPP_PING_RESPONSE, "the link serves while the session runs");
    r.device(A).get_mut().connected = true; // still on Bluetooth (hands-free)
    r.session.store(false, Relaxed);
    phone.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut b = [0u8; 1];
    assert_eq!(phone.read(&mut b).unwrap(), 0, "the link closes with its session");
    let calls = r.calls().len();
    r.at(10.0);
    sleep(Duration::from_millis(300));
    r.at(20.0);
    r.wait("a fresh page", |r| r.calls()[calls..].iter().any(|c| c == &format!("disconnect {A}")));
}

/// The maintainer (round 2, B): unplugging the cable is getting out of the car, not a wish for wireless. With "wait until I
/// connect" (the default) wireless Android Auto stays quiet after the cable's phone leaves (no fresh page, no
/// StartRequest) until Connect; with "reconnect wirelessly" it pages again. A cold start pages by itself either way.
/// w1-calls (RB11): the hands-free link is paged all the same, so the phone's calls reach the car.
#[test]
fn after_the_cable_wait_for_connect_or_reconnect() {
    let r = rig(Setup { devices: &[(A, true, true)], ap: true, ..PLAIN });
    r.wait("a cold start pages", |r| !r.pages().is_empty());
    let cable = |r: &Rig| {
        r.wired.store(true, Relaxed);
        r.cable_ran.store(true, Relaxed); // the phone ran Android Auto on the cable
        sleep(Duration::from_millis(300));
        r.wired.store(false, Relaxed); // the cable's phone gone (after oneauto's grace)
        sleep(Duration::from_millis(300));
    };
    let quiet = |r: &Rig, from: f64| {
        let calls = r.calls().len();
        for s in 1..=15 {
            r.at(from + 2.0 * s as f64);
            sleep(Duration::from_millis(20));
        }
        sleep(Duration::from_millis(300));
        !r.calls()[calls..].iter().any(|c| c.starts_with("disconnect"))
    };
    cable(&r);
    let pages = r.pages().len();
    assert!(quiet(&r, 0.0), "waiting for Connect: {:?}", r.calls());
    assert!(r.pages().len() > pages, "the hands-free link is paged for calls while waiting");
    r.device(A).get_mut().connected = true; // on Bluetooth with no AA link: a fresh page would be due
    assert!(quiet(&r, 40.0), "no fresh page while waiting: {:?}", r.calls());
    let mut phone = r.connect(AA_PATH);
    assert_eq!(read_frame(&mut phone).0, WPP_VERSION_REQUEST);
    phone.write_all(&frame(WPP_VERSION_RESPONSE, &pb::WifiVersionResponse::default().encode_to_vec())).unwrap();
    let mut b = [0u8; 1];
    assert_eq!(phone.read(&mut b).unwrap(), 0, "no StartRequest while waiting");
    let pages = r.pages().len();
    r.w.connect_now(A);
    r.wait("Connect pages it", |r| r.pages().len() > pages);
    let mut phone = r.connect(AA_PATH);
    play_phone(&r, &mut phone); // Connect ended the wait: this link gets its StartRequest
    // Reconnect wirelessly: paging goes on after the cable.
    r.w.after_cable(false);
    cable(&r);
    let pages = r.pages().len();
    r.at(100.0);
    r.wait("paging again", |r| r.pages().len() > pages);
}

/// Bug audit H4: a device on the cable that never ran Android Auto (a charging tablet, given up by the USB side) leaving
/// is no driver getting out of the car: with "wait for Connect" set, wireless goes on (here the phone's fresh page).
#[test]
fn a_cable_device_that_never_ran_android_auto_leaves_wireless_alone() {
    let r = rig(Setup { devices: &[(A, true, true)], ap: true, ..PLAIN });
    r.wait("listening", |r| !r.listened.lock().unwrap().is_empty());
    r.wired.store(true, Relaxed); // the tablet's probe answered; its sessions never started
    sleep(Duration::from_millis(300));
    r.wired.store(false, Relaxed);
    sleep(Duration::from_millis(300));
    r.device(A).get_mut().connected = true; // on Bluetooth with no AA link: a fresh page is due
    let calls = r.calls().len();
    for s in 1..=10 {
        r.at(2.0 * s as f64);
        sleep(Duration::from_millis(30));
    }
    r.wait("the phone's fresh page", |r| r.calls()[calls..].iter().any(|c| c == &format!("disconnect {A}")));
}

#[test]
fn wired_session_blocks_start_request() {
    let r = rig(Setup { devices: &[(A, true, true)], ap: true, ..PLAIN });
    r.wired.store(true, Relaxed);
    let mut phone = r.connect(AA_PATH);
    assert_eq!(read_frame(&mut phone).0, WPP_VERSION_REQUEST);
    phone.write_all(&frame(WPP_VERSION_RESPONSE, &pb::WifiVersionResponse::default().encode_to_vec())).unwrap();
    let mut b = [0u8; 1];
    assert_eq!(phone.read(&mut b).unwrap(), 0, "the link closes with no StartRequest (R123)");
}


/// The research (round 2, G): the hands-free link's indicators reach the paired list: signal, the call state as the
/// phone updates it, and its battery (bug audit L4: `battchg`, 0 to 5); gone with the link.
#[test]
fn hands_free_indicators_reach_the_paired_list() {
    let r = rig(Setup { devices: &[(A, true, true)], ..PLAIN });
    r.device(A).get_mut().connected = true;
    let mut phone = r.connect(HFP_PATH);
    let mut lines = BufReader::new(phone.try_clone().unwrap());
    let mut ask = |reply: &str| {
        let mut cmd = Vec::new();
        lines.read_until(b'\r', &mut cmd).unwrap();
        phone.write_all(reply.as_bytes()).unwrap();
        String::from_utf8_lossy(&cmd).to_string()
    };
    assert_eq!(ask("\r\n+BRSF: 871\r\n\r\nOK\r\n"), "AT+BRSF=52\r", "M5b's features (RB3)");
    ask("\r\n+CIND: (\"service\",(0,1)),(\"call\",(0,1)),(\"callsetup\",(0-3)),(\"signal\",(0-5)),(\"battchg\",(0-5))\r\n\r\nOK\r\n");
    ask("\r\n+CIND: 1,0,0,4,3\r\n\r\nOK\r\n");
    ask("\r\nOK\r\n");
    let state = |r: &Rig| r.w.phones().first().map(|p| (p.signal, p.call.clone(), p.battery));
    r.wait("signal and battery", |r| state(r) == Some((Some(4), String::new(), Some(3))));
    drop(ask);
    phone.write_all(b"\r\n+CIEV: 3,1\r\n\r\n+CIEV: 5,2\r\n").unwrap();
    r.wait("a call coming", |r| state(r) == Some((Some(4), "Incoming call".into(), Some(2))));
    phone.write_all(b"\r\n+CIEV: 3,0\r\n\r\n+CIEV: 2,1\r\n").unwrap();
    r.wait("in the call", |r| state(r) == Some((Some(4), "In a call".into(), Some(2))));
    drop((lines, phone));
    r.wait("gone with the link", |r| state(r) == Some((None, String::new(), None)));
}

#[test]
fn slc_dropped_after_10s_without_ok() {
    let r = rig(PLAIN);
    let mut phone = r.connect(HFP_PATH);
    let mut cmd = [0u8; 11];
    phone.read_exact(&mut cmd).unwrap();
    assert_eq!(&cmd, b"AT+BRSF=52\r");
    phone.write_all(b"\r\nERROR\r\n").unwrap();
    phone.set_read_timeout(Some(Duration::from_millis(300))).unwrap();
    r.at(9.0);
    let mut b = [0u8; 1];
    assert!(phone.read(&mut b).is_err(), "still open before 10 s");
    r.at(10.0);
    phone.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    assert_eq!(phone.read(&mut b).unwrap(), 0, "dropped at 10 s (R131)");
    assert!(logs().iter().any(|l| l.contains("no HFP service-level connection within 10 s")));
}


/// M1: the passphrase link only for a bonded, trusted phone, and only from BlueZ.
#[test]
fn aa_fd_from_untrusted_device_closed() {
    let r = rig(Setup { devices: &[(A, true, false)], ap: true, ..PLAIN });
    let mut phone = r.connect(AA_PATH);
    assert_eq!(phone.read(&mut [0u8; 1]).unwrap(), 0, "closed with no VersionRequest");
}

#[test]
fn aa_fd_from_a_stranger_closed() {
    let r = rig(Setup { devices: &[(A, true, true)], ap: true, ..PLAIN });
    let stranger = zbus::blocking::connection::Builder::address(r.bus.addr.as_str()).unwrap().build().unwrap();
    let mut phone = r.connect_via(&stranger, AA_PATH);
    assert_eq!(phone.read(&mut [0u8; 1]).unwrap(), 0, "closed with no VersionRequest");
}

/// A pager look with the clock at `t`, and time for it to run.
fn look(r: &Rig, t: f64) {
    r.at(t);
    sleep(Duration::from_millis(300));
}

/// Hardware run 2: the AP came 10 s after the phone's AA link. WPP had sent VersionRequest at once and then waited for
/// the AP before StartRequest, and the phone gave up on it. Now the link stays quiet until the AP is up.
#[test]
fn late_ap_holds_the_aa_link_until_it_is_up() {
    let r = rig(Setup { devices: &[(A, true, true)], ..PLAIN });
    let mut phone = r.connect(AA_PATH);
    r.wait("link served", |r| r.status.get() == WirelessState::Connecting("RFCOMM"));
    phone.set_read_timeout(Some(Duration::from_millis(300))).unwrap();
    assert!(phone.read(&mut [0u8; 1]).is_err(), "a frame before the AP is up");
    r.at(9.0);
    assert!(phone.read(&mut [0u8; 1]).is_err(), "a frame before the AP is up, 9 s in");
    r.ap_up();
    phone.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    play_phone(&r, &mut phone);
}

/// Hardware run 2: after the attempt failed, the phone stayed on Bluetooth (HFP up) with no AA link, and each page of it
/// was a no-op (BlueZ answers a page of a connected profile at once): no new attempt, ever. Now OneAuto disconnects it,
/// pages it again, and the phone opens a new AA link.
#[test]
fn failed_attempt_gets_a_fresh_page() {
    let r = rig(Setup { devices: &[(A, true, true)], ap: true, ..PLAIN });
    r.answering(A);
    r.wait("paged", |r| r.count("page") == 1);
    drop(r.connect(AA_PATH)); // the phone gives up: the link ends without a join
    sleep(Duration::from_millis(300));
    look(&r, 2.0);
    look(&r, 3.9);
    assert_eq!(r.calls(), [format!("page {A}")], "no page of a connected phone, and no disconnect before 2 s");
    r.at(4.0);
    r.wait("disconnected", |r| r.count("disconnect") == 1);
    r.at(6.0);
    r.wait("paged again", |r| r.count("page") == 2);
    assert_eq!(r.calls(), [format!("page {A}"), format!("disconnect {A}"), format!("page {A}")]);
    let mut phone = r.connect(AA_PATH);
    play_phone(&r, &mut phone);
}

/// A phone that answers every page and never opens the AA link: a fresh attempt 2 s after it is seen stuck, then 4, 8,
/// 16 and 32 s; one page after each, none of it while connected, and no busy loop in between. Only then, its attempts
/// spanning two minutes, is it a device without Android Auto (w1-calls; bug audit L2: three in 14 s had marked a phone
/// slow to open its link for a week).
#[test]
fn retries_back_off_without_a_busy_loop() {
    let r = rig(Setup { devices: &[(A, true, true)], ap: true, ..PLAIN });
    r.answering(A);
    r.wait("paged", |r| r.count("page") == 1);
    let mut paged = 0.0;
    for (n, wait) in [2.0, 4.0, 8.0, 16.0, 32.0].into_iter().enumerate() {
        let stuck = paged + 2.0; // the next look finds it connected with no AA link
        look(&r, stuck);
        look(&r, stuck + wait - 0.1);
        assert_eq!(r.count("disconnect"), n, "attempt {} before {wait} s", n + 1);
        r.at(stuck + wait);
        r.wait("disconnected", |r| r.count("disconnect") == n + 1);
        paged = stuck + wait + 2.0;
        r.at(paged);
        r.wait("paged again", |r| r.count("page") == n + 2);
    }
    assert_eq!(r.calls().len(), 11, "a page, then a disconnect and a page per attempt: {:?}", r.calls());
    assert!(!r.w.phones()[0].no_aa, "five attempts in 80 s: not yet a device without Android Auto");
    // The maintainer's tablet (w1-calls): two minutes on, a device with no Android Auto link keeps its hands-free link.
    for s in 0..20 {
        look(&r, paged + 4.0 * s as f64);
    }
    assert_eq!(r.count("disconnect"), 5, "{:?}", r.calls());
    r.wait("calls only", |r| r.w.phones().first().is_some_and(|p| p.no_aa));
}

#[test]
fn phone_away_then_back() {
    let r = rig(Setup { devices: &[(A, true, true)], ap: true, ..PLAIN });
    r.device(A).get_mut().away = true;
    r.wait("paged", |r| r.count("page") == 1);
    for n in 1..=5 {
        r.at(2.0 * n as f64);
        r.wait("paged while away", |r| r.count("page") == n + 1);
    }
    {
        let d = r.device(A);
        let mut d = d.get_mut();
        (d.away, d.answers) = (false, true);
    }
    r.at(12.0);
    r.wait("paged once back", |r| r.count("page") == 7);
    let mut phone = r.connect(AA_PATH);
    play_phone(&r, &mut phone);
    assert_eq!(r.count("disconnect"), 0, "nothing left behind to clear");
}

/// The AP later than the 10 s the AA link waits for it: the link ends with nothing sent, nothing is tried while there is
/// no AP, and a fresh attempt follows once it is up.
#[test]
fn ap_later_than_10_s_retried_once_it_is_up() {
    let r = rig(Setup { devices: &[(A, true, true)], ..PLAIN });
    r.answering(A);
    r.wait("paged", |r| r.count("page") == 1);
    let mut phone = r.connect(AA_PATH);
    r.wait("link served", |r| r.status.get() == WirelessState::Connecting("RFCOMM"));
    r.at(10.0);
    assert_eq!(phone.read(&mut [0u8; 1]).unwrap(), 0, "the link ends at 10 s with no AP, nothing sent");
    for t in [12.0, 20.0, 40.0] {
        look(&r, t);
    }
    assert_eq!(r.count("disconnect"), 0, "no attempt while there is no AP");
    r.ap_up();
    r.wait("listening", |r| !r.listened.lock().unwrap().is_empty());
    look(&r, 42.0);
    r.at(44.0);
    r.wait("disconnected once the AP is up", |r| r.count("disconnect") == 1);
    r.at(46.0);
    r.wait("paged again", |r| r.count("page") == 2);
    let mut phone = r.connect(AA_PATH);
    play_phone(&r, &mut phone);
}

/// Seen live on the Pi (0.7.0-pre2): after the first attempt every page came back org.bluez.Error.InProgress
/// (br-connection-busy), BlueZ still holding an earlier connect. A Disconnect clears that; then the page gets through.
#[test]
fn busy_page_cleared_by_disconnect() {
    let r = rig(Setup { devices: &[(A, true, true)], ap: true, ..PLAIN });
    {
        let d = r.device(A);
        let mut d = d.get_mut();
        (d.busy, d.answers) = (true, true);
    }
    r.wait("paged", |r| r.count("page") == 1);
    r.at(2.0);
    r.wait("disconnected", |r| r.count("disconnect") == 1);
    r.at(4.0);
    r.wait("paged again", |r| r.count("page") == 2);
    assert_eq!(r.calls(), [format!("page {A}"), format!("disconnect {A}"), format!("page {A}")]);
    let mut phone = r.connect(AA_PATH);
    play_phone(&r, &mut phone);
}

/// Hardware run 2: the maintainer paired the bonded phone again; it was trusted already, so the window stayed open its whole
/// 120 s (discoverable, inquiry scan on) through the session.
#[test]
fn window_closes_when_a_trusted_phone_pairs_again() {
    let r = rig(Setup { devices: &[(A, true, true)], ..PLAIN });
    r.w.pair_window();
    r.wait("window open", |r| r.adapter().1);
    let call = r.confirm_request(4821);
    showing(&r, &shown(A, 4821));
    r.w.confirm(&shown(A, 4821), true);
    assert!(call.join().unwrap().is_ok());
    r.wait("window closed on pairing", |r| r.adapter() == (true, false, false));
}

/// The maintainer's Pi (fb3): a bonded phone whose key no longer matched answered a page with Authentication Failure, then
/// every page after it (every 2 to 30 s) with Repeated Attempts, and that lockout swallowed its fresh pairing. BlueZ
/// reports both as "br-connection-unknown": the second such answer, 60 s after the first (its pages held meanwhile),
/// now stops the pages to it (bug audit M1); its row says why (Forget is beside it); Connect tries once more; pairing
/// again ends it.
#[test]
fn a_phone_refusing_its_bond_is_not_paged_again() {
    let r = rig(Setup { devices: &[(A, true, true)], ..PLAIN });
    r.wait("a cold start pages", |r| r.count("page") == 1);
    r.device(A).get_mut().refuses = true;
    r.at(2.0);
    r.wait("refused", |r| r.count("page") == 2);
    for s in 2..=60 {
        r.at(2.0 * s as f64);
        sleep(Duration::from_millis(20));
    }
    sleep(Duration::from_millis(300));
    assert!(r.count("page") <= 3, "at most one more attempt: {:?}", r.calls());
    let why = |r: &Rig| r.w.phones().first().map(|p| p.progress.clone()).unwrap_or_default();
    r.wait("the row says why", |r| why(r) == format!("Couldn't connect: {BOND_BROKEN}"));
    let pages = r.count("page");
    r.w.connect_now(A);
    r.wait("Connect tries once", |r| r.count("page") == pages + 1);
    r.wait("and says why again", |r| why(r) == format!("Couldn't connect: {BOND_BROKEN}"));
    r.at(200.0);
    sleep(Duration::from_millis(300));
    assert_eq!(r.count("page"), pages + 1, "still no pages after Connect's");
    // Removed on the phone and paired again: pages as before.
    r.device(A).get_mut().refuses = false;
    r.w.pair_window();
    r.wait("window open", |r| r.adapter().1);
    let call = r.confirm_request(4821);
    showing(&r, &shown(A, 4821));
    r.w.confirm(&shown(A, 4821), true);
    assert!(call.join().unwrap().is_ok());
    r.wait("paired again", |r| r.adapter() == (true, false, false));
    r.wait("no reason left", |r| why(r).is_empty());
    r.at(300.0);
    r.wait("paged again", |r| r.count("page") > pages + 1);
}

/// Bug audit M1: BlueZ's catch-all "br-connection-unknown" once (a transient HCI error, the adapter resetting) is not a
/// broken bond: that phone's pages wait 60 s, and the next that gets through clears it. "key-missing" (the phone has
/// no bond for the car at all) is one at once.
#[test]
fn a_transient_unknown_error_is_not_a_broken_bond() {
    let r = rig(Setup { devices: &[(A, true, true)], ..PLAIN });
    r.wait("a cold start pages", |r| r.count("page") == 1);
    r.device(A).get_mut().refuses = true;
    r.at(2.0);
    r.wait("refused once", |r| r.count("page") == 2);
    r.device(A).get_mut().refuses = false;
    let run = |r: &Rig, from: u32, to: u32| {
        for s in from..=to {
            r.at(2.0 * f64::from(s));
            sleep(Duration::from_millis(20));
        }
        sleep(Duration::from_millis(300));
    };
    run(&r, 2, 30);
    assert_eq!(r.count("page"), 2, "its pages wait after the unknown answer: {:?}", r.calls());
    let why = |r: &Rig| r.w.phones().first().map(|p| p.progress.clone()).unwrap_or_default();
    assert_eq!(why(&r), "", "not a broken bond");
    run(&r, 31, 60);
    assert!(r.count("page") > 2, "paged again once the wait is over: {:?}", r.calls());
    assert_eq!(why(&r), "");
    r.device(A).get_mut().key_missing = true;
    run(&r, 61, 100);
    r.wait("key-missing: a broken bond at once", |r| why(r) == format!("Couldn't connect: {BOND_BROKEN}"));
}

/// fb3: Forget (here after a Connect that failed while the cable's session ran, as on the Pi), then pairing again,
/// ends with a bonded, trusted phone, listed and first in the paging order, with nothing left of the old one.
#[test]
fn forget_then_pair_again() {
    let r = rig(Setup { devices: &[(A, true, true)], recent: "AA:AA:AA:AA:AA:01\n", ..PLAIN });
    r.wait("listed", |r| r.w.phones().len() == 1);
    r.session.store(true, Relaxed);
    r.w.connect_now(A);
    r.wait("Connect failed", |r| r.w.phones()[0].progress.starts_with("Couldn't connect"));
    r.w.forget(A);
    r.wait("forgotten", |r| r.w.phones().is_empty());
    r.session.store(false, Relaxed);
    r.fake.object_server().at(dev_path(A), Device::new(A, false, false, &r.rec)).unwrap(); // BlueZ's new object
    r.w.pair_window();
    r.wait("window open", |r| r.adapter().1);
    let call = r.confirm_request(4821);
    showing(&r, &shown(A, 4821));
    r.w.confirm(&shown(A, 4821), true);
    assert!(call.join().unwrap().is_ok());
    r.device(A).get_mut().paired = true;
    r.wait("trusted", |r| r.device(A).get().trusted);
    r.wait("first in the order", |r| std::fs::read_to_string(r.dir.join("phones")).unwrap() == format!("{A}\n"));
    r.wait("listed with no old reason", |r| r.w.phones().first().is_some_and(|p| p.address == A && p.progress.is_empty()));
}

/// fb3: a pairing the user confirmed that no bond follows (the phone's side failed: its old bond, or its user said no)
/// says so, and closes the window, never a silent return to an empty list.
#[test]
fn a_confirmed_pairing_without_a_bond_says_so() {
    let r = rig(Setup { devices: &[(A, false, false)], ..PLAIN });
    r.w.pair_window();
    r.wait("window open", |r| r.adapter().1);
    let call = r.confirm_request(4821);
    showing(&r, &shown(A, 4821));
    r.w.confirm(&shown(A, 4821), true);
    assert!(call.join().unwrap().is_ok());
    r.at(5.0);
    sleep(Duration::from_millis(300));
    assert!(matches!(r.status.get(), WirelessState::Pairing { .. }), "the phone's side may still be finishing");
    r.at(25.0);
    r.wait("says so", |r| r.status.get() == WirelessState::Failed(PAIR_UNFINISHED.into()));
    assert_eq!(r.adapter(), (true, false, false), "the window is closed");
}

/// The maintainer's tablet: it completes hands-free and never opens the Android Auto profile (Android Auto doesn't run on
/// tablets). Fresh pages for two minutes (L2), then no more disconnects: its hands-free link stays up for calls, its
/// row says why, it is remembered across boots, and it no longer keeps another paired phone from its fresh page.
#[test]
fn a_device_without_android_auto_keeps_its_calls() {
    let r = rig(Setup { devices: &[(A, true, true), (B, true, true)], ap: true, ..PLAIN });
    r.wait("listening", |r| !r.listened.lock().unwrap().is_empty());
    r.answering(A);
    r.device(A).get_mut().connected = true;
    let mut hfp = r.connect_as(&r.fake, HFP_PATH, A);
    let _lines = play_ag(&mut hfp, 0);
    r.wait("hands-free up", |r| r.w.phone().connected);
    for s in 1..=150 {
        r.at(2.0 * s as f64);
        sleep(Duration::from_millis(15));
    }
    sleep(Duration::from_millis(300));
    let row = |r: &Rig, a: &str| r.w.phones().into_iter().find(|p| p.address == a).unwrap();
    r.wait("its row says why", |r| row(r, A).no_aa);
    let fresh = r.count(&format!("disconnect {A}"));
    assert!((3..=6).contains(&fresh), "fresh pages over two minutes, then none: {:?}", r.calls());
    for s in 151..=180 {
        r.at(2.0 * s as f64);
        sleep(Duration::from_millis(15));
    }
    assert_eq!(r.count(&format!("disconnect {A}")), fresh, "none once marked");
    assert!(r.w.phone().connected, "its hands-free link is up");
    let kept = std::fs::read_to_string(r.dir.join("no-aa")).unwrap();
    assert!(kept.starts_with(&format!("{A} ")), "remembered across boots: {kept:?}");
    // The other phone, on Bluetooth with no Android Auto link, still gets its fresh page.
    r.device(B).get_mut().connected = true;
    r.at(400.0);
    sleep(Duration::from_millis(200));
    r.at(410.0);
    r.wait("B's fresh page", |r| r.count(&format!("disconnect {B}")) == 1);
}

/// The maintainer's O-2: the tablet pairs and connects, and Connect's row then said "Couldn't connect: no Android Auto link
/// came". A Connect that brings the device onto hands-free but no Android Auto link within 20 s ends as what it is: a
/// device connected for calls, without Android Auto (its row's NO_AA), not a failure.
#[test]
fn connect_of_a_device_without_android_auto_says_it_is_connected_for_calls() {
    let r = rig(Setup { devices: &[(A, true, true)], ap: true, ..PLAIN });
    r.wait("listening", |r| !r.listened.lock().unwrap().is_empty());
    r.answering(A);
    r.device(A).get_mut().connected = true;
    let mut hfp = r.connect_as(&r.fake, HFP_PATH, A);
    let _lines = play_ag(&mut hfp, 0);
    r.wait("hands-free up", |r| r.w.phone().connected);
    let row = |r: &Rig| r.w.phones().first().cloned().unwrap_or_default();
    r.w.connect_now(A);
    r.wait("connecting", |r| row(r).progress.starts_with("Connecting"));
    r.wait("its fresh page", |r| r.count(&format!("disconnect {A}")) == 1);
    drop((_lines, hfp)); // the disconnect drops its hands-free link, and the page brings a new one
    let mut hfp = r.connect_as(&r.fake, HFP_PATH, A);
    let _lines = play_ag(&mut hfp, 0);
    r.at(25.0);
    r.wait("connected for calls", |r| {
        let p = row(r);
        p.progress.is_empty() && p.no_aa
    });
    sleep(Duration::from_millis(300));
    assert!(!row(&r).progress.starts_with("Couldn't"), "{:?}", row(&r));
}

/// Remembered from an earlier boot: no fresh page of it at all, until the user's Connect, which tries once.
#[test]
fn a_remembered_device_without_android_auto_is_left_alone() {
    let r = rig(Setup { devices: &[(A, true, true)], ap: true, no_aa: &[A], ..PLAIN });
    r.wait("listening", |r| !r.listened.lock().unwrap().is_empty());
    r.device(A).get_mut().connected = true;
    for s in 1..=60 {
        r.at(2.0 * s as f64);
        sleep(Duration::from_millis(15));
    }
    sleep(Duration::from_millis(300));
    assert_eq!(r.count("disconnect"), 0, "{:?}", r.calls());
    r.wait("its row says why", |r| r.w.phones().first().is_some_and(|p| p.no_aa));
    r.w.connect_now(A);
    r.wait("Connect tries it", |r| r.count(&format!("disconnect {A}")) == 1);
    r.wait("and clears the mark", |r| r.w.phones().first().is_some_and(|p| !p.no_aa) && std::fs::read_to_string(r.dir.join("no-aa")).unwrap().is_empty());
    // Marked again, then it opens an Android Auto link itself: it has Android Auto after all (L2).
    let r = rig(Setup { devices: &[(A, true, true)], ap: true, no_aa: &[A], ..PLAIN });
    r.wait("listening", |r| !r.listened.lock().unwrap().is_empty());
    let mut phone = r.connect(AA_PATH);
    assert_eq!(read_frame(&mut phone).0, WPP_VERSION_REQUEST);
    r.wait("its own link clears the mark", |r| r.w.phones().first().is_some_and(|p| !p.no_aa) && std::fs::read_to_string(r.dir.join("no-aa")).unwrap().is_empty());
}

/// The maintainer's Pi (fb3, hardware): the Repeated Attempts lockout was held by the car's own Bluetooth controller too,
/// and only a restart cleared it. A phone refusing the car's bond while the pairing window is open says to restart
/// if it keeps failing, as does a confirmed pairing that no bond follows.
#[test]
fn a_refusal_during_pairing_says_to_restart() {
    let r = rig(Setup { devices: &[(A, true, true)], ..PLAIN });
    r.wait("a cold start pages", |r| r.count("page") == 1);
    r.device(A).get_mut().refuses = true;
    r.w.pair_window();
    r.wait("window open", |r| r.adapter().1);
    r.at(2.0);
    r.wait("refused once", |r| r.count("page") == 2);
    for s in 2..=50 {
        r.at(2.0 * s as f64); // the second answer like it, 60 s on, is a broken bond (bug audit M1)
        sleep(Duration::from_millis(20));
    }
    let why = |r: &Rig| r.w.phones().first().map(|p| p.progress.clone()).unwrap_or_default();
    r.wait("the row says to restart", |r| why(r) == format!("Couldn't connect: {BOND_BROKEN_PAIRING}"));
    assert!(BOND_BROKEN_PAIRING.ends_with("If it keeps failing, restart the head unit"));
    assert!(PAIR_UNFINISHED.ends_with("If it keeps failing, restart the head unit."));
}
