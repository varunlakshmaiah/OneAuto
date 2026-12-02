// SPDX-License-Identifier: GPL-3.0-or-later
//! Task 19, the pure parts (R155): SRT and ASS-as-text parsers, text encodings, the cue timeline and external files.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use oneauto::media::subs::{Cue, Cues, decode_text, external_for, parse_ass_text, parse_srt, strip_markup};

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("oneauto-subs-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

fn cue(start_ms: u64, end_ms: u64, text: &str) -> Cue {
    Cue { start_ms, end_ms, text: text.into() }
}

#[test]
fn srt_basic_multiline_and_crlf() {
    let srt = "1\r\n00:00:01,000 --> 00:00:02,500\r\nHello\r\n<i>world</i>\r\n\r\n2\r\n01:02:03,004 --> 01:02:04,000 X1:10 X2:20\r\n<font color=\"red\">Bye</font>\r\n";
    assert_eq!(parse_srt(srt.as_bytes()), [cue(1000, 2500, "Hello\nworld"), cue(3_723_004, 3_724_000, "Bye")]);
}

#[test]
fn srt_dot_millis_and_missing_index() {
    let srt = "\u{feff}00:00:01.5 --> 00:00:02.25\nNo index\n\n\n7\n00:00:03,000 --> 00:00:04,000\n42\n\n";
    assert_eq!(parse_srt(srt.as_bytes()), [cue(1500, 2250, "No index"), cue(3000, 4000, "42")], "a number in the text is text");
}

#[test]
fn srt_skips_broken_blocks() {
    let srt = "1\n00:00:05,000 --> 00:00:04,000\nends before it starts\n\n2\nnot a time --> either\ntext\n\n3\n00:00:01,000 --> 00:00:02,000\n<b></b>\n\n\
               4\n99999999999999999999:00:00,000 --> 99999999999999999999:00:01,000\noverflow\n\n5\n00:00:06,000 --> 00:00:07,000\nkept\n";
    assert_eq!(parse_srt(srt.as_bytes()), [cue(6000, 7000, "kept")]);
}

#[test]
fn ass_dialogue_text_with_commas_and_overrides() {
    let ass = "[Script Info]\nTitle: x\n\n[V4+ Styles]\nFormat: Name, Fontname\nStyle: Default,Arial\n\n[Events]\n\
               Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
               Comment: 0,0:00:00.00,0:00:09.00,Default,,0,0,0,,not shown\n\
               Dialogue: 0,0:00:01.50,0:00:03.00,Default,,0,0,0,,{\\an8\\i1}Well, hello,{\\i0} there\\Nsecond line\\hend\n\
               Dialogue: 0,1:00:00.00,1:00:01.00,Default,,0,0,0,,{\\p1}m 0 0 l 1 1{\\p0}\n";
    assert_eq!(parse_ass_text(ass.as_bytes()), [cue(1500, 3000, "Well, hello, there\nsecond line end")]);
}

#[test]
fn ass_format_order_honoured_and_ssa() {
    // SSA v4 with its Marked field, and a Format line in another order.
    let ssa = "[Events]\nFormat: Marked, Text, End, Start\nDialogue: Marked=0,Hi, a comma,0:00:02.00,0:00:01.00\n";
    assert_eq!(parse_ass_text(ssa.as_bytes()), [], "Text not last: it takes the commas, so the times are lost and the line is dropped");
    let ssa = "[Events]\nFormat: End, Start, Marked, Text\nDialogue: 0:00:02.00,0:00:01.00,Marked=0,Hi, a comma\n";
    assert_eq!(parse_ass_text(ssa.as_bytes()), [cue(1000, 2000, "Hi, a comma")]);
    let no_format = "[Events]\nDialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,Default order\n";
    assert_eq!(parse_ass_text(no_format.as_bytes()), [cue(1000, 2000, "Default order")]);
    let other_section = "[Fonts]\nDialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,not an event\n";
    assert_eq!(parse_ass_text(other_section.as_bytes()), []);
}

#[test]
fn strip_markup_keeps_plain_angles() {
    assert_eq!(strip_markup("<I>a</I> <u>b</u> <s>c</s> <font face=\"x\">d</font> {\\b1}e{\\b0}"), "a b c d e");
    assert_eq!(strip_markup("1 < 2 > 0, <3 and {unclosed"), "1 < 2 > 0, <3 and {unclosed");
    assert_eq!(strip_markup("<bogus>x</bogus>"), "<bogus>x</bogus>");
}

#[test]
fn cp1252_and_utf16_files() {
    assert_eq!(decode_text(b"caf\xe9 \x80 \x93quoted\x94 \x81"), "café € “quoted” \u{fffd}", "not UTF-8: Windows-1252");
    assert_eq!(decode_text("caf\u{e9}".as_bytes()), "café");
    assert_eq!(decode_text(b"\xef\xbb\xbfbom"), "bom");
    let le: Vec<u8> = [0xff, 0xfe].into_iter().chain("é1\n".encode_utf16().flat_map(u16::to_le_bytes)).collect();
    let be: Vec<u8> = [0xfe, 0xff].into_iter().chain("é1\n".encode_utf16().flat_map(u16::to_be_bytes)).collect();
    assert_eq!((decode_text(&le), decode_text(&be)), ("é1\n".to_string(), "é1\n".to_string()));
    assert_eq!(decode_text(&le[..le.len() - 1]), "é1", "an odd last byte is dropped");
    assert_eq!(decode_text(&[0xff, 0xfe, 0x00, 0xd8]), "\u{fffd}", "a lone surrogate");
    // A whole SRT in UTF-16LE.
    let srt: Vec<u8> = [0xff, 0xfe].into_iter().chain("00:00:01,000 --> 00:00:02,000\r\nÜber\r\n".encode_utf16().flat_map(u16::to_le_bytes)).collect();
    assert_eq!(parse_srt(&srt), [cue(1000, 2000, "Über")]);
}

#[test]
fn cue_text_has_no_controls() {
    let srt = b"00:00:01,000 --> 00:00:02,000\na\0b\x07c\td\x1b[31m\n";
    assert_eq!(parse_srt(srt), [cue(1000, 2000, "abc d[31m")]);
}

#[test]
fn cues_at_overlap_shows_latest() {
    let mut cues = Cues::from(vec![cue(0, 10_000, "long sign"), cue(2000, 3000, "dialogue"), cue(2000, 2500, "same start, later")]);
    assert_eq!(cues.at(1000), Some("long sign"));
    assert_eq!(cues.at(2200), Some("same start, later"));
    assert_eq!(cues.at(2700), Some("dialogue"));
    assert_eq!(cues.at(3000), Some("long sign"), "end is exclusive");
    assert_eq!(cues.at(10_000), None);
    cues.push(cue(9000, 9500, "embedded, pushed late"));
    assert_eq!(cues.at(9100), Some("embedded, pushed late"));
    cues.push(cue(20_000, 21_000, "<i>it\u{7}alic</i>")); // SRT in Matroska keeps its markup
    cues.push(cue(20_000, 21_000, "<b></b>"));
    assert_eq!(cues.at(20_500), Some("italic"), "made showable, and an empty one not kept");
    assert_eq!(Cues::default().at(0), None);
}

#[test]
fn external_for_finds_lang_variants() {
    let d = dir("external");
    for n in [
        "Movie.mkv", "Movie.srt", "Movie.en.srt", "Movie.pt-BR.SRT", "Movie.ass", "Movie.ssa", "Movie.en.forced.srt",
        "Movie 2.srt", "Movie2.srt", "Movie.txt", "Movie.srt.bak", ".Movie.srt", "Other.srt", "Movie..srt",
    ] {
        fs::write(d.join(n), "x").unwrap();
    }
    fs::create_dir(d.join("Movie.de.srt")).unwrap(); // a folder named like one
    fs::write(d.join("elsewhere.srt"), "x").unwrap();
    symlink(d.join("elsewhere.srt"), d.join("Movie.fr.srt")).unwrap();
    symlink("/etc/passwd", d.join("Movie.it.srt")).unwrap();
    fs::write(d.join("Movie.big.srt"), vec![b'x'; 10 * 1024 * 1024 + 1]).unwrap();
    let names: Vec<String> = external_for(&d.join("Movie.mkv")).iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
    assert_eq!(names, ["Movie.ass", "Movie.srt", "Movie.ssa", "Movie.en.forced.srt", "Movie.en.srt", "Movie.pt-BR.SRT"]);
    assert!(external_for(&d.join("missing/Movie.mkv")).is_empty());
    assert!(external_for(Path::new("/")).is_empty());
}

#[test]
fn subs_caps_hold() {
    // 100,000 cues at most.
    let mut srt = String::new();
    for i in 0..100_010u64 {
        srt.push_str(&format!("{i}\n00:00:{:02},000 --> 00:00:{:02},500\nc\n\n", i % 60, i % 60));
    }
    assert_eq!(parse_srt(srt.as_bytes()).len(), 100_000);
    // 1,000 characters a cue, and a 10 MiB file: what follows is not read.
    let long = format!("00:00:01,000 --> 00:00:02,000\n{}\n\n", "é".repeat(5000));
    assert_eq!(parse_srt(long.as_bytes())[0].text.chars().count(), 1000);
    let mut big = format!("00:00:01,000 --> 00:00:02,000\nfirst\n\n{}\n\n", "x".repeat(10 * 1024 * 1024)).into_bytes();
    big.extend_from_slice(b"00:00:03,000 --> 00:00:04,000\nbeyond the cap\n");
    assert_eq!(parse_srt(&big), [cue(1000, 2000, "first")]);
    let mut ass = format!("[Events]\nDialogue: 0,0:00:01.00,0:00:02.00,D,,0,0,0,,first\n{}\n", "y".repeat(10 * 1024 * 1024)).into_bytes();
    ass.extend_from_slice(b"Dialogue: 0,0:00:03.00,0:00:04.00,D,,0,0,0,,beyond the cap\n");
    assert_eq!(parse_ass_text(&ass), [cue(1000, 2000, "first")]);
}

#[test]
fn subs_hostile_lines() {
    // A huge line with no newline, NUL bytes, and arrows without times.
    let huge = vec![b'-'; 4 * 1024 * 1024];
    assert!(parse_srt(&huge).is_empty() && parse_ass_text(&huge).is_empty());
    let nul = vec![0u8; 100_000];
    assert!(parse_srt(&nul).is_empty() && parse_ass_text(&nul).is_empty());
    let arrows = "-->\n".repeat(100_000);
    assert!(parse_srt(arrows.as_bytes()).is_empty());
    let commas = format!("[Events]\nFormat: Start, End, Text\nDialogue: {}\n", ",".repeat(1_000_000));
    assert!(parse_ass_text(commas.as_bytes()).is_empty());
}

#[test]
fn subs_random_bytes_never_panic() {
    let mut x: u64 = 0x2545_f491_4f6c_dd1d;
    let mut rnd = move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    // Biased towards subtitle syntax, so buffers reach the time, field and markup parsers.
    const ALPHA: &[u8] = b"0123456789:,.-->\n\r \\N{}<>/ifontb[Events]Format:Dialogue:StartEndText\xff\xfe\xef\xbb\xbf";
    for _ in 0..10_000 {
        let n = (rnd() % 400) as usize;
        let bytes: Vec<u8> = (0..n).map(|_| if rnd() % 4 == 0 { rnd() as u8 } else { ALPHA[(rnd() as usize) % ALPHA.len()] }).collect();
        let text = decode_text(&bytes);
        let _ = strip_markup(&text);
        for c in parse_srt(&bytes).into_iter().chain(parse_ass_text(&bytes)) {
            assert!(c.start_ms <= c.end_ms && !c.text.is_empty() && c.text.chars().count() <= 1000, "{c:?}");
        }
    }
}

/// R155: an embedded ASS event (Matroska's order: ReadOrder, Layer, Style, Name, MarginL, MarginR, MarginV, Effect,
/// Text) gives its text, commas in it kept.
#[test]
fn ass_event_text_after_eight_fields() {
    use oneauto::media::pipeline::ass_event_text;
    assert_eq!(ass_event_text("12,0,Default,,0,0,0,,Hello, world"), "Hello, world");
    assert_eq!(ass_event_text("3,0,Sign,Bob,10,10,20,fade,{\\an8}Top"), "{\\an8}Top");
    assert_eq!(ass_event_text("not an event"), "not an event", "fewer fields: taken whole");
    assert_eq!(ass_event_text(""), "");
}
