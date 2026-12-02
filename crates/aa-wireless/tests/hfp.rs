// SPDX-License-Identifier: GPL-3.0-or-later
//! The HFP hands-free side: the service-level connection (docs/protocol/wireless.md section 2.4) and, from M5b, calls,
//! codecs, volume and recents (docs/design/bluetooth-calls-and-music.md section 3).
use std::time::{Duration, Instant};

use aa_wireless::hfp::*;

fn lines(s: &[&str]) -> Vec<String> {
    s.iter().map(|x| x.to_string()).collect()
}

const ANDROID_CIND: &str = r#"+CIND: ("call",(0,1)),("callsetup",(0-3)),("service",(0-1)),("signal",(0-5)),("roam",(0,1)),("battchg",(0-5)),("callheld",(0-2))"#;

/// Android's gateway: three-way, EC/NR, in-band ring, reject, enhanced call status and control, extended errors and
/// codec negotiation (bits 0, 1, 3, 5, 6, 7, 8, 9).
const ANDROID_BRSF: u32 = 0b11_1110_1011;

/// The phone's side of the link, with a clock that stands still unless a test moves it.
struct Ag {
    hf: Hf,
    t: Instant,
}

impl Ag {
    fn new(msbc: bool) -> Ag {
        let t = Instant::now();
        Ag { hf: Hf::new(msbc, t), t }
    }
    fn line(&mut self, l: &str) -> Vec<String> {
        self.hf.on_line(l, self.t)
    }
    fn ok(&mut self) -> Vec<String> {
        self.line("OK")
    }
    fn cmd(&mut self, c: Command) -> Vec<String> {
        self.hf.command(c, self.t)
    }
    /// Through the SLC and the commands after it, with the AG's features `brsf`.
    fn up(msbc: bool, brsf: u32) -> Ag {
        let mut a = Ag::new(msbc);
        a.hf.hello();
        a.line(&format!("+BRSF: {brsf}"));
        let mut sent = a.ok();
        while let Some(c) = sent.pop() {
            if c.starts_with("AT+CIND=?") {
                a.line(ANDROID_CIND);
            } else if c.starts_with("AT+CIND?") {
                a.line("+CIND: 0,0,1,4,0,5,0");
            }
            sent = a.ok();
        }
        assert!(a.hf.established());
        a
    }
}

#[test]
fn slc_sequence_cvsd() {
    let mut a = Ag::new(false);
    assert_eq!(a.hf.hello(), "AT+BRSF=52\r", "CLI, remote volume and enhanced call status; no codec negotiation");
    assert!(a.line(&format!("+BRSF: {ANDROID_BRSF}")).is_empty());
    assert_eq!(a.ok(), lines(&["AT+CIND=?\r"]), "no AT+BAC without mSBC");
    assert!(a.line(ANDROID_CIND).is_empty());
    assert_eq!(a.ok(), lines(&["AT+CIND?\r"]));
    assert!(a.line("+CIND: 0,0,1,4,0,5,0").is_empty());
    assert!(!a.hf.established());
    assert_eq!(a.ok(), lines(&["AT+CMER=3,0,0,1\r"]));
    assert!(!a.hf.established());
    assert_eq!(a.ok(), lines(&["AT+CLIP=1\r"]));
    assert!(a.hf.established());
    assert_eq!(a.ok(), lines(&["AT+VGS=15\r"]));
    assert_eq!(a.ok(), lines(&["AT+VGM=15\r"]));
    assert_eq!(a.ok(), lines(&["AT+CLCC\r"]), "the AG has enhanced call status");
    assert!(a.ok().is_empty());
    assert_eq!(a.hf.codec(), CODEC_CVSD);
}

#[test]
fn slc_with_codec_negotiation() {
    let mut a = Ag::new(true);
    assert_eq!(a.hf.hello(), "AT+BRSF=180\r", "codec negotiation with mSBC");
    a.line(&format!("+BRSF: {ANDROID_BRSF}"));
    assert_eq!(a.ok(), lines(&["AT+BAC=1,2\r"]));
    assert_eq!(a.ok(), lines(&["AT+CIND=?\r"]));
}

#[test]
fn no_bac_when_the_ag_lacks_codec_negotiation() {
    let mut a = Ag::new(true);
    a.hf.hello();
    a.line("+BRSF: 0");
    assert_eq!(a.ok(), lines(&["AT+CIND=?\r"]));
}

#[test]
fn no_clcc_without_enhanced_call_status() {
    let mut a = Ag::up(false, 0);
    assert!(a.line("+CIEV: 2,2").is_empty(), "nothing to ask a phone without AT+CLCC");
    assert_eq!(a.hf.state().call.setup, Setup::Dialling);
}

#[test]
fn sdp_features_match_brsf() {
    assert_eq!(sdp_features(false), 0x14);
    assert_eq!(sdp_features(true), 0x34, "wideband speech with mSBC");
}

#[test]
fn answers_ag_brsf() {
    let mut a = Ag::new(false);
    assert_eq!(a.line("AT+BRSF=1023"), lines(&["\r\n+BRSF: 52\r\n", "\r\nOK\r\n"]));
    assert!(!a.hf.established());
}

#[test]
fn answers_chld_test() {
    let mut a = Ag::new(false);
    assert_eq!(a.line("AT+CHLD=?"), lines(&["\r\n+CHLD: (0)\r\n", "\r\nOK\r\n"]));
}

#[test]
fn unknown_command_gets_error() {
    let mut a = Ag::new(false);
    assert_eq!(a.line("AT+XYZZY=1"), lines(&["\r\nERROR\r\n"]));
    assert_eq!(a.line("AT+BCS=2"), lines(&["\r\nERROR\r\n"]));
}

#[test]
fn incoming_call_ring_clip_answer() {
    let mut a = Ag::up(false, ANDROID_BRSF);
    assert_eq!(a.line("+CIEV: 2,1"), lines(&["AT+CLCC\r"]), "callsetup is the AG's second indicator");
    assert!(a.line("RING").is_empty());
    assert!(a.line(r#"+CLIP: "+4915112345678",145"#).is_empty());
    let s = a.hf.state();
    assert_eq!(s.call.setup, Setup::Incoming);
    assert_eq!(s.call.number.as_deref(), Some("+4915112345678"));
    assert!(a.cmd(Command::Answer).is_empty(), "waits for the CLCC's answer");
    assert_eq!(a.ok(), lines(&["ATA\r"]), "an empty CLCC list keeps the CLIP number");
    assert!(a.ok().is_empty());
    a.line("+CIEV: 1,1");
    a.line("+CIEV: 2,0");
    let c = a.hf.state().call;
    assert!(c.active);
    assert_eq!(c.setup, Setup::None);
    assert_eq!(c.number.as_deref(), Some("+4915112345678"), "the number stays for the call");
}

#[test]
fn ring_alone_is_an_incoming_call() {
    let mut a = Ag::up(false, 0);
    a.line("RING");
    assert_eq!(a.hf.state().call.setup, Setup::Incoming);
}

#[test]
fn call_end_clears_the_number() {
    let mut a = Ag::up(false, 0);
    a.line("+CIEV: 2,1");
    a.line(r#"+CLIP: "5551234",129"#);
    a.line("+CIEV: 2,0");
    assert_eq!(a.hf.state().call, Call::default(), "declined: idle again, no number");
}

#[test]
fn hang_up_and_answer_only_when_they_mean_something() {
    let mut a = Ag::up(false, 0);
    assert!(a.cmd(Command::Answer).is_empty(), "nothing to answer");
    assert!(a.cmd(Command::HangUp).is_empty(), "nothing to end");
    a.line("+CIEV: 2,1");
    assert_eq!(a.cmd(Command::HangUp), lines(&["AT+CHUP\r"]), "declines the incoming call");
    a.ok();
    a.line("+CIEV: 2,0");
    a.line("+CIEV: 1,1");
    assert!(a.cmd(Command::Answer).is_empty(), "already active");
    assert_eq!(a.cmd(Command::HangUp), lines(&["AT+CHUP\r"]));
}

#[test]
fn dial_validates_the_number() {
    let mut a = Ag::up(false, 0);
    for bad in ["", "12a", "1+2", "12 3", "1;ATA", "+", &"9".repeat(33)] {
        assert!(a.cmd(Command::Dial(bad.into())).is_empty(), "{bad:?}");
    }
    assert_eq!(a.cmd(Command::Dial("+49*31#".into())), lines(&["ATD+49*31#;\r"]));
    a.ok();
    a.line("+CIEV: 2,2");
    let c = a.hf.state().call;
    assert_eq!((c.setup, c.number.as_deref()), (Setup::Dialling, Some("+49*31#")));
    assert!(a.cmd(Command::Dial("123".into())).is_empty(), "not while a call is being set up");
}

#[test]
fn a_refused_dial_leaves_no_number() {
    let mut a = Ag::up(false, 0);
    a.cmd(Command::Dial("123".into()));
    a.line("ERROR");
    assert_eq!(a.hf.state().call, Call::default());
}

#[test]
fn dtmf_only_in_a_call() {
    let mut a = Ag::up(false, 0);
    assert!(a.cmd(Command::Dtmf('5')).is_empty());
    a.line("+CIEV: 1,1");
    assert_eq!(a.cmd(Command::Dtmf('#')), lines(&["AT+VTS=#\r"]));
    a.ok();
    assert!(a.cmd(Command::Dtmf('x')).is_empty());
    assert!(a.cmd(Command::Dtmf(';')).is_empty());
}

#[test]
fn clcc_fills_the_number_of_a_call_the_phone_dialled() {
    let mut a = Ag::up(false, ANDROID_BRSF);
    assert_eq!(a.line("+CIEV: 2,2"), lines(&["AT+CLCC\r"]));
    assert!(a.line(r#"+CLCC: 1,0,2,0,0,"0301234567",129"#).is_empty());
    assert_eq!(a.hf.state().call.number, None, "taken at the OK");
    a.ok();
    assert_eq!(a.hf.state().call.number.as_deref(), Some("0301234567"));
    a.line("+CIEV: 2,3");
    assert_eq!(a.hf.state().call.setup, Setup::Alerting);
}

#[test]
fn only_one_clcc_waits_at_a_time() {
    let mut a = Ag::up(false, ANDROID_BRSF);
    assert_eq!(a.line("+CIEV: 2,2"), lines(&["AT+CLCC\r"]));
    assert!(a.line("+CIEV: 2,3").is_empty());
    assert!(a.line("+CIEV: 1,1").is_empty());
    assert_eq!(a.ok(), lines(&["AT+CLCC\r"]), "one more for the changes since");
    assert!(a.ok().is_empty());
}

#[test]
fn ciev_follows_the_ag_indicator_order() {
    let mut a = Ag::new(false);
    a.hf.hello();
    a.ok();
    a.line(r#"+CIND: ("service",(0,1)),("callsetup",(0-3)),("call",(0,1))"#);
    a.ok();
    a.line("+CIND: 1,0,1");
    a.ok();
    a.ok();
    assert!(a.hf.state().call.active, "call=1 from CIND? at the SLC");
    a.line("+CIEV: 2,1");
    assert_eq!(a.hf.state().call.setup, Setup::Incoming);
    a.line("+CIEV: 3,0");
    assert!(!a.hf.state().call.active);
    for junk in ["+CIEV: 9,1", "+CIEV: 0,1", "+CIEV: x,y", "+CIEV:", "+CIEV: 2"] {
        a.line(junk);
    }
    assert_eq!(a.hf.state().call.setup, Setup::Incoming);
}

#[test]
fn bcs_confirms_an_offered_codec() {
    let mut a = Ag::up(true, ANDROID_BRSF);
    assert_eq!(a.line("+BCS: 2"), lines(&["AT+BCS=2\r"]));
    assert_eq!(a.hf.codec(), CODEC_CVSD, "taken at the OK");
    a.ok();
    assert_eq!(a.hf.codec(), CODEC_MSBC);
    assert_eq!(a.line("+BCS:1"), lines(&["AT+BCS=1\r"]));
    a.ok();
    assert_eq!(a.hf.codec(), CODEC_CVSD);
}

#[test]
fn bcs_for_a_codec_not_offered_sends_bac_again() {
    let mut a = Ag::up(false, ANDROID_BRSF);
    assert_eq!(a.line("+BCS: 2"), lines(&["AT+BAC=1\r"]));
    a.ok();
    assert_eq!(a.hf.codec(), CODEC_CVSD);
    let mut a = Ag::up(true, ANDROID_BRSF);
    assert_eq!(a.line("+BCS: 7"), lines(&["AT+BAC=1,2\r"]));
}

#[test]
fn gains_from_the_ag() {
    let mut a = Ag::up(false, 0);
    assert_eq!(a.hf.gains(), (15, 15));
    a.line("+VGS: 7");
    a.line("+VGM=3");
    assert_eq!(a.hf.gains(), (7, 3));
    a.line("+VGS: 99");
    a.line("+VGM: -1");
    assert_eq!(a.hf.gains(), (15, 3), "over the top is the top; garbage is ignored");
}

#[test]
fn one_command_at_a_time() {
    let mut a = Ag::up(false, 0);
    a.line("+CIEV: 1,1");
    assert_eq!(a.cmd(Command::Dtmf('1')), lines(&["AT+VTS=1\r"]));
    assert!(a.cmd(Command::Dtmf('2')).is_empty());
    assert!(a.cmd(Command::HangUp).is_empty());
    assert_eq!(a.ok(), lines(&["AT+VTS=2\r"]));
    assert_eq!(a.line("ERROR"), lines(&["AT+CHUP\r"]), "an ERROR frees the queue too");
    assert!(a.line("+CME ERROR: 3").is_empty());
    assert_eq!(a.hf.queued(), 0);
}

#[test]
fn queue_is_bounded() {
    let mut a = Ag::up(false, 0);
    a.line("+CIEV: 1,1");
    for _ in 0..100 {
        a.cmd(Command::Dtmf('9'));
    }
    assert!(a.hf.queued() <= MAX_QUEUE, "{} queued", a.hf.queued());
}

#[test]
fn a_command_with_no_answer_times_out_in_10s() {
    let mut a = Ag::up(false, 0);
    a.line("+CIEV: 1,1");
    a.cmd(Command::Dtmf('1'));
    a.cmd(Command::Dtmf('2'));
    assert!(a.hf.tick(a.t + Duration::from_secs(9)).is_empty());
    assert_eq!(a.hf.tick(a.t + COMMAND_TIMEOUT), lines(&["AT+VTS=2\r"]));
}

#[test]
fn commands_before_the_slc_are_dropped() {
    let mut a = Ag::new(false);
    a.hf.hello();
    assert!(a.cmd(Command::Dial("123".into())).is_empty());
    assert!(a.cmd(Command::FetchRecents).is_empty());
    assert_eq!(a.hf.queued(), 0);
}

fn list(a: &mut Ag, store: &str, entries: &[&str]) {
    assert_eq!(a.ok(), lines(&[&format!("AT+CPBS=\"{store}\"\r")]));
    assert_eq!(a.ok(), lines(&["AT+CPBR=?\r"]));
    a.line(&format!("+CPBR: (1-{}),40,24", entries.len()));
    let read = a.ok();
    if entries.is_empty() {
        assert!(read.is_empty(), "an empty list is not read");
        return;
    }
    assert_eq!(read, lines(&[&format!("AT+CPBR=1,{}\r", entries.len())]));
    for e in entries {
        a.line(e);
    }
}

/// Android's AtPhonebook: the memories it offers, as `AT+CPBS=?` answers (the maintainer's O-6).
const ANDROID_CPBS: &str = r#"+CPBS: ("ME","SM","DC","RC","MC")"#;

/// The fetch starts by asking which memories the phone offers (O-6), then reads the call lists it has.
fn fetch(a: &mut Ag) {
    assert_eq!(a.cmd(Command::FetchRecents), lines(&["AT+CPBS=?\r"]));
    a.line(ANDROID_CPBS);
}

#[test]
fn recents_fetch_sequence() {
    let mut a = Ag::up(false, 0);
    fetch(&mut a);
    assert_eq!(a.ok(), lines(&["AT+CPBS=\"MC\"\r"]));
    assert!(a.line(r#"+CPBR: 1,"5550001",129,"Alice""#).is_empty(), "no read was asked for: ignored");
    assert_eq!(a.ok(), lines(&["AT+CPBR=?\r"]));
    a.line("+CPBR: (1-2),40,24");
    assert_eq!(a.ok(), lines(&["AT+CPBR=1,2\r"]));
    a.line(r#"+CPBR: 1,"5550001",129,"Alice""#);
    a.line(r#"+CPBR: 2,"+15550002",145,"""#);
    list(&mut a, "RC", &[r#"+CPBR: 1,"5550003",129,"Doe, John",2026/11/28"#]);
    list(&mut a, "DC", &[]);
    assert!(a.ok().is_empty(), "done");
    let r = a.hf.state().recents;
    assert_eq!(r[MISSED], [Recent { number: "5550001".into(), name: Some("Alice".into()) }, Recent { number: "+15550002".into(), name: None }]);
    assert_eq!(r[RECEIVED], [Recent { number: "5550003".into(), name: Some("Doe, John".into()) }], "a comma inside quotes");
    assert!(r[DIALLED].is_empty());
    assert_eq!(a.hf.state().history, History::Shared);
}

#[test]
fn recents_capped_and_denied_lists_skipped() {
    let mut a = Ag::up(false, 0);
    assert_eq!(a.cmd(Command::FetchRecents), lines(&["AT+CPBS=?\r"]));
    assert_eq!(a.line("ERROR"), lines(&["AT+CPBS=\"MC\"\r"]), "no answer to which memories: each list is asked for");
    assert_eq!(a.line("ERROR"), lines(&["AT+CPBS=\"RC\"\r"]), "missed denied: the next list");
    a.ok();
    a.line("+CPBR: (1-500),40,24");
    assert_eq!(a.ok(), lines(&[&format!("AT+CPBR=1,{MAX_RECENTS}\r")]));
    for i in 0..30 {
        a.line(&format!(r#"+CPBR: {i},"{i}",129,"""#));
    }
    a.ok();
    assert_eq!(a.hf.state().recents[RECEIVED].len(), MAX_RECENTS);
    assert!(a.cmd(Command::FetchRecents).is_empty(), "one fetch at a time");
}

/// The maintainer's O-6: only the call lists the phone says it has are asked for.
#[test]
fn recents_only_from_the_memories_the_phone_offers() {
    let mut a = Ag::up(false, 0);
    a.cmd(Command::FetchRecents);
    a.line(r#"+CPBS: ("ME","SM","DC")"#);
    list(&mut a, "DC", &[r#"+CPBR: 1,"5550009",129,"Bob""#]);
    assert!(a.ok().is_empty(), "done: no MC or RC asked for");
    assert_eq!(a.hf.state().recents[DIALLED].len(), 1);
    // A phone with no call history memory at all.
    let mut a = Ag::up(false, 0);
    a.cmd(Command::FetchRecents);
    a.line(r#"+CPBS: ("ME","SM")"#);
    assert!(a.ok().is_empty());
    assert_eq!(a.hf.state().history, History::NotOffered);
}

/// The maintainer's O-6, Android's AtPhonebook: the lists' sizes come without asking, but reading them needs the
/// phonebook access the user grants the car on the phone. Refused (unticked at pairing): ERROR, and the history is
/// marked as not shared. Not asked yet: the phone asks its user and answers nothing; the read times out, the phone
/// refuses the next lists' reads while it waits, and the history is marked as waiting for an answer; the late answer
/// changes nothing; once allowed, the next fetch reads it.
#[test]
fn call_history_withheld_by_the_phone_says_so() {
    let mut a = Ag::up(false, 0);
    fetch(&mut a);
    let mut sent = a.ok();
    for store in ["MC", "RC", "DC"] {
        assert_eq!(sent, lines(&[&format!("AT+CPBS=\"{store}\"\r")]));
        assert_eq!(a.ok(), lines(&["AT+CPBR=?\r"]));
        a.line("+CPBR: (1-12),30,30");
        assert_eq!(a.ok(), lines(&["AT+CPBR=1,12\r"]));
        sent = a.line("+CME ERROR: 0");
    }
    assert!(sent.is_empty(), "done");
    assert_eq!(a.hf.state().history, History::NotShared);
    // Not asked yet.
    let mut a = Ag::up(false, 0);
    fetch(&mut a);
    assert_eq!(a.ok(), lines(&["AT+CPBS=\"MC\"\r"]));
    a.ok();
    a.line("+CPBR: (1-12),30,30");
    assert_eq!(a.ok(), lines(&["AT+CPBR=1,12\r"]));
    a.t += COMMAND_TIMEOUT;
    assert_eq!(a.hf.tick(a.t), lines(&["AT+CPBS=\"RC\"\r"]), "no answer while the phone asks: the next list");
    a.ok();
    a.line("+CPBR: (1-3),30,30");
    a.ok();
    assert_eq!(a.line("+CME ERROR: 3"), lines(&["AT+CPBS=\"DC\"\r"]));
    a.ok();
    a.line("+CPBR: (1-1),30,30");
    a.ok();
    a.line("+CME ERROR: 3");
    assert_eq!(a.hf.state().history, History::NoAnswer);
    a.line(r#"+CPBR: 1,"5550001",129,"Alice""#); // the user allowed it: the first read's answer, too late
    a.ok();
    assert!(a.hf.state().recents.iter().all(Vec::is_empty));
    fetch(&mut a);
    list(&mut a, "MC", &[r#"+CPBR: 1,"5550001",129,"Alice""#]);
    list(&mut a, "RC", &[r#"+CPBR: 1,"5550002",129,"""#]);
    list(&mut a, "DC", &[]);
    assert_eq!(a.hf.state().history, History::Shared, "allowed: the next fetch reads it");
    assert_eq!(a.hf.state().recents[MISSED].len(), 1);
}

#[test]
fn parsed_fields_are_bounded() {
    let mut a = Ag::up(false, 0);
    a.line("+CIEV: 2,1");
    a.line(&format!(r#"+CLIP: "{}",129,,,"{}""#, "1".repeat(200), "N".repeat(500)));
    let c = a.hf.state().call;
    assert_eq!(c.number.map(|n| n.len()), Some(MAX_NUMBER));
    assert_eq!(c.name.map(|n| n.chars().count()), Some(MAX_NAME));
    a.line("+CLIP: \"12-34 (56)\u{1}\",129");
    assert_eq!(a.hf.state().call.number.as_deref(), Some("123456"), "only dial characters");
}

#[test]
fn line_reader_splits_and_drops_lf() {
    let mut r = LineReader::default();
    assert_eq!(r.push(b"\r\n+BRSF: 8").unwrap(), Vec::<String>::new());
    assert_eq!(r.push(b"71\r\n\r\nOK\r\nRI").unwrap(), lines(&["+BRSF: 871", "OK"]));
    assert_eq!(r.push(b"NG\r").unwrap(), lines(&["RING"]));
}

#[test]
fn slc_line_over_512_bytes_drops_link() {
    let mut r = LineReader::default();
    assert_eq!(r.push(&[b'A'; 512]).unwrap(), Vec::<String>::new());
    assert_eq!(r.push(b"\r").unwrap().len(), 1);
    let mut r = LineReader::default();
    assert!(r.push(&[b'A'; 300]).is_ok());
    assert_eq!(r.push(&[b'A'; 213]), Err(HfpError::TooLong));
    // Also inside a single push that holds a whole over-long line.
    let mut r = LineReader::default();
    let mut long = vec![b'A'; 513];
    long.push(b'\r');
    assert_eq!(r.push(&long), Err(HfpError::TooLong));
}

#[test]
fn random_lines_and_commands_never_panic() {
    let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut rnd = move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    // Bias the bytes towards AT syntax so lines reach every parser.
    const WORDS: &[&str] = &[
        "AT", "+", "=", "?", ",", ":", "\r", "\n", "OK", "ERROR", "+CME ERROR", "+BRSF", "+CIND", "+CIEV", "RING", "+CLIP",
        "+CLCC", "+BCS", "+VGS", "+VGM", "+CPBR", "(", ")", "-", "\"", "0", "1", "2", "3", "7", "99", " ", "\u{ff}", "é",
    ];
    let t0 = Instant::now();
    for round in 0..10_000u64 {
        let n = (rnd() % 40) as usize;
        let mut buf = Vec::new();
        for _ in 0..n {
            if rnd() % 4 == 0 {
                buf.push(rnd() as u8);
            } else {
                buf.extend_from_slice(WORDS[(rnd() as usize) % WORDS.len()].as_bytes());
            }
        }
        let mut hf = Hf::new(round % 2 == 0, t0);
        hf.hello();
        let mut r = LineReader::default();
        let mut t = t0;
        for chunk in buf.chunks(1 + (rnd() % 7) as usize) {
            match r.push(chunk) {
                Ok(ls) => ls.iter().for_each(|l| {
                    hf.on_line(l, t);
                }),
                Err(_) => break,
            }
            let c = match rnd() % 6 {
                0 => Command::Answer,
                1 => Command::HangUp,
                2 => Command::Dial(String::from_utf8_lossy(chunk).into_owned()),
                3 => Command::Dtmf(char::from(chunk[0])),
                4 => Command::FetchRecents,
                _ => Command::Dtmf('1'),
            };
            hf.command(c, t);
            t += Duration::from_millis(rnd() % 4000);
            hf.tick(t);
        }
        let s = hf.state();
        assert!(s.call.number.is_none_or(|n| n.len() <= MAX_NUMBER));
        assert!(s.call.name.is_none_or(|n| n.chars().count() <= MAX_NAME));
        assert!(s.recents.iter().all(|r| r.len() <= MAX_RECENTS));
        assert!(hf.queued() <= MAX_QUEUE);
        // The indicators stay bounded however the lines go (round 2, G).
        assert!(hf.indicators().len() <= 20);
        let _ = (hf.indicator("signal"), hf.indicator("call"));
    }
}

/// The research (round 2, G): the phone's indicators, which the SLC asks for anyway: their names from `+CIND=?`, their
/// values from `+CIND?`, and each `+CIEV` update (1-based), for signal bars and the call state on Home. Out-of-range
/// indexes and junk change nothing; at most 20 indicators.
#[test]
fn indicators_named_read_and_updated() {
    let t = Instant::now();
    let mut s = Hf::new(false, t);
    s.hello();
    s.on_line("OK", t);
    s.on_line(r#"+CIND: ("service",(0,1)),("call",(0,1)),("callsetup",(0-3)),("callheld",(0-2)),("signal",(0-5)),("roam",(0,1)),("battchg",(0-5))"#, t);
    s.on_line("OK", t);
    s.on_line("+CIND: 1,0,0,0,4,0,5", t);
    s.on_line("OK", t);
    assert_eq!((s.indicator("signal"), s.indicator("battchg"), s.indicator("call")), (Some(4), Some(5), Some(0)));
    s.on_line("+CIEV: 2,1", t);
    s.on_line("+CIEV: 5,2", t);
    assert_eq!((s.indicator("call"), s.indicator("signal")), (Some(1), Some(2)));
    for junk in ["+CIEV: 99,1", "+CIEV: 0,1", "+CIEV: x", "+CIEV: 3,300", "+CIND: 9,9,9"] {
        s.on_line(junk, t);
    }
    assert_eq!((s.indicator("call"), s.indicator("callsetup")), (Some(1), Some(0)), "junk changes nothing");
    assert_eq!(s.indicator("nonesuch"), None);
    let mut many = Hf::new(false, t);
    many.hello();
    many.on_line("OK", t);
    many.on_line(&format!("+CIND: {}", (0..40).map(|i| format!("(\"i{i}\",(0,1))")).collect::<Vec<_>>().join(",")), t);
    assert_eq!(many.indicators().len(), 20);
}
