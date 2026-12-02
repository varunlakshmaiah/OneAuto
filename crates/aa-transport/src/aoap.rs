// SPDX-License-Identifier: GPL-3.0-or-later
//! Android Open Accessory Protocol (AOAP) rules: which devices to probe and what to send.
//! Identification strings are unconfirmed plan defaults; see docs/protocol/checked-values.md.

use std::time::Duration;

pub const GOOGLE_VID: u16 = 0x18D1;
pub const REQ_GET_PROTOCOL: u8 = 51;
pub const REQ_SEND_STRING: u8 = 52;
pub const REQ_START: u8 = 53;
pub const PROBE_TIMEOUT: Duration = Duration::from_millis(1000);
pub const REENUMERATE_TIMEOUT: Duration = Duration::from_secs(5);
pub const USB_CLASS_HUB: u8 = 0x09;

const ACCESSORY_PIDS: std::ops::RangeInclusive<u16> = 0x2D00..=0x2D05;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AccessoryStrings {
    pub manufacturer: &'static str,
    pub model: &'static str,
    pub description: &'static str,
    pub version: &'static str,
    pub uri: &'static str,
    pub serial: &'static str,
}

pub const ONEAUTO_STRINGS: AccessoryStrings = AccessoryStrings {
    manufacturer: "Android",
    model: "Android Auto",
    description: "Android Auto",
    version: "2.0.1",
    uri: "https://github.com/",
    serial: "ONEAUTO0001",
};

/// A device that has already switched to accessory mode.
pub fn is_accessory(vid: u16, pid: u16) -> bool {
    vid == GOOGLE_VID && ACCESSORY_PIDS.contains(&pid)
}

/// Whether a device of this USB class is worth probing for AOAP (hubs never are).
pub fn is_candidate(device_class: u8) -> bool {
    device_class != USB_CLASS_HUB
}

/// The AOAP protocol version from a GET_PROTOCOL reply: exactly 2 bytes, little-endian, at least 1.
pub fn parse_protocol(reply: &[u8]) -> Option<u16> {
    let [lo, hi] = reply else { return None };
    let version = u16::from_le_bytes([*lo, *hi]);
    (version >= 1).then_some(version)
}

/// The six SEND_STRING requests as (wIndex, UTF-8 bytes with a trailing NUL).
pub fn string_requests(s: &AccessoryStrings) -> [(u16, Vec<u8>); 6] {
    let nul = |text: &str| {
        let mut bytes = text.as_bytes().to_vec();
        bytes.push(0);
        bytes
    };
    [
        (0, nul(s.manufacturer)),
        (1, nul(s.model)),
        (2, nul(s.description)),
        (3, nul(s.version)),
        (4, nul(s.uri)),
        (5, nul(s.serial)),
    ]
}

/// How long a device that answered "not a phone" is left alone before it is probed again.
pub const SKIP_NOT_PHONE_FOR: Duration = Duration::from_secs(30);

/// Remembers devices that are not phones, so keyboards and disks are not opened and sent
/// vendor requests every round. Entries expire, in case a phone was merely slow to answer.
#[derive(Debug, Default)]
pub struct ProbeCache {
    skip_until: std::collections::HashMap<String, std::time::Instant>,
}

impl ProbeCache {
    pub fn should_probe(&self, key: &str, now: std::time::Instant) -> bool {
        self.skip_until.get(key).is_none_or(|until| now >= *until)
    }

    pub fn not_a_phone(&mut self, key: &str, now: std::time::Instant) {
        self.skip_until.insert(key.to_string(), now + SKIP_NOT_PHONE_FOR);
    }

    /// Drops entries for devices that are no longer plugged in.
    pub fn forget_missing(&mut self, present: &[String]) {
        self.skip_until.retain(|key, _| present.contains(key));
    }
}
