// SPDX-License-Identifier: GPL-3.0-or-later
//! The ELM327 dialogue against recorded and synthetic transcripts, the unusual replies, and random bytes.

mod common;

use common::{Noise, Rng, Script, can_car};
use oneauto_obd::elm::{Elm, Error, MAX_REPLY, Which};
use oneauto_obd::reply::{classify, messages};

const INIT: [&str; 7] = ["ATZ", "ATE0", "ATL0", "ATH1", "ATAT1", "ATST32", "ATSP0"];

#[test]
fn init_resets_echo_off_headers_on_protocol_auto() {
    let link = can_car(&[]);
    let sent = link.sent();
    let elm = Elm::connect(link).unwrap();
    assert_eq!(*sent.lock().unwrap(), INIT);
    assert_eq!(elm.version(), "ELM327 v1.5");
    assert!(elm.headers());
}

/// A clone that keeps echoing after ATE0, answers "?" to what its firmware lacks, and pads with NULs and noise
/// after the reset: still an ELM327, and its echo never reaches the parser.
#[test]
fn clone_with_echo_missing_commands_and_noise() {
    let link = Script::new(|cmd| {
        let r = match cmd {
            "ATZ" => "\u{0}\u{0}\u{7f}ELM327 v2.1",
            "ATAT1" | "ATST32" | "ATL0" => "?",
            "0100" => "SEARCHING...\n7E8 06 41 00 98 3B 80 13",
            "0120" => "7E8 06 41 20 80 02 A0 01",
            "0140" => "7E8 06 41 40 40 00 00 00",
            "ATDPN" => "A6",
            "010C" => "7E8 04 41 0C 1A F8",
            c if c.starts_with("AT") => "OK",
            _ => "NO DATA",
        };
        Some(format!("{cmd}\n{r}")) // the echo, each time
    });
    let mut elm = Elm::connect(link).unwrap();
    assert_eq!(elm.version(), "ELM327 v2.1");
    let s = elm.discover().unwrap();
    assert_eq!(elm.protocol(), Some(6));
    for pid in [0x01, 0x04, 0x05, 0x0B, 0x0C, 0x0D, 0x0F, 0x10, 0x11, 0x1C, 0x1F, 0x21, 0x2F, 0x31, 0x33, 0x42] {
        assert!(s.has(pid), "{pid:02X}");
    }
    assert!(!s.has(0x46) && !s.has(0x5E) && !s.has(0x0E));
    assert_eq!(elm.pid(0x0C).unwrap(), [0x1A, 0xF8]);
}

#[test]
fn a_gps_or_silence_is_not_an_elm() {
    let gps = Script::new(|_| Some("$GPGGA,123519,4807.038,N,01131.000,E,1,08,0.9,545.4,M".into()));
    assert_eq!(Elm::connect(gps).err(), Some(Error::NotElm));
    let gps = Script::new(|_| Some("$GPGGA,123519,4807.038,N".into()));
    let sent = gps.sent();
    assert_eq!(Elm::connect(gps).err(), Some(Error::NotElm));
    // ATZ twice (a busy adapter answers the first with STOPPED), then ATI; never a bare CR, which repeats the last command.
    assert_eq!(*sent.lock().unwrap(), ["ATZ", "ATZ", "ATI"]);
    // Silence (or the wrong speed's garbage, with no prompt) to the first ATZ ends it: the next speed is tried sooner.
    let silent = Script::new(|_| None);
    let sent = silent.sent();
    assert_eq!(Elm::connect(silent).err(), Some(Error::NotElm));
    assert_eq!(*sent.lock().unwrap(), ["ATZ"]);
}

#[test]
fn stopped_reset_is_tried_again() {
    let mut first = true;
    let link = Script::new(move |cmd| {
        Some(match cmd {
            "ATZ" if std::mem::take(&mut first) => "STOPPED".into(),
            "ATZ" => "ELM327 v1.4b".into(),
            _ => "OK".into(),
        })
    });
    assert_eq!(Elm::connect(link).unwrap().version(), "ELM327 v1.4b");
}

#[test]
fn ignition_off_is_no_car() {
    for reply in ["SEARCHING...\nUNABLE TO CONNECT", "BUS INIT: ...ERROR", "BUS INIT: ERROR"] {
        let link = Script::table(&[("ATZ", "ELM327 v1.5"), ("0100", reply)]);
        let mut elm = Elm::connect(link).unwrap();
        assert_eq!(elm.discover().err(), Some(Error::NoCar), "{reply}");
    }
}

#[test]
fn unusual_replies() {
    let link = can_car(&[
        ("0100", "7E8 06 41 00 BE 3F A8 13"),
        ("0105", "STOPPED"),
        ("010B", "?"),
        ("010C", "CAN ERROR"),
        ("010F", "7E8 03 41 0F 45 <DATA ERROR"),
        ("0111", "BUFFER FULL"),
    ]);
    let mut elm = Elm::connect(link).unwrap();
    elm.discover().unwrap();
    assert_eq!(elm.pid(0x2F).err(), Some(Error::NoData));
    assert_eq!(elm.pid(0x05).err(), Some(Error::Stopped));
    assert_eq!(elm.pid(0x0B).err(), Some(Error::Unknown));
    assert_eq!(elm.pid(0x0C).err(), Some(Error::Adapter("CAN ERROR".into())));
    assert_eq!(elm.pid(0x0F).err(), Some(Error::Adapter("7E8 03 41 0F 45 <DATA ERROR".into())), "a bad checksum is not a value");
    assert_eq!(elm.pid(0x11).err(), Some(Error::Adapter("BUFFER FULL".into())));
}

/// Two ECUs answer: support is the union, a value is the engine's (the lowest address).
#[test]
fn multi_ecu_support_and_values() {
    let link = can_car(&[
        ("0100", "7E9 06 41 00 80 00 00 01\n7E8 06 41 00 BE 3F A8 12"),
        ("0120", "7E9 06 41 20 00 00 00 01"),
        ("0140", "7E9 06 41 40 00 00 00 00"),
        ("010D", "7E9 03 41 0D 32\n7E8 03 41 0D 30"),
    ]);
    let sent = link.sent();
    let mut elm = Elm::connect(link).unwrap();
    let s = elm.discover().unwrap();
    assert!(s.has(0x01) && s.has(0x0D) && s.has(0x20) && s.has(0x40));
    assert_eq!(elm.pid(0x0D).unwrap(), [0x30]);
    assert!(sent.lock().unwrap().contains(&"0140".to_string()), "the 7E9's bit 0x20 asks for 0x40's range");
    assert!(!sent.lock().unwrap().contains(&"0160".to_string()));
}

#[test]
fn a_reply_for_another_pid_is_never_taken() {
    let mut elm = Elm::connect(can_car(&[("010D", "7E8 04 41 0C 1A F8")])).unwrap();
    assert_eq!(elm.pid(0x0D).err(), Some(Error::NoData));
}

/// A clone that says OK to ATH1 and sends no headers anyway.
#[test]
fn headers_ignored_by_a_clone() {
    let mut elm = Elm::connect(can_car(&[("0100", "41 00 BE 3F A8 13"), ("010C", "41 0C 1A F8")])).unwrap();
    assert!(elm.discover().unwrap().has(0x0C));
    assert_eq!(elm.pid(0x0C).unwrap(), [0x1A, 0xF8]);
}

#[test]
fn can_29_bit() {
    let link = Script::table(&[("ATZ", "ELM327 v1.5"), ("ATDPN", "A7"), ("0100", "18 DA F1 10 06 41 00 98 18 00 01"), ("010C", "18DAF1100441 0C1AF8")]);
    let mut elm = Elm::connect(link).unwrap();
    elm.discover().unwrap();
    assert_eq!(elm.protocol(), Some(7));
    assert_eq!(elm.pid(0x0C).unwrap(), [0x1A, 0xF8]);
}

/// ISO 9141-2 (K-line): the slow init's lines, three header bytes and a checksum.
#[test]
fn iso9141_with_bus_init() {
    let link = Script::table(&[
        ("ATZ", "ELM327 v1.5"),
        ("ATDPN", "A3"),
        ("0100", "BUS INIT: ...OK\n48 6B 10 41 00 BE 3E B8 11 CA"),
        ("010C", "48 6B 10 41 0C 1A F8 2F"),
        ("03", "48 6B 10 43 01 04 01 13 00 00 E4\n48 6B 10 43 02 02 00 00 00 00 FF"),
    ]);
    let mut elm = Elm::connect(link).unwrap();
    assert!(elm.discover().unwrap().has(0x0C));
    assert_eq!(elm.protocol(), Some(3));
    assert_eq!(elm.pid(0x0C).unwrap(), [0x1A, 0xF8]);
    assert_eq!(elm.codes(Which::Stored).unwrap(), ["P0104", "P0113", "P0202"]);
}

/// Four codes in two CAN frames (ISO-TP first and consecutive frames), one of them a network (U) code.
#[test]
fn multi_frame_codes() {
    let link = can_car(&[("03", "7E8 10 0A 43 04 01 23 01 24\n7E8 21 02 01 C1 23 00 00 00")]);
    let mut elm = Elm::connect(link).unwrap();
    assert_eq!(elm.codes(Which::Stored).unwrap(), ["P0123", "P0124", "P0201", "U0123"]);
}

#[test]
fn multi_ecu_codes_and_pending() {
    let link = can_car(&[("03", "7E8 04 43 01 04 01\n7E9 04 43 01 07 00\n7EA 02 43 00"), ("07", "7E8 02 47 00"), ("04", "7E8 01 44")]);
    let sent = link.sent();
    let mut elm = Elm::connect(link).unwrap();
    assert_eq!(elm.codes(Which::Stored).unwrap(), ["P0401", "P0700"]);
    assert_eq!(elm.codes(Which::Pending).unwrap(), Vec::<String>::new());
    assert!(!sent.lock().unwrap().contains(&"04".to_string()), "nothing clears unasked");
    elm.clear_codes().unwrap();
    assert_eq!(sent.lock().unwrap().last().unwrap(), "04");
}

#[test]
fn codes_when_none_and_car_says_no_data() {
    let mut elm = Elm::connect(can_car(&[])).unwrap();
    assert_eq!(elm.codes(Which::Stored).unwrap(), Vec::<String>::new(), "NO DATA to mode 03: no codes");
}

/// Headers refused ("?"): CAN's numbered multi-frame lines, after the byte count.
#[test]
fn headerless_numbered_multi_frame() {
    let link = Script::table(&[("ATZ", "ELM327 v1.5"), ("ATH1", "?"), ("03", "00A\n0: 43 04 01 23 01 24\n1: 02 01 C1 23 00 00 00")]);
    let mut elm = Elm::connect(link).unwrap();
    assert!(!elm.headers());
    assert_eq!(elm.codes(Which::Stored).unwrap(), ["P0123", "P0124", "P0201", "U0123"]);
}

#[test]
fn voltage_from_the_adapter() {
    let mut elm = Elm::connect(can_car(&[])).unwrap();
    assert!((elm.voltage().unwrap() - 12.4).abs() < 1e-6);
    let mut elm = Elm::connect(Script::table(&[("ATZ", "ELM327 v1.5"), ("ATRV", "V?")])).unwrap();
    assert!(elm.voltage().is_err());
}

/// An adapter that floods: the reply is cut at MAX_REPLY, and the next command still works.
#[test]
fn a_flood_is_bounded() {
    let mut flooded = false;
    let link = Script::new(move |cmd| {
        Some(match cmd {
            "ATZ" => "ELM327 v1.5".into(),
            "010C" if !std::mem::replace(&mut flooded, true) => "41 0C 1A F8 ".repeat(2000),
            "010C" => "41 0C 1A F8".into(),
            _ => "OK".into(),
        })
    });
    let mut elm = Elm::connect(link).unwrap();
    assert_eq!(elm.pid(0x0C).err(), Some(Error::Overflow));
    assert_eq!(elm.pid(0x0C).unwrap(), [0x1A, 0xF8]);
}

#[test]
fn classify_by_itself() {
    assert_eq!(classify("010C\r7E8 04 41 0C 1A F8\r\r", "010C"), Ok(vec!["7E8 04 41 0C 1A F8".to_string()]));
    assert_eq!(classify("\r\r", "010C"), Err(Error::NoData), "an empty reply");
    assert_eq!(classify("SEARCHING...\rNO DATA", "0100"), Err(Error::NoData));
    assert_eq!(classify("41 0c 1a f8", "010c"), Ok(vec!["41 0C 1A F8".to_string()]), "lower case");
}

/// The adapter is untrusted (WAVE2 rules): random bytes, mostly reply-like, through every call never panic, and every
/// reply stays within MAX_REPLY.
#[test]
fn random_bytes_never_panic() {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    for round in 0..400 {
        let seed = rng.next() | 1;
        let link = Noise(Rng(seed), Default::default(), if round % 7 == 0 { 3 * MAX_REPLY } else { 64 });
        if let Ok(mut elm) = Elm::connect(link) {
            let _ = elm.discover();
            for pid in [0x0C, 0x0D, 0x05, 0x42] {
                let _ = elm.pid(pid);
            }
            let _ = elm.codes(Which::Stored);
            let _ = elm.codes(Which::Pending);
            let _ = elm.voltage();
        }
        const ALPHABET: &[u8] = b"0123456789ABCDEF :\r\n.?<>NODATSPHR";
        let text: String = rng.bytes(200).iter().map(|&b| ALPHABET[b as usize % ALPHABET.len()] as char).collect();
        if let Ok(lines) = classify(&text, "03") {
            assert!(lines.iter().map(String::len).sum::<usize>() <= MAX_REPLY);
            for protocol in [None, Some(3), Some(6), Some(7)] {
                for headers in [false, true] {
                    let _ = messages(&lines, protocol, headers);
                }
            }
        }
    }
}
