// SPDX-License-Identifier: GPL-3.0-or-later
use aa_transport::usb::{BulkOut, send};

#[derive(Default)]
struct FakeOut {
    calls: Vec<String>,
}

impl BulkOut for FakeOut {
    fn write_all(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        self.calls.push(format!("write {}", bytes.len()));
        Ok(())
    }
    fn flush_end(&mut self) -> std::io::Result<()> {
        self.calls.push("flush_end".into());
        Ok(())
    }
}

#[test]
fn every_message_ends_the_transfer() {
    // a 1024-byte message is an exact multiple of the 512-byte packet size: without a
    // zero-length packet the phone would wait for more data
    let mut out = FakeOut::default();
    send(&mut out, &[0u8; 1024]).unwrap();
    assert_eq!(out.calls, vec!["write 1024", "flush_end"]);
}

/// The controller on the Pi: OneAuto restarted while a phone on the cable, already in accessory mode, still talked its
/// earlier session, and every new session failed for ever; and a cable phone that had half gone to wireless timed out
/// every session for minutes. A phone found in accessory mode is reset once per attach (a new plug-in has a new
/// address): at once when it sent data but never got past the TLS handshake, else at its second failed session in a
/// row; never twice within RESET_BACKOFF.
#[test]
fn a_stale_accessory_is_reset_once_per_attach() {
    use aa_transport::usb::{Attaches, RESET_BACKOFF, Stale};
    use std::time::{Duration, Instant};
    let t0 = Instant::now();
    let later = |s: u64| t0 + RESET_BACKOFF + Duration::from_secs(s);
    let stale = Stale { found: true, data: true, established: false };
    let mut seen = Attaches::default();
    assert!(!Stale { found: false, ..stale }.should_reset("1:004", &mut seen, t0), "switched by us: a fresh session");
    assert!(stale.should_reset("1:004", &mut seen, t0), "an earlier session's data: at once");
    assert!(!stale.should_reset("1:004", &mut seen, later(1)), "once per attach");
    // Silent failures (USB timeouts), no data: the second in a row resets; a session past the handshake starts again.
    let silent = Stale { found: true, data: false, established: false };
    let mut seen = Attaches::default();
    assert!(!silent.should_reset("1:016", &mut seen, t0), "one failure: maybe nothing");
    assert!(silent.should_reset("1:016", &mut seen, t0), "the second in a row");
    let mut seen = Attaches::default();
    assert!(!silent.should_reset("1:017", &mut seen, t0));
    assert!(!Stale { established: true, ..silent }.should_reset("1:017", &mut seen, t0), "a session that got going: the count starts again");
    assert!(silent.should_reset("1:017", &mut seen, t0), "then a second failure in a row");
    // A reset whose phone comes back with a new address: no second reset within the backoff.
    assert!(!stale.should_reset("1:018", &mut seen, t0 + Duration::from_secs(5)), "within the backoff");
    assert!(stale.should_reset("1:019", &mut seen, later(0)), "after it");
    for i in 0..100 {
        stale.should_reset(&format!("2:{i}"), &mut seen, later(i));
    }
    assert!(seen.len() <= 16, "bounded: {}", seen.len());
}

/// Bug audit H4: a device on the cable that answers the accessory probe but never starts Android Auto (a charging
/// tablet, Android Auto off, its consent declined) was probed, switched and counted as a phone for ever, so wireless
/// Android Auto stopped. Its port is now given up after two sessions in a row that never heard from it, or at once when
/// it ignores the switch to accessory mode; a session that hears from it starts the count again. A given-up port is left
/// alone until its device is unplugged: the port seen empty once the device's own re-enumeration is surely over.
#[test]
fn a_silent_cable_device_is_given_up_until_unplugged() {
    use aa_transport::usb::{GIVE_UP_SETTLE, Silent};
    use std::time::{Duration, Instant};
    let t0 = Instant::now();
    let mut s = Silent::default();
    assert!(!s.session_failed("1-1", false, false, t0), "one silent session: maybe its consent dialog");
    assert!(!s.given_up("1-1"));
    assert!(s.session_failed("1-1", false, false, t0), "the second in a row: given up");
    assert!(s.given_up("1-1") && !s.given_up("1-2"));
    assert!(!s.session_failed("1-1", false, false, t0), "given up once");
    // A session that heard from the device: the count starts again.
    assert!(!s.session_failed("1-2", false, false, t0));
    assert!(!s.session_failed("1-2", true, false, t0), "it answered: a phone with a problem, not a silent device");
    assert!(!s.session_failed("1-2", false, false, t0));
    assert!(!s.given_up("1-2"));
    // A stuck phone found in accessory mode (Stale) is reset first; still silent after that, given up.
    assert!(!s.session_failed("1-4", false, false, t0));
    assert!(!s.session_failed("1-4", false, true, t0), "the failure that reset it gives nothing up");
    assert!(s.session_failed("1-4", false, false, t0), "silent after its reset");
    // An ignored switch: at once.
    s.ignored_switch("1-3", t0);
    assert!(s.given_up("1-3"));
    // Its port empty while it may still be re-enumerating: still given up; empty later: free again.
    assert!(s.present(&["1-2".into()], t0 + Duration::from_secs(1)).is_empty());
    assert!(s.given_up("1-1") && s.given_up("1-3"));
    let late = t0 + GIVE_UP_SETTLE;
    assert_eq!(s.present(&["1-1".into()], late), ["1-4", "1-3"], "only the unplugged ones");
    assert!(s.given_up("1-1") && !s.given_up("1-3") && !s.given_up("1-4"));
    for i in 0..100 {
        s.ignored_switch(&format!("2-{i}"), late);
    }
    assert!(s.len() <= 16, "bounded: {}", s.len());
}
