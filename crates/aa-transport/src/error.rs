// SPDX-License-Identifier: GPL-3.0-or-later
//! Transport errors, phrased so a log line says what to fix.

use std::io::{Error, ErrorKind};
use std::time::Duration;

#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    #[error(
        "no permission to open USB device {0}; install /etc/udev/rules.d/70-oneauto-usb.rules and add the user to group oneauto"
    )]
    PermissionDenied(String),
    #[error("phone disconnected")]
    Disconnected,
    #[error("no Android phone found")]
    NoPhone,
    #[error("phone did not reappear in accessory mode within {0:?}")]
    NoAccessory(Duration),
    #[error("USB device or interface not found: {0}")]
    NotFound(String),
    #[error("usb error: {0}")]
    Usb(String),
    /// A read with no data within the link's read timeout (the phone is still there), or a write
    /// or control transfer the phone did not take in time.
    #[error("USB transfer timed out")]
    TimedOut,
    #[error("a phone on the cable takes over")]
    Preempted,
}

pub fn from_io(err: &Error, device: &str) -> TransportError {
    match err.kind() {
        ErrorKind::PermissionDenied => TransportError::PermissionDenied(device.to_string()),
        // nusb 0.2.9: NotConnected = device gone, ConnectionAborted = gone mid-transfer.
        // ConnectionReset is a STALL and stays a plain USB error.
        ErrorKind::BrokenPipe | ErrorKind::NotConnected | ErrorKind::ConnectionAborted => TransportError::Disconnected,
        ErrorKind::NotFound => TransportError::NotFound(device.to_string()),
        ErrorKind::TimedOut => TransportError::TimedOut,
        _ => TransportError::Usb(format!("{device}: {err}")),
    }
}

/// What probing one candidate device found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeResult {
    Phone,
    NotPhone,
    /// The device could not be opened for lack of permission; holds its label.
    Refused(String),
}

/// The error to report when no candidate turned out to be a phone: a permission problem
/// wins over "no phone", because on a fresh install it is the phone that gets refused.
pub fn no_phone_error(results: &[ProbeResult]) -> TransportError {
    results
        .iter()
        .find_map(|r| match r {
            ProbeResult::Refused(label) => Some(TransportError::PermissionDenied(label.clone())),
            _ => None,
        })
        .unwrap_or(TransportError::NoPhone)
}

/// Errors that are expected while the phone re-enumerates in accessory mode: udev has not
/// yet applied the rule's group to the new device node, or the node is not there yet.
pub fn retry_while_reenumerating(err: &TransportError) -> bool {
    matches!(err, TransportError::PermissionDenied(_) | TransportError::Disconnected | TransportError::NotFound(_))
}
