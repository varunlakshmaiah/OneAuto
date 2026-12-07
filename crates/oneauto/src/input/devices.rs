// SPDX-License-Identifier: GPL-3.0-or-later
//! The input devices: /dev/input is scanned every 2 s, and each new touchscreen, mouse or keyboard gets
//! a thread that routes its gestures or keys, to the phone through the outbox or to the UI, until a read
//! fails (unplug).

use std::io;
use std::path::{Path, PathBuf};
use std::thread::{JoinHandle, sleep};
use std::time::{Duration, Instant};

use evdev::raw_stream::RawDevice;
use evdev::{AbsInfo, AbsoluteAxisCode as Abs, AttributeSetRef, Device, EventType, InputEvent, KeyCode, PropType, RelativeAxisCode as Rel};

use super::keys::{KeyRoute, MusicKeys};
use super::route::{Route, Router};
use super::{MouseTracker, TouchTracker};
use crate::display::poll_readable;
use crate::outbox::Outbox;
use crate::panics::restarting;
use crate::screen::{CursorPos, ScreenSize, SessionProjection};
use crate::settings::SettingsHub;

const SCAN_EVERY: Duration = Duration::from_secs(2);
/// The cursor hides this long after the mouse last moved.
const CURSOR_IDLE: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Touchscreen,
    Mouse,
    Keyboard,
}

/// A direct (on-screen) multi-touch device with slots is a touchscreen; relative X with a left
/// button is a mouse; without a left button, any key (not a button: a joystick's or a pen's are `BTN_*`) or a turning
/// axis makes a keyboard, so a keyboard's separate media-key node, a remote, the DAC's buttons, a steering-wheel
/// adapter's unknown keys (learnt in Settings › Vehicle › Controls) and a rotary encoder count (R51, O-14); anything
/// else is not ours.
pub fn classify(
    props: &AttributeSetRef<PropType>,
    abs: Option<&AttributeSetRef<Abs>>,
    rel: Option<&AttributeSetRef<Rel>>,
    keys: Option<&AttributeSetRef<KeyCode>>,
) -> Option<Kind> {
    let mt = abs.is_some_and(|a| [Abs::ABS_MT_SLOT, Abs::ABS_MT_POSITION_X, Abs::ABS_MT_POSITION_Y].into_iter().all(|c| a.contains(c)));
    if props.contains(PropType::DIRECT) && mt {
        return Some(Kind::Touchscreen);
    }
    let has = |c| keys.is_some_and(|k| k.contains(c));
    if rel.is_some_and(|r| r.contains(Rel::REL_X)) && has(KeyCode::BTN_LEFT) {
        return Some(Kind::Mouse);
    }
    let key = keys.is_some_and(|k| k.iter().any(|c| c.0 < KeyCode::BTN_0.0 || (KeyCode::KEY_OK.0..KeyCode::BTN_TRIGGER_HAPPY1.0).contains(&c.0)));
    let turns = rel.is_some_and(|r| [Rel::REL_X, Rel::REL_DIAL, Rel::REL_WHEEL, Rel::REL_HWHEEL].into_iter().any(|a| r.contains(a)));
    ((key || turns) && !has(KeyCode::BTN_LEFT)).then_some(Kind::Keyboard)
}

/// The paths in `now` that are not `known` (added), and the `known` ones gone from `now` (removed).
pub fn scan_diff(known: &[PathBuf], now: &[PathBuf]) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let missing = |from: &[PathBuf], to: &[PathBuf]| from.iter().filter(|p| !to.contains(p)).cloned().collect();
    (missing(now, known), missing(known, now))
}

/// One scan. A path is in `failed` before `serve` runs, so a device whose `serve` panics every time is
/// tried last and cannot keep the paths after it from being served. (shortcut: two such devices at once
/// would still starve the later one; not worth more until seen.)
pub fn scan_step<D>(
    known: &mut Vec<(PathBuf, Option<JoinHandle<()>>)>,
    failed: &mut Vec<PathBuf>,
    now: &[PathBuf],
    mut open: impl FnMut(&Path) -> io::Result<D>,
    mut serve: impl FnMut(&Path, D) -> Option<JoinHandle<()>>,
) {
    known.retain(|(_, t)| !t.as_ref().is_some_and(JoinHandle::is_finished));
    let paths: Vec<PathBuf> = known.iter().map(|(p, _)| p.clone()).collect();
    let (mut added, removed) = scan_diff(&paths, now);
    known.retain(|(p, _)| !removed.contains(p));
    failed.retain(|p| now.contains(p));
    added.sort_by_key(|p| failed.contains(p));
    for path in added {
        match open(&path) {
            Ok(dev) => {
                if !failed.contains(&path) {
                    failed.push(path.clone());
                }
                let thread = serve(&path, dev);
                failed.retain(|p| *p != path);
                known.push((path, thread));
            }
            Err(e) if !failed.contains(&path) => {
                log::warn!("input {}: {e}", path.display());
                failed.push(path);
            }
            Err(_) => {}
        }
    }
}

/// Never returns. Gestures go to the phone only while it projects (R41), a session runs and a display
/// has opened (R31); to the UI otherwise. Keys likewise, but the volume keys change `hub`'s volume, and the media keys
/// go to local music while it owns the music (`music`, R159).
pub fn run(outbox: Outbox, screen: ScreenSize, projection: SessionProjection, cursor: CursorPos, router: Router, hub: SettingsHub, music: Option<MusicKeys>) {
    // Every device seen, with its thread (none for one that is not ours). A finished thread is
    // forgotten, so a device unplugged and back at the same path within a scan is opened again.
    let mut known: Vec<(PathBuf, Option<JoinHandle<()>>)> = Vec::new();
    // Failed opens: retried every scan (udev may not have handed the node to `input` yet), logged once.
    let mut failed: Vec<PathBuf> = Vec::new();
    // vehnet: the canbox's steering-wheel keys, as one more keyboard ("Canbox").
    // Vehicle parts: the second knob, the fan and the ring, once their settings say so (nothing runs before).
    {
        let (o, r, h, m) = (outbox.clone(), router.clone(), hub.clone(), music.clone());
        let make = move || {
            let k = KeyRoute::new(o.clone(), r.clone(), h.clone());
            match &m {
                Some(m) => k.with_music(m.clone()),
                None => k,
            }
        };
        let (r2, h2) = (router.clone(), hub.clone());
        let _ = std::thread::Builder::new().name("parts-supervisor".into()).spawn(move || crate::parts::supervise(h2, r2, make, PathBuf::from(crate::power::REQUEST_PATH)));
    }
    let keys = KeyRoute::new(outbox.clone(), router.clone(), hub.clone()).untrusted();
    crate::vehicle::can::serve_keys(match &music {
        Some(m) => keys.with_music(m.clone()),
        None => keys,
    });
    loop {
        // Restarted here, not around `run`: the devices served outlive a panic, so none gets a second thread.
        restarting("input-scan", || {
            let now = event_nodes();
            scan_step(&mut known, &mut failed, &now, |p| RawDevice::open(p), |path, dev| {
                let out = Route::new(outbox.clone(), screen.clone(), projection.clone(), router.clone());
                let keys = KeyRoute::new(outbox.clone(), router.clone(), hub.clone());
                let keys = match &music {
                    Some(m) => keys.with_music(m.clone()),
                    None => keys,
                };
                serve(path, dev, out, keys, cursor.clone())
            });
        });
        sleep(SCAN_EVERY);
    }
}

fn event_nodes() -> Vec<PathBuf> {
    let entries = std::fs::read_dir("/dev/input").into_iter().flatten().flatten();
    entries.map(|e| e.path()).filter(|p| p.file_name().is_some_and(|n| n.as_encoded_bytes().starts_with(b"event"))).collect()
}

/// Starts `dev`'s thread if it is a touchscreen, a mouse or a keyboard.
fn serve(path: &Path, dev: RawDevice, out: Route, keys: KeyRoute, cursor: CursorPos) -> Option<JoinHandle<()>> {
    let label = format!("{} ({})", path.display(), dev.name().unwrap_or("unnamed"));
    let Some(kind) = classify(dev.properties(), dev.supported_absolute_axes(), dev.supported_relative_axes(), dev.supported_keys()) else {
        log::debug!("input {label}: not a touchscreen, mouse or keyboard");
        return None;
    };
    log::info!("input {label}: {kind:?}");
    let keys = if kind == Kind::Keyboard { keys.for_device(dev.name().unwrap_or("unnamed")) } else { keys };
    let (name, path) = (label.clone(), path.to_owned());
    let run = move || {
        let e = match kind {
            Kind::Touchscreen => touchscreen(dev, out),
            // Reopened synced: after a SYN_DROPPED, evdev puts back a button or key release the drop lost.
            Kind::Mouse | Kind::Keyboard => {
                drop(dev);
                match (Device::open(&path), kind) {
                    (Err(e), _) => e,
                    (Ok(dev), Kind::Mouse) => mouse(dev, out, cursor),
                    (Ok(dev), _) => keyboard(dev, keys),
                }
            }
        };
        log::info!("input {name}: {e}; device gone");
    };
    std::thread::Builder::new().name("input".into()).spawn(run).inspect_err(|e| log::error!("input {label}: no thread: {e}")).ok()
}

/// Reads until the device fails; then every finger still down is lifted, so the phone gets its Up.
/// Raw, not synced: the tracker sees SYN_DROPPED itself (evdev's resync covers only one slot).
fn touchscreen(mut dev: RawDevice, mut out: Route) -> io::Error {
    let (Some(x), Some(y)) = (absinfo(&dev, Abs::ABS_MT_POSITION_X), absinfo(&dev, Abs::ABS_MT_POSITION_Y)) else {
        return io::Error::other("no ABS_MT_POSITION ranges");
    };
    let mut touch = TouchTracker::new((x.minimum(), x.maximum()), (y.minimum(), y.maximum()), (0, 0));
    // Events name the slot only when it changes, so the current one is read at open and after a drop.
    let read_slot = |dev: &RawDevice, touch: &mut TouchTracker| {
        if let Some(slot) = absinfo(dev, Abs::ABS_MT_SLOT) {
            touch.feed(InputEvent::new(EventType::ABSOLUTE.0, Abs::ABS_MT_SLOT.0, slot.value()));
        }
    };
    read_slot(&dev, &mut touch);
    let e = loop {
        let events: Vec<InputEvent> = match dev.fetch_events() {
            Ok(events) => events.collect(), // collected: the slot read below needs `dev`
            Err(e) => break e,
        };
        for ev in events {
            touch.screen = out.screen().unwrap_or_default();
            let resyncing = touch.resyncing();
            touch.feed(ev).iter().for_each(|g| out.send(g));
            if resyncing && !touch.resyncing() {
                read_slot(&dev, &mut touch);
            }
        }
    };
    touch.lift_all().iter().for_each(|g| out.send(g));
    e
}

fn absinfo(dev: &RawDevice, axis: Abs) -> Option<AbsInfo> {
    dev.get_absinfo().ok()?.find(|&(a, _)| a == axis).map(|(_, i)| i)
}

/// Like `touchscreen`, and the cursor is shown from each motion until 10 s without one.
fn mouse(mut dev: Device, mut out: Route, cursor: CursorPos) -> io::Error {
    let mut mouse: Option<MouseTracker> = None; // made once there is a screen, at its centre (R30)
    let mut moved: Option<Instant> = None;
    let e = loop {
        if let Some(at) = moved {
            match poll_readable(&dev, CURSOR_IDLE.saturating_sub(at.elapsed())) {
                Ok(true) => {}
                Ok(false) => {
                    cursor.set(None);
                    moved = None;
                    continue;
                }
                Err(e) => break e,
            }
        }
        let events = match dev.fetch_events() {
            Ok(events) => events,
            Err(e) => break e,
        };
        for ev in events {
            let Some(screen) = out.screen() else { continue };
            let m = mouse.get_or_insert_with(|| MouseTracker::new(screen));
            m.screen = screen;
            let before = m.cursor();
            let gesture = m.feed(ev);
            if m.cursor() != before {
                cursor.set(Some(m.cursor()));
                moved = Some(Instant::now());
            }
            gesture.iter().for_each(|g| out.send(g));
        }
    };
    cursor.set(None);
    let release = InputEvent::new(EventType::KEY.0, KeyCode::BTN_LEFT.0, 0);
    mouse.and_then(|mut m| m.feed(release)).iter().for_each(|g| out.send(g));
    e
}

/// Reads keys and turns until the device fails, waking for a held key's repeat or Select's long press (O-14).
fn keyboard(mut dev: Device, mut keys: KeyRoute) -> io::Error {
    let e = loop {
        if let Some(due) = keys.due() {
            match poll_readable(&dev, due.saturating_duration_since(Instant::now())) {
                Ok(true) => {}
                Ok(false) => {
                    keys.tick(Instant::now());
                    continue;
                }
                Err(e) => break e,
            }
        }
        match dev.fetch_events() {
            Ok(events) => {
                let now = Instant::now();
                for ev in events {
                    match ev.event_type() {
                        EventType::KEY => keys.feed_at(KeyCode(ev.code()), ev.value(), now),
                        EventType::RELATIVE => keys.turn(Rel(ev.code()), ev.value(), now),
                        _ => {}
                    }
                }
                keys.tick(now);
            }
            Err(e) => break e,
        }
    };
    keys.release_all();
    e
}
