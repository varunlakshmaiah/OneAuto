// SPDX-License-Identifier: GPL-3.0-or-later
//! The Climate page's model (docs/user/vehicle-bluetooth-and-climate.md). What it shows comes from the six `climate.*` channels the
//! CAN process decodes with the profile's `show` lines; what a key does is a `Cmd::ClimSet` to the CAN process, which writes
//! the frame only on an interface set to the `bus` role, never on the car's own listen-only one. The page is hidden (no key
//! to it) until a profile is loaded and a signal has been seen, and says "Read-only" when nothing can be sent.

use std::cell::Cell;
use std::time::{Duration, Instant};

use oneauto_can::climate::{MODES, ROLES, Role};
use oneauto_can::proto::Cmd;

use super::UiAction;
use super::app::ButtonId;
use crate::units::Units;

/// The CAN process's `climate` status, read: the profile, what it may send and where.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Profile {
    /// `ready`, `readonly`, `absent` or `off` ("" before any word).
    pub state: String,
    pub name: String,
    pub example: bool,
    /// Role, minimum, maximum and step of each `send` line.
    pub sends: Vec<(Role, f64, f64, f64)>,
    pub bus: Option<String>,
    /// The last send's answer, "" none.
    pub sent: String,
}

impl Profile {
    /// `name;example;role:min:max:step,...;bus` (`oneauto_can::climate::status_text`). Anything odd is left out.
    pub fn parse(state: &str, text: &str) -> Profile {
        let mut p = Profile { state: state.into(), ..Default::default() };
        let mut f = text.splitn(4, ';');
        p.name = f.next().unwrap_or("").chars().filter(|c| !c.is_control()).take(60).collect();
        p.example = f.next() == Some("1");
        for part in f.next().unwrap_or("").split(',').take(6) {
            let w: Vec<&str> = part.split(':').collect();
            if let [r, a, b, c] = w[..]
                && let (Some(role), Ok(a), Ok(b), Ok(c)) = (Role::from_word(r), a.parse::<f64>(), b.parse::<f64>(), c.parse::<f64>())
                && a.is_finite() && b.is_finite() && c.is_finite() && c > 0.0 && a < b
            {
                p.sends.push((role, a, b, c));
            }
        }
        p.bus = f.next().filter(|b| *b != "-" && !b.is_empty()).map(str::to_string);
        p
    }

    fn range(&self, r: Role) -> Option<(f64, f64, f64)> {
        self.sends.iter().find(|s| s.0 == r).map(|s| (s.1, s.2, s.3))
    }
}

/// What the page needs of a gathering: the channels and the CAN process's statuses.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Model {
    pub profile: Profile,
    /// Each role's value, in `ROLES` order, if fresh.
    pub values: [Option<f64>; 6],
    /// The target a key last sent per role and when: the shown value follows only after the car's next frame, so a fast
    /// second press steps from the target, not from the stale value (never the same target twice).
    pub pending: Cell<[Option<(f64, Instant)>; 6]>,
}

/// A sent target is stepped from for this long; after it the shown value is the truth again.
const PENDING_FOR: Duration = Duration::from_millis(1500);

impl Model {
    pub fn from_info(i: &super::devices::Info) -> Model {
        let status = |what| i.can.status(what);
        let mut profile = match status("climate") {
            Some((state, text)) => Profile::parse(state, text),
            None => Profile::default(),
        };
        if let Some((state, text)) = status("climate-send") {
            profile.sent = if state == "error" { text.to_string() } else { String::new() };
        }
        let mut values = [None; 6];
        for (k, r) in ROLES.iter().enumerate() {
            values[k] = i.values.iter().find(|v| v.0 == r.2).map(|v| v.1);
        }
        Model { profile, values, pending: Cell::default() }
    }

    /// A profile is loaded and a signal has been seen: the page exists.
    pub fn available(&self) -> bool {
        matches!(self.profile.state.as_str(), "ready" | "readonly") && self.values.iter().any(Option::is_some)
    }

    pub fn sendable(&self) -> bool {
        self.profile.state == "ready" && self.profile.bus.is_some() && !self.profile.sends.is_empty()
    }

    fn value(&self, r: Role) -> Option<f64> {
        self.values[ROLES.iter().position(|x| x.0 == r).unwrap_or(0)]
    }

    /// What a step starts from: a recent target of this role that the shown value has not reached yet, else the shown value.
    fn base(&self, r: Role) -> Option<f64> {
        let shown = self.value(r)?;
        let i = ROLES.iter().position(|x| x.0 == r).unwrap_or(0);
        Some(self.pending.get()[i].filter(|(to, t)| t.elapsed() < PENDING_FOR && (to - shown).abs() > 1e-9).map_or(shown, |p| p.0))
    }
}

/// What the page shows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Page {
    pub title: String,
    pub note: String,
    pub temp: String,
    pub fan: String,
    pub mode: String,
    pub ac: bool,
    pub recirc: bool,
    pub defrost: bool,
    pub sendable: bool,
}

pub fn page(m: &Model, u: Units) -> Page {
    let p = &m.profile;
    let note = if !p.sent.is_empty() {
        format!("Not sent: {}", p.sent)
    } else if m.sendable() {
        format!("Changes go to the car on {}", p.bus.as_deref().unwrap_or("the bus"))
    } else if p.sends.is_empty() {
        "Read-only: this profile has no way to change anything".to_string()
    } else {
        "Read-only: no interface is set to the bus role, so nothing can be sent (the car's own bus is listen-only)".to_string()
    };
    let example = if p.example && !p.name.to_lowercase().contains("example") { " (an example, not a real vehicle)" } else { "" };
    Page {
        title: format!("{}{example}", if p.name.is_empty() { "Climate" } else { &p.name }),
        note,
        temp: m.value(Role::Temp).map_or("–".into(), |c| u.fmt_temp(c)),
        fan: m.value(Role::Fan).map_or("–".into(), |f| format!("{f:.0}")),
        mode: m.value(Role::Mode).map_or("–".to_string(), |v| MODES.get(v.round().max(0.0) as usize).copied().unwrap_or("–").to_string()),
        ac: m.value(Role::Ac).is_some_and(|v| v > 0.5),
        recirc: m.value(Role::Recirc).is_some_and(|v| v > 0.5),
        defrost: m.value(Role::Defrost).is_some_and(|v| v > 0.5),
        sendable: m.sendable(),
    }
}

/// The role a key changes and how: a step of `by`, or a flip, or the next mode.
pub fn key(b: ButtonId) -> Option<(Role, i32)> {
    Some(match b {
        ButtonId::ClimTempUp => (Role::Temp, 1),
        ButtonId::ClimTempDown => (Role::Temp, -1),
        ButtonId::ClimFanUp => (Role::Fan, 1),
        ButtonId::ClimFanDown => (Role::Fan, -1),
        ButtonId::ClimAc => (Role::Ac, 1),
        ButtonId::ClimRecirc => (Role::Recirc, 1),
        ButtonId::ClimDefrost => (Role::Defrost, 1),
        ButtonId::ClimMode => (Role::Mode, 1),
        _ => return None,
    })
}

/// A key pressed: the command for the CAN process, or `None` when it is not sendable, the value is not known (a step from
/// nothing would guess), or it would go past the profile's range.
pub fn press(m: &Model, b: ButtonId) -> Option<UiAction> {
    let (role, by) = key(b)?;
    if !m.sendable() {
        return None;
    }
    let (min, max, step) = m.profile.range(role)?;
    let now = m.base(role)?;
    let to = match role {
        Role::Ac | Role::Recirc | Role::Defrost => if now > 0.5 { min } else { max },
        Role::Mode => if now + step > max + 1e-9 { min } else { now + step },
        _ => now + f64::from(by) * step,
    };
    if (to - now).abs() <= 1e-9 || to < min - 1e-9 || to > max + 1e-9 {
        return None;
    }
    let mut p = m.pending.get();
    p[ROLES.iter().position(|x| x.0 == role).unwrap_or(0)] = Some((to, Instant::now()));
    m.pending.set(p);
    Some(UiAction::Can(Cmd::ClimSet(role, to)))
}

/// The second knob's turn on this page: the temperature one step.
pub fn dial(m: &Model, by: i32) -> Option<UiAction> {
    press(m, if by > 0 { ButtonId::ClimTempUp } else { ButtonId::ClimTempDown })
}

#[cfg(test)]
mod tests {
    use super::*;

    const EX: &str = "Example climate unit;1;temp:16:30:0.5,fan:0:8:1,mode:0:4:1,ac:0:1:1,recirc:0:1:1,defrost:0:1:1;can1";

    fn model(state: &str, text: &str, values: [Option<f64>; 6]) -> Model {
        Model { profile: Profile::parse(state, text), values, pending: Cell::default() }
    }

    const SEEN: [Option<f64>; 6] = [Some(21.5), Some(3.0), Some(1.0), Some(1.0), Some(0.0), Some(0.0)];

    #[test]
    fn the_status_is_read_and_junk_is_left_out() {
        let p = Profile::parse("ready", EX);
        assert_eq!((p.name.as_str(), p.example, p.bus.as_deref(), p.sends.len()), ("Example climate unit", true, Some("can1"), 6));
        assert_eq!(p.range(Role::Temp), Some((16.0, 30.0, 0.5)));
        let p = Profile::parse("readonly", "X;0;temp:30:16:1,bogus:1:2:3,fan:0:8:0,fan:0:NaN:1,ac:0:1:1;-");
        assert_eq!((p.sends.len(), p.bus.clone(), p.example), (1, None, false), "{p:?}");
        assert_eq!(Profile::parse("absent", "").sends, []);
        assert!(Profile::parse("ready", &"x;".repeat(500)).name.len() <= 60);
    }

    #[test]
    fn the_page_is_hidden_until_a_profile_is_loaded_and_a_signal_seen() {
        assert!(!model("off", "", SEEN).available());
        assert!(!model("absent", "", SEEN).available());
        assert!(!model("ready", EX, [None; 6]).available(), "loaded, nothing seen");
        assert!(model("ready", EX, SEEN).available());
        assert!(model("readonly", "X;0;-;-", [Some(20.0), None, None, None, None, None]).available(), "one signal is enough");
    }

    #[test]
    fn it_says_read_only_without_a_bus_and_dims_the_keys() {
        let m = model("readonly", "Example climate unit;1;temp:16:30:0.5;-", SEEN);
        let p = page(&m, Units::default());
        assert!(!p.sendable && p.note.starts_with("Read-only: no interface is set to the bus role"), "{}", p.note);
        assert_eq!(press(&m, ButtonId::ClimTempUp), None, "never a command without a bus");
        let m = model("readonly", "X;0;-;-", SEEN);
        assert!(page(&m, Units::default()).note.contains("no way to change anything"));
    }

    #[test]
    fn the_keys_make_the_commands_within_the_profiles_range() {
        let m = model("ready", EX, SEEN);
        let p = page(&m, Units::default());
        assert!(p.sendable && p.note == "Changes go to the car on can1" && p.title.contains("Example"));
        assert_eq!((p.temp.as_str(), p.fan.as_str(), p.mode.as_str(), p.ac, p.recirc), ("22 °C", "3", "Face and feet", true, false));
        let cmd = |b| match press(&m.clone(), b) {
            Some(UiAction::Can(Cmd::ClimSet(r, v))) => Some((r, v)),
            None => None,
            other => panic!("{other:?}"),
        };
        assert_eq!(cmd(ButtonId::ClimTempUp), Some((Role::Temp, 22.0)));
        assert_eq!(cmd(ButtonId::ClimTempDown), Some((Role::Temp, 21.0)));
        assert_eq!(cmd(ButtonId::ClimFanUp), Some((Role::Fan, 4.0)));
        assert_eq!(cmd(ButtonId::ClimAc), Some((Role::Ac, 0.0)), "a flip");
        assert_eq!(cmd(ButtonId::ClimRecirc), Some((Role::Recirc, 1.0)));
        assert_eq!(cmd(ButtonId::ClimMode), Some((Role::Mode, 2.0)));
        assert_eq!(cmd(ButtonId::Back), None);
        // At the ends nothing is sent; the mode wraps.
        let top = model("ready", EX, [Some(30.0), Some(0.0), Some(4.0), None, None, None]);
        assert_eq!(match press(&top, ButtonId::ClimTempUp) { None => None, _ => Some(()) }, None, "30 is the top");
        assert_eq!(match press(&top, ButtonId::ClimFanDown) { None => None, _ => Some(()) }, None, "0 is the bottom");
        assert!(matches!(press(&top, ButtonId::ClimMode), Some(UiAction::Can(Cmd::ClimSet(Role::Mode, v))) if v == 0.0));
        // An unknown value is never guessed from.
        let blind = model("ready", EX, [None, Some(3.0), None, None, None, None]);
        assert_eq!(press(&blind, ButtonId::ClimTempUp), None);
        assert!(dial(&m, 1).is_some() && dial(&m, -1).is_some());
        assert_eq!(dial(&blind, 1), None);
    }

    #[test]
    fn a_fast_second_press_steps_from_the_target_not_the_stale_value() {
        let m = model("ready", EX, SEEN);
        let to = |b| match press(&m, b) {
            Some(UiAction::Can(Cmd::ClimSet(_, v))) => v,
            other => panic!("{other:?}"),
        };
        // The shown temperature stays 21.5 (the car's frame is not back yet): each press goes one step further.
        assert_eq!((to(ButtonId::ClimTempUp), to(ButtonId::ClimTempUp), to(ButtonId::ClimTempUp)), (22.0, 22.5, 23.0));
        // A flip pressed twice quickly flips back (A/C was on: off, then on), not "off" twice.
        assert_eq!((to(ButtonId::ClimAc), to(ButtonId::ClimAc)), (0.0, 1.0));
        // Once the shown value is the target, it is the base again.
        let mut shown = m.clone();
        shown.values[0] = Some(23.0);
        assert!(matches!(press(&shown, ButtonId::ClimTempUp), Some(UiAction::Can(Cmd::ClimSet(Role::Temp, v))) if v == 23.5));
    }

    #[test]
    fn a_refused_send_shows_its_reason() {
        let mut m = model("ready", EX, SEEN);
        m.profile.sent = "can1 is not up".into();
        assert_eq!(page(&m, Units::default()).note, "Not sent: can1 is not up");
    }
}
