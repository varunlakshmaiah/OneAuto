// SPDX-License-Identifier: GPL-3.0-or-later
//! The display's pure parts: mode choice, video placement and touch mapping, and the values the
//! display thread shares.

use aa_channels::projection;
use drm::control::PlaneType;
use oneauto::display::run::Controller;
use oneauto::display::{PlaneCaps, arrow_argb, cursor_plane};
use oneauto::display::{geometry::*, mode::*};
use std::sync::{Mutex, Once};
use std::time::{Duration, Instant};

use oneauto::screen::{CursorPos, FirstCommit, ScreenSize, SessionProjection};
use oneauto::video::VideoMsg;

fn m(w: u16, h: u16, r: u32, p: bool) -> ModeChoice {
    ModeChoice { width: w, height: h, refresh: r, preferred: p }
}

static RECORDS: Mutex<Vec<String>> = Mutex::new(Vec::new());

struct Capture;
impl log::Log for Capture {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }
    fn log(&self, r: &log::Record) {
        RECORDS.lock().unwrap().push(r.args().to_string());
    }
    fn flush(&self) {}
}

/// The log lines so far that mention `about`.
fn logs(about: &str) -> Vec<String> {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        log::set_logger(&Capture).unwrap();
        log::set_max_level(log::LevelFilter::Trace);
    });
    RECORDS.lock().unwrap().iter().filter(|m| m.contains(about)).cloned().collect()
}

#[test]
fn gigabyte_m27f_gets_1080p60() {
    let modes = [m(1920, 1080, 60, true), m(1920, 1080, 144, false), m(1920, 1080, 120, false), m(1280, 720, 144, false)];
    assert_eq!(pick_mode(&modes, None), Ok(0));
}

#[test]
fn high_refresh_preferred_falls_back_to_its_60hz_twin() {
    assert_eq!(pick_mode(&[m(1920, 1080, 144, true), m(1920, 1080, 60, false)], None), Ok(1));
    // A larger 60 Hz mode must not win over the preferred resolution's own 60 Hz mode.
    assert_eq!(pick_mode(&[m(2560, 1440, 144, true), m(3840, 2160, 60, false), m(2560, 1440, 60, false)], None), Ok(2));
}

#[test]
fn small_native_panel_keeps_its_resolution() {
    assert_eq!(pick_mode(&[m(1024, 600, 60, true), m(1920, 1080, 60, false)], None), Ok(0));
}

#[test]
fn ntsc_59hz_counts_as_60() {
    assert_eq!(pick_mode(&[m(1920, 1080, 59, true)], None), Ok(0));
}

#[test]
fn no_60hz_mode_is_a_clear_error() {
    let err = pick_mode(&[m(1920, 1080, 144, true)], None).unwrap_err();
    assert!(err.contains("no 60 Hz mode") && err.contains("1920x1080@144"), "{err}");
    assert!(pick_mode(&[], None).unwrap_err().contains("no display connected"));
}

/// R39, spec 7.2: a display mode setting whose size has no 60 Hz mode falls back to the usual
/// choice, never to that size at 144 Hz, and says so.
#[test]
fn mode_setting_never_picks_non_60hz() {
    logs("");
    assert_eq!(pick_mode(&[m(1920, 1080, 144, true), m(1280, 720, 60, false)], Some((1920, 1080))), Ok(1));
    let fallback = logs("1920x1080");
    assert!(fallback.iter().any(|l| l.contains("no 60 Hz 1920x1080 mode")), "{fallback:?}");
}

#[test]
fn mode_setting_picks_wanted_60hz() {
    let modes = [m(1920, 1080, 60, true), m(1920, 1080, 144, false), m(1280, 720, 144, false), m(1280, 720, 60, false), m(1280, 720, 59, false)];
    assert_eq!(pick_mode(&modes, Some((1280, 720))), Ok(3));
    assert_eq!(pick_mode(&modes, None), Ok(0), "auto: the preferred mode");
    assert_eq!(pick_mode(&[m(1920, 1080, 60, true), m(1024, 600, 59, false)], Some((1024, 600))), Ok(1), "59.94 Hz counts as 60");
}

#[test]
fn fit_keeps_aspect_and_centres() {
    assert_eq!(fit(1920, 1080, Rect { x: 0, y: 0, w: 1920, h: 1080 }), Rect { x: 0, y: 0, w: 1920, h: 1080 });
    assert_eq!(fit(1920, 1080, Rect { x: 0, y: 0, w: 1024, h: 600 }), Rect { x: 0, y: 12, w: 1024, h: 576 });
}

#[test]
fn to_touch_maps_centre_and_corners() {
    // 1024x600: the 1228x720 content is cropped to fill the screen (R26: dst is fit's own).
    let (p, screen) = (projection(1024, 600), (1024, 600));
    let (cw, ch) = (p.content.w, p.content.h);
    let dst = fit(cw, ch, Rect { x: 0, y: 0, w: 1024, h: 600 });
    assert_eq!(dst, Rect { x: 0, y: 0, w: 1023, h: 600 });
    let centre = to_touch(512, 300, screen, &p);
    assert!(matches!(centre, Touch::Inside(x, 360) if x.abs_diff(614) <= 1), "{centre:?}");
    assert_eq!(to_touch(0, 0, screen, &p), Touch::Inside(0, 0));
    let last = to_touch(dst.x + dst.w as i32 - 1, dst.y + dst.h as i32 - 1, screen, &p);
    assert!(matches!(last, Touch::Inside(x, y) if x.abs_diff(cw - 1) <= 1 && y.abs_diff(ch - 1) <= 1), "{last:?}");
    assert_eq!(to_touch(1023, 599, screen, &p), Touch::Outside { clamped: (1227, 719) });
    assert_eq!(to_touch(-5, 300, screen, &p), Touch::Outside { clamped: (0, 360) });
}

#[test]
fn video_source_is_the_content_crop() {
    assert_eq!(crop(&projection(1920, 1080), (1920, 1080)), Rect { x: 0, y: 0, w: 1920, h: 1080 });
    // 1024x600: the 52 px of side margins are cut off the 1280x720 tier frame.
    assert_eq!(crop(&projection(1024, 600), (1280, 720)), Rect { x: 26, y: 0, w: 1228, h: 720 });
    // A decoder's 1088 rows for 1080 are padding, not picture: the crop stays in tier pixels.
    assert_eq!(crop(&projection(1920, 720), (1920, 1088)), Rect { x: 0, y: 180, w: 1920, h: 720 });
    // A frame of another size (the 1080p test clip on a 1024x600 panel) is scaled to.
    assert_eq!(crop(&projection(1024, 600), (1920, 1080)), Rect { x: 39, y: 0, w: 1842, h: 1080 });
}

#[test]
fn screen_size_round_trips() {
    let s = ScreenSize::new();
    assert_eq!(s.get(), None);
    s.clone().set(1024, 600); // clones share the value: the display thread publishes, main reads
    assert_eq!(s.get(), Some((1024, 600)));
}

#[test]
fn cursor_pos_round_trips() {
    let c = CursorPos::new();
    assert_eq!(c.get(), None);
    c.set(Some((5, 7)));
    assert_eq!(c.get(), Some((5, 7)));
    c.set(None);
    assert_eq!(c.get(), None);
    for pos in [(-3, 0), (-1, -1)] {
        c.clone().set(Some(pos));
        assert_eq!(c.get(), Some(pos));
    }
}

#[test]
fn display_crops_with_the_session_projection() {
    // The session was set up for a 1024x600 display; the one open now is 1920x1080.
    let mut c = Controller::new();
    assert_eq!(c.projection(), None);
    c.on_msg(VideoMsg::Start(projection(1024, 600)));
    assert_eq!(c.projection(), Some(projection(1024, 600)));
    let screen = Rect { x: 0, y: 0, w: 1920, h: 1080 };
    let want = (Rect { x: 26, y: 0, w: 1228, h: 720 }, fit(1228, 720, screen));
    assert_eq!(video_rects(c.projection(), (1280, 720), (1920, 1080)), want);
    // Before any Start, the open display's own projection: here the whole frame on the whole screen.
    assert_eq!(video_rects(None, (1920, 1080), (1920, 1080)), (screen, screen));
}

#[test]
fn session_projection_round_trips() {
    let s = SessionProjection::new();
    assert_eq!(s.get(), None);
    s.clone().set(Some(projection(1024, 600)));
    assert_eq!(s.get(), Some(projection(1024, 600)));
    s.set(None);
    assert_eq!(s.get(), None);
}

/// G1: audio, mic and input wait for the splash; one signal lets all of them go.
#[test]
fn first_commit_gate_releases_all_waiters() {
    let gate = FirstCommit::new();
    let waiters: Vec<_> = (0..2)
        .map(|_| {
            let g = gate.clone();
            std::thread::spawn(move || (g.wait(Duration::from_secs(5)), Instant::now()))
        })
        .collect();
    std::thread::sleep(Duration::from_millis(50)); // both are waiting
    let signalled = Instant::now();
    gate.signal();
    gate.signal(); // idempotent
    for w in waiters {
        let (released, at) = w.join().unwrap();
        assert!(released);
        assert!(at.saturating_duration_since(signalled) < Duration::from_millis(50), "{:?}", at - signalled);
    }
    let start = Instant::now();
    assert!(gate.wait(Duration::from_secs(5)), "after the signal");
    assert!(start.elapsed() < Duration::from_millis(5), "at once: {:?}", start.elapsed());
}

/// No display: the waiters go on after their timeout.
#[test]
fn first_commit_gate_times_out() {
    let start = Instant::now();
    assert!(!FirstCommit::new().wait(Duration::from_millis(20)));
    let took = start.elapsed();
    assert!(took >= Duration::from_millis(20) && took < Duration::from_millis(200), "{took:?}");
}

#[test]
fn cursor_plane_is_picked_by_type() {
    let plane = |kind| PlaneCaps { kind, nv12: true, argb: true };
    let planes = [plane(PlaneType::Primary), plane(PlaneType::Overlay), plane(PlaneType::Cursor)];
    assert_eq!(cursor_plane(&planes), Some(2));
    assert_eq!(cursor_plane(&planes[..2]), None, "no cursor plane");
}

/// R22: the hotspot is the arrow's tip, at (0, 0).
#[test]
fn arrow_has_opaque_tip_and_transparent_corner() {
    let arrow = arrow_argb();
    let alpha = |x: usize, y: usize| arrow[y * 32 + x] >> 24;
    assert_eq!(alpha(0, 0), 255);
    assert_eq!(alpha(31, 0), 0);
}

// M6 Task 17: software frames into the display's NV12 ring, and a local video's place on screen (R152).

#[test]
fn copy_i420_to_nv12_exact() {
    use oneauto::display::copy_i420_to_nv12;
    // 5x3: odd both ways, so the chroma is 3x2. Source rows are padded, and so are the destination's.
    let (w, h) = (5usize, 3usize);
    let y: Vec<u8> = (0..3).flat_map(|r| (0..8).map(move |c| if c < 5 { (r * 10 + c) as u8 } else { 0xAA })).collect();
    let u: Vec<u8> = (0..2).flat_map(|r| (0..4).map(move |c| if c < 3 { (100 + r * 10 + c) as u8 } else { 0xAA })).collect();
    let v: Vec<u8> = (0..2).flat_map(|r| (0..4).map(move |c| if c < 3 { (200 + r * 10 + c) as u8 } else { 0xAA })).collect();
    let stride = 7;
    let mut dst = vec![0xEEu8; stride * (4 + 2)];
    copy_i420_to_nv12([&y, &u, &v], [8, 4, 4], w, h, &mut dst, stride);
    for r in 0..3 {
        assert_eq!(&dst[r * stride..r * stride + 5], &(0..5).map(|c| (r * 10 + c) as u8).collect::<Vec<_>>()[..], "luma row {r}");
        assert_eq!(&dst[r * stride + 5..(r + 1) * stride], &[0xEE, 0xEE], "padding untouched");
    }
    assert!(dst[3 * stride..4 * stride].iter().all(|&b| b == 0xEE), "the luma's rounding row untouched");
    for r in 0..2 {
        let row = &dst[(4 + r) * stride..(5 + r) * stride];
        let want: Vec<u8> = (0..3).flat_map(|c| [(100 + r * 10 + c) as u8, (200 + r * 10 + c) as u8]).collect();
        assert_eq!(&row[..6], &want[..], "chroma row {r}: U, V interleaved");
        assert_eq!(row[6], 0xEE);
    }
}

#[test]
fn fit_par_anamorphic() {
    let screen = (1920, 1080);
    assert_eq!(fit_par(720, 480, (32, 27), screen), Rect { x: 0, y: 0, w: 1920, h: 1080 }, "an anamorphic DVD fills 16:9");
    assert_eq!(fit_par(640, 480, (1, 1), screen), Rect { x: 240, y: 0, w: 1440, h: 1080 }, "4:3: bars at the sides");
    assert_eq!(fit_par(1920, 804, (1, 1), screen), Rect { x: 0, y: 138, w: 1920, h: 804 }, "2.39:1: bars above and below");
    assert_eq!(fit_par(1280, 720, (1, 1), (800, 480)), Rect { x: 0, y: 15, w: 800, h: 450 }, "scaled down");
    assert_eq!(fit_par(1080, 1920, (1, 1), screen), Rect { x: 656, y: 0, w: 607, h: 1080 }, "portrait");
    assert_eq!(fit_par(720, 576, (0, 0), screen), fit_par(720, 576, (1, 1), screen), "a nonsense ratio is square pixels");
    let wild = fit_par(4096, 2, (i32::MAX, 1), screen);
    assert!(wild.w == 1920 && wild.h <= 1, "no overflow: {wild:?}");
}
