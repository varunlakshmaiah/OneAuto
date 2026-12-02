// SPDX-License-Identifier: GPL-3.0-or-later
//! O-14: Settings › Vehicle › Controls: keys learnt per device for any action, and what a long press of Select does.
//! Saved on the data partition through the safe-file helper (`data::write_atomic`), read at the first key or the first
//! look at the page (tier 1, after the first frame: the input threads wait for it). A device is known by its name, so
//! two of one model share their keys.

use std::path::PathBuf;
use std::str::FromStr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use evdev::{KeyCode, RelativeAxisCode};
use serde::{Deserialize, Serialize};

use super::keys::Action;

pub const CONTROLS_PATH: &str = "/var/lib/oneauto/controls.toml";
/// The file is read up to this size; keys past `MAX_KEYS`, and devices past `MAX_DEVICES` seen this boot, are dropped.
const MAX_FILE: u64 = 64 * 1024;
const MAX_KEYS: usize = 256;
const MAX_DEVICES: usize = 16;
/// "Press the key for Up" waits this long.
pub const LEARN_FOR: Duration = Duration::from_secs(10);
/// f-install: a second press of a key with a double-press action within this is the double press.
pub const DOUBLE_GAP: Duration = Duration::from_millis(300);
/// f-install: the key test lasts this long after the last key (keys do nothing meanwhile: they are shown).
pub const TEST_FOR: Duration = Duration::from_secs(15);
/// f-install: the key test shows this many of the latest keys.
pub const RECENT: usize = 6;

/// f-install: which press of a key an action is for: the plain one, a hold (ui::LONG_PRESS), or two presses within
/// `DOUBLE_GAP`. A key with a hold or a double action acts at its release (or at the hold's time), not at its press.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Press {
    #[default]
    Short,
    Long,
    Double,
}

impl Press {
    pub fn word(self) -> &'static str {
        match self {
            Press::Short => "press",
            Press::Long => "hold",
            Press::Double => "double press",
        }
    }
}

/// One input of a device: a key, or a turn of an axis one way (a rotary encoder's detent, a wheel's notch).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Input {
    Key(KeyCode),
    Turn(RelativeAxisCode, bool),
}

impl Input {
    /// "KEY_UP", "REL_DIAL+": evdev's names, as the file keeps them.
    pub fn name(self) -> String {
        match self {
            Input::Key(k) => format!("{k:?}"),
            Input::Turn(axis, up) => format!("{axis:?}{}", if up { '+' } else { '-' }),
        }
    }

    pub fn parse(s: &str) -> Option<Input> {
        match s.strip_suffix('+').map(|a| (a, true)).or_else(|| s.strip_suffix('-').map(|a| (a, false))) {
            Some((axis, up)) => RelativeAxisCode::from_str(axis).ok().map(|a| Input::Turn(a, up)),
            None => KeyCode::from_str(s).ok().map(Input::Key),
        }
    }

    /// The default action of a turn: clockwise (+) on a dial or an encoder's axis (X) is Next; a wheel's + (up) is
    /// Previous; other axes have none.
    pub fn default_action(self) -> Option<Action> {
        match self {
            Input::Key(k) => super::keys::default_action(k),
            Input::Turn(RelativeAxisCode::REL_WHEEL | RelativeAxisCode::REL_HWHEEL, up) => Some(if up { Action::Previous } else { Action::Next }),
            Input::Turn(RelativeAxisCode::REL_DIAL | RelativeAxisCode::REL_X, up) => Some(if up { Action::Next } else { Action::Previous }),
            Input::Turn(..) => None,
        }
    }
}

/// What holding Select does (docs/design/input-design.md, rule 8).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LongPress {
    #[default]
    Back,
    Home,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Learnt {
    device: String,
    input: String,
    action: Action,
    /// f-install: the press it is for; files before it have none: the plain press.
    #[serde(default)]
    press: Press,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct File {
    #[serde(default)]
    long_press: LongPress,
    #[serde(default, rename = "key")]
    keys: Vec<Learnt>,
}

#[derive(Default)]
struct State {
    loaded: bool,
    file: File,
    learning: Option<(Action, Instant)>,
    /// f-install: the press the next key learnt is for; the key test's last key; the latest keys (device, input,
    /// what each press does).
    learn_press: Press,
    testing: Option<Instant>,
    recent: std::collections::VecDeque<(String, String, String)>,
    /// The devices seen this boot (their names), and the one a key last came from.
    devices: Vec<String>,
    last: Option<String>,
    version: u64,
    /// Keys with no action, logged once each (at most MAX_KEYS): what the next hardware run's remotes send.
    unknown: Vec<(String, String)>,
}

/// Shared by every input thread and the UI.
#[derive(Clone)]
pub struct Controls {
    path: PathBuf,
    state: Arc<Mutex<State>>,
}

impl Default for Controls {
    fn default() -> Self {
        Controls::new(PathBuf::from(CONTROLS_PATH))
    }
}

impl Controls {
    pub fn new(path: PathBuf) -> Self {
        Controls { path, state: Arc::default() }
    }

    fn with<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        let mut s = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if !s.loaded {
            s.loaded = true;
            s.file = self.load();
        }
        f(&mut s)
    }

    /// The saved file, its bad entries dropped; defaults without one.
    fn load(&self) -> File {
        let text = match crate::data::read(&self.path, MAX_FILE) {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return File::default(),
            Err(e) => {
                log::warn!("controls: {}: {e}; using the defaults", self.path.display());
                return File::default();
            }
        };
        match toml::from_str::<File>(&text) {
            Ok(mut f) => {
                f.keys.retain(|k| Input::parse(&k.input).is_some() && !k.device.is_empty() && k.device.len() <= 256);
                f.keys.truncate(MAX_KEYS);
                f
            }
            Err(e) => {
                log::warn!("controls: {}: {e}; using the defaults", self.path.display());
                File::default()
            }
        }
    }

    fn save(&self, s: &mut State) {
        s.version += 1;
        let body = toml::to_string(&s.file).unwrap_or_default();
        if let Err(e) = crate::data::write_atomic(&self.path, body.as_bytes()) {
            log::warn!("controls: cannot save {}: {e}; kept until the next restart", self.path.display());
        }
    }

    /// A device's thread started: it is offered on the page.
    pub fn seen(&self, device: &str) {
        self.with(|s| {
            if !s.devices.iter().any(|d| d == device) && s.devices.len() < MAX_DEVICES {
                s.devices.push(device.to_string());
                s.version += 1;
            }
        });
    }

    /// The action of `input` on `device`: one learnt for it, else the default. While "press the key for ..." waits, the
    /// first press from any device is learnt for it instead, and does nothing else (`None`).
    pub fn action(&self, device: &str, input: Input, now: Instant) -> Option<Action> {
        self.with(|s| {
            if s.last.as_deref() != Some(device) {
                s.last = Some(device.to_string());
                s.version += 1;
            }
            // f-install: the key test: each key shown with what it does, and nothing else done.
            if s.testing.is_some_and(|at| now.saturating_duration_since(at) < TEST_FOR) {
                let name = input.name();
                let does = Self::describe(s, device, &name, input);
                if s.recent.len() == RECENT {
                    s.recent.pop_front();
                }
                s.recent.push_back((device.to_string(), name, does));
                (s.testing, s.version) = (Some(now), s.version + 1);
                return None;
            }
            match s.learning.take() {
                Some((a, at)) if now.saturating_duration_since(at) < LEARN_FOR => {
                    let (name, press) = (input.name(), s.learn_press);
                    s.file.keys.retain(|k| !(k.device == device && k.input == name && k.press == press));
                    if s.file.keys.len() < MAX_KEYS {
                        s.file.keys.push(Learnt { device: device.to_string(), input: name, action: a, press });
                    }
                    log::info!("controls: {device}: {} ({}) is {a:?}", input.name(), press.word());
                    self.save(s);
                    None
                }
                _ => {
                    let name = input.name();
                    let learnt = s.file.keys.iter().find(|k| k.device == device && k.input == name && k.press == Press::Short).map(|k| k.action);
                    let a = learnt.or_else(|| input.default_action());
                    if a.is_none() && s.unknown.len() < MAX_KEYS && !s.unknown.iter().any(|(d, i)| d == device && *i == name) {
                        log::info!("controls: {device}: {name} has no action (Settings › Vehicle › Controls can give it one)");
                        s.unknown.push((device.to_string(), name));
                    }
                    a
                }
            }
        })
    }

    /// f-install: the hold or double-press action learnt for `input` on `device`, if any.
    pub fn extra(&self, device: &str, input: Input, press: Press) -> Option<Action> {
        let name = input.name();
        self.with(|s| s.file.keys.iter().find(|k| k.device == device && k.input == name && k.press == press).map(|k| k.action))
    }

    /// f-install: what a key does, in words: its press (learnt or default), hold and double press.
    fn describe(s: &State, device: &str, name: &str, input: Input) -> String {
        let named = |a: Action| super::keys::ACTIONS.iter().find(|x| x.0 == a).map_or("?", |x| x.1);
        let of = |p: Press| s.file.keys.iter().find(|k| k.device == device && k.input == name && k.press == p).map(|k| k.action);
        let short = of(Press::Short).or_else(|| input.default_action());
        let mut words = vec![short.map_or("nothing".to_string(), |a| named(a).to_string())];
        for p in [Press::Long, Press::Double] {
            if let Some(a) = of(p) {
                words.push(format!("{}: {}", p.word(), named(a)));
            }
        }
        words.join(" · ")
    }

    /// f-install: every key learnt on `device`, and what each does, for the help: (input, words).
    pub fn help(&self, device: &str) -> Vec<(String, String)> {
        self.with(|s| {
            let mut names: Vec<String> = s.file.keys.iter().filter(|k| k.device == device).map(|k| k.input.clone()).collect();
            names.dedup();
            names.sort();
            names.dedup();
            names.into_iter().filter_map(|n| Input::parse(&n).map(|i| (n.clone(), Self::describe(s, device, &n, i)))).collect()
        })
    }

    /// f-install: the press the next learnt key is for (the page's switch).
    pub fn learn_press(&self) -> Press {
        self.with(|s| s.learn_press)
    }

    pub fn set_learn_press(&self, p: Press) {
        self.with(|s| {
            s.learn_press = p;
            s.version += 1;
        });
    }

    /// f-install: the key test on (from now) or off.
    pub fn test(&self, on: bool, now: Instant) {
        self.with(|s| {
            (s.testing, s.version) = (on.then_some(now), s.version + 1);
            if on {
                s.recent.clear();
            }
        });
    }

    /// The key test runs (a key within TEST_FOR of the last), and its latest keys: device, input, what it does.
    pub fn testing(&self, now: Instant) -> Option<Vec<(String, String, String)>> {
        self.with(|s| s.testing.filter(|&at| now.saturating_duration_since(at) < TEST_FOR).map(|_| s.recent.iter().cloned().collect()))
    }

    /// "Press the key for `a`": the next press from any device, within LEARN_FOR, is learnt for it.
    pub fn learn(&self, a: Action, now: Instant) {
        self.with(|s| {
            s.learning = Some((a, now));
            s.version += 1;
        });
    }

    /// The action waiting for its key, if its time hasn't run out.
    pub fn learning(&self, now: Instant) -> Option<Action> {
        self.with(|s| s.learning.filter(|&(_, at)| now.saturating_duration_since(at) < LEARN_FOR).map(|l| l.0))
    }

    pub fn cancel_learning(&self) {
        self.with(|s| {
            if s.learning.take().is_some() {
                s.version += 1;
            }
        });
    }

    pub fn long_press(&self) -> LongPress {
        self.with(|s| s.file.long_press)
    }

    pub fn set_long_press(&self, l: LongPress) {
        self.with(|s| {
            s.file.long_press = l;
            self.save(s);
        });
    }

    /// The devices seen this boot, and the one a key came from last.
    pub fn devices(&self) -> (Vec<String>, Option<String>) {
        self.with(|s| (s.devices.clone(), s.last.clone()))
    }

    /// The inputs learnt on `device` for `a`, by name ("KEY_F13", "REL_DIAL+"; f-install: "KEY_F13 (hold)").
    pub fn learnt(&self, device: &str, a: Action) -> Vec<String> {
        self.with(|s| {
            s.file.keys.iter().filter(|k| k.device == device && k.action == a).map(|k| if k.press == Press::Short { k.input.clone() } else { format!("{} ({})", k.input, k.press.word()) }).collect()
        })
    }

    /// Forgets every key learnt on `device`: its keys do as they did by default.
    pub fn reset(&self, device: &str) {
        self.with(|s| {
            s.file.keys.retain(|k| k.device != device);
            self.save(s);
        });
    }

    /// O-20: Reset all: every device's learnt keys forgotten and Hold Select at its default, saved: the keys do as
    /// they did out of the box.
    pub fn reset_all(&self) {
        self.with(|s| {
            s.file = File::default();
            self.save(s);
        });
    }

    /// Grows with every change, for the page to redraw.
    pub fn version(&self) -> u64 {
        self.with(|s| s.version)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("oneauto-controls-{}-{name}.toml", std::process::id()));
        let _ = std::fs::remove_file(&p);
        p
    }

    /// A key learnt for an action on one device is that action there, and saved; other devices keep the default; a
    /// new Controls reads it back; a reset forgets it.
    #[test]
    fn learnt_per_device_and_saved() {
        let path = temp("learn");
        let c = Controls::new(path.clone());
        let t = Instant::now();
        let f13 = Input::Key(KeyCode::KEY_F13);
        assert_eq!(c.action("wheel", f13, t), None, "no default");
        c.learn(Action::Up, t);
        assert_eq!(c.learning(t), Some(Action::Up));
        assert_eq!(c.action("wheel", f13, t), None, "learnt, and does nothing else");
        assert_eq!(c.learning(t), None);
        assert_eq!((c.action("wheel", f13, t), c.action("keyboard", f13, t)), (Some(Action::Up), None));
        // A key with a default, learnt for another action on one device only.
        c.learn(Action::Next, t);
        c.action("knob", Input::Key(KeyCode::KEY_VOLUMEUP), t);
        assert_eq!(c.action("knob", Input::Key(KeyCode::KEY_VOLUMEUP), t), Some(Action::Next));
        assert_eq!(c.action("dac", Input::Key(KeyCode::KEY_VOLUMEUP), t), Some(Action::VolumeUp));
        c.set_long_press(LongPress::Home);
        let again = Controls::new(path.clone());
        assert_eq!((again.action("wheel", f13, t), again.long_press()), (Some(Action::Up), LongPress::Home));
        assert_eq!(again.learnt("knob", Action::Next), ["KEY_VOLUMEUP"]);
        again.reset("knob");
        assert_eq!(again.action("knob", Input::Key(KeyCode::KEY_VOLUMEUP), t), Some(Action::VolumeUp));
        let _ = std::fs::remove_file(path);
    }

    /// O-20: Reset all forgets every device's keys and the long press, and the file says so after a restart.
    #[test]
    fn reset_all_goes_back_to_the_defaults() {
        let path = temp("reset-all");
        let c = Controls::new(path.clone());
        let t = Instant::now();
        let f13 = Input::Key(KeyCode::KEY_F13);
        for device in ["wheel", "knob"] {
            c.learn(Action::Up, t);
            c.action(device, f13, t);
        }
        c.set_long_press(LongPress::Home);
        let before = c.version();
        c.reset_all();
        assert!(c.version() > before, "the page redraws");
        for c in [c, Controls::new(path.clone())] {
            assert_eq!((c.action("wheel", f13, t), c.action("knob", f13, t), c.long_press()), (None, None, LongPress::Back));
            assert_eq!(c.action("knob", Input::Key(KeyCode::KEY_UP), t), Some(Action::Up), "the defaults again");
        }
        let _ = std::fs::remove_file(path);
    }

    /// Learning waits LEARN_FOR, then the key is itself again.
    #[test]
    fn learning_times_out() {
        let c = Controls::new(temp("timeout"));
        let t = Instant::now();
        c.learn(Action::Back, t);
        assert_eq!(c.learning(t + LEARN_FOR), None);
        assert_eq!(c.action("kb", Input::Key(KeyCode::KEY_UP), t + LEARN_FOR), Some(Action::Up));
    }

    /// Turns: a dial's or an encoder's clockwise is Next, a wheel's up is Previous; names round-trip.
    #[test]
    fn turns_and_names() {
        use RelativeAxisCode as R;
        assert_eq!((Input::Turn(R::REL_DIAL, true).default_action(), Input::Turn(R::REL_X, false).default_action()), (Some(Action::Next), Some(Action::Previous)));
        assert_eq!(Input::Turn(R::REL_WHEEL, true).default_action(), Some(Action::Previous));
        for i in [Input::Key(KeyCode::KEY_OK), Input::Turn(R::REL_DIAL, false), Input::Turn(R::REL_WHEEL, true)] {
            assert_eq!(Input::parse(&i.name()), Some(i));
        }
        assert_eq!((Input::parse("KEY_NOPE"), Input::parse("REL_NOPE+"), Input::parse("")), (None, None, None));
    }

    /// The file is untrusted: garbage, a huge file, bad entries and too many keys never panic and keep it bounded.
    #[test]
    fn a_bad_file_is_survived() {
        let t = Instant::now();
        for body in ["\u{0}\u{ff}garbage", "long_press = 7", "[[key]]\ndevice = \"\"\ninput = \"KEY_UP\"\naction = \"up\""] {
            let path = temp("bad");
            std::fs::write(&path, body).unwrap();
            let c = Controls::new(path.clone());
            assert_eq!((c.action("kb", Input::Key(KeyCode::KEY_UP), t), c.long_press()), (Some(Action::Up), LongPress::Back), "{body:?}");
        }
        let path = temp("many");
        let one = "[[key]]\ndevice = \"d\"\ninput = \"KEY_F13\"\naction = \"down\"\n";
        std::fs::write(&path, one.repeat(1000)).unwrap();
        let c = Controls::new(path.clone());
        assert_eq!(c.learnt("d", Action::Down).len(), MAX_KEYS);
        std::fs::write(&path, vec![b'#'; MAX_FILE as usize + 1]).unwrap();
        assert_eq!(Controls::new(path.clone()).action("d", Input::Key(KeyCode::KEY_F13), t), None, "over the cap: defaults");
        let _ = std::fs::remove_file(path);
    }

    /// f-install: a hold and a double press learnt beside a key's press, kept apart, saved, and read back; an older
    /// file's entries are plain presses; the help lists each key with all three.
    #[test]
    fn holds_and_double_presses_are_learnt_beside_the_press() {
        let path = temp("press");
        let c = Controls::new(path.clone());
        let t = Instant::now();
        let f13 = Input::Key(KeyCode::KEY_F13);
        for (p, a) in [(Press::Short, Action::PlayPause), (Press::Long, Action::Home), (Press::Double, Action::NextTrack)] {
            c.set_learn_press(p);
            c.learn(a, t);
            assert_eq!(c.action("wheel", f13, t), None, "learnt");
        }
        let again = Controls::new(path.clone());
        assert_eq!(again.action("wheel", f13, t), Some(Action::PlayPause));
        assert_eq!((again.extra("wheel", f13, Press::Long), again.extra("wheel", f13, Press::Double)), (Some(Action::Home), Some(Action::NextTrack)));
        assert_eq!(again.learnt("wheel", Action::Home), ["KEY_F13 (hold)"]);
        assert_eq!(again.help("wheel"), [("KEY_F13".to_string(), "Play/pause · hold: Home · double press: Next track".to_string())]);
        std::fs::write(&path, "[[key]]\ndevice = \"d\"\ninput = \"KEY_F14\"\naction = \"up\"\n").unwrap();
        assert_eq!(Controls::new(path.clone()).action("d", Input::Key(KeyCode::KEY_F14), t), Some(Action::Up), "an older file");
        let _ = std::fs::remove_file(path);
    }

    /// f-install: the key test shows each key and what it does, does nothing with it, keeps the latest few, and ends
    /// TEST_FOR after the last key.
    #[test]
    fn the_key_test_shows_keys_and_swallows_them() {
        let c = Controls::new(temp("test"));
        let t = Instant::now();
        c.test(true, t);
        for i in 0..RECENT + 2 {
            assert_eq!(c.action("knob", Input::Key(KeyCode::KEY_UP), t + Duration::from_secs(i as u64)), None, "shown, not done");
        }
        let seen = c.testing(t + Duration::from_secs(RECENT as u64 + 2)).unwrap();
        assert_eq!(seen.len(), RECENT);
        assert_eq!(seen[0], ("knob".to_string(), "KEY_UP".to_string(), "Up".to_string()));
        assert!(c.testing(t + Duration::from_secs(RECENT as u64 + 1) + TEST_FOR).is_none(), "ends after its time");
        assert_eq!(c.action("knob", Input::Key(KeyCode::KEY_UP), t + Duration::from_secs(60)), Some(Action::Up));
    }
}
