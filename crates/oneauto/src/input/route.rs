// SPDX-License-Identifier: GPL-3.0-or-later
//! Where input goes (R41): to the phone while it projects, to the Slint UI on every other screen. In
//! the Split and Strip layouts a pointer is the phone's if it landed in the projection's region, the
//! UI's if it landed beside it (load tier 1, with the projection).

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, PoisonError};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};

use aa_channels::PointerAction::*;
use aa_channels::touch_message;

use super::controls::Controls;
use super::{Gesture, GenerationGate};
use crate::boot::monotonic_us;
use crate::display::geometry::Rect;
use crate::outbox::Outbox;
use crate::screen::{ScreenSize, SessionProjection};
use crate::ui::{Screen, UiInput};

/// Inputs that may wait for the display thread; past that, new ones are dropped.
const UI_ROOM: usize = 64;

/// Shared by every input thread and the display thread, which sets the screen and the region.
#[derive(Clone)]
pub struct Router {
    shared: Arc<Shared>,
    ui: SyncSender<UiInput>,
}

struct Shared {
    /// O-14: the keys learnt per device and the long press, for every keyboard's thread and the UI.
    controls: Controls,
    to_phone: AtomicBool,
    region: Mutex<Option<Rect>>,
    knob: AtomicBool,
    /// The screen's kind for the second knob's table (`parts::context`), an index into `knobmap::CONTEXTS`.
    context: std::sync::atomic::AtomicU8,
    /// f-maps: the Map page shows: two fingers are a pinch (its zoom), not a pointer.
    pinch: AtomicBool,
    /// w1-calls: the UI's panel over the projection (a call ringing): pointers landing in it are the UI's.
    panel: Mutex<Option<Rect>>,
}

impl Router {
    /// The router, and the display thread's end of the UI's input. Nothing goes to the phone until
    /// the screen is `Projection`.
    pub fn new() -> (Self, Receiver<UiInput>) {
        Self::with_controls(Controls::default())
    }

    /// With the keys learnt in `controls` (tests: a file of their own).
    pub fn with_controls(controls: Controls) -> (Self, Receiver<UiInput>) {
        let (ui, rx) = sync_channel(UI_ROOM);
        let shared = Shared { controls, to_phone: AtomicBool::new(false), region: Mutex::new(None), knob: AtomicBool::new(false), context: Default::default(), pinch: AtomicBool::new(false), panel: Mutex::new(None) };
        (Self { shared: Arc::new(shared), ui }, rx)
    }

    /// O-14: Settings › Vehicle › Controls' store.
    pub fn controls(&self) -> &Controls {
        &self.shared.controls
    }

    pub fn set_screen(&self, s: Screen) {
        self.shared.to_phone.store(s == Screen::Projection, Relaxed);
        self.shared.pinch.store(s == Screen::Map, Relaxed);
        let c = crate::parts::context(s);
        self.shared.context.store(oneauto_ctl::knobmap::CONTEXTS.iter().position(|x| x.0 == c).unwrap_or(2) as u8, Relaxed);
    }

    /// The kind of page on screen, for the second knob's table.
    pub fn context(&self) -> oneauto_ctl::knobmap::Context {
        oneauto_ctl::knobmap::CONTEXTS[usize::from(self.shared.context.load(Relaxed)).min(4)].0
    }

    pub fn to_phone(&self) -> bool {
        self.shared.to_phone.load(Relaxed)
    }

    /// Where the video is while it is not the whole screen (Split, Strip), as the display thread
    /// placed it; `None` is Full, and input is routed as it always was.
    pub fn set_region(&self, r: Option<Rect>) {
        *self.shared.region.lock().unwrap_or_else(PoisonError::into_inner) = r;
    }

    pub fn region(&self) -> Option<Rect> {
        *self.shared.region.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// w1-calls: a panel of the UI over the projection (the incoming call), as the display thread publishes it each
    /// frame; `None` when there is none.
    pub fn set_panel(&self, r: Option<Rect>) {
        *self.shared.panel.lock().unwrap_or_else(PoisonError::into_inner) = r;
    }

    pub fn panel(&self) -> Option<Rect> {
        *self.shared.panel.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// b2-split: the shell's side beside the projection has the knob (its outline is up), as the display thread
    /// publishes it after each pass of the UI's input.
    pub fn set_knob(&self, on: bool) {
        self.shared.knob.store(on, Relaxed);
    }

    pub fn knob(&self) -> bool {
        self.shared.knob.load(Relaxed)
    }

    /// Never blocks: dropped when the display thread is behind or gone.
    pub fn send_ui(&self, ev: UiInput) {
        let _ = self.ui.try_send(ev);
    }
}

/// One touchscreen's or mouse's way out: to the phone through its gate, or to the UI.
pub struct Route {
    outbox: Outbox,
    screen: ScreenSize,
    projection: SessionProjection,
    router: Router,
    gate: GenerationGate,
    /// The one pointer the UI follows while projecting: the first to land beside the region.
    ui_pointer: Option<u32>,
}

impl Route {
    pub fn new(outbox: Outbox, screen: ScreenSize, projection: SessionProjection, router: Router) -> Self {
        Self { outbox, screen, projection, router, gate: GenerationGate::default(), ui_pointer: None }
    }

    /// The display's size, `None` before one opened.
    pub fn screen(&self) -> Option<(u32, u32)> {
        self.screen.get()
    }

    /// Never blocks: a refused report is dropped.
    pub fn send(&mut self, g: &Gesture) {
        // A session or input channel opening since this read refuses the report (`send_in`), and the
        // gate then forgets the downs the phone never saw.
        let (outbox, generation) = (&self.outbox, self.outbox.generation());
        let send = |p: &[(u32, u32, u32)], a, i| outbox.send_in(generation, touch_message(monotonic_us(), p, a, i));
        if self.router.to_phone() {
            let (region, panel) = (self.router.region(), self.router.panel());
            match region {
                _ if lands_on_ui(g, region, panel) => {}
                None => self.gate.pass(g, self.screen.get().zip(self.projection.get()), generation, send),
                // The phone's pointers are those that landed in the region, which is its whole screen.
                Some(r) => {
                    let pointers = g.pointers.iter().map(|&(x, y, id)| (x.saturating_sub(r.x), y.saturating_sub(r.y), id)).collect();
                    let local = Gesture { pointers, action: g.action, action_index: g.action_index };
                    self.gate.pass(&local, self.screen.get().and(self.projection.get()).map(|p| ((r.w, r.h), p)), generation, send);
                }
            }
            return self.beside(g, region, panel);
        }
        self.ui_pointer = None; // the UI takes every pointer now
        // shortcut: a finger held still through the flip keeps the phone's pointer down until its next event; lift at the flip itself if the hardware run shows a stuck press.
        self.gate.lift_all(generation, send); // the phone gets its Ups before the UI takes over
        // f-maps: on the Map page two fingers are a pinch: their distance at each move, None once one lifts.
        if self.router.shared.pinch.load(Relaxed) && g.pointers.len() >= 2 && matches!(g.action, Moved | PointerDown | PointerUp) {
            let (a, b) = (g.pointers[0], g.pointers[1]);
            let dist = (g.action != PointerUp).then(|| ((a.0 - b.0) as f32).hypot((a.1 - b.1) as f32));
            return self.router.send_ui(UiInput::Pinch(dist));
        }
        // One pointer for the UI: the one going down or up; a second finger's are not its.
        let ui = match (g.action, g.pointers.get(g.action_index as usize)) {
            (Down | Up, Some(&(x, y, _))) => UiInput::Pointer { x, y, down: g.action == Down },
            (Moved, Some(&(x, y, _))) => UiInput::Move { x, y },
            _ => return,
        };
        self.router.send_ui(ui);
    }

    /// While projecting, the UI follows one pointer: the first to land beside the region, until it
    /// lifts, wherever it goes (into the region, or after a change to Full).
    fn beside(&mut self, g: &Gesture, region: Option<Rect>, panel: Option<Rect>) {
        let Some(&(x, y, id)) = g.pointers.get(g.action_index as usize) else { return };
        let ui = match g.action {
            Down | PointerDown if self.ui_pointer.is_none() && lands_on_ui(g, region, panel) => {
                self.ui_pointer = Some(id);
                UiInput::Pointer { x, y, down: true }
            }
            Up | PointerUp if self.ui_pointer == Some(id) => {
                self.ui_pointer = None;
                UiInput::Pointer { x, y, down: false }
            }
            Moved => match g.pointers.iter().find(|p| Some(p.2) == self.ui_pointer) {
                Some(&(x, y, _)) => UiInput::Move { x, y },
                None => return,
            },
            _ => return,
        };
        self.router.send_ui(ui);
    }
}

/// The gesture's acting pointer lands beside the projection's region (Split, Strip), or on the UI's panel over it (a
/// call ringing): it is not the phone's.
fn lands_on_ui(g: &Gesture, region: Option<Rect>, panel: Option<Rect>) -> bool {
    let on = |x, y| region.is_some_and(|r| !r.contains(x, y)) || panel.is_some_and(|p| p.contains(x, y));
    matches!(g.action, Down | PointerDown) && g.pointers.get(g.action_index as usize).is_some_and(|&(x, y, _)| on(x, y))
}
