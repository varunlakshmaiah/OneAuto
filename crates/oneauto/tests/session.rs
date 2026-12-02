// SPDX-License-Identifier: GPL-3.0-or-later
use aa_session::{frame::encode, version::version_request};
use aa_transport::{error::TransportError, usb::Link};
use oneauto::session::*;

struct FakeLink {
    reads: Vec<Vec<u8>>,
    writes: Vec<Vec<u8>>,
}

impl Link for FakeLink {
    fn read(&mut self) -> Result<Vec<u8>, TransportError> {
        if self.reads.is_empty() { Err(TransportError::Disconnected) } else { Ok(self.reads.remove(0)) }
    }
    fn write(&mut self, b: &[u8]) -> Result<(), TransportError> {
        self.writes.push(b.to_vec());
        Ok(())
    }
}

#[test]
fn disconnect_ends_session_cleanly() {
    let resp = encode(0, 0x03, &[0x00, 0x02, 0x00, 0x01, 0x00, 0x07, 0x00, 0x00]).unwrap();
    let mut link = FakeLink { reads: vec![resp[..3].to_vec(), resp[3..].to_vec()], writes: vec![] };
    let mut seen = vec![];
    let r = run_m0(&mut link, &mut |f| seen.push(format_frame(f)));
    assert_eq!(link.writes, vec![version_request()]);
    assert_eq!(seen, vec!["ch=0 flags=0x03 len=8 msg=0x0002 data=00 02 00 01 00 07 00 00".to_string()]);
    assert!(matches!(r, Err(SessionError::Transport(TransportError::Disconnected))));
}

#[test]
fn format_truncates_long_payloads() {
    let f = aa_session::frame::Frame { channel: 2, flags: 0x0B, total_len: None, payload: vec![0xAA; 100] };
    let s = format_frame(&f);
    assert!(s.starts_with("ch=2 flags=0x0b len=100 msg=0xaaaa data=aa aa"));
    assert_eq!(s.matches("aa").count(), 2 + 32);
}

#[test]
fn session_end_waits_before_reconnecting() {
    let delay = run_once(|| Ok(FakeLink { reads: vec![], writes: vec![] }), |link| run_m0(link, &mut |_| {}));
    assert_eq!(delay, RETRY_NO_PHONE);
    assert!(!delay.is_zero());
}

#[test]
fn connect_errors_choose_the_retry_delay() {
    assert_eq!(run_once::<FakeLink>(|| Err(TransportError::PermissionDenied("x".into())), |link| run_m0(link, &mut |_| {})), RETRY_PERMISSION);
    assert_eq!(run_once::<FakeLink>(|| Err(TransportError::NoPhone), |link| run_m0(link, &mut |_| {})), RETRY_NO_PHONE);
}

/// Bug audit H4: a device that ignores the accessory request is no reason to probe it every second: NoAccessory backs
/// off as a failing session does.
#[test]
fn an_ignored_accessory_request_backs_off() {
    use std::time::Duration;
    let ignored = || run_once::<FakeLink>(|| Err(TransportError::NoAccessory(Duration::from_secs(5))), |link| run_m0(link, &mut |_| {}));
    let waits: Vec<Duration> = (0..4).map(|_| ignored()).collect();
    assert_eq!(waits, [RETRY_NO_PHONE, RETRY_NO_PHONE, RETRY_NO_PHONE * 2, RETRY_NO_PHONE * 4]);
    assert_eq!(run_once::<FakeLink>(|| Err(TransportError::NoPhone), |link| run_m0(link, &mut |_| {})), RETRY_NO_PHONE, "gone: the count starts again");
    assert_eq!(ignored(), RETRY_NO_PHONE);
}

#[test]
fn preempted_session_reconnects_at_once() {
    let delay = run_once(|| Ok(FakeLink { reads: vec![], writes: vec![] }), |_| Err(SessionError::Transport(TransportError::Preempted)));
    assert!(delay.is_zero(), "the cable's phone is taken without the no-phone sleep");
}

/// R133: channel 10 only on wireless sessions; USB discovery is byte for byte what it was before M5.
#[test]
fn usb_discovery_has_no_bluetooth_channel() {
    use aa_channels::{CH_BLUETOOTH, HeadUnitConfig, handlers};
    use prost::Message as _;
    let descriptors = |cfg: &HeadUnitConfig| handlers(cfg).iter().map(|h| h.descriptor().encode_to_vec()).collect::<Vec<_>>();
    let before = descriptors(&HeadUnitConfig::default());
    let usb = with_bluetooth(HeadUnitConfig::default(), false, Some("DC:A6:32:00:00:01".into()));
    assert!(!handlers(&usb).iter().any(|h| h.channel() == CH_BLUETOOTH));
    assert_eq!(descriptors(&usb), before);
    let wifi = with_bluetooth(HeadUnitConfig::default(), true, Some("DC:A6:32:00:00:01".into()));
    assert!(handlers(&wifi).iter().any(|h| h.channel() == CH_BLUETOOTH), "offered over wifi once the address is known");
    let no_adapter = with_bluetooth(HeadUnitConfig::default(), true, None);
    assert_eq!(descriptors(&no_adapter), before);
}

/// The health counts: a session that ends with an error is one, and its text is a last error; a phone that ends its
/// session, a preemption and a round with no phone are none. Parallel tests count too, so only the error's own
/// session is checked by its text.
#[test]
fn session_errors_are_counted() {
    use oneauto::health::{self, SESSION_ERRORS};
    use std::sync::atomic::Ordering::Relaxed;
    let before = SESSION_ERRORS.load(Relaxed);
    run_once(|| Ok(FakeLink { reads: vec![], writes: vec![] }), |_| Err(SessionError::Protocol("counted-7f3a".into())));
    assert!(SESSION_ERRORS.load(Relaxed) > before);
    let h = health::snapshot(std::path::Path::new("/nonexistent"));
    assert!(h.errors.iter().any(|e| e == "session: protocol error: counted-7f3a"), "{:?}", h.errors);
}

/// The Pi: a cable phone stuck elsewhere failed its session every 3 s for minutes. Sessions that keep failing wait the
/// usual time twice, then twice as long each time, up to 30 s; one that ends well starts the count again.
#[test]
fn failing_sessions_back_off() {
    use std::time::Duration;
    let fail = || run_once(|| Ok(FakeLink { reads: vec![], writes: vec![] }), |_| Err(SessionError::Transport(TransportError::TimedOut)));
    let waits: Vec<u64> = (0..8).map(|_| fail().as_secs()).collect();
    assert_eq!(waits, [1, 1, 2, 4, 8, 16, 30, 30]);
    assert_eq!(run_once(|| Ok(FakeLink { reads: vec![], writes: vec![] }), |_| Ok(())), RETRY_NO_PHONE);
    assert_eq!(fail(), Duration::from_secs(1), "a session that ended well starts the count again");
}

/// A link that resets its device after a failed session (a stale accessory): the next session starts clean, at the
/// usual wait; a preemption asks nothing of it.
#[test]
fn a_reset_link_starts_clean() {
    struct Resets(u32);
    impl Link for Resets {
        fn read(&mut self) -> Result<Vec<u8>, TransportError> {
            Err(TransportError::TimedOut)
        }
        fn write(&mut self, _: &[u8]) -> Result<(), TransportError> {
            Ok(())
        }
        fn reset_stale(&mut self) -> bool {
            self.0 += 1;
            true
        }
    }
    for _ in 0..4 {
        let wait = run_once(|| Ok(Resets(0)), |_| Err(SessionError::Transport(TransportError::TimedOut)));
        assert_eq!(wait, RETRY_NO_PHONE, "each reset starts clean: no backoff");
    }
    let wait = run_once(|| Ok(Resets(0)), |_| Err(SessionError::Transport(TransportError::Preempted)));
    assert!(wait.is_zero());
}
