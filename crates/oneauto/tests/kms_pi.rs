// SPDX-License-Identifier: GPL-3.0-or-later
//! The display on the Pi. Ignored; run on the Pi with oneauto.service stopped, since each test
//! needs DRM master, one at a time: `cargo test -p oneauto --test kms_pi -- --ignored --nocapture
//! --test-threads=1` (the hardware test plan items 3 and 9).

use std::time::{Duration, Instant};

use oneauto::display::Display;
use oneauto::video::decode::Decoder;
use oneauto::video::gop;

const CLIP: &[u8] = include_bytes!("fixtures/clip-1080p.h264");

/// A grey veil at 50% (premultiplied B, G, R, A) inside an opaque white border 16 pixels wide.
fn test_pattern(buf: &mut [u8], w: u32, h: u32) {
    for (i, px) in buf.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (x, y) = (i as u32 % w, i as u32 / w);
        let border = x < 16 || y < 16 || x >= w - 16 || y >= h - 16;
        px.copy_from_slice(if border { &[255; 4] } else { &[64, 64, 64, 128] });
    }
}

/// 120 vblanks, one commit each, take 2.0 ± 0.1 s (115-125 vblanks in 2 s): the mode is 60 Hz.
/// The maintainer checks the monitor: the clip shows sharp under the grey veil, inside the border.
#[test]
#[ignore = "needs the Pi's display, with oneauto.service stopped"]
fn shows_test_pattern_and_decoded_clip() {
    let _ = env_logger::builder().is_test(true).filter_level(log::LevelFilter::Info).try_init();
    let mut display = Display::open_first(None).unwrap();
    let (w, h) = display.size();
    test_pattern(display.ui_buffer(), w, h);
    let mut dec = Decoder::new().unwrap();
    let (mut aus, mut pts) = (gop::access_units(CLIP).into_iter().cycle(), 0);
    let (mut shown, mut stamps) = (0, Vec::new());
    let start = Instant::now();
    for i in 0..120 {
        dec.push(pts, aus.next().unwrap()).unwrap(); // one access unit per vblank: a 60 fps stream
        pts += 16_667;
        let frame = dec.try_frame();
        shown += usize::from(frame.is_some());
        display.commit(frame, i == 0).unwrap();
        stamps.push(display.wait_vblank().unwrap());
    }
    let elapsed = start.elapsed();
    display.clear_video().unwrap();
    display.commit(None, false).unwrap();
    display.wait_vblank().unwrap();
    let span = stamps[119] - stamps[0]; // 119 intervals by the flip events' own timestamps
    assert!(elapsed.abs_diff(Duration::from_secs(2)) <= Duration::from_millis(100), "120 vblanks in {elapsed:?}");
    assert!(span.abs_diff(Duration::from_secs_f64(119.0 / 60.0)) <= Duration::from_millis(100), "flip timestamps span {span:?}");
    assert!(shown >= 60, "only {shown} decoded frames shown");
}

/// The Android Auto layouts on the HVS: the decoded 1080p clip in Shell, Full, Split and Strip, 120 vblanks
/// each, which take 2.0 ± 0.1 s (the scaled plane keeps 60 Hz), with the pointer crossing the region's
/// edge. A region the driver rejects fails its first commit. The maintainer checks the monitor: the clip
/// sharp in each region (Shell scales 1080p down to 0.86, Split to 3/4, Strip to 5/6), black beside it, and the
/// arrow above the video all the way across.
#[test]
#[ignore = "needs the Pi's display, with oneauto.service stopped"]
fn layouts_scale_the_clip_into_their_regions() {
    use oneauto::display::geometry::{LayoutMode, ProjectionLayout};
    let _ = env_logger::builder().is_test(true).filter_level(log::LevelFilter::Info).try_init();
    let mut display = Display::open_first(None).unwrap();
    let (w, h) = display.size();
    let mut dec = Decoder::new().unwrap();
    let (mut aus, mut pts) = (gop::access_units(CLIP).into_iter().cycle(), 0);
    for mode in LayoutMode::ALL {
        let region = ProjectionLayout::new(mode, (w, h)).region;
        display.set_region(region);
        let start = Instant::now();
        for i in 0..120 {
            dec.push(pts, aus.next().unwrap()).unwrap();
            pts += 16_667;
            display.set_cursor(Some((i * (w as i32 - 1) / 119, h as i32 / 2)));
            display.commit(dec.try_frame(), false).unwrap_or_else(|e| panic!("{mode:?} in {region:?}: {e}"));
            display.wait_vblank().unwrap();
        }
        let elapsed = start.elapsed();
        assert!(elapsed.abs_diff(Duration::from_secs(2)) <= Duration::from_millis(100), "{mode:?}: 120 vblanks in {elapsed:?}");
    }
    display.set_cursor(None);
    display.clear_video().unwrap();
    display.commit(None, false).unwrap();
    display.wait_vblank().unwrap();
}

/// R22: the pointer crosses the screen, moved every vblank, then hides. 180 vblanks, one commit
/// each, take 3.0 ± 0.1 s: commits carrying cursor moves still flip every vblank. The maintainer checks
/// the monitor: a white arrow with a black outline, tip first, goes from the top-left corner to
/// the bottom-right.
#[test]
#[ignore = "needs the Pi's display, with oneauto.service stopped"]
fn cursor_moves() {
    let _ = env_logger::builder().is_test(true).filter_level(log::LevelFilter::Info).try_init();
    let mut display = Display::open_first(None).unwrap();
    let (w, h) = display.size();
    let start = Instant::now();
    for i in 0..180 {
        display.set_cursor(Some((i * (w as i32 - 1) / 179, i * (h as i32 - 1) / 179)));
        display.commit(None, false).unwrap();
        display.wait_vblank().unwrap();
    }
    let elapsed = start.elapsed();
    display.set_cursor(None);
    display.commit(None, false).unwrap();
    display.wait_vblank().unwrap();
    assert!(elapsed.abs_diff(Duration::from_secs(3)) <= Duration::from_millis(100), "180 vblanks in {elapsed:?}");
}
