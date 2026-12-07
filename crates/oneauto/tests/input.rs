// SPDX-License-Identifier: GPL-3.0-or-later
//! Touch and mouse input, pure: synthetic evdev events through the trackers, gestures through the
//! gate, and the device scan. Docker has no /dev/input, so the device threads are not run here.

use std::path::PathBuf;

use aa_channels::PointerAction::{self, *};
use aa_channels::{Area, HeadUnitConfig, InputChannel, Projection, projection};
use aa_session::session::ChannelHandler;
use evdev::{AbsoluteAxisCode as Abs, AttributeSet, EventType, InputEvent, KeyCode, PropType, RelativeAxisCode as Rel, SynchronizationCode};
use oneauto::input::devices::{Kind, classify, scan_diff, scan_step};
use oneauto::input::controls::{Controls, Input, LongPress};
use oneauto::input::keys::{self, Action, KeyRoute, MusicKeys, REPEAT_AFTER, REPEAT_EVERY};
use oneauto::media::arbiter::{MusicOwner, Owner};
use oneauto::media::player::Cmd;
use oneauto::input::route::{Route, Router};
use oneauto::input::{Gesture, GenerationGate, MouseTracker, TouchTracker};
use oneauto::outbox::{Outbox, OutboxRx};
use oneauto::screen::{ScreenSize, SessionProjection};
use oneauto::settings::{Settings, SettingsHub};
use oneauto::ui::{Screen, UiInput, UiKey};
use prost::Message as _;

fn abs(code: Abs, v: i32) -> InputEvent {
    InputEvent::new(EventType::ABSOLUTE.0, code.0, v)
}

fn rel(code: Rel, v: i32) -> InputEvent {
    InputEvent::new(EventType::RELATIVE.0, code.0, v)
}

fn button(v: i32) -> InputEvent {
    InputEvent::new(EventType::KEY.0, KeyCode::BTN_LEFT.0, v)
}

fn syn() -> InputEvent {
    InputEvent::new(EventType::SYNCHRONIZATION.0, 0, 0)
}

fn g(pointers: &[(i32, i32, u32)], action: PointerAction, action_index: u32) -> Gesture {
    Gesture { pointers: pointers.to_vec(), action, action_index }
}

fn touch(t: &mut TouchTracker, events: &[InputEvent]) -> Vec<Gesture> {
    events.iter().flat_map(|&e| t.feed(e)).collect()
}

fn mouse(m: &mut MouseTracker, events: &[InputEvent]) -> Vec<Gesture> {
    events.iter().filter_map(|&e| m.feed(e)).collect()
}

type Report = (Vec<(u32, u32, u32)>, PointerAction, u32);
type View = Option<((u32, u32), Projection)>;

/// What the gate sends for `gesture`, the send accepted.
fn pass(gate: &mut GenerationGate, gesture: Gesture, view: View, generation: u64) -> Option<Report> {
    let mut sent = None;
    gate.pass(&gesture, view, generation, |p, a, i| {
        sent = Some((p.to_vec(), a, i));
        true
    });
    sent
}

#[test]
fn single_touch_down_move_up() {
    let mut t = TouchTracker::new((0, 1023), (0, 599), (1024, 600)); // one ABS unit a pixel
    let (slot, id, x, y) = (Abs::ABS_MT_SLOT, Abs::ABS_MT_TRACKING_ID, Abs::ABS_MT_POSITION_X, Abs::ABS_MT_POSITION_Y);
    assert_eq!(touch(&mut t, &[abs(slot, 0), abs(id, 5), abs(x, 100), abs(y, 200), syn()]), [g(&[(100, 200, 0)], Down, 0)]);
    assert_eq!(touch(&mut t, &[abs(x, 110), syn()]), [g(&[(110, 200, 0)], Moved, 0)]);
    assert_eq!(touch(&mut t, &[abs(id, -1), syn()]), [g(&[(110, 200, 0)], Up, 0)]);
    assert_eq!(touch(&mut t, &[abs(x, 120), syn()]), [], "a slot with no finger sends nothing");
    // Unplugged mid-touch: the finger still gets its Up.
    assert_eq!(touch(&mut t, &[abs(id, 6), syn()]), [g(&[(120, 200, 0)], Down, 0)]);
    assert_eq!(t.lift_all(), [g(&[(120, 200, 0)], Up, 0)]);
}

#[test]
fn second_finger_is_pointer_down_with_index() {
    let mut t = TouchTracker::new((0, 2047), (0, 1199), (1024, 600)); // two ABS units a pixel
    let (slot, id, x, y) = (Abs::ABS_MT_SLOT, Abs::ABS_MT_TRACKING_ID, Abs::ABS_MT_POSITION_X, Abs::ABS_MT_POSITION_Y);
    assert_eq!(touch(&mut t, &[abs(slot, 0), abs(id, 1), abs(x, 200), abs(y, 400), syn()]), [g(&[(100, 200, 0)], Down, 0)]);
    let two = [(100, 200, 0), (300, 400, 1)];
    assert_eq!(touch(&mut t, &[abs(slot, 1), abs(id, 2), abs(x, 600), abs(y, 800), syn()]), [g(&two, PointerDown, 1)]);
    assert_eq!(touch(&mut t, &[abs(slot, 1), abs(id, -1), syn()]), [g(&two, PointerUp, 1)]);
    assert_eq!(touch(&mut t, &[abs(slot, 0), abs(id, -1), syn()]), [g(&[(100, 200, 0)], Up, 0)]);
    // One report per finger that went down or up in a frame (5.3), then one for the motion.
    let frame = [abs(slot, 0), abs(id, 3), abs(slot, 1), abs(id, 4), syn()];
    assert_eq!(touch(&mut t, &frame), [g(&[(100, 200, 0)], Down, 0), g(&two, PointerDown, 1)]);
    let frame = [abs(slot, 0), abs(id, -1), abs(slot, 1), abs(x, 610), syn()];
    assert_eq!(touch(&mut t, &frame), [g(&[(100, 200, 0), (305, 400, 1)], PointerUp, 0), g(&[(305, 400, 1)], Moved, 0)]);
    // A new tracking id on a slot without a lift between is the old finger up and a new one down.
    let frame = [abs(id, 9), syn()];
    assert_eq!(touch(&mut t, &frame), [g(&[(305, 400, 1)], Up, 0), g(&[(305, 400, 1)], Down, 0)]);
}

/// After SYN_DROPPED the device's state is unknown: everything up to the next SYN_REPORT is ignored,
/// then every finger is lifted. A lift lost in the drop would otherwise hold a phantom finger.
#[test]
fn syn_dropped_lifts_all_pointers() {
    let mut t = TouchTracker::new((0, 1023), (0, 599), (1024, 600));
    let (slot, id, x, y) = (Abs::ABS_MT_SLOT, Abs::ABS_MT_TRACKING_ID, Abs::ABS_MT_POSITION_X, Abs::ABS_MT_POSITION_Y);
    let two = [(100, 200, 0), (300, 400, 1)];
    let down = [abs(slot, 0), abs(id, 1), abs(x, 100), abs(y, 200), abs(slot, 1), abs(id, 2), abs(x, 300), abs(y, 400), syn()];
    assert_eq!(touch(&mut t, &down).last(), Some(&g(&two, PointerDown, 1)));
    let dropped = InputEvent::new(EventType::SYNCHRONIZATION.0, SynchronizationCode::SYN_DROPPED.0, 0);
    let frame = [dropped, abs(slot, 0), abs(id, -1), abs(x, 999), syn()];
    assert_eq!(touch(&mut t, &frame), [g(&two, PointerUp, 0), g(&[(300, 400, 1)], Up, 0)]);
    // The next tap is a plain Down with one pointer, not a PointerDown beside a phantom.
    assert_eq!(touch(&mut t, &[abs(id, 7), abs(x, 50), abs(y, 60), syn()]), [g(&[(50, 60, 1)], Down, 0)]);
}

#[test]
fn mouse_click_drag_release() {
    let mut m = MouseTracker::new((1024, 600));
    assert_eq!(m.cursor(), (512, 300), "R30: a new mouse starts at the screen's centre");
    assert_eq!(mouse(&mut m, &[rel(Rel::REL_X, 100), button(1), syn()]), [g(&[(612, 300, 0)], Down, 0)]);
    assert_eq!(mouse(&mut m, &[rel(Rel::REL_X, 10), syn()]), [g(&[(622, 300, 0)], Moved, 0)]);
    assert_eq!(mouse(&mut m, &[button(0), syn()]), [g(&[(622, 300, 0)], Up, 0)]);
    assert_eq!(mouse(&mut m, &[rel(Rel::REL_Y, 5), syn()]), [], "motion with no button held sends nothing");
    assert_eq!(m.cursor(), (622, 305));
}

#[test]
fn mouse_cursor_clamps_to_screen() {
    let mut m = MouseTracker::new((1024, 600));
    mouse(&mut m, &[rel(Rel::REL_X, -10000), rel(Rel::REL_Y, 10000), syn()]);
    assert_eq!(m.cursor(), (0, 599));
}

#[test]
fn drag_off_content_clamps_and_lifts() {
    // A 1080p session on a 1024x600 screen: the content shows at 1024x576, with 12 px bands above and below.
    let view = Some(((1024, 600), projection(1920, 1080)));
    let mut gate = GenerationGate::default();
    assert_eq!(pass(&mut gate, g(&[(512, 300, 0)], Down, 0), view, 1), Some((vec![(960, 540, 0)], Down, 0)));
    assert_eq!(pass(&mut gate, g(&[(512, 5, 0)], Moved, 0), view, 1), Some((vec![(960, 0, 0)], Moved, 0)));
    assert_eq!(pass(&mut gate, g(&[(512, 5, 0)], Up, 0), view, 1), Some((vec![(960, 0, 0)], Up, 0)));
    // A down in the band is dropped, and so is everything until its up.
    assert_eq!(pass(&mut gate, g(&[(512, 595, 0)], Down, 0), view, 1), None);
    assert_eq!(pass(&mut gate, g(&[(512, 300, 0)], Moved, 0), view, 1), None);
    assert_eq!(pass(&mut gate, g(&[(512, 300, 0)], Up, 0), view, 1), None);
    // A second finger landing in the band is left out: the phone sees one finger, so its lift is Up.
    assert_eq!(pass(&mut gate, g(&[(512, 300, 0)], Down, 0), view, 1), Some((vec![(960, 540, 0)], Down, 0)));
    assert_eq!(pass(&mut gate, g(&[(512, 300, 0), (100, 2, 1)], PointerDown, 1), view, 1), None);
    assert_eq!(pass(&mut gate, g(&[(512, 300, 0), (100, 2, 1)], PointerUp, 1), view, 1), None);
    assert_eq!(pass(&mut gate, g(&[(512, 300, 0)], Up, 0), view, 1), Some((vec![(960, 540, 0)], Up, 0)));
}

#[test]
fn gesture_from_an_old_session_is_dropped_until_lift() {
    let view = Some(((1024, 600), projection(1024, 600)));
    let mut gate = GenerationGate::default();
    assert_eq!(pass(&mut gate, g(&[(512, 300, 0)], Down, 0), view, 1).map(|r| r.1), Some(Down));
    // A new session: it never saw that down.
    assert_eq!(pass(&mut gate, g(&[(520, 300, 0)], Moved, 0), view, 2), None);
    assert_eq!(pass(&mut gate, g(&[(520, 300, 0)], Up, 0), view, 2), None);
    assert_eq!(pass(&mut gate, g(&[(512, 300, 0)], Down, 0), view, 2).map(|r| r.1), Some(Down));
}

/// T9: a Down queued after the session started but before the phone opened the input channel never
/// reached the phone. The session renews the outbox at that open (tests/m1.rs,
/// input_channel_open_renews_the_outbox), so the gate drops the gesture until it lifts.
#[test]
fn down_before_the_input_channel_opens_is_dropped_until_lift() {
    let view = Some(((1024, 600), projection(1024, 600)));
    let (outbox, mut gate) = (Outbox::new(), GenerationGate::default());
    let _session = outbox.open();
    let mut send = |gesture: Gesture| {
        let generation = outbox.generation();
        let mut sent = None;
        gate.pass(&gesture, view, generation, |p, a, i| {
            sent = Some(a);
            outbox.send_in(generation, aa_channels::touch_message(0, p, a, i))
        });
        sent
    };
    assert_eq!(send(g(&[(512, 300, 0)], Down, 0)), Some(Down), "queued, but the channel is not open yet");
    let input = outbox.open(); // the phone opens channel 8
    assert_eq!(send(g(&[(520, 300, 0)], Moved, 0)), None);
    assert_eq!(send(g(&[(520, 300, 0)], Up, 0)), None);
    assert!(input.try_recv().is_none(), "nothing of that gesture reaches the phone");
    assert_eq!(send(g(&[(512, 300, 0)], Down, 0)), Some(Down), "the next touch goes through");
    assert!(input.try_recv().is_some());
}

/// R31: send only with both a session (its projection) and a display (its size).
#[test]
fn nothing_is_sent_without_a_session_or_display() {
    let view = Some(((1024, 600), projection(1024, 600)));
    let mut gate = GenerationGate::default();
    let mut calls = 0;
    for gesture in [g(&[(512, 300, 0)], Down, 0), g(&[(520, 300, 0)], Moved, 0), g(&[(520, 300, 0)], Up, 0)] {
        gate.pass(&gesture, None, 1, |_, _, _| {
            calls += 1;
            true
        });
    }
    assert_eq!(calls, 0);
    // A down the outbox refused was never sent: no moves or up for it either.
    gate.pass(&g(&[(512, 300, 0)], Down, 0), view, 1, |_, _, _| false);
    assert_eq!(pass(&mut gate, g(&[(520, 300, 0)], Moved, 0), view, 1), None);
    assert_eq!(pass(&mut gate, g(&[(520, 300, 0)], Up, 0), view, 1), None);
}

#[test]
fn scanner_adds_new_devices_and_forgets_removed_ones() {
    let p = |n: &str| PathBuf::from(format!("/dev/input/{n}"));
    let (added, removed) = scan_diff(&[p("event0"), p("event1")], &[p("event1"), p("event2")]);
    assert_eq!((added, removed), (vec![p("event2")], vec![p("event0")]));
    assert_eq!(scan_diff(&[p("event1")], &[p("event1")]), (vec![], vec![]));
}

#[test]
fn devices_are_classified_by_capabilities() {
    let direct: AttributeSet<PropType> = [PropType::DIRECT].into_iter().collect();
    let none = AttributeSet::<PropType>::new();
    let mt: AttributeSet<Abs> = [Abs::ABS_MT_SLOT, Abs::ABS_MT_POSITION_X, Abs::ABS_MT_POSITION_Y].into_iter().collect();
    let rel: AttributeSet<Rel> = [Rel::REL_X, Rel::REL_Y].into_iter().collect();
    let btn: AttributeSet<KeyCode> = [KeyCode::BTN_LEFT].into_iter().collect();
    let keys: AttributeSet<KeyCode> = [KeyCode::KEY_A].into_iter().collect();
    let keyboard: AttributeSet<KeyCode> = [KeyCode::KEY_A, KeyCode::KEY_ENTER].into_iter().collect();
    let with_button: AttributeSet<KeyCode> = [KeyCode::KEY_A, KeyCode::KEY_ENTER, KeyCode::BTN_LEFT].into_iter().collect();
    // R51: most USB keyboards put the media and volume keys on a separate consumer-control node.
    let media: AttributeSet<KeyCode> = [KeyCode::KEY_VOLUMEUP, KeyCode::KEY_PLAYPAUSE, KeyCode::KEY_NEXTSONG].into_iter().collect();
    let power: AttributeSet<KeyCode> = [KeyCode::KEY_POWER].into_iter().collect();
    assert_eq!(classify(&direct, Some(&mt), None, None), Some(Kind::Touchscreen));
    assert_eq!(classify(&none, Some(&mt), None, Some(&btn)), None, "a touchpad is not direct");
    assert_eq!(classify(&none, None, Some(&rel), Some(&btn)), Some(Kind::Mouse));
    // O-14: any key or a turning axis without a left button: a steering-wheel adapter's unusual keys can be learnt.
    assert_eq!(classify(&none, None, Some(&rel), Some(&keys)), Some(Kind::Keyboard), "no left button");
    assert_eq!(classify(&none, None, None, Some(&keys)), Some(Kind::Keyboard), "a key we don't map, to learn");
    let dial: AttributeSet<Rel> = [Rel::REL_DIAL].into_iter().collect();
    let push: AttributeSet<KeyCode> = [KeyCode::BTN_0].into_iter().collect();
    assert_eq!(classify(&none, None, Some(&dial), Some(&push)), Some(Kind::Keyboard), "a knob: its turn and its push");
    assert_eq!(classify(&none, None, None, Some(&push)), None, "buttons alone (a joystick's) are not ours");
    assert_eq!(classify(&none, None, None, Some(&keyboard)), Some(Kind::Keyboard));
    assert_eq!(classify(&none, None, None, Some(&with_button)), None, "a left button: not a keyboard");
    assert_eq!(classify(&none, None, Some(&rel), Some(&with_button)), Some(Kind::Mouse));
    assert_eq!(classify(&none, None, None, Some(&media)), Some(Kind::Keyboard), "a consumer-control node");
    assert_eq!(classify(&none, None, None, Some(&power)), Some(Kind::Keyboard), "a power button: no action unless learnt");
    assert_eq!(classify(&none, None, Some(&rel), Some(&btn)), Some(Kind::Mouse), "a mouse is still a mouse");
}

/// R42's map and O-15's: a keyboard's, a remote's and the consumer-control keys, each to its action; every phone
/// keycode an action has is one discovery offers.
#[test]
fn default_actions() {
    use Action as A;
    use KeyCode as K;
    let offered = InputChannel::new(&HeadUnitConfig::default()).descriptor().input.unwrap().keycodes;
    let map = [
        (K::KEY_UP, A::Up), (K::KEY_DOWN, A::Down), (K::KEY_LEFT, A::Left), (K::KEY_RIGHT, A::Right),
        (K::KEY_ENTER, A::Select), (K::KEY_KPENTER, A::Select), (K::KEY_OK, A::Select), (K::KEY_SELECT, A::Select),
        (K::KEY_ESC, A::Back), (K::KEY_BACKSPACE, A::Back), (K::KEY_BACK, A::Back), (K::KEY_EXIT, A::Back),
        (K::KEY_HOME, A::Home), (K::KEY_HOMEPAGE, A::Home), (K::KEY_F2, A::Menu), (K::KEY_MENU, A::Menu), (K::KEY_CONTEXT_MENU, A::Menu),
        (K::KEY_PLAYPAUSE, A::PlayPause), (K::KEY_PLAY, A::Play), (K::KEY_PLAYCD, A::Play), (K::KEY_PAUSE, A::Pause), (K::KEY_PAUSECD, A::Pause),
        (K::KEY_STOPCD, A::Stop), (K::KEY_STOP, A::Stop), (K::KEY_NEXTSONG, A::NextTrack), (K::KEY_PREVIOUSSONG, A::PreviousTrack),
        (K::KEY_FASTFORWARD, A::FastForward), (K::KEY_REWIND, A::Rewind), (K::KEY_VOLUMEUP, A::VolumeUp), (K::KEY_VOLUMEDOWN, A::VolumeDown),
        (K::KEY_MUTE, A::Mute), (K::KEY_PICKUP_PHONE, A::Answer), (K::KEY_PHONE, A::Answer), (K::KEY_HANGUP_PHONE, A::HangUp),
        (K::KEY_VOICECOMMAND, A::Voice), (K::KEY_ASSISTANT, A::Voice), (K::KEY_SEARCH, A::Voice),
    ];
    for (key, a) in map {
        assert_eq!(keys::default_action(key), Some(a), "{key:?}");
        assert!(a.android().is_none_or(|c| offered.contains(&(c as i32))), "{a:?}'s {:?} is not offered", a.android());
    }
    assert_eq!(keys::default_action(K::KEY_A), None);
}

fn hub(name: &str) -> SettingsHub {
    let path = std::env::temp_dir().join(format!("oneauto-input-{}-{name}.toml", std::process::id()));
    let _ = std::fs::remove_file(&path);
    SettingsHub::new(Settings::default(), path)
}

/// The keys the phone got, as (keycode, down); a turn of its rotary as (65536, clockwise).
fn keys_sent(phone: &OutboxRx) -> Vec<(u32, bool)> {
    let report = |m: aa_session::message::Message| aa_proto::pb::InputReport::decode(m.payload()).unwrap();
    let sent = |r: aa_proto::pb::InputReport| match (r.key_event, r.relative_event) {
        (Some(k), _) => (k.keys[0].keycode, k.keys[0].down),
        (_, Some(t)) => (t.data[0].keycode, t.data[0].delta > 0),
        _ => panic!("neither a key nor a turn"),
    };
    std::iter::from_fn(|| phone.try_recv()).map(report).map(sent).collect()
}

/// A route with its own controls file, so a test's learnt keys don't meet another's.
fn route(name: &str) -> (KeyRoute, OutboxRx, Router, std::sync::mpsc::Receiver<UiInput>, SettingsHub) {
    let outbox = Outbox::new();
    let phone = outbox.open();
    let path = std::env::temp_dir().join(format!("oneauto-input-{}-{name}-controls.toml", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let (router, ui) = Router::with_controls(Controls::new(path));
    let hub = hub(name);
    (KeyRoute::new(outbox, router.clone(), hub.clone()).for_device("keyboard"), phone, router, ui, hub)
}

fn ui_got(ui: &std::sync::mpsc::Receiver<UiInput>) -> Vec<UiInput> {
    std::iter::from_fn(|| ui.try_recv().ok()).collect()
}

/// R41: off the projection a key reaches the UI once, at its press, as the UI's key (Escape and
/// Backspace are Back); keys the UI has no use for are dropped, and nothing reaches the phone.
/// The volume keys step our own volume, clamped to 0-100, on any screen.
#[test]
fn keys_go_to_ui_when_not_projecting() {
    use KeyCode as K;
    let outbox = Outbox::new();
    let phone = outbox.open();
    let (router, ui) = Router::new();
    let hub = hub("keys-ui");
    let mut keys = KeyRoute::new(outbox, router.clone(), hub.clone());
    router.set_screen(Screen::Home);
    let mut press = |key| {
        keys.feed(key, 1);
        keys.feed(key, 0);
    };
    let to_ui = [
        (K::KEY_ENTER, UiKey::Enter), (K::KEY_ESC, UiKey::Back), (K::KEY_BACKSPACE, UiKey::Back), (K::KEY_UP, UiKey::Up),
        (K::KEY_DOWN, UiKey::Down), (K::KEY_LEFT, UiKey::Left), (K::KEY_RIGHT, UiKey::Right), (K::KEY_F2, UiKey::Menu), (K::KEY_MENU, UiKey::Menu),
        (K::KEY_HOME, UiKey::Home), (K::KEY_OK, UiKey::Enter),
    ];
    for (key, k) in to_ui {
        press(key);
        assert_eq!(ui_got(&ui), [UiInput::Key(k)], "{key:?}");
    }
    press(K::KEY_A);
    assert_eq!((ui_got(&ui), keys_sent(&phone)), (vec![], vec![]));
    hub.update(|s| s.volume = 95);
    press(K::KEY_VOLUMEUP);
    assert_eq!(hub.get().volume, 100);
    press(K::KEY_VOLUMEUP);
    assert_eq!(hub.get().volume, 100, "clamped");
    keys.feed(K::KEY_VOLUMEDOWN, 1);
    keys.feed(K::KEY_VOLUMEDOWN, 2); // autorepeat: only the arrows repeat
    keys.feed(K::KEY_VOLUMEDOWN, 0);
    assert_eq!(hub.get().volume, 95);
    // O-15: Mute is ours too, a toggle; a volume key unmutes, as a car's does.
    let mut tap = |key| [1, 2, 0].into_iter().for_each(|v| keys.feed(key, v));
    tap(K::KEY_MUTE);
    assert!(hub.muted());
    tap(K::KEY_MUTE);
    assert!(!hub.muted());
    tap(K::KEY_MUTE);
    tap(K::KEY_VOLUMEDOWN);
    assert!(!hub.muted() && hub.get().volume == 90);
    assert_eq!((ui_got(&ui), keys_sent(&phone)), (vec![], vec![]), "volume is ours, never the phone's");
    // O-14: the kernel's autorepeat is ignored (ours is timed: `held_keys_repeat_and_select_long_press`).
    for value in [1, 2, 2, 0] {
        keys.feed(K::KEY_RIGHT, value);
    }
    assert_eq!(ui_got(&ui), [UiInput::Key(UiKey::Right)]);
}

/// O-14 (docs/design/input-design.md, rules 8 and 9): a held arrow moves once, then after REPEAT_AFTER every REPEAT_EVERY,
/// as repeats; a held volume key steps the same way; nothing else repeats. Select acts at its release, or at LONG_PRESS
/// while held as Back (the default) or Home, once; its release then does nothing.
#[test]
fn held_keys_repeat_and_select_long_press() {
    use KeyCode as K;
    let (mut keys, phone, router, ui, hub) = route("held");
    router.set_screen(Screen::Home);
    let t = std::time::Instant::now();
    keys.feed_at(K::KEY_DOWN, 1, t);
    assert_eq!(keys.due(), Some(t + REPEAT_AFTER));
    keys.tick(t + REPEAT_AFTER - std::time::Duration::from_millis(1));
    keys.tick(t + REPEAT_AFTER);
    keys.tick(t + REPEAT_AFTER + REPEAT_EVERY);
    keys.feed_at(K::KEY_DOWN, 0, t + REPEAT_AFTER + REPEAT_EVERY);
    assert_eq!(keys.due(), None, "released: nothing more");
    assert_eq!(ui_got(&ui), [UiInput::Key(UiKey::Down), UiInput::Repeat(UiKey::Down), UiInput::Repeat(UiKey::Down)]);
    hub.update(|s| s.volume = 50);
    keys.feed_at(K::KEY_VOLUMEUP, 1, t);
    keys.tick(t + REPEAT_AFTER);
    keys.feed_at(K::KEY_VOLUMEUP, 0, t + REPEAT_AFTER);
    assert_eq!(hub.get().volume, 60, "a held volume key steps on");
    keys.feed_at(K::KEY_PLAYPAUSE, 1, t);
    assert_eq!(keys.due(), None, "media keys don't repeat");
    keys.feed_at(K::KEY_PLAYPAUSE, 0, t);
    keys_sent(&phone);
    // Select: at its release.
    keys.feed_at(K::KEY_ENTER, 1, t);
    assert_eq!(ui_got(&ui), [], "not at the press");
    keys.feed_at(K::KEY_ENTER, 0, t + std::time::Duration::from_millis(300));
    assert_eq!(ui_got(&ui), [UiInput::Key(UiKey::Enter)]);
    // Held: Back at LONG_PRESS, once; the release does nothing; then Home, as set.
    for (long, want) in [(LongPress::Back, UiKey::Back), (LongPress::Home, UiKey::Home)] {
        router.controls().set_long_press(long);
        keys.feed_at(K::KEY_ENTER, 1, t);
        assert_eq!(keys.due(), Some(t + oneauto::ui::LONG_PRESS));
        keys.tick(t + oneauto::ui::LONG_PRESS);
        keys.tick(t + oneauto::ui::LONG_PRESS * 3);
        assert_eq!(keys.due(), None);
        keys.feed_at(K::KEY_ENTER, 0, t + oneauto::ui::LONG_PRESS * 3);
        assert_eq!(ui_got(&ui), [UiInput::Key(want)], "{long:?}");
    }
}

/// O-14: over the projection the phone gets each arrow, Select and Back as a press and release at once (Select at its
/// release; nothing is ever left down on the phone), each repeat again, and a rotary's turn as its relative event;
/// Home and Menu stay the UI's; a long press of Select is the phone's Back.
#[test]
fn projection_gets_dpad_clicks_and_rotary() {
    use KeyCode as K;
    let (mut keys, phone, router, ui, _hub) = route("projection");
    router.set_screen(Screen::Projection);
    let t = std::time::Instant::now();
    keys.feed_at(K::KEY_RIGHT, 1, t);
    keys.tick(t + REPEAT_AFTER);
    keys.feed_at(K::KEY_RIGHT, 0, t + REPEAT_AFTER);
    assert_eq!(keys_sent(&phone), [(22, true), (22, false), (22, true), (22, false)]);
    keys.feed_at(K::KEY_ENTER, 1, t);
    assert_eq!(keys_sent(&phone), [], "Select waits for its release");
    keys.feed_at(K::KEY_ENTER, 0, t);
    keys.feed_at(K::KEY_ESC, 1, t);
    keys.feed_at(K::KEY_ESC, 0, t);
    assert_eq!(keys_sent(&phone), [(23, true), (23, false), (4, true), (4, false)]);
    keys.feed_at(K::KEY_ENTER, 1, t);
    keys.tick(t + oneauto::ui::LONG_PRESS);
    keys.feed_at(K::KEY_ENTER, 0, t + oneauto::ui::LONG_PRESS);
    assert_eq!(keys_sent(&phone), [(4, true), (4, false)], "held: the phone's Back");
    keys.turn(Rel::REL_DIAL, 2, t);
    keys.turn(Rel::REL_DIAL, -1, t);
    keys.turn(Rel::REL_DIAL, i32::MAX, t);
    assert_eq!(keys_sent(&phone), [(65536, true); 2].into_iter().chain([(65536, false)]).chain([(65536, true); 8]).collect::<Vec<_>>(), "at most 8 a report");
    for key in [K::KEY_HOME, K::KEY_F2] {
        keys.feed_at(key, 1, t);
        keys.feed_at(key, 0, t);
    }
    assert_eq!((keys_sent(&phone), ui_got(&ui)), (vec![], vec![UiInput::Key(UiKey::Home), UiInput::Key(UiKey::Menu)]));
    // Off the projection a turn is the UI's: the next control in reading order.
    router.set_screen(Screen::Home);
    keys.turn(Rel::REL_DIAL, -1, t);
    assert_eq!(ui_got(&ui), [UiInput::Key(UiKey::Prev)]);
}

/// O-14: Settings › Vehicle › Controls: a key learnt for an action on a device is that action there, from then on; the
/// press that is learnt does nothing else; another device's same key keeps its default.
#[test]
fn learnt_keys_route() {
    use KeyCode as K;
    let (mut keys, phone, router, ui, hub) = route("learnt");
    router.set_screen(Screen::Home);
    let t = std::time::Instant::now();
    router.controls().learn(Action::Up, t);
    keys.feed_at(K::KEY_VOLUMEUP, 1, t);
    keys.feed_at(K::KEY_VOLUMEUP, 0, t);
    assert_eq!((ui_got(&ui), hub.get().volume), (vec![], Settings::default().volume), "learnt, nothing else");
    keys.feed_at(K::KEY_VOLUMEUP, 1, t);
    keys.feed_at(K::KEY_VOLUMEUP, 0, t);
    assert_eq!(ui_got(&ui), [UiInput::Key(UiKey::Up)]);
    assert_eq!(router.controls().action("dac", Input::Key(K::KEY_VOLUMEUP), t), Some(Action::VolumeUp));
    assert_eq!(router.controls().devices().0, ["keyboard"]);
    assert_eq!(keys_sent(&phone), []);
}

/// Security review 0.12.0: the canbox (its process untrusted): its media and volume keys act by default; its arrows and
/// OK only once the maintainer taught them, and then as `Untrusted` (so the UI can refuse Select where security rests on it);
/// at most five presses a second.
#[test]
fn the_canbox_moves_about_only_with_taught_keys_and_slowly() {
    use KeyCode as K;
    let (keys, phone, router, ui, hub) = route("canbox");
    let mut keys = keys.for_device("Canbox").untrusted();
    router.set_screen(Screen::Home);
    hub.update(|s| s.volume = 50);
    let mut t = std::time::Instant::now();
    let press = |keys: &mut KeyRoute, k, t| {
        keys.feed_at(k, 1, t);
        keys.feed_at(k, 0, t);
    };
    press(&mut keys, K::KEY_OK, t);
    press(&mut keys, K::KEY_UP, t);
    assert_eq!(ui_got(&ui), [], "not taught: nothing");
    press(&mut keys, K::KEY_VOLUMEUP, t);
    assert_eq!(hub.get().volume, 55, "volume by default");
    t += std::time::Duration::from_secs(2);
    router.controls().learn(Action::Select, t);
    press(&mut keys, K::KEY_OK, t); // taught
    press(&mut keys, K::KEY_OK, t);
    assert_eq!(ui_got(&ui), [UiInput::Untrusted(UiKey::Enter)]);
    // Five presses in a second at most: the sixth and seventh are dropped; a second later it acts again.
    t += std::time::Duration::from_secs(2);
    (0..7).for_each(|_| press(&mut keys, K::KEY_OK, t));
    assert_eq!(ui_got(&ui).len(), 5);
    press(&mut keys, K::KEY_OK, t + std::time::Duration::from_millis(1001));
    assert_eq!(ui_got(&ui), [UiInput::Untrusted(UiKey::Enter)]);
    assert_eq!(keys_sent(&phone), []);
}

/// b2-split: while the shell's side beside the projection has the knob (`Router::set_knob`, its outline up), the
/// knob's keys (the arrows, Enter, Back) are the UI's, and a key the phone has down gets its up first; every other
/// key still goes to the phone. Without it, they are all the phone's again.
#[test]
fn the_side_takes_the_knobs_keys_while_it_has_the_knob() {
    use KeyCode as K;
    let outbox = Outbox::new();
    let phone = outbox.open();
    let (router, ui) = Router::new();
    let mut keys = KeyRoute::new(outbox, router.clone(), hub("keys-knob"));
    let press = |keys: &mut KeyRoute, key| {
        keys.feed(key, 1);
        keys.feed(key, 0);
    };
    router.set_screen(Screen::Projection);
    keys.feed(K::KEY_DOWN, 1); // the phone's, at the press: a press and release at once
    router.set_knob(true);
    assert!(router.knob() && router.to_phone(), "pointers still go by where they land");
    for (key, k) in [(K::KEY_DOWN, UiKey::Down), (K::KEY_UP, UiKey::Up), (K::KEY_LEFT, UiKey::Left), (K::KEY_RIGHT, UiKey::Right), (K::KEY_ENTER, UiKey::Enter), (K::KEY_ESC, UiKey::Back)] {
        press(&mut keys, key);
        assert_eq!(ui_got(&ui), [UiInput::Key(k)], "{key:?}");
    }
    assert_eq!(keys_sent(&phone), [(20, true), (20, false)], "the first, then nothing");
    press(&mut keys, K::KEY_PLAYPAUSE);
    press(&mut keys, K::KEY_SEARCH);
    assert_eq!((keys_sent(&phone), ui_got(&ui)), (vec![(85, true), (85, false), (84, true), (84, false)], vec![]), "the others stay the phone's");
    router.set_knob(false);
    press(&mut keys, K::KEY_ENTER);
    assert_eq!((keys_sent(&phone), ui_got(&ui)), (vec![(23, true), (23, false)], vec![]), "the knob is the phone's again");
}

/// R42, O-14: a down the phone never got gets no up: every key is a press and release at once, sent in one session;
/// a new session (or the input channel opening again) gets only what follows.
#[test]
fn phone_never_has_a_key_left_down() {
    use KeyCode as K;
    let outbox = Outbox::new();
    let phone = outbox.open();
    let (router, _ui) = Router::new();
    let mut keys = KeyRoute::new(outbox.clone(), router.clone(), hub("keys-phone"));
    router.set_screen(Screen::Projection);
    keys.feed(K::KEY_UP, 1);
    let renewed = outbox.open(); // the phone opens the input channel again
    keys.feed(K::KEY_UP, 0);
    keys.feed(K::KEY_DOWN, 1);
    keys.release_all(); // the keyboard is gone
    assert_eq!((keys_sent(&phone), keys_sent(&renewed)), (vec![(19, true), (19, false)], vec![(20, true), (20, false)]));
}

/// Devices are untrusted: bogus slots and tracking ids, huge values, zero and inverted ranges.
#[test]
fn hostile_events_do_not_panic() {
    let (slot, id, x, y) = (Abs::ABS_MT_SLOT, Abs::ABS_MT_TRACKING_ID, Abs::ABS_MT_POSITION_X, Abs::ABS_MT_POSITION_Y);
    let events = [
        abs(slot, -1), abs(id, 7), abs(slot, i32::MAX), abs(id, 3), abs(x, i32::MAX), syn(),
        abs(slot, 9), abs(id, i32::MAX), abs(x, i32::MIN), abs(y, i32::MAX), syn(),
        abs(slot, 10), abs(id, 1), syn(), abs(slot, 9), abs(id, i32::MIN), syn(),
    ];
    for (xr, yr, screen) in [((5, 5), (10, 0), (1024, 600)), ((i32::MIN, i32::MAX), (0, 0), (0, 0))] {
        let mut t = TouchTracker::new(xr, yr, screen);
        for gesture in touch(&mut t, &events) {
            assert!(gesture.pointers.iter().all(|&(px, py, id)| (0..1024).contains(&px) && (0..600).contains(&py) && id < 10));
        }
    }
    let mut downs = vec![];
    let mut t = TouchTracker::new((0, 100), (0, 100), (100, 100));
    for s in 0..20 {
        downs.extend(touch(&mut t, &[abs(slot, s), abs(id, s), syn()]));
    }
    assert_eq!(downs.len(), 10, "at most 10 fingers");
    let mut m = MouseTracker::new((0, 0));
    mouse(&mut m, &[rel(Rel::REL_X, i32::MAX), rel(Rel::REL_X, i32::MAX), rel(Rel::REL_Y, i32::MIN), button(7), syn()]);
    assert_eq!(m.cursor(), (0, 0));
    let mut gate = GenerationGate::default();
    let view = Some(((1024, 600), projection(1024, 600)));
    assert_eq!(pass(&mut gate, g(&[(0, 0, 0)], Down, 3), view, 1), None, "an action index past the pointers");
    assert_eq!(pass(&mut gate, g(&[(i32::MIN, i32::MAX, 0)], Down, 0), view, 1), None);
    let empty = Projection { tier: (1920, 1080), margins: (1920, 0), content: Area { x: 960, y: 0, w: 0, h: 1080 } };
    pass(&mut gate, g(&[(5, 5, 0)], Down, 0), Some(((1024, 600), empty)), 2); // an empty content area
}

#[test]
fn panicking_device_does_not_block_the_scan() {
    let p = |s: &str| PathBuf::from(s);
    let mut known = Vec::new();
    let mut failed: Vec<PathBuf> = Vec::new();
    let now = [p("/dev/input/event1"), p("/dev/input/event2")];
    let served = std::cell::RefCell::new(Vec::new());
    let scan = |known: &mut Vec<(PathBuf, Option<std::thread::JoinHandle<()>>)>, failed: &mut Vec<PathBuf>| {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            scan_step(known, failed, &now, |_| Ok(()), |path, ()| {
                if path.ends_with("event1") {
                    panic!("device panics");
                }
                served.borrow_mut().push(path.to_path_buf());
                None
            })
        }))
    };
    assert!(scan(&mut known, &mut failed).is_err());
    assert_eq!(failed, [p("/dev/input/event1")], "the panicking path is marked failed before serve");
    assert!(scan(&mut known, &mut failed).is_err()); // event1 again, but event2 went first
    assert_eq!(*served.borrow(), [p("/dev/input/event2")]);
}

/// R41: input that turns away from the phone mid-gesture (Home shown) first lifts every pointer the
/// phone has down, at its last reported place; then nothing reaches the phone and the UI gets the
/// acting pointer. Back in projection, the gesture still down stays unseen by the phone until it lifts.
#[test]
fn home_mid_gesture_lifts_the_phones_pointers() {
    let (outbox, size, session) = (Outbox::new(), ScreenSize::new(), SessionProjection::new());
    let phone = outbox.open();
    size.set(1024, 600);
    session.set(Some(projection(1024, 600)));
    let (router, ui) = Router::new();
    let mut route = Route::new(outbox, size, session, router.clone());
    let sent = || -> Vec<Report> {
        std::iter::from_fn(|| phone.try_recv())
            .map(|m| aa_proto::pb::InputReport::decode(m.payload()).unwrap().touch_event.unwrap())
            .map(|t| (t.pointers.iter().map(|p| (p.x, p.y, p.pointer_id)).collect(), action(t.action.unwrap()), t.action_index.unwrap()))
            .collect()
    };
    route.send(&g(&[(512, 300, 0)], Down, 0));
    assert_eq!(sent(), [], "Splash: not to the phone");
    assert_eq!(ui.try_recv(), Ok(UiInput::Pointer { x: 512, y: 300, down: true }));
    route.send(&g(&[(512, 300, 0)], Up, 0));
    assert_eq!(ui.try_recv(), Ok(UiInput::Pointer { x: 512, y: 300, down: false }));

    router.set_screen(Screen::Projection);
    let two = [(512, 300, 0), (100, 100, 1)];
    route.send(&g(&[(512, 300, 0)], Down, 0));
    route.send(&g(&two, PointerDown, 1));
    route.send(&g(&[(520, 300, 0), (100, 100, 1)], Moved, 0));
    let told = sent();
    assert_eq!(told.iter().map(|r| r.1).collect::<Vec<_>>(), [Down, PointerDown, Moved]);
    assert!(ui.try_recv().is_err());

    router.set_screen(Screen::Home);
    route.send(&g(&[(530, 300, 0), (100, 100, 1)], Moved, 0));
    let at = told[2].0.clone(); // where the phone has the two pointers
    assert_eq!(sent(), [(at.clone(), PointerUp, 1), (at[..1].to_vec(), Up, 0)], "every Down the phone got gets its Up, where it was told");
    assert_eq!(ui.try_recv(), Ok(UiInput::Move { x: 530, y: 300 }));
    route.send(&g(&[(530, 300, 0), (100, 100, 1)], PointerUp, 1));
    route.send(&g(&[(530, 300, 0)], Up, 0));
    assert_eq!(sent(), [], "nothing more to the phone");
    assert_eq!(ui.try_recv(), Ok(UiInput::Pointer { x: 530, y: 300, down: false }), "a second finger's lift is not the UI's");

    route.send(&g(&[(400, 300, 0)], Down, 0));
    router.set_screen(Screen::Projection);
    route.send(&g(&[(410, 300, 0)], Moved, 0));
    route.send(&g(&[(410, 300, 0)], Up, 0));
    assert_eq!(sent(), [], "a Down the phone never got: no Move or Up for it");
}

/// Up to 64 inputs wait for the display thread; past that they are dropped, and the sender never blocks.
#[test]
fn ui_input_is_bounded() {
    let (router, ui) = Router::new();
    (0..100).for_each(|x| router.send_ui(UiInput::Move { x, y: 0 }));
    assert_eq!(std::iter::from_fn(|| ui.try_recv().ok()).count(), 64);
}

fn action(a: i32) -> PointerAction {
    [Down, Up, Moved, PointerDown, PointerUp].into_iter().find(|&p| p as i32 == a).unwrap()
}

/// A key route whose local music commands land in the returned list, with the music owner to set.
#[allow(clippy::type_complexity)] // a test's fixture tuple
fn music_route(name: &str) -> (KeyRoute, OutboxRx, Router, std::sync::mpsc::Receiver<UiInput>, MusicOwner, std::sync::Arc<std::sync::Mutex<Vec<Cmd>>>) {
    let outbox = Outbox::new();
    let phone = outbox.open();
    let (router, ui) = Router::new();
    let (owner, got) = (MusicOwner::default(), std::sync::Arc::new(std::sync::Mutex::new(Vec::new())));
    let sink = got.clone();
    let music = MusicKeys { owner: owner.clone(), send: std::sync::Arc::new(move |c| sink.lock().unwrap().push(c)) };
    (KeyRoute::new(outbox, router.clone(), hub(name)).with_music(music), phone, router, ui, owner, got)
}

/// R159: while local music owns, the media keys drive it, on the projection and off it; the arrows and Enter still
/// go where they went.
#[test]
fn media_keys_to_local_owner() {
    use KeyCode as K;
    let (mut keys, phone, router, ui, owner, got) = music_route("keys-local");
    owner.set(Owner::Local);
    let media = [
        (K::KEY_PLAYPAUSE, Cmd::Toggle), (K::KEY_PLAY, Cmd::Play), (K::KEY_PLAYCD, Cmd::Play), (K::KEY_PAUSE, Cmd::Pause), (K::KEY_PAUSECD, Cmd::Pause),
        (K::KEY_NEXTSONG, Cmd::Next), (K::KEY_PREVIOUSSONG, Cmd::Prev), (K::KEY_STOPCD, Cmd::Stop), (K::KEY_STOP, Cmd::Stop),
        (K::KEY_FASTFORWARD, Cmd::SeekBy(10_000)), (K::KEY_REWIND, Cmd::SeekBy(-10_000)),
    ];
    for screen in [Screen::Projection, Screen::Home] {
        router.set_screen(screen);
        for &(key, _) in &media {
            keys.feed(key, 1);
            keys.feed(key, 2);
            keys.feed(key, 0);
        }
        let want: Vec<Cmd> = media.iter().map(|(_, c)| c.clone()).collect();
        assert_eq!(std::mem::take(&mut *got.lock().unwrap()), want, "{screen:?}: once each, at the press");
        assert_eq!(keys_sent(&phone), [], "{screen:?}: none to the phone");
    }
    keys.feed(K::KEY_DOWN, 1);
    keys.feed(K::KEY_DOWN, 0);
    assert_eq!(ui_got(&ui), [UiInput::Key(UiKey::Down)], "off the projection the arrows drive the UI");
    router.set_screen(Screen::Projection);
    keys.feed(K::KEY_ENTER, 1);
    keys.feed(K::KEY_ENTER, 0);
    assert_eq!(keys_sent(&phone), [(23, true), (23, false)], "on it, the phone's");
    // A media key the phone got is a press and release at once: nothing is left down when local takes over.
    owner.set(Owner::Phone);
    keys.feed(K::KEY_PLAYPAUSE, 1);
    owner.set(Owner::Local);
    keys.feed(K::KEY_PLAYPAUSE, 0);
    assert_eq!(keys_sent(&phone), [(85, true), (85, false)]);
    assert!(got.lock().unwrap().is_empty());
}

/// O-15: otherwise every transport key is the phone's, pressed and released at its press, on the projection and off it
/// (Home's card drives the phone's music too); Stop is the phone's stop.
#[test]
fn media_keys_to_phone_otherwise() {
    use KeyCode as K;
    let media = [
        (K::KEY_PLAYPAUSE, 85), (K::KEY_NEXTSONG, 87), (K::KEY_PREVIOUSSONG, 88), (K::KEY_PLAY, 126), (K::KEY_PAUSE, 127), (K::KEY_STOPCD, 86),
        (K::KEY_STOP, 86), (K::KEY_FASTFORWARD, 90), (K::KEY_REWIND, 89),
    ];
    for o in [Owner::None, Owner::Phone] {
        let (mut keys, phone, router, ui, owner, got) = music_route("keys-phone-media");
        owner.set(o);
        for screen in [Screen::Projection, Screen::Home] {
            router.set_screen(screen);
            for (key, _) in media {
                keys.feed(key, 1);
                keys.feed(key, 2);
                keys.feed(key, 0);
            }
            let want: Vec<(u32, bool)> = media.iter().flat_map(|&(_, c)| [(c, true), (c, false)]).collect();
            assert_eq!((keys_sent(&phone), ui_got(&ui)), (want, vec![]), "{o:?} on {screen:?}");
        }
        assert!(got.lock().unwrap().is_empty(), "{o:?}");
    }
}

/// O-15: with nothing owning the music and no session to take the key, a transport key drives the local player (a Play
/// resumes it); while the phone owns, nothing does.
#[test]
fn media_keys_without_a_session() {
    use KeyCode as K;
    for (o, want) in [(Owner::None, vec![Cmd::Play, Cmd::Stop]), (Owner::Phone, vec![])] {
        let (mut keys, phone, _router, _ui, owner, got) = music_route("keys-no-session");
        drop(phone); // no session
        owner.set(o);
        for key in [K::KEY_PLAY, K::KEY_STOP] {
            keys.feed(key, 1);
            keys.feed(key, 0);
        }
        assert_eq!(*got.lock().unwrap(), want, "{o:?}");
    }
}

/// O-15: the phone keys are the UI's on every screen, at their press (it knows the call); Voice is the phone's Assistant
/// key on every screen, as the rail's Voice button.
#[test]
fn call_keys_to_the_ui_and_voice_to_the_phone() {
    use KeyCode as K;
    let outbox = Outbox::new();
    let phone = outbox.open();
    let (router, ui) = Router::new();
    let mut keys = KeyRoute::new(outbox, router.clone(), hub("keys-call"));
    for screen in [Screen::Projection, Screen::Home] {
        router.set_screen(screen);
        for key in [K::KEY_PICKUP_PHONE, K::KEY_HANGUP_PHONE, K::KEY_VOICECOMMAND] {
            keys.feed(key, 1);
            keys.feed(key, 2);
            keys.feed(key, 0);
        }
        assert_eq!(ui_got(&ui), [UiInput::Key(UiKey::Answer), UiInput::Key(UiKey::HangUp)], "{screen:?}");
        assert_eq!(keys_sent(&phone), [(84, true), (84, false)], "{screen:?}");
    }
}

/// f-install: a key with a learnt hold acts its hold at LONG_PRESS and nothing at release; a short press acts at its
/// release; a learnt double press acts on the second press within DOUBLE_GAP (and its release does nothing), and a
/// single press waits DOUBLE_GAP, then acts plainly; another key in between gives the waiting one its press first.
#[test]
fn learnt_holds_and_double_presses() {
    use KeyCode as K;
    use oneauto::input::controls::{DOUBLE_GAP, Press};
    use oneauto::input::keys::Action;
    let (mut keys, _phone, router, ui, _hub) = route("presses");
    router.set_screen(Screen::Home);
    let t = std::time::Instant::now();
    let c = router.controls();
    for (p, a) in [(Press::Long, Action::Home), (Press::Double, Action::Back)] {
        c.set_learn_press(p);
        c.learn(a, t);
        c.action("keyboard", oneauto::input::controls::Input::Key(K::KEY_DOWN), t);
    }
    c.set_learn_press(Press::Short);
    let ms = std::time::Duration::from_millis;
    // Held: Home at LONG_PRESS; the release nothing.
    keys.feed_at(K::KEY_DOWN, 1, t);
    assert_eq!(ui_got(&ui), [], "not at the press");
    keys.tick(t + oneauto::ui::LONG_PRESS);
    keys.feed_at(K::KEY_DOWN, 0, t + oneauto::ui::LONG_PRESS + ms(50));
    keys.tick(t + oneauto::ui::LONG_PRESS + DOUBLE_GAP * 2);
    assert_eq!(ui_got(&ui), [UiInput::Key(UiKey::Home)]);
    // Twice quickly: Back, once.
    let t2 = t + std::time::Duration::from_secs(5);
    keys.feed_at(K::KEY_DOWN, 1, t2);
    keys.feed_at(K::KEY_DOWN, 0, t2 + ms(80));
    assert_eq!(keys.due(), Some(t2 + ms(80) + DOUBLE_GAP));
    keys.feed_at(K::KEY_DOWN, 1, t2 + ms(200));
    keys.feed_at(K::KEY_DOWN, 0, t2 + ms(260));
    keys.tick(t2 + std::time::Duration::from_secs(1));
    assert_eq!(ui_got(&ui), [UiInput::Key(UiKey::Back)]);
    // Once: Down, after the wait.
    let t3 = t + std::time::Duration::from_secs(10);
    keys.feed_at(K::KEY_DOWN, 1, t3);
    keys.feed_at(K::KEY_DOWN, 0, t3 + ms(80));
    keys.tick(t3 + ms(80) + DOUBLE_GAP - ms(1));
    assert_eq!(ui_got(&ui), [], "waiting for a second press");
    keys.tick(t3 + ms(80) + DOUBLE_GAP);
    assert_eq!(ui_got(&ui), [UiInput::Key(UiKey::Down)]);
    // Once, then another key at once: the waiting Down first.
    let t4 = t + std::time::Duration::from_secs(15);
    keys.feed_at(K::KEY_DOWN, 1, t4);
    keys.feed_at(K::KEY_DOWN, 0, t4 + ms(50));
    keys.feed_at(K::KEY_UP, 1, t4 + ms(100));
    keys.feed_at(K::KEY_UP, 0, t4 + ms(150));
    assert_eq!(ui_got(&ui), [UiInput::Key(UiKey::Down), UiInput::Key(UiKey::Up)]);
}

/// O-3: while Bluetooth music owns, the media keys go to the media thread, which sends them to the phone over AVRCP;
/// none goes to Android Auto's phone.
#[test]
fn media_keys_to_bluetooth_owner() {
    use KeyCode as K;
    let (mut keys, phone, _router, _ui, owner, got) = music_route("keys-bluetooth");
    owner.set(Owner::Bluetooth);
    for key in [K::KEY_PLAYPAUSE, K::KEY_NEXTSONG] {
        keys.feed(key, 1);
        keys.feed(key, 0);
    }
    assert_eq!(*got.lock().unwrap(), [Cmd::Toggle, Cmd::Next]);
    assert_eq!(keys_sent(&phone), []);
}
