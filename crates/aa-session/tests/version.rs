// SPDX-License-Identifier: GPL-3.0-or-later
use aa_session::version::*;

#[test]
fn version_request_is_one_control_frame() {
    let (maj, min) = PROTOCOL_VERSION;
    let mut expected = vec![0x00, VERSION_REQUEST_FLAGS, 0x00, 0x06, 0x00, 0x01];
    expected.extend(maj.to_be_bytes());
    expected.extend(min.to_be_bytes());
    assert_eq!(version_request(), expected);
}

#[test]
fn parses_version_response() {
    let p = [0x00, 0x02, 0x00, 0x01, 0x00, 0x07, 0x00, 0x00];
    assert_eq!(parse_version_response(&p), Some(VersionResponse { major: 1, minor: 7, status: 0 }));
    assert_eq!(parse_version_response(&p[..5]), None);
    assert_eq!(parse_version_response(&[0x00, 0x09, 0, 0, 0, 0, 0, 0]), None);
}
