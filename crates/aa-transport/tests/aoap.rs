// SPDX-License-Identifier: GPL-3.0-or-later
use aa_transport::{aoap::*, error::*};
use std::io::{Error, ErrorKind};

#[test]
fn accessory_ids_are_recognised() {
    assert!(is_accessory(0x18D1, 0x2D00));
    assert!(is_accessory(0x18D1, 0x2D05));
    assert!(!is_accessory(0x18D1, 0x2D06));
    assert!(!is_accessory(0x22D9, 0x2769)); // realme GT 6 in normal mode
}

#[test]
fn non_phones_are_rejected() {
    assert!(!is_candidate(USB_CLASS_HUB));
    assert!(is_candidate(0x00));
    assert_eq!(parse_protocol(&[]), None);
    assert_eq!(parse_protocol(&[0x02]), None);
    assert_eq!(parse_protocol(&[0x00, 0x00]), None);
    assert_eq!(parse_protocol(&[0x02, 0x00]), Some(2));
    assert_eq!(PROBE_TIMEOUT.as_millis(), 1000);
}

#[test]
fn identification_strings_are_nul_terminated_in_order() {
    let reqs = string_requests(&ONEAUTO_STRINGS);
    assert_eq!(reqs[0], (0, b"Android\0".to_vec()));
    assert_eq!(reqs[1], (1, b"Android Auto\0".to_vec()));
    assert_eq!(reqs.iter().map(|r| r.0).collect::<Vec<_>>(), vec![0, 1, 2, 3, 4, 5]);
}

#[test]
fn permission_error_names_the_rule() {
    let e = from_io(&Error::from(ErrorKind::PermissionDenied), "001:004");
    let msg = e.to_string();
    assert!(matches!(e, TransportError::PermissionDenied(_)));
    assert!(
        msg.contains("/etc/udev/rules.d/70-oneauto-usb.rules") && msg.contains("group oneauto"),
        "{msg}"
    );
    assert!(matches!(from_io(&Error::from(ErrorKind::BrokenPipe), "x"), TransportError::Disconnected));
    assert!(matches!(from_io(&Error::from(ErrorKind::NotConnected), "x"), TransportError::Disconnected));
}

#[test]
fn transfer_disconnect_maps_to_disconnected() {
    // nusb turns TransferError::Disconnected into io::ErrorKind::ConnectionAborted
    assert!(matches!(from_io(&Error::from(ErrorKind::ConnectionAborted), "x"), TransportError::Disconnected));
}

#[test]
fn refused_candidates_report_permission() {
    let refused = [ProbeResult::NotPhone, ProbeResult::Refused("1-1.2".into())];
    assert!(matches!(no_phone_error(&refused), TransportError::PermissionDenied(d) if d == "1-1.2"));
    assert!(matches!(no_phone_error(&[ProbeResult::NotPhone]), TransportError::NoPhone));
    assert!(matches!(no_phone_error(&[]), TransportError::NoPhone));
}

#[test]
fn udev_race_errors_are_retried() {
    assert!(retry_while_reenumerating(&TransportError::PermissionDenied("x".into())));
    assert!(retry_while_reenumerating(&TransportError::Disconnected));
    assert!(!retry_while_reenumerating(&TransportError::Usb("x".into())));
}

#[test]
fn stalls_and_missing_interfaces_are_not_unplugs() {
    // nusb 0.2.9: ConnectionReset is a STALL, NotFound is "interface/device not found"
    assert!(matches!(from_io(&Error::from(ErrorKind::ConnectionReset), "x"), TransportError::Usb(_)));
    assert!(matches!(from_io(&Error::from(ErrorKind::NotFound), "dev"), TransportError::NotFound(d) if d == "dev"));
    // a node that is not there yet during re-enumeration is still worth retrying
    assert!(retry_while_reenumerating(&TransportError::NotFound("dev".into())));
}

#[test]
fn non_phones_are_not_reprobed_every_round() {
    use std::time::{Duration, Instant};
    let t0 = Instant::now();
    let mut cache = ProbeCache::default();
    assert!(cache.should_probe("1:3", t0));
    cache.not_a_phone("1:3", t0);
    assert!(!cache.should_probe("1:3", t0 + Duration::from_secs(1)));
    assert!(cache.should_probe("1:3", t0 + SKIP_NOT_PHONE_FOR));
    assert!(cache.should_probe("1:4", t0));
    cache.forget_missing(&["1:4".to_string()]);
    assert!(cache.should_probe("1:3", t0 + Duration::from_secs(1)), "unplugged devices are forgotten");
}

#[test]
fn read_timeouts_are_their_own_error() {
    // UsbLink's 500 ms read timeout is an idle tick for the session loop, not an unplug.
    assert!(matches!(from_io(&Error::from(ErrorKind::TimedOut), "x"), TransportError::TimedOut));
}

#[test]
fn timeout_message_fits_reads_writes_and_control_transfers() {
    // Bulk writes (2 s) and AOAP control transfers time out too, not just reads.
    assert_eq!(TransportError::TimedOut.to_string(), "USB transfer timed out");
}
