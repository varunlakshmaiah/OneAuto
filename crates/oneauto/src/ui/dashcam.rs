// SPDX-License-Identifier: GPL-3.0-or-later
//! Apps › Dashcam (load tier 3: nothing here exists until the page is first opened, and the display thread reads the
//! drive only while it shows). The page's words and rows from the dashcam's `View` (crate::dashcam): what it is doing in
//! plain words, the drive's room, the clips newest first with their local time, and the delete question. Pure, so the
//! texts are tested; `sync` puts them on screen. docs/design/cameras.md, docs/user/dashcam.md.

use oneauto_dashcam::pipeline::bitrate;
use oneauto_dashcam::recorder::State;
use oneauto_dashcam::store::{Clip, RESERVE};
use slint::{ComponentHandle, Model as _};
// The Slint model trait is only for `get_rows().iter()`.

use super::app::{App, ClipRow, DashData};
use crate::dashcam::View;
use crate::units::Units;

/// What a missing drive needs, in words (nothing here erases or formats anything).
pub const DRIVE_HELP: &str = "Plug in a USB drive or SSD named OneAutoCam, formatted ext4 (best) or FAT32, then tap Use this drive. OneAuto never formats or erases a drive; a drive with another name, or one you have not chosen, is only read.";

/// A drive labelled OneAutoCam is plugged in and not chosen yet: said with its size and filesystem, so a stranger's stick
/// is not recorded to by label alone.
fn candidate_help(c: &oneauto_dashcam::store::Candidate) -> String {
    format!("A drive labelled OneAutoCam is plugged in ({}, {}). It is only read until you tap Use this drive, which records the dashcam's clips on it from then on. Do not use a drive that is not yours.", size(c.size), c.fs)
}

/// The page as it is drawn.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Model {
    pub title: String,
    pub body: String,
    pub space: String,
    /// The drive button's words ("Use this drive", "Forget drive"); empty: no button.
    pub action: String,
    /// 0 calm, 1 recording, 2 a problem.
    pub tone: i32,
    /// Newest first, and each row's clip.
    pub rows: Vec<ClipRow>,
    pub stems: Vec<String>,
    pub empty: String,
    pub can_incident: bool,
    pub has_sel: bool,
    pub sel_protected: bool,
    /// The delete question, if asked: its title and line.
    pub panel: Option<(String, String)>,
}

fn size(b: u64) -> String {
    if b >= 1 << 30 { format!("{:.1} GB", b as f64 / 1e9) } else { format!("{} MB", (b + (1 << 19)) >> 20) }
}

/// "30 s", "1 min", "2 min".
pub fn span(s: u32) -> String {
    if s < 60 { format!("{s} s") } else { format!("{} min", s / 60) }
}

/// How much footage the drive keeps at the recording's bitrate: the newest `cap_gb`, or what the drive has room for.
fn keeps(v: &View) -> Option<f64> {
    let free = v.free?;
    let kept = (u64::from(v.settings.cap_gb) << 30).min(v.used + free.saturating_sub(RESERVE));
    Some(kept as f64 / (bitrate(&v.settings) / 8) as f64 / 3600.0)
}

fn hours(h: f64) -> String {
    if h < 10.0 { format!("{h:.1} h") } else { format!("{:.0} h", h) }
}

/// A clip's start in the unit's time zone and clock style: "Thu 3 Dec · 15:35" (the file name stays UTC); a clock that
/// was never set (the name says 1970) is shown by the name.
pub fn when(c: &Clip, offset_s: i32, u: Units) -> String {
    let Some(w) = super::wall_clock(c.start as i64, offset_s) else { return format!("Clip {}", c.stem) };
    let (time, date, _) = super::clock_text(Some(w), u);
    // 12 hours: "PM · Thu Dec 3" becomes "Thu Dec 3 · 3:35 PM".
    match date.split_once(" · ") {
        Some((m, d)) => format!("{d} · {time} {m}"),
        None => format!("{date} · {time}"),
    }
}

/// About how long a finished clip runs: its bytes at the recording's bitrate, at most one segment.
fn length(c: &Clip, v: &View) -> String {
    let secs = (c.bytes / (bitrate(&v.settings) / 8)).min(u64::from(v.settings.segment_s));
    format!("about {}:{:02}", secs / 60, secs % 60)
}

/// The page's drive button: "Use this drive" for a labelled drive that is plugged in and not paired, "Forget drive" for
/// the paired one in use (the pairing, once removed, leaves it read-only like any stick).
pub fn drive_action(v: &View) -> Option<(&'static str, crate::dashcam::DashCmd)> {
    if v.drive {
        Some(("Forget drive", crate::dashcam::DashCmd::Forget))
    } else {
        v.candidate.as_ref().map(|_| ("Use this drive", crate::dashcam::DashCmd::Pair))
    }
}

pub fn model(v: Option<&View>, sel: Option<&str>, ask: bool, off: &dyn Fn(u64) -> i32, u: Units) -> Model {
    let Some(v) = v else {
        return Model { title: "Looking at the drive".into(), empty: "One moment".into(), ..Default::default() };
    };
    let s = &v.settings;
    let n = v.clips.len();
    let prot = v.clips.iter().filter(|c| c.protected).count();
    // No drive in use, but a labelled one is plugged in: it is offered, with its size, never recorded to by label alone.
    let (storage_title, storage_help) = match &v.candidate {
        Some(c) if !v.drive => ("Drive found: not yet in use", candidate_help(c)),
        _ => ("Storage needed", DRIVE_HELP.to_string()),
    };
    let (title, body, tone) = match &v.state {
        State::Recording if v.incident_failed => ("Recording · incident NOT saved".to_string(), "The drive refused to protect the clips of the incident. Check the drive: it may be failing or full.".to_string(), 2),
        State::Recording => (
            if v.incident { "Recording · incident saved" } else { "Recording" }.to_string(),
            format!("Clips of {} each. {n} on the drive, {prot} protected. A hit over {:.1} G protects the clip and the one before it.", span(s.segment_s), s.incident_g()),
            1,
        ),
        State::NoDrive if s.enabled => (storage_title.into(), storage_help, 2),
        State::Full => ("The drive is full".into(), "It holds only protected clips. Delete some, or use a bigger drive: nothing protected is ever overwritten.".into(), 2),
        State::Failed(e) => ("Not recording".into(), format!("{e}. Trying again every 10 seconds."), 2),
        _ if !s.enabled => ("The dashcam is off".into(), "Turn on Record when the ignition is on under Settings > Vehicle > Cameras. Until then the clips below can still be played.".into(), 0),
        _ if !v.drive => (storage_title.into(), storage_help, 2),
        _ => ("Ready".into(), "It records while the ignition is on.".into(), 0),
    };
    // What the encoder says about its start (no sound and why) goes with the words.
    let body = match &v.note {
        Some(note) => format!("{body} {note}."),
        None => body,
    };
    let older = if v.older > 0 { format!(" {} older clips are not listed.", v.older) } else { String::new() };
    let space = match (v.drive, v.free) {
        (true, Some(f)) => format!("Drive: {} free{}. Storage cap {} GB.{older}", size(f), keeps(v).map(|h| format!(", room for about {} of footage", hours(h))).unwrap_or_default(), s.cap_gb),
        _ if v.candidate.is_some() => "A drive labelled OneAutoCam is plugged in, not yet in use.".into(),
        _ => "No dashcam drive is plugged in.".into(),
    };
    let action = drive_action(v).map_or(String::new(), |a| a.0.to_string());
    let stems: Vec<String> = v.clips.iter().rev().map(|c| c.stem.clone()).collect();
    let rows = v
        .clips
        .iter()
        .rev()
        .map(|c| {
            let current = v.current.as_deref() == Some(c.stem.as_str());
            ClipRow { name: when(c, off(c.start), u).into(), len: if current { "recording now".into() } else { length(c, v).into() }, protected: c.protected, current, selected: sel == Some(c.stem.as_str()) }
        })
        .collect();
    let chosen = v.clips.iter().find(|c| sel == Some(c.stem.as_str()));
    let panel = chosen.filter(|_| ask).map(|c| {
        let note = if c.protected { "It is protected: an incident was saved in it. Deleting cannot be undone." } else { "Deleting cannot be undone." };
        (format!("Delete the clip from {}?", when(c, off(c.start), u)), note.to_string())
    });
    Model {
        title,
        body,
        space,
        action,
        tone,
        rows,
        stems,
        empty: if v.drive { "No clips yet. They appear here as the dashcam records.".into() } else { "No clips: there is no dashcam drive.".into() },
        can_incident: v.state == State::Recording,
        has_sel: chosen.is_some(),
        sel_protected: chosen.is_some_and(|c| c.protected),
        panel,
    }
}

/// The model on screen, each property set only when it changed.
pub fn sync(app: &App, m: &Model) {
    let d = app.global::<DashData>();
    if d.get_title() != m.title.as_str() || d.get_body() != m.body.as_str() || d.get_space() != m.space.as_str() || d.get_empty() != m.empty.as_str() || d.get_action() != m.action.as_str() {
        d.set_title(m.title.as_str().into());
        d.set_body(m.body.as_str().into());
        d.set_space(m.space.as_str().into());
        d.set_action(m.action.as_str().into());
        d.set_empty(m.empty.as_str().into());
    }
    d.set_tone(m.tone);
    d.set_can_incident(m.can_incident);
    d.set_has_sel(m.has_sel);
    d.set_sel_protected(m.sel_protected);
    let (title, note) = m.panel.clone().unwrap_or_default();
    d.set_panel(i32::from(m.panel.is_some()));
    if d.get_panel_title() != title.as_str() || d.get_panel_note() != note.as_str() {
        d.set_panel_title(title.into());
        d.set_panel_note(note.into());
    }
    if !d.get_rows().iter().eq(m.rows.iter().cloned()) {
        d.set_rows(slint::ModelRc::new(slint::VecModel::from(m.rows.clone())));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oneauto_dashcam::Settings;

    fn clip(stem: &str, bytes: u64, protected: bool) -> Clip {
        Clip { stem: stem.into(), bytes, protected, start: oneauto_dashcam::store::stem_time(stem).unwrap(), modified: 0 }
    }

    fn view(state: State) -> View {
        View { settings: Settings { enabled: true, ..Default::default() }, state, current: None, drive: true, free: Some(100_000_000_000), clips: vec![clip("20261203-100500", 45_000_000, true), clip("20261203-100600", 20_000_000, false)], older: 0, used: 65_000_000, incident: false, incident_failed: false, note: None, candidate: None }
    }

    /// 24 hours, day before month (the metric defaults).
    fn u24() -> Units {
        Units { h24: true, ..Units::default() }
    }

    /// The states in plain words; storage needed says what to plug in and offers nothing destructive.
    #[test]
    fn the_states_are_said_in_plain_words() {
        let m = model(Some(&view(State::Recording)), None, false, &|_| 0, u24());
        assert_eq!((m.title.as_str(), m.tone, m.can_incident), ("Recording", 1, true));
        assert!(m.body.contains("2.5 G") && m.body.contains("1 min"), "{}", m.body);
        assert!(m.space.contains("100.0 GB free") && m.space.contains("room for about 13 h") && m.space.contains("cap 32 GB"), "{}", m.space);
        let flagged = View { incident: true, ..view(State::Recording) };
        assert_eq!(model(Some(&flagged), None, false, &|_| 0, u24()).title, "Recording · incident saved");
        let none = View { drive: false, free: None, clips: vec![], ..view(State::NoDrive) };
        let m = model(Some(&none), None, false, &|_| 0, u24());
        assert_eq!((m.title.as_str(), m.tone, m.can_incident), ("Storage needed", 2, false));
        assert!(m.body.contains("named OneAutoCam") && m.body.contains("ext4 or FAT32") && m.body.contains("never formats or erases"), "{}", m.body);
        assert_eq!(m.space, "No dashcam drive is plugged in.");
        assert!(m.empty.contains("no dashcam drive"));
        assert_eq!(model(Some(&view(State::Full)), None, false, &|_| 0, u24()).title, "The drive is full");
        let m = model(Some(&view(State::Failed("The camera did not start".into()))), None, false, &|_| 0, u24());
        assert_eq!((m.title.as_str(), m.tone), ("Not recording", 2));
        assert!(m.body.starts_with("The camera did not start."));
        let off = View { settings: Settings::default(), ..view(State::Idle) };
        assert_eq!(model(Some(&off), None, false, &|_| 0, u24()).title, "The dashcam is off");
        assert_eq!(model(Some(&view(State::Idle)), None, false, &|_| 0, u24()).title, "Ready");
        assert_eq!(model(None, None, false, &|_| 0, u24()).title, "Looking at the drive");
    }

    /// M5: a drive labelled OneAutoCam is recorded to only once the owner chose it: until then the page says it is there,
    /// with its size and filesystem, and offers Use this drive; the paired drive in use offers Forget drive.
    #[test]
    fn a_labelled_drive_is_offered_not_used() {
        use oneauto_dashcam::store::Candidate;
        let none = View { drive: false, free: None, clips: vec![], used: 0, candidate: Some(Candidate { fs: "FAT".into(), size: 31_914_983_424 }), ..view(State::NoDrive) };
        let m = model(Some(&none), None, false, &|_| 0, u24());
        assert_eq!((m.title.as_str(), m.tone, m.action.as_str()), ("Drive found: not yet in use", 2, "Use this drive"));
        assert!(m.body.contains("labelled OneAutoCam") && m.body.contains("31.9 GB") && m.body.contains("FAT") && m.body.contains("only read until you tap Use this drive"), "{}", m.body);
        assert_eq!(m.space, "A drive labelled OneAutoCam is plugged in, not yet in use.");
        assert_eq!(drive_action(&none).unwrap().1, crate::dashcam::DashCmd::Pair);
        // Dashcam off, the drive offered all the same.
        let off = View { settings: Settings::default(), ..none.clone() };
        assert_eq!(model(Some(&off), None, false, &|_| 0, u24()).title, "The dashcam is off");
        assert_eq!(model(Some(&off), None, false, &|_| 0, u24()).action, "Use this drive");
        // No labelled drive: no button, the plain help (which now says to tap Use this drive).
        let bare = View { candidate: None, ..none };
        let m = model(Some(&bare), None, false, &|_| 0, u24());
        assert_eq!((m.title.as_str(), m.action.as_str()), ("Storage needed", ""));
        // The paired drive in use: Forget.
        let m = model(Some(&view(State::Recording)), None, false, &|_| 0, u24());
        assert_eq!(m.action, "Forget drive");
        assert_eq!(drive_action(&view(State::Recording)).unwrap().1, crate::dashcam::DashCmd::Forget);
    }

    /// M10, M14, M7: a refused protection, the encoder's note (no sound) and clips not listed are all said.
    #[test]
    fn refusals_notes_and_unlisted_clips_are_said() {
        let failed = View { incident_failed: true, ..view(State::Recording) };
        let m = model(Some(&failed), None, false, &|_| 0, u24());
        assert_eq!((m.title.as_str(), m.tone), ("Recording · incident NOT saved", 2));
        let noisy = View { note: Some("The microphone chosen under Sound is not plugged in: recording without sound".into()), older: 340, ..view(State::Recording) };
        let m = model(Some(&noisy), None, false, &|_| 0, u24());
        assert!(m.body.ends_with("recording without sound."), "{}", m.body);
        assert!(m.space.ends_with("340 older clips are not listed."), "{}", m.space);
    }

    /// Clips newest first, in the unit's zone; the file names stay UTC; the one being written says so.
    #[test]
    fn clips_are_listed_newest_first_in_local_time() {
        let mut v = view(State::Recording);
        v.current = Some("20261203-100600".into());
        let m = model(Some(&v), Some("20261203-100500"), false, &|_| 19_800, u24()); // India: +5:30
        assert_eq!(m.stems, ["20261203-100600", "20261203-100500"]);
        assert_eq!(m.rows[0].name, "Thu 3 Dec · 15:36");
        assert_eq!(m.rows[1].name, "Thu 3 Dec · 15:35");
        assert_eq!((m.rows[0].len.as_str(), m.rows[0].current), ("recording now", true));
        assert_eq!(m.rows[1].len, "about 1:00", "45 MB at 6 Mbit/s fills the minute");
        assert!(m.rows[1].protected && m.rows[1].selected && !m.rows[0].selected);
        assert!(m.has_sel && m.sel_protected);
        let twelve = Units { h24: false, ..u24() };
        assert_eq!(model(Some(&v), None, false, &|_| 19_800, twelve).rows[1].name, "Thu 3 Dec · 3:35 PM");
        assert!(!model(Some(&v), Some("gone"), false, &|_| 0, u24()).has_sel, "a deleted clip is not selected");
    }

    /// Delete asks first, naming the clip; a protected one says so.
    #[test]
    fn delete_asks_and_says_what_it_deletes() {
        let v = view(State::Idle);
        assert_eq!(model(Some(&v), Some("20261203-100600"), false, &|_| 0, u24()).panel, None);
        assert_eq!(model(Some(&v), None, true, &|_| 0, u24()).panel, None, "nothing chosen: nothing to ask");
        let (t, n) = model(Some(&v), Some("20261203-100600"), true, &|_| 0, u24()).panel.unwrap();
        assert_eq!((t.as_str(), n.as_str()), ("Delete the clip from Thu 3 Dec · 10:06?", "Deleting cannot be undone."));
        assert!(model(Some(&v), Some("20261203-100500"), true, &|_| 0, u24()).panel.unwrap().1.contains("protected"));
    }
}
