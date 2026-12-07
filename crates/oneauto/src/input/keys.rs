// SPDX-License-Identifier: GPL-3.0-or-later
//! Keys (R41, R42, O-14, O-15): every input device's keys mean one of the abstract `Action`s (`default_action`, or
//! one learnt for the device: `controls`). Navigation (the arrows, a turn, Select, Back) goes to the phone while it
//! projects, to the UI on every other screen, and to the shell beside the projection while it has the knob (b2-split);
//! Home and Menu are always the UI's. The media keys go to whatever owns the music, on any screen: the local player
//! (music or video) while it owns (R159), else the phone. Volume and mute are always our own mixer's; the call keys
//! are the UI's, which knows the call; Voice is the phone's Assistant key.
//!
//! Timing is ours, not the device's (docs/design/input-design.md, rules 8 and 9): a held arrow, turn key or volume key acts at
//! once, then after REPEAT_AFTER every REPEAT_EVERY; Select acts at its release, or at LONG_PRESS while held as Back or
//! Home (Settings › Vehicle › Controls), never both; the kernel's autorepeat is ignored. The phone gets each key as a
//! press and release at once, so nothing is ever left down on it.

use std::sync::Arc;
use std::time::{Duration, Instant};

use aa_channels::{key_message, rotary_message};
use evdev::{KeyCode, RelativeAxisCode};

use super::controls::{DOUBLE_GAP, Input, LongPress, Press};
use super::route::Router;
use crate::boot::monotonic_us;
use crate::media::arbiter::{MusicOwner, Owner};
use crate::media::player::Cmd;
use crate::outbox::Outbox;
use crate::settings::{SettingChange, SettingsHub};
use crate::ui::{UiInput, UiKey};

/// What a key means, whichever device it is on (O-14, O-15). The names are the controls file's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Action {
    Up,
    Down,
    Left,
    Right,
    /// A rotary encoder's turn: the next or previous control in reading order.
    Next,
    Previous,
    Select,
    Back,
    Home,
    Menu,
    PlayPause,
    Play,
    Pause,
    Stop,
    NextTrack,
    PreviousTrack,
    FastForward,
    Rewind,
    VolumeUp,
    VolumeDown,
    Mute,
    Answer,
    HangUp,
    Voice,
}

/// Every action, in the order Settings › Vehicle › Controls lists them, with its name there.
pub const ACTIONS: [(Action, &str); 24] = [
    (Action::Up, "Up"),
    (Action::Down, "Down"),
    (Action::Left, "Left"),
    (Action::Right, "Right"),
    (Action::Select, "Select"),
    (Action::Back, "Back"),
    (Action::Home, "Home"),
    (Action::Menu, "Menu (the shell over Android Auto)"),
    (Action::Next, "Turn: next"),
    (Action::Previous, "Turn: previous"),
    (Action::PlayPause, "Play/pause"),
    (Action::Play, "Play"),
    (Action::Pause, "Pause"),
    (Action::Stop, "Stop"),
    (Action::NextTrack, "Next track"),
    (Action::PreviousTrack, "Previous track"),
    (Action::FastForward, "Fast forward"),
    (Action::Rewind, "Rewind"),
    (Action::VolumeUp, "Volume up"),
    (Action::VolumeDown, "Volume down"),
    (Action::Mute, "Mute"),
    (Action::Answer, "Answer a call"),
    (Action::HangUp, "Hang up"),
    (Action::Voice, "Voice assistant"),
];

/// Rule 9: a held key acts again after this, then this often.
pub const REPEAT_AFTER: Duration = Duration::from_millis(500);
pub const REPEAT_EVERY: Duration = Duration::from_millis(150);
/// A turn's detents taken from one event at most (a device reporting a huge delta).
const MAX_DETENTS: i32 = 8;

/// The volume keys' step, in percent.
const VOLUME_STEP: i32 = 5;
/// Fast forward and rewind on local music and video: this far.
const SEEK_MS: i64 = 10_000;

impl Action {
    /// The phone's Android keycode (M2 notes 5.5), every one offered in discovery (aa_channels' input descriptor).
    pub fn android(self) -> Option<u32> {
        Some(match self {
            Action::Up => 19,
            Action::Down => 20,
            Action::Left => 21,
            Action::Right => 22,
            Action::Select => 23,
            Action::Back => 4,
            Action::Home => 3,
            Action::PlayPause => 85,
            Action::Stop => 86,
            Action::NextTrack => 87,
            Action::PreviousTrack => 88,
            Action::Rewind => 89,
            Action::FastForward => 90,
            Action::Play => 126,
            Action::Pause => 127,
            Action::Voice => 84,
            _ => return None,
        })
    }

    /// Moves about OneAuto's pages, or presses on one: what an untrusted device's key does only if the maintainer taught it.
    fn navigates(self) -> bool {
        matches!(self, Action::Up | Action::Down | Action::Left | Action::Right | Action::Next | Action::Previous | Action::Select | Action::Back | Action::Home | Action::Menu)
    }

    /// A held key acts again (rule 9): the arrows, a turn key, the volume keys.
    fn repeats(self) -> bool {
        matches!(self, Action::Up | Action::Down | Action::Left | Action::Right | Action::Next | Action::Previous | Action::VolumeUp | Action::VolumeDown)
    }

    /// The local player's command for a transport key (R159).
    pub fn local(self) -> Option<Cmd> {
        Some(match self {
            Action::PlayPause => Cmd::Toggle,
            Action::Play => Cmd::Play,
            Action::Pause => Cmd::Pause,
            Action::Stop => Cmd::Stop,
            Action::NextTrack => Cmd::Next,
            Action::PreviousTrack => Cmd::Prev,
            Action::FastForward => Cmd::SeekBy(SEEK_MS),
            Action::Rewind => Cmd::SeekBy(-SEEK_MS),
            _ => return None,
        })
    }

    /// The UI's key for a navigation or call action.
    pub fn ui(self) -> Option<UiKey> {
        Some(match self {
            Action::Up => UiKey::Up,
            Action::Down => UiKey::Down,
            Action::Left => UiKey::Left,
            Action::Right => UiKey::Right,
            Action::Select => UiKey::Enter,
            Action::Back => UiKey::Back,
            Action::Home => UiKey::Home,
            Action::Menu => UiKey::Menu,
            Action::Next => UiKey::Next,
            Action::Previous => UiKey::Prev,
            Action::Answer => UiKey::Answer,
            Action::HangUp => UiKey::HangUp,
            _ => return None,
        })
    }
}

/// The action of a key on any device: a keyboard's (R42's arrows, Enter, Escape, F2), a TV or media remote's (OK,
/// Select, Back, Exit, Home), and the consumer-control keys of keyboards, remotes, the USB DAC's own buttons and
/// steering-wheel adapters (HID usage page 0x0C, as Linux names them). `None`: a key with no use.
pub fn default_action(code: KeyCode) -> Option<Action> {
    use KeyCode as K;
    Some(match code {
        K::KEY_UP => Action::Up,
        K::KEY_DOWN => Action::Down,
        K::KEY_LEFT => Action::Left,
        K::KEY_RIGHT => Action::Right,
        K::KEY_ENTER | K::KEY_KPENTER | K::KEY_OK | K::KEY_SELECT => Action::Select,
        K::KEY_ESC | K::KEY_BACKSPACE | K::KEY_BACK | K::KEY_EXIT => Action::Back,
        K::KEY_HOME | K::KEY_HOMEPAGE => Action::Home,
        K::KEY_F2 | K::KEY_MENU | K::KEY_COMPOSE | K::KEY_CONTEXT_MENU => Action::Menu,
        K::KEY_PLAYPAUSE => Action::PlayPause,
        K::KEY_PLAY | K::KEY_PLAYCD => Action::Play,
        K::KEY_PAUSE | K::KEY_PAUSECD => Action::Pause,
        K::KEY_STOPCD | K::KEY_STOP => Action::Stop,
        K::KEY_NEXTSONG => Action::NextTrack,
        K::KEY_PREVIOUSSONG => Action::PreviousTrack,
        K::KEY_FASTFORWARD => Action::FastForward,
        K::KEY_REWIND => Action::Rewind,
        K::KEY_VOLUMEUP => Action::VolumeUp,
        K::KEY_VOLUMEDOWN => Action::VolumeDown,
        K::KEY_MUTE => Action::Mute,
        K::KEY_PICKUP_PHONE | K::KEY_PHONE => Action::Answer,
        K::KEY_HANGUP_PHONE => Action::HangUp,
        K::KEY_VOICECOMMAND | K::KEY_ASSISTANT | K::KEY_SEARCH => Action::Voice,
        _ => return None,
    })
}

/// R159: where the media keys go while local music owns the music: the maintainer as the media thread publishes it, and
/// the player's commands.
#[derive(Clone)]
pub struct MusicKeys {
    pub owner: MusicOwner,
    pub send: Arc<dyn Fn(Cmd) + Send + Sync>,
}

/// One keyboard's (or remote's, or knob's) way out.
pub struct KeyRoute {
    outbox: Outbox,
    router: Router,
    hub: SettingsHub,
    music: Option<MusicKeys>,
    /// The device's name, for the keys learnt on it (`controls`).
    device: String,
    held: Option<Held>,
    /// f-install: a key with a double-press action, released: its plain action at `until` unless pressed again first;
    /// and that second press's release, which does nothing.
    pending: Option<Pending>,
    swallow: Option<Input>,
    /// Security review 0.12.0: the canbox's (`untrusted`): its recent presses' times, for the rate limit.
    untrusted: Option<std::collections::VecDeque<Instant>>,
}

/// An untrusted device's presses in any second, at most; more are dropped.
pub const UNTRUSTED_PER_S: usize = 5;

struct Pending {
    input: Input,
    short: Action,
    double: Action,
    until: Instant,
}

/// The key held down: what it does, when it next acts (a repeat, or Select's long press), and whether Select's long
/// press has acted (its release then does nothing).
struct Held {
    input: Input,
    action: Action,
    due: Instant,
    long_done: bool,
    /// f-install: the key's learnt hold and double-press actions: with either, it acts at its release (or the hold).
    long: Option<Action>,
    double: Option<Action>,
}

impl KeyRoute {
    pub fn new(outbox: Outbox, router: Router, hub: SettingsHub) -> Self {
        Self { outbox, router, hub, music: None, device: String::new(), held: None, pending: None, swallow: None, untrusted: None }
    }

    /// Security review 0.12.0: a device whose process OneAuto doesn't trust (the canbox, through the CAN process): its
    /// keys that would move about the UI (the arrows, the turns, Select, Back, Home, Menu) act only if the maintainer taught
    /// them on Settings › Vehicle › Controls, the media, volume and call keys by default; at most `UNTRUSTED_PER_S`
    /// presses a second; and its Select never presses anything on a page that gates security (`UiInput::Untrusted`).
    pub fn untrusted(self) -> Self {
        Self { untrusted: Some(Default::default()), ..self }
    }

    /// The media keys to local music while it owns the music (R159).
    pub fn with_music(self, music: MusicKeys) -> Self {
        Self { music: Some(music), ..self }
    }

    /// The device this route reads, by name: offered in Settings › Vehicle › Controls, and its learnt keys used.
    pub fn for_device(self, name: &str) -> Self {
        self.router.controls().seen(name);
        Self { device: name.to_string(), ..self }
    }

    /// One EV_KEY event now; `feed_at` with the time.
    pub fn feed(&mut self, code: KeyCode, value: i32) {
        self.feed_at(code, value, Instant::now());
    }

    /// One EV_KEY event at `now`: `value` 1 a press, 0 a release, 2 the kernel's autorepeat (ignored: ours is `tick`).
    pub fn feed_at(&mut self, code: KeyCode, value: i32, now: Instant) {
        let input = Input::Key(code);
        match value {
            0 => {
                if self.swallow.take_if(|s| *s == input).is_some() {
                    return; // a double press's second release
                }
                let Some(h) = self.held.take_if(|h| h.input == input) else { return };
                if h.long_done {
                    return;
                }
                // f-install: a key with a hold or a double press acts at its release; with a double press, after a
                // short wait for the second.
                match (h.long.is_some() || h.double.is_some(), h.double) {
                    (true, Some(double)) => self.pending = Some(Pending { input, short: h.action, double, until: now + DOUBLE_GAP }),
                    (true, None) => self.act(h.action, false),
                    (false, _) if h.action == Action::Select => self.act(Action::Select, false),
                    _ => {}
                }
            }
            1 => {
                if let Some(t) = self.untrusted.as_mut() {
                    t.retain(|&at| now.saturating_duration_since(at) < Duration::from_secs(1));
                    if t.len() >= UNTRUSTED_PER_S {
                        return; // dropped: its release finds nothing held
                    }
                    t.push_back(now);
                }
                // f-install: the second press of a double press; another key first gives the waiting one its press.
                if let Some(p) = self.pending.take() {
                    if p.input == input && now < p.until {
                        self.swallow = Some(input);
                        return self.act(p.double, false);
                    }
                    self.act(p.short, false);
                }
                // Learnt, or no use: nothing else (a learnt key's release then finds nothing held).
                let Some(action) = self.router.controls().action(&self.device, input, now) else { return };
                if self.untrusted.is_some() && action.navigates() && self.router.controls().extra(&self.device, input, Press::Short).is_none() {
                    return; // the canbox's: not taught by the maintainer
                }
                let (long, double) = {
                    let c = self.router.controls();
                    (c.extra(&self.device, input, Press::Long), c.extra(&self.device, input, Press::Double))
                };
                if long.is_some() || double.is_some() {
                    let due = if long.is_some() { now + crate::ui::LONG_PRESS } else { now + Duration::from_secs(3600) };
                    self.held = Some(Held { input, action, due, long_done: false, long, double });
                    return;
                }
                if action != Action::Select {
                    self.act(action, false);
                }
                let due = if action == Action::Select { now + crate::ui::LONG_PRESS } else { now + REPEAT_AFTER };
                self.held = (action == Action::Select || action.repeats()).then_some(Held { input, action, due, long_done: false, long: None, double: None });
            }
            _ => {}
        }
    }

    /// One EV_REL event of a knob: `value` detents (at most MAX_DETENTS), each its action (a turn: Next or Previous).
    pub fn turn(&mut self, axis: RelativeAxisCode, value: i32, now: Instant) {
        let input = Input::Turn(axis, value > 0);
        if value == 0 {
            return;
        }
        let Some(action) = self.router.controls().action(&self.device, input, now) else { return };
        (0..value.unsigned_abs().min(MAX_DETENTS as u32)).for_each(|_| self.act(action, false));
    }

    /// When `tick` next has something to do: a repeat, Select's long press, a learnt hold, or a double press's wait.
    pub fn due(&self) -> Option<Instant> {
        let held = self.held.as_ref().filter(|h| !h.long_done).map(|h| h.due);
        let pending = self.pending.as_ref().map(|p| p.until);
        held.into_iter().chain(pending).min()
    }

    /// The held key's repeat, Select's long press or a learnt hold, once due; a double press not come in time: the
    /// plain press.
    pub fn tick(&mut self, now: Instant) {
        if let Some(p) = self.pending.take_if(|p| now >= p.until) {
            self.act(p.short, false);
        }
        let Some(h) = self.held.as_mut().filter(|h| !h.long_done && now >= h.due) else { return };
        let action = h.action;
        if let Some(long) = h.long {
            h.long_done = true;
            return self.act(long, false);
        }
        if action == Action::Select {
            h.long_done = true;
            let long = match self.router.controls().long_press() {
                LongPress::Back => Action::Back,
                LongPress::Home => Action::Home,
            };
            return self.act(long, false);
        }
        h.due = now + REPEAT_EVERY; // from now: a late tick (a busy thread) is one repeat, not a burst
        self.act(action, true);
    }

    /// The second knob's action, as the same key on any device would act (parts.rs).
    pub fn knob(&mut self, a: Action) {
        self.act(a, false);
    }

    /// What `a` does, now. `repeat`: a held key acting again.
    fn act(&mut self, a: Action, repeat: bool) {
        match a {
            Action::VolumeUp => self.hub.apply_deferred(SettingChange::VolumeStep(VOLUME_STEP)),
            Action::VolumeDown => self.hub.apply_deferred(SettingChange::VolumeStep(-VOLUME_STEP)),
            Action::Mute => self.hub.apply_deferred(SettingChange::Mute(!self.hub.muted())),
            Action::Voice => {
                self.click(84);
            }
            a if a.local().is_some() => self.media(a),
            // Home, Menu and the call keys are the UI's on every screen.
            Action::Home | Action::Menu | Action::Answer | Action::HangUp => a.ui().into_iter().for_each(|k| self.router.send_ui(self.ui_key(k))),
            // b2-split: while the shell beside the projection has the knob, the knob's keys are the UI's.
            a if self.router.to_phone() && !self.router.knob() => {
                let _sent = match a {
                    Action::Next => self.rotary(1),
                    Action::Previous => self.rotary(-1),
                    a => a.android().is_some_and(|k| self.click(k)),
                };
            }
            a => {
                a.ui().into_iter().for_each(|k| self.router.send_ui(if repeat { UiInput::Repeat(k) } else { self.ui_key(k) }));
            }
        }
    }

    /// A press for the UI, marked as the untrusted device's if it is one.
    fn ui_key(&self, k: UiKey) -> UiInput {
        if self.untrusted.is_some() { UiInput::Untrusted(k) } else { UiInput::Key(k) }
    }

    /// O-15: a transport key goes to whatever owns the music: the local player (music or video) while it owns, else
    /// the phone, pressed and released, on any screen; with neither owning and no session to take it, the local player
    /// (a Play resumes it).
    fn media(&mut self, a: Action) {
        let (Some(cmd), Some(code)) = (a.local(), a.android()) else { return };
        let owner = self.music.as_ref().map(|m| m.owner.get());
        // O-3: the media thread sends Bluetooth's on; f-radio: main's sender gives the radio its own.
        let ours = matches!(owner, Some(Owner::Local | Owner::Bluetooth | Owner::Radio));
        if ours || !self.click(code) && owner != Some(Owner::Phone) {
            self.music.iter().for_each(|m| (m.send)(cmd.clone()));
        }
    }

    /// An Android key pressed and released on the phone, on any screen; false with no session to take it.
    fn click(&mut self, code: u32) -> bool {
        let (at, generation) = (monotonic_us(), self.outbox.generation());
        self.outbox.send_in(generation, key_message(at, code, true)) && self.outbox.send_in(generation, key_message(at, code, false))
    }

    /// O-14: a detent of the phone's rotary (relative 65536).
    fn rotary(&mut self, delta: i32) -> bool {
        self.outbox.send(rotary_message(monotonic_us(), delta))
    }

    /// The device is gone, or input turned away: the held key is forgotten (the phone never has one down).
    pub fn release_all(&mut self) {
        (self.pending, self.swallow) = (None, None);
        self.held = None;
    }
}
