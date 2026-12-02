// SPDX-License-Identifier: GPL-3.0-or-later
//! The Android Auto split view: the video plane's rects and the input mapping in each layout (Shell,
//! Full, Split, Strip) at 800x480, 1280x720 and 1920x1080, and the "Android Auto layout" setting. The plane
//! rects are what `Display::commit` writes to the video plane (no KMS here); input runs through the
//! real `Route`, and the phone's touch reports are decoded from the outbox.

use aa_channels::PointerAction::{self, *};
use aa_channels::{Projection, projection};
use aa_session::message::Message;
use oneauto::display::geometry::LayoutMode::{self, *};
use oneauto::display::geometry::{ProjectionLayout, Rect, beside, fit, video_rects, video_rects_in};
use oneauto::input::route::{Route, Router};
use oneauto::input::{Gesture, MouseTracker};
use oneauto::outbox::{Outbox, OutboxRx};
use oneauto::screen::{ScreenSize, SessionProjection};
use oneauto::settings::{self, SettingChange, Settings, SettingsHub, check_strict, load, session_config};
use oneauto::ui::{Screen, UiInput};
use prost::Message as _;

const SCREENS: [(u32, u32); 3] = [(800, 480), (1280, 720), (1920, 1080)];
const MODES: [LayoutMode; 4] = [Shell, Full, Split, Strip];

fn r(x: i32, y: i32, w: u32, h: u32) -> Rect {
    Rect { x, y, w, h }
}

/// The decoded frame's size for a tier: the Pi's decoder pads 1080 rows to 1088.
fn frame(tier: (u32, u32)) -> (u32, u32) {
    if tier.1 == 1080 { (tier.0, 1088) } else { tier }
}

fn region(mode: LayoutMode, screen: (u32, u32)) -> Rect {
    ProjectionLayout::new(mode, screen).region
}

/// The projection a session set up with the layout `mode` gets (R39: taken at each connection).
fn negotiated(mode: LayoutMode, screen: (u32, u32)) -> Projection {
    session_config(&Settings { aa_layout: mode, ..Default::default() }, screen).projection()
}

#[test]
fn each_mode_has_its_region_at_each_size() {
    let want = [
        ((800, 480), [r(96, 60, 696, 412), r(0, 0, 800, 480), r(0, 0, 600, 480), r(0, 0, 800, 400)]),
        ((1280, 720), [r(144, 90, 1124, 618), r(0, 0, 1280, 720), r(0, 0, 960, 720), r(0, 0, 1280, 600)]),
        ((1920, 1080), [r(216, 135, 1686, 926), r(0, 0, 1920, 1080), r(0, 0, 1440, 1080), r(0, 0, 1920, 900)]),
    ];
    for (screen, regions) in want {
        for (mode, region) in MODES.into_iter().zip(regions) {
            assert_eq!(ProjectionLayout::new(mode, screen), ProjectionLayout { mode, region }, "{mode:?} on {screen:?}");
        }
    }
    assert_eq!(LayoutMode::default(), Shell, "the maintainer's: inside the shell");
    // Shell: the shell's page area beside the rail and under the status bar, to the screen's foot (no bottom bar), its
    // size even (the phone's content is centred in the tier frame: even margins split exactly).
    for screen in SCREENS.into_iter().chain([(1024, 600)]) {
        let (x, y, w, h) = oneauto::ui::page_rect(oneauto::ui::PageKind::Tall, screen.0, screen.1);
        assert_eq!(region(Shell, screen), r(x, y, w as u32 & !1, h as u32 & !1), "{screen:?}");
    }
    assert!(r(10, 20, 5, 5).contains(10, 20) && r(10, 20, 5, 5).contains(14, 24));
    assert!(!r(10, 20, 5, 5).contains(15, 20) && !r(10, 20, 5, 5).contains(9, 20) && !r(0, 0, 5, 5).contains(i32::MIN, 0));
}

/// b2-split: the screen beside the region is the shell's side: a column on the right (Split), a band along the
/// foot (Strip), nothing in Full. The band is the shell's bottom bar with its margin, so its keys keep 64 px at 480
/// lines; the column is a quarter of the width, about 200 of the shell's units at every size.
#[test]
fn the_side_is_the_rest_of_the_screen() {
    let want = [
        ((800, 480), r(600, 0, 200, 480), r(0, 400, 800, 80)),
        ((1024, 600), r(768, 0, 256, 600), r(0, 500, 1024, 100)),
        ((1280, 720), r(960, 0, 320, 720), r(0, 600, 1280, 120)),
        ((1920, 1080), r(1440, 0, 480, 1080), r(0, 900, 1920, 180)),
    ];
    for (screen, split, strip) in want {
        assert_eq!(beside(region(Full, screen), screen), None, "{screen:?}");
        assert_eq!(beside(region(Split, screen), screen), Some(split), "{screen:?}");
        assert_eq!(beside(region(Strip, screen), screen), Some(strip), "{screen:?}");
        let u = screen.1 as f32 / 480.0; // the shell's unit
        assert!(strip.h as f32 >= 64.0 + 16.0 * u - 0.01, "{screen:?}: a 64 px key and its margins");
        assert!((200.0..=214.0).contains(&(split.w as f32 / u)), "{screen:?}: {} units", split.w as f32 / u);
    }
    assert_eq!(beside(r(0, 0, 900, 900), (800, 480)), None, "a region past the screen leaves nothing");
}

/// Full is today's plane setup, rect for rect, for every screen and every session's projection.
#[test]
fn full_places_the_video_exactly_as_before() {
    let sessions = [None, Some(projection(1920, 1080)), Some(projection(1024, 600)), Some(projection(1920, 720)), Some(projection(800, 480))];
    for screen in SCREENS.into_iter().chain([(1024, 600)]) {
        for p in sessions {
            let f = frame(p.map_or((1920, 1080), |p| p.tier));
            assert_eq!(video_rects_in(p, f, region(Full, screen)), video_rects(p, f, screen), "{p:?} on {screen:?}");
        }
    }
}

/// Mid-session (a stream set up for the whole screen): the same stream, scaled by the HVS into the
/// region, aspect kept. Shell's 0.86, Split's 3/4 and Strip's 5/6 stay at or above vc4's 2/3 polyphase limit.
#[test]
fn the_layouts_scale_the_same_stream_into_their_region() {
    let want = [
        ((800, 480), r(101, 60, 686, 412), r(0, 60, 600, 360), r(67, 0, 666, 400)),
        ((1280, 720), r(157, 90, 1098, 618), r(0, 90, 960, 540), r(107, 0, 1066, 600)),
        ((1920, 1080), r(236, 135, 1646, 926), r(0, 135, 1440, 810), r(160, 0, 1600, 900)),
    ];
    for (screen, shell, split, strip) in want {
        let p = projection(screen.0, screen.1);
        let whole = r(0, 0, screen.0, screen.1);
        for (mode, dst) in [(Shell, shell), (Split, split), (Strip, strip)] {
            let (src, d) = video_rects_in(Some(p), frame(p.tier), region(mode, screen));
            assert_eq!((src, d), (whole, dst), "{mode:?} on {screen:?}");
            assert!(3 * d.w >= 2 * src.w && 3 * d.h >= 2 * src.h, "{mode:?} on {screen:?}: under 2/3");
        }
    }
}

/// From the next connection the phone lays out for the region (its margins, M1 5.7): the content
/// fills the region, pixel for pixel.
#[test]
fn a_session_set_up_for_the_region_fills_it_one_to_one() {
    for screen in SCREENS {
        for mode in MODES {
            let (p, region) = (negotiated(mode, screen), region(mode, screen));
            assert_eq!(p.tier, aa_channels::video_tier(screen.0, screen.1), "{mode:?} on {screen:?}: the screen's tier");
            let (src, dst) = video_rects_in(Some(p), frame(p.tier), region);
            assert_eq!(dst, region, "{mode:?} on {screen:?}");
            assert_eq!((src.w, src.h), (region.w, region.h), "{mode:?} on {screen:?}: no scaling");
        }
    }
    assert_eq!(negotiated(Split, (1920, 1080)).margins, (480, 0));
    assert_eq!(negotiated(Strip, (1920, 1080)).margins, (0, 180));
    // Shell: the content area is not 16:9 (1.69 at 800x480, 1.82 at 1080p): the phone is offered both margins, so it
    // draws exactly the area in its frame, pixel for pixel, and nothing is scaled, cropped of its UI, or stretched.
    assert_eq!(negotiated(Shell, (1920, 1080)).margins, (234, 154));
    assert_eq!(negotiated(Shell, (800, 480)).margins, (104, 68));
    assert_eq!(negotiated(Full, (1920, 1080)), projection(1920, 1080), "Full asks for what it always has");
}

/// A phone that projects, and the route a touchscreen or mouse uses, with the router as the
/// display thread sets it for `mode`.
struct Rig {
    route: Route,
    router: Router,
    phone: OutboxRx,
    ui: std::sync::mpsc::Receiver<UiInput>,
}

type Report = (Vec<(u32, u32, u32)>, PointerAction, u32);

fn rig(screen: (u32, u32), mode: LayoutMode, p: Projection) -> Rig {
    let (outbox, size, session) = (Outbox::new(), ScreenSize::new(), SessionProjection::new());
    let phone = outbox.open();
    size.set(screen.0, screen.1);
    session.set(Some(p));
    let (router, ui) = Router::new();
    router.set_screen(Screen::Projection);
    let region = region(mode, screen);
    router.set_region((mode != Full).then_some(region));
    Rig { route: Route::new(outbox, size, session, router.clone()), router, phone, ui }
}

impl Rig {
    fn send(&mut self, pointers: &[(i32, i32, u32)], action: PointerAction, index: u32) {
        self.route.send(&Gesture { pointers: pointers.to_vec(), action, action_index: index });
    }

    fn tap(&mut self, x: i32, y: i32) {
        self.send(&[(x, y, 0)], Down, 0);
        self.send(&[(x, y, 0)], Up, 0);
    }

    fn phone_got(&self) -> Vec<Report> {
        std::iter::from_fn(|| self.phone.try_recv()).map(report).collect()
    }

    fn ui_got(&self) -> Vec<UiInput> {
        std::iter::from_fn(|| self.ui.try_recv().ok()).collect()
    }
}

fn report(m: Message) -> Report {
    let t = aa_proto::pb::InputReport::decode(m.payload()).unwrap().touch_event.unwrap();
    let action = [Down, Up, Moved, PointerDown, PointerUp].into_iter().find(|&a| a as i32 == t.action.unwrap()).unwrap();
    (t.pointers.iter().map(|p| (p.x, p.y, p.pointer_id)).collect(), action, t.action_index.unwrap())
}

fn down_up(x: u32, y: u32) -> Vec<Report> {
    vec![(vec![(x, y, 0)], Down, 0), (vec![(x, y, 0)], Up, 0)]
}

fn pointer(x: i32, y: i32, down: bool) -> UiInput {
    UiInput::Pointer { x, y, down }
}

/// In the region a touch is the phone's, in its own content pixels; beside it, the UI's, in screen
/// pixels; in a letterbox band inside the region, nobody's (as in Full).
#[test]
fn touches_in_the_region_go_to_the_phone_and_beside_it_to_the_ui() {
    // (screen, mode, a tap at the video's centre, a tap beside the region, a tap in a band)
    let cases = [
        ((800, 480), Shell, (444, 266), (40, 240), Some((98, 200))),
        ((1920, 1080), Shell, (1059, 598), (100, 540), Some((220, 540))),
        ((800, 480), Split, (300, 240), (700, 240), Some((300, 30))),
        ((800, 480), Strip, (400, 200), (400, 460), Some((10, 200))),
        ((1280, 720), Split, (480, 360), (1100, 300), Some((480, 50))),
        ((1280, 720), Strip, (640, 300), (640, 700), Some((20, 300))),
        ((1920, 1080), Split, (720, 540), (1700, 540), Some((720, 50))),
        ((1920, 1080), Strip, (960, 450), (960, 1050), Some((50, 486))),
        ((1920, 1080), Full, (960, 540), (-1, -1), None),
    ];
    for (screen, mode, centre, beside, band) in cases {
        let p = projection(screen.0, screen.1); // mid-session: the stream for the whole screen
        let mut rig = rig(screen, mode, p);
        rig.tap(centre.0, centre.1);
        assert_eq!(rig.phone_got(), down_up(p.content.w / 2, p.content.h / 2), "{mode:?} on {screen:?}: the centre");
        assert_eq!(rig.ui_got(), [], "{mode:?} on {screen:?}");
        if mode != Full {
            rig.tap(beside.0, beside.1);
            assert_eq!((rig.phone_got(), rig.ui_got()), (vec![], vec![pointer(beside.0, beside.1, true), pointer(beside.0, beside.1, false)]), "{mode:?} on {screen:?}");
        }
        if let Some((x, y)) = band {
            rig.tap(x, y);
            assert_eq!((rig.phone_got(), rig.ui_got()), (vec![], vec![]), "{mode:?} on {screen:?}: a band");
        }
    }
    // The region's corners are the content's, with the session set up for the region.
    let mut rig = rig((1920, 1080), Split, negotiated(Split, (1920, 1080)));
    rig.tap(0, 0);
    rig.tap(1439, 1079);
    assert_eq!(rig.phone_got(), [down_up(0, 0), down_up(1439, 1079)].concat());
    rig.tap(1440, 0);
    assert_eq!((rig.phone_got(), rig.ui_got()), (vec![], vec![pointer(1440, 0, true), pointer(1440, 0, false)]), "the first pixel beside it");
}

/// Inside the shell the page area follows the core's way around (Main and Race: the rail, unchanged; Cockpit's dock,
/// Editorial's tabs, Mosaic's column), the session is set up for it, a touch in it is the phone's in its own content
/// pixels and a touch on the way around is the UI's.
#[test]
fn the_region_and_the_touches_follow_each_cores_way_around() {
    use oneauto::ui::Nav;
    // (core, screen, the region, a point on the way around)
    let cases = [
        ("main", (800, 480), r(96, 60, 696, 412), (40, 240)),
        ("race", (1920, 1080), r(216, 135, 1686, 926), (100, 540)),
        ("cockpit", (800, 480), r(8, 60, 784, 340), (400, 450)),
        ("cockpit", (1920, 1080), r(18, 135, 1884, 764), (960, 1000)),
        ("editorial", (800, 480), r(8, 116, 784, 356), (400, 80)),
        ("editorial", (1920, 1080), r(18, 252, 1884, 810), (960, 180)),
        ("mosaic", (800, 480), r(8, 60, 696, 412), (760, 240)),
        ("mosaic", (1920, 1080), r(18, 135, 1686, 926), (1860, 540)),
    ];
    for (core, screen, want, way) in cases {
        let s = Settings { core: core.into(), ..Default::default() };
        let layout = ProjectionLayout::with_nav(Nav::of(core), Shell, screen);
        assert_eq!(layout.region, want, "{core} on {screen:?}");
        let cfg = session_config(&s, screen).projection();
        assert_eq!((cfg.content.w, cfg.content.h), (want.w, want.h), "{core} on {screen:?}: the phone lays out for the region");
        let mut rig = rig(screen, Shell, cfg);
        rig.router.set_region(Some(layout.region));
        rig.tap(want.x + want.w as i32 / 2, want.y + want.h as i32 / 2);
        assert_eq!(rig.phone_got(), down_up(want.w / 2, want.h / 2), "{core} on {screen:?}: the centre");
        rig.tap(want.x, want.y);
        rig.tap(want.x + want.w as i32 - 1, want.y + want.h as i32 - 1);
        assert_eq!(rig.phone_got(), [down_up(0, 0), down_up(want.w - 1, want.h - 1)].concat(), "{core} on {screen:?}: the corners");
        assert_eq!(rig.ui_got(), []);
        rig.tap(way.0, way.1);
        assert_eq!((rig.phone_got(), rig.ui_got()), (vec![], vec![pointer(way.0, way.1, true), pointer(way.0, way.1, false)]), "{core} on {screen:?}: the way around");
    }
}

/// A drag that leaves the region stays the phone's, clamped to the content's edge, until it lifts;
/// one that starts beside the region stays the UI's when it crosses into it.
#[test]
fn a_drag_belongs_where_it_landed() {
    let mut rig = rig((1920, 1080), Split, negotiated(Split, (1920, 1080)));
    rig.send(&[(720, 540, 0)], Down, 0);
    rig.send(&[(1700, 540, 0)], Moved, 0);
    rig.send(&[(1700, 2000, 0)], Up, 0);
    let edge = vec![(1439, 540, 0)];
    assert_eq!(rig.phone_got(), [(vec![(720, 540, 0)], Down, 0), (edge, Moved, 0), (vec![(1439, 1079, 0)], Up, 0)]);
    assert_eq!(rig.ui_got(), []);

    rig.send(&[(1700, 540, 0)], Down, 0);
    rig.send(&[(720, 540, 0)], Moved, 0);
    rig.send(&[(720, 540, 0)], Up, 0);
    assert_eq!(rig.phone_got(), []);
    assert_eq!(rig.ui_got(), [pointer(1700, 540, true), UiInput::Move { x: 720, y: 540 }, pointer(720, 540, false)]);
}

/// Multi-touch across the edge: each finger is the phone's or the UI's by where it landed. The phone
/// sees only its own fingers (a single one is a Down, not a PointerDown); the UI follows its one.
#[test]
fn multi_touch_splits_the_fingers() {
    let mut rig = rig((1920, 1080), Split, negotiated(Split, (1920, 1080)));
    let (phone, strip) = ((100, 100, 0), (1600, 900, 1));
    rig.send(&[phone], Down, 0);
    rig.send(&[phone, strip], PointerDown, 1);
    rig.send(&[(110, 100, 0), (1610, 900, 1)], Moved, 0);
    rig.send(&[(110, 100, 0), (1610, 900, 1)], PointerUp, 1);
    rig.send(&[(110, 100, 0)], Up, 0);
    assert_eq!(rig.phone_got(), [(vec![(100, 100, 0)], Down, 0), (vec![(110, 100, 0)], Moved, 0), (vec![(110, 100, 0)], Up, 0)]);
    assert_eq!(rig.ui_got(), [pointer(1600, 900, true), UiInput::Move { x: 1610, y: 900 }, pointer(1610, 900, false)]);

    // The other order: the UI's finger first, then one on the phone, which gets it as its first.
    rig.send(&[strip], Down, 0);
    rig.send(&[strip, (200, 300, 2)], PointerDown, 1);
    rig.send(&[strip, (200, 300, 2)], PointerUp, 1);
    rig.send(&[strip], Up, 0);
    assert_eq!(rig.phone_got(), [(vec![(200, 300, 2)], Down, 0), (vec![(200, 300, 2)], Up, 0)]);
    assert_eq!(rig.ui_got(), [pointer(1600, 900, true), pointer(1600, 900, false)]);

    // A second finger beside the region while the UI already follows one: nobody's.
    rig.send(&[strip], Down, 0);
    rig.send(&[strip, (1700, 100, 3)], PointerDown, 1);
    rig.send(&[strip, (1700, 100, 3)], PointerUp, 1);
    rig.send(&[strip], Up, 0);
    assert_eq!((rig.phone_got(), rig.ui_got()), (vec![], vec![pointer(1600, 900, true), pointer(1600, 900, false)]));
}

/// The mouse: the cursor plane goes where the pointer's tip is in screen pixels, whatever the
/// layout (it is not scaled with the video), and a click is the phone's or the UI's by that tip.
#[test]
fn a_click_goes_where_the_cursor_tip_is() {
    use evdev::{EventType, InputEvent, KeyCode, RelativeAxisCode as Rel};
    let (screen, p) = ((1920, 1080), projection(1920, 1080));
    let mut rig = rig(screen, Split, p);
    let mut mouse = MouseTracker::new(screen);
    let mut at = |rig: &mut Rig, dx: i32, dy: i32| {
        for ev in [InputEvent::new(EventType::RELATIVE.0, Rel::REL_X.0, dx), InputEvent::new(EventType::RELATIVE.0, Rel::REL_Y.0, dy), InputEvent::new(0, 0, 0)] {
            mouse.feed(ev).iter().for_each(|g| rig.route.send(g));
        }
        for v in [1, 0] {
            mouse.feed(InputEvent::new(EventType::KEY.0, KeyCode::BTN_LEFT.0, v)).iter().for_each(|g| rig.route.send(g));
        }
        mouse.cursor()
    };
    assert_eq!(at(&mut rig, -240, 0), (720, 540), "the tip, where the cursor plane is drawn");
    assert_eq!(rig.phone_got(), down_up(960, 540), "the content pixel under the tip");
    assert_eq!(at(&mut rig, 980, 0), (1700, 540));
    assert_eq!((rig.phone_got(), rig.ui_got()), (vec![], vec![pointer(1700, 540, true), pointer(1700, 540, false)]));
    assert_eq!(at(&mut rig, -261, 404), (1439, 944), "the region's last column and the video's last row");
    assert_eq!(rig.phone_got(), down_up(1919, 1079));
}

/// Home mid-gesture: the phone's pointers are lifted as before, and the UI's finger beside the region
/// gets its Up from the UI's own path. A layout change mid-gesture keeps the UI's finger the UI's.
#[test]
fn leaving_the_projection_or_the_split_keeps_every_up() {
    let mut rig = rig((1920, 1080), Split, negotiated(Split, (1920, 1080)));
    rig.send(&[(100, 100, 0)], Down, 0);
    rig.send(&[(100, 100, 0), (1600, 900, 1)], PointerDown, 1);
    rig.router.set_screen(Screen::Home);
    rig.send(&[(100, 100, 0), (1600, 900, 1)], PointerUp, 0);
    rig.send(&[(1600, 900, 1)], Up, 0);
    assert_eq!(rig.phone_got(), down_up(100, 100));
    assert_eq!(rig.ui_got(), [pointer(1600, 900, true), pointer(1600, 900, false)]);

    rig.router.set_screen(Screen::Projection);
    rig.send(&[(1600, 900, 1)], Down, 0);
    rig.router.set_region(None); // Full now, the finger still down
    rig.send(&[(1500, 900, 1)], Moved, 0);
    rig.send(&[(1500, 900, 1)], Up, 0);
    assert_eq!(rig.phone_got(), []);
    assert_eq!(rig.ui_got(), [pointer(1600, 900, true), UiInput::Move { x: 1500, y: 900 }, pointer(1500, 900, false)]);
    rig.tap(960, 540);
    assert_eq!(rig.phone_got(), down_up(720, 540), "Full: the stream set up for the split, pillarboxed, and mapped");
    assert_eq!(rig.ui_got(), []);
}

/// b2-split: the shell takes the touches beside the region, through the real route, and each of its targets raises its
/// action there; every touch on the video is the phone's and reaches no target. Both sizes, the session set up for the
/// region. Shell: the rail (its Auto key is Full now, the projection on the whole screen until Menu or the projection
/// ends); Split and Strip: the side (the phone's play/pause and next, as nothing local plays; Home; Full).
#[test]
fn the_shells_targets_take_the_touches_beside_the_region() {
    use oneauto::ui::{Ui, UiAction};
    let rail = vec![UiAction::Home, UiAction::FullScreen, UiAction::OpenMedia, UiAction::OpenPhone, UiAction::OpenVehicle, UiAction::OpenApps, UiAction::PhoneKey(84)];
    let side = vec![UiAction::PhoneKey(85), UiAction::PhoneKey(87), UiAction::Home, UiAction::FullScreen];
    for screen in [(800, 480), (1920, 1080)] {
        for (mode, want) in [(Shell, &rail), (Split, &side), (Strip, &side)] {
            let mut rig = rig(screen, mode, negotiated(mode, screen));
            let mut ui = Ui::new(screen.0, screen.1);
            ui.load_shell(false);
            ui.set_phone(true);
            ui.set_screen(Screen::Projection);
            ui.set_layout(rig.router.region().map(|region| ProjectionLayout { mode, region }));
            let (region, step) = (region(mode, screen), screen.1 as usize / 48);
            let mut raised: Vec<UiAction> = Vec::new();
            for y in (0..screen.1 as i32).step_by(step) {
                for x in (0..screen.0 as i32).step_by(step) {
                    rig.tap(x, y);
                    let (phone, input) = (rig.phone_got(), rig.ui_got());
                    input.into_iter().for_each(|ev| ui.input(ev));
                    let acts = ui.take_actions();
                    if region.contains(x, y) {
                        assert_eq!((phone.len(), acts), (2, vec![]), "({x}, {y}): {mode:?} on {screen:?}, the phone's");
                    } else {
                        assert_eq!(phone, [], "({x}, {y}): {mode:?} on {screen:?}, the side's");
                        for a in acts {
                            if !raised.contains(&a) {
                                raised.push(a);
                            }
                        }
                    }
                }
            }
            assert_eq!(&raised, want, "{mode:?} on {screen:?}");
        }
    }
}

/// The round trip: for random points, the touch mapping (screen to the phone's pixels, through the
/// real route) followed by its inverse (the phone's pixel to where it is drawn) gives the point back,
/// starting where the mapping is one to one: on screen when the video is scaled down or 1:1, in the
/// phone's pixels when it is scaled up (the 480p tier on a larger region).
#[test]
fn random_points_map_and_map_back() {
    let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut rand = |n: u32| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        (x % u64::from(n.max(1))) as u32
    };
    let small_tier = Settings { video_tier: "480p".into(), ..Default::default() };
    for screen in SCREENS.into_iter().chain([(1024, 600)]) {
        for mode in MODES {
            let sessions = [projection(screen.0, screen.1), negotiated(mode, screen), session_config(&Settings { aa_layout: mode, ..small_tier.clone() }, screen).projection()];
            for p in sessions {
                let region = region(mode, screen);
                let mut rig = rig(screen, mode, p);
                let (c, dst) = (p.content, fit(p.content.w, p.content.h, region));
                let to_phone = |rig: &mut Rig, (sx, sy): (i32, i32)| {
                    rig.tap(sx, sy);
                    let got = rig.phone_got();
                    assert_eq!(got.len(), 2, "({sx}, {sy}) in {dst:?}: {mode:?} on {screen:?}, {p:?}");
                    (got[0].0[0].0, got[0].0[0].1)
                };
                let (down, up) = (dst.w <= c.w && dst.h <= c.h, dst.w >= c.w && dst.h >= c.h);
                assert!(down || up, "fit keeps the aspect: {dst:?} for {c:?}");
                for _ in 0..300 {
                    if down {
                        let s = (dst.x + rand(dst.w) as i32, dst.y + rand(dst.h) as i32);
                        assert_eq!(to_screen(to_phone(&mut rig, s), region, &p), s, "{mode:?} on {screen:?}, {p:?}");
                    }
                    if up {
                        let t = (rand(c.w), rand(c.h));
                        assert_eq!(to_phone(&mut rig, to_screen(t, region, &p)), t, "{mode:?} on {screen:?}, {p:?}");
                    }
                }
                assert_eq!(rig.ui_got(), [], "a point on the video is never the UI's");
            }
        }
    }
}

/// The inverse of the touch mapping: the screen pixel the phone's content pixel `t` is drawn at,
/// rounded to nearest, with the content fitted into `region` as the display places it.
fn to_screen(t: (u32, u32), region: Rect, p: &Projection) -> (i32, i32) {
    let (c, dst) = (p.content, fit(p.content.w, p.content.h, region));
    let map = |v: u32, from: i32, span: u32, size: u32| from + ((2 * u64::from(v) * u64::from(span) + u64::from(size)) / (2 * u64::from(size))) as i32;
    (map(t.0, dst.x, dst.w, c.w), map(t.1, dst.y, dst.h, c.h))
}

fn hub(name: &str) -> (SettingsHub, std::path::PathBuf) {
    let path = std::env::temp_dir().join(format!("oneauto-aa-split-{}-{name}.toml", std::process::id()));
    let _ = std::fs::remove_file(&path);
    (SettingsHub::new(Settings::default(), path.clone()), path)
}

/// "Android Auto layout": shell, full, split or strip in settings.toml, Shell by default and for
/// anything else; a change is saved and is strict-valid.
#[test]
fn layout_setting_is_stored_in_settings_toml() {
    assert_eq!(Settings::default().aa_layout, Shell);
    assert_eq!(LayoutMode::ALL, MODES);
    let (hub, path) = hub("store");
    for mode in [Split, Strip, Full, Shell] {
        hub.apply(SettingChange::AaLayout(mode));
        assert_eq!(load(&path).aa_layout, mode);
        assert_eq!(check_strict(&path), Ok(()));
    }
    hub.apply(SettingChange::AaLayout(Strip));
    assert!(std::fs::read_to_string(&path).unwrap().contains("aa_layout = \"strip\""));
    for (text, mode) in [("aa_layout = \"split\"", Split), ("aa_layout = \"full\"", Full), ("aa_layout = \"Split\"", Shell), ("aa_layout = 3", Shell), ("aa_layout = \"sideways\"", Shell)] {
        std::fs::write(&path, text).unwrap();
        assert_eq!(load(&path).aa_layout, mode, "{text}");
        assert_eq!(check_strict(&path).is_ok(), matches!(mode, Split | Full), "{text}");
    }
}

/// Full is the session config of before (the screen, aspect-kept margins on one axis, the tier), and a router
/// with no region until the display thread publishes one; the default, Shell, offers its region exactly.
#[test]
fn full_offers_what_it_always_has_and_the_default_its_region() {
    let (router, _ui) = Router::new();
    assert_eq!(router.region(), None);
    let full = Settings { aa_layout: Full, ..Default::default() };
    for screen in SCREENS.into_iter().chain([(1024, 600)]) {
        let cfg = session_config(&full, screen);
        assert_eq!((cfg.display_width, cfg.display_height, cfg.tier, cfg.exact), (screen.0, screen.1, Some(settings::tier_for(&full, screen)), false));
        let cfg = session_config(&Settings::default(), screen);
        let shell = region(Shell, screen);
        assert_eq!((cfg.display_width, cfg.display_height, cfg.exact), (shell.w, shell.h, true), "{screen:?}");
    }
}

/// w1-calls: a call ringing over the projection (Full, and inside the shell): a tap on its panel is the UI's and never
/// reaches the phone; a tap elsewhere on the video is still the phone's; with the panel gone the phone has it all again.
#[test]
fn a_ringing_calls_panel_takes_its_taps_over_the_projection() {
    for mode in [Full, Shell] {
        let p = projection(800, 480);
        let mut rig = rig((800, 480), mode, p);
        let panel = oneauto::ui::incoming_rect(800, 480);
        rig.router.set_panel(Some(panel));
        let (x, y) = (panel.x + panel.w as i32 / 2, panel.y + panel.h as i32 / 2);
        rig.tap(x, y);
        assert!(rig.phone_got().is_empty(), "{mode:?}: the panel's tap");
        assert_eq!(rig.ui_got(), [pointer(x, y, true), pointer(x, y, false)], "{mode:?}");
        rig.tap(400, 120);
        assert_eq!(rig.phone_got().len(), 2, "{mode:?}: the video above the panel is the phone's");
        rig.router.set_panel(None);
        rig.tap(x, y);
        assert_eq!(rig.phone_got().len(), 2, "{mode:?}: no panel, the phone's again");
    }
}
