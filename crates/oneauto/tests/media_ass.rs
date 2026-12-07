// SPDX-License-Identifier: GPL-3.0-or-later
//! Styled ASS/SSA subtitles: the basic subset's values, the bounds, and hostile files.

use oneauto::media::ass::{CueStyle, parse_ass_styled};
use oneauto::media::subs::Cues;

const HEAD: &str = "[Script Info]\nPlayResX: 640\nPlayResY: 360\n\n[V4+ Styles]\n\
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
Style: Default,Arial,36,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,2,0,2,10,10,10,1\n\
Style: Top,DejaVu Sans,45,&H0000FFFF,&H000000FF,&H00000000,&H00000000,-1,-1,0,0,100,100,0,0,1,2,0,8,10,10,10,1\n\n\
[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n";

fn one(dialogue: &str) -> (String, CueStyle) {
    let f = format!("{HEAD}Dialogue: 0,0:00:01.00,0:00:05.00,{dialogue}");
    let v = parse_ass_styled(f.as_bytes());
    assert_eq!(v.len(), 1, "{dialogue}");
    (v[0].0.text.clone(), v[0].1.clone())
}

#[test]
fn a_style_line_gives_font_colour_weight_slant_alignment_and_size() {
    let (t, s) = one("Top,,0,0,0,,Hello");
    assert_eq!(t, "Hello");
    // &H0000FFFF is BGR 00,FF,FF: yellow.
    assert_eq!((s.color, s.bold, s.italic, s.align, s.font.as_str()), (0xFFFF00, true, true, 8, "DejaVu Sans"));
    // 45 px of a 360-line script is 45/360*288/20 = 1.8 lines.
    assert!((s.size - 1.8).abs() < 1e-3, "{}", s.size);
    let (_, d) = one("Default,,0,0,0,,Hi");
    assert_eq!((d.color, d.bold, d.italic, d.align), (0xFFFFFF, false, false, 2));
}

#[test]
fn override_tags_win_over_the_style_for_the_whole_cue() {
    let (t, s) = one("Default,,0,0,0,,{\\an7\\c&H0000FF&\\b1\\i1\\fs18\\fnLiberation Serif\\pos(320,90)\\fad(200,300)}Left {\\i0}text");
    assert_eq!(t, "Left text");
    assert_eq!((s.align, s.color, s.bold, s.italic, s.font.as_str()), (7, 0xFF0000, true, true, "Liberation Serif"), "red: BGR 0000FF");
    assert_eq!(s.pos, Some((0.5, 0.25)), "320/640 and 90/360");
    assert_eq!(s.fade, (200, 300));
    assert!((s.size - 0.72).abs() < 1e-3, "{}", s.size); // 18 / 360 * 288 / 20
}

#[test]
fn legacy_alignment_and_mid_line_formatting() {
    let (_, s) = one("Default,,0,0,0,,{\\a6}Top centre");
    assert_eq!(s.align, 8, "SSA's 6 is top centre");
    let (_, s) = one("Default,,0,0,0,,{\\a10}Middle");
    assert_eq!(s.align, 5);
    // A colour after the first text is a mid-line change: not drawn, the cue keeps its look.
    let (_, s) = one("Default,,0,0,0,,Plain {\\c&H0000FF&}red");
    assert_eq!(s.color, 0xFFFFFF);
    // But a position or alignment anywhere in the line counts.
    let (_, s) = one("Default,,0,0,0,,Plain {\\an9}late");
    assert_eq!(s.align, 9);
}

#[test]
fn the_first_of_a_kind_wins_and_odd_values_are_ignored() {
    let (_, s) = one("Default,,0,0,0,,{\\an8\\an1\\c&H0000FF&\\c&H00FF00&\\fs0\\fs9999\\an12\\pos(abc,2)\\fad(-5,99999999)\\b2}x");
    assert_eq!((s.align, s.color), (8, 0xFF0000));
    assert!(s.size >= 0.5 && s.size <= 2.5, "{}", s.size);
    assert_eq!(s.pos, None);
    assert_eq!(s.fade, (0, 5000), "a fade is clamped to 0..5 s");
}

#[test]
fn positions_are_clamped_to_the_picture() {
    let (_, s) = one("Default,,0,0,0,,{\\pos(100000,-50)}x");
    assert_eq!(s.pos, Some((1.0, 0.0)));
}

#[test]
fn fade_opacity_ramps_in_and_out() {
    let (cue, st) = {
        let f = format!("{HEAD}Dialogue: 0,0:00:01.00,0:00:05.00,Default,,0,0,0,,{{\\fad(1000,1000)}}x");
        parse_ass_styled(f.as_bytes()).remove(0)
    };
    assert_eq!(st.opacity(&cue, 1000), 0.0);
    assert!((st.opacity(&cue, 1500) - 0.5).abs() < 1e-3);
    assert_eq!(st.opacity(&cue, 3000), 1.0);
    assert!((st.opacity(&cue, 4750) - 0.25).abs() < 1e-3);
    assert_eq!(CueStyle::default().opacity(&cue, 1000), 1.0, "no \\fad: always opaque");
}

#[test]
fn cues_keep_their_styles_and_plain_cues_get_the_default() {
    let f = format!("{HEAD}Dialogue: 0,0:00:01.00,0:00:05.00,Top,,0,0,0,,Styled\n");
    let cues: Cues = parse_ass_styled(f.as_bytes()).into();
    let (c, st) = cues.styled_at(2000).unwrap();
    assert_eq!((c.text.as_str(), st.align), ("Styled", 8));
    assert_eq!(cues.at(2000), Some("Styled"));
    assert!(cues.styled_at(5000).is_none());
    let plain: Cues = vec![oneauto::media::subs::Cue { start_ms: 0, end_ms: 10, text: "x".into() }].into();
    assert_eq!(plain.styled_at(5).unwrap().1, &CueStyle::default());
}

#[test]
fn an_unknown_style_falls_back_to_default_and_a_file_without_styles_works() {
    let (_, s) = one("Nope,,0,0,0,,x");
    assert_eq!(s.font, "Arial");
    let f = "[Events]\nDialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,{\\an5}bare\n";
    let v = parse_ass_styled(f.as_bytes());
    assert_eq!((v[0].0.text.as_str(), v[0].1.align), ("bare", 5));
}

#[test]
fn hostile_files_do_not_panic_or_stall() {
    let t = std::time::Instant::now();
    let mut inputs: Vec<Vec<u8>> = vec![
        Vec::new(),
        b"[Events]\nDialogue: ,,,,".to_vec(),
        format!("{HEAD}Dialogue: 0,0:00:01.00,0:00:05.00,Default,,0,0,0,,{}", "{".repeat(200_000)).into_bytes(),
        format!("{HEAD}Dialogue: 0,0:00:01.00,0:00:05.00,Default,,0,0,0,,{}x", "{\\".repeat(100_000)).into_bytes(),
        format!("{HEAD}Dialogue: 0,0:00:01.00,0:00:05.00,Default,,0,0,0,,{{\\pos({})}}x", "9".repeat(100_000)).into_bytes(),
        format!("{HEAD}Dialogue: 0,0:00:01.00,0:00:05.00,Default,,0,0,0,,{{\\fn{}}}x", "a".repeat(100_000)).into_bytes(),
        format!("[V4+ Styles]\n{}\n[Events]\nDialogue: 0,0:00:01.00,0:00:05.00,Default,,0,0,0,,x\n", "Style: a,b,c\n".repeat(50_000)).into_bytes(),
        "[Script Info]\nPlayResX: 0\nPlayResY: -3\n[Events]\nDialogue: 0,0:00:01.00,0:00:02.00,D,,0,0,0,,{\\pos(1,1)}x\n".to_string().into_bytes(),
        vec![0xFF, 0xFE, 0x00, 0xD8, 0x5B, 0x00],
        (0..=255u8).cycle().take(300_000).collect(),
        format!("{HEAD}Dialogue: 0,0:00:01.00,0:00:05.00,Default,,0,0,0,,\u{202e}{{\\c&HZZZZ&\\b}}x\u{0}\n").into_bytes(),
    ];
    // 150,000 cue lines: capped at 100,000.
    inputs.push(format!("{HEAD}{}", "Dialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,x\n".repeat(150_000)).into_bytes());
    for i in &inputs {
        let v = parse_ass_styled(i);
        assert!(v.len() <= 100_000);
        for (c, s) in &v {
            assert!(c.text.chars().count() <= 1000);
            assert!((0.5..=2.5).contains(&s.size));
            assert!((1..=9).contains(&s.align));
            if let Some((x, y)) = s.pos {
                assert!((0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y));
            }
            assert!(s.font.chars().count() <= 48);
            assert!(s.color <= 0xFF_FFFF);
            assert!(s.fade.0 <= 5000 && s.fade.1 <= 5000);
        }
    }
    assert!(t.elapsed().as_secs() < 20, "hostile files took {:?}", t.elapsed());
}

/// `\t(...)` is an animation toward the tags inside it: the cue starts as it was, not at the end state.
#[test]
fn tags_inside_an_animation_are_not_applied_statically() {
    let (_, s) = one("Default,,0,0,0,,{\\t(0,500,\\c&H0000FF&\\fs60)\\b1}Fade to red");
    assert_eq!((s.color, s.bold), (0xFFFFFF, true), "the colour is the style's; the \\b1 after the closing bracket counts");
    assert!((s.size - 0.72).abs() > 1e-3 && s.size < 1.5, "{}", s.size);
    let (_, s) = one("Default,,0,0,0,,{\\move(0,0,5,5)\\c&H0000FF&}Moving");
    assert_eq!(s.color, 0xFF0000, "tags after a closed \\move are applied");
}
