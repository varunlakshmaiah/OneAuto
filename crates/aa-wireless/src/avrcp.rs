// SPDX-License-Identifier: GPL-3.0-or-later
//! AVRCP through BlueZ's objects (RB16): no AVRCP parsing in OneAuto. As controller, the phone's `MediaPlayer1`: play,
//! pause, stop, next, previous, and seek as fast-forward or rewind held for a moment; its track, status and position
//! for Now Playing. As target, absolute volume (AVRCP 1.4, `MediaTransport1.Volume`, 0–127) both ways: the phone's
//! volume keys move OneAuto's volume, and OneAuto's volume is written back so the phone's slider follows (the maintainer's
//! request: with Android Auto the head unit owns the volume; with Bluetooth music the two stay in step).
//!
//! The phone is untrusted: strings are cut to `TEXT_MAX`, numbers are taken as they come (a duration is shown only).

use std::collections::HashMap;
use std::time::{Duration, Instant};

use zbus::blocking::Connection;
use zbus::zvariant::{OwnedValue, Value};

const PLAYER: &str = "org.bluez.MediaPlayer1";
const BLUEZ: &str = "org.bluez";
const PROPS: &str = "org.freedesktop.DBus.Properties";
/// A title, artist, album or player name is cut to this many characters.
const TEXT_MAX: usize = 120;
/// A seek holds fast-forward or rewind this long, then plays.
const SEEK_HOLD: Duration = Duration::from_secs(1);
/// The phone's player is looked for again this often while there is none.
const FIND_EVERY: Duration = Duration::from_secs(1);

/// A transport command for the phone's player.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MusicCmd {
    Play,
    Pause,
    Stop,
    Next,
    Previous,
    /// Forward (positive) or back: AVRCP has no position to set, so fast-forward or rewind, held `SEEK_HOLD`.
    SeekBy(i64),
}

/// The phone's track as AVRCP gives it (`Track`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Track {
    pub title: String,
    pub artist: String,
    pub album: String,
    /// 0 while unknown.
    pub duration_ms: u64,
}

/// The controller's view of one phone, followed by the wireless thread.
#[derive(Clone, Default)]
pub(crate) struct Avrcp {
    /// The device (BlueZ path) followed, and its player's path once found.
    device: String,
    player: Option<String>,
    looked: Option<Instant>,
    /// The phone's name (its alias).
    pub name: String,
    pub status: String,
    pub track: Track,
    /// The player's name ("Spotify"), if it says.
    pub app: String,
    /// The position BlueZ last gave, and when it was read: a playing track runs on from it.
    position: (u64, Option<Instant>),
    /// The transport's absolute volume (0–127) last seen; how many times the phone changed it; what OneAuto last
    /// wrote (its echo isn't the phone's change).
    pub volume: Option<u16>,
    pub volume_seq: u64,
    wrote: Option<u16>,
    /// What the UI asked, for the wireless thread's next tick.
    pub want: Vec<MusicCmd>,
    pub want_volume: Option<u16>,
    /// A seek's fast-forward or rewind ends then, with Play.
    seek_until: Option<Instant>,
}

fn text(v: Option<&OwnedValue>) -> String {
    let s = v.and_then(|v| String::try_from(v.try_clone().ok()?).ok()).unwrap_or_default();
    s.chars().filter(|c| !c.is_control()).take(TEXT_MAX).collect()
}

fn number(v: Option<&OwnedValue>) -> u64 {
    v.and_then(|v| u32::try_from(v).ok()).map_or(0, u64::from)
}

/// Percent (0–100) from AVRCP's 0–127, and back.
pub fn percent(v: u16) -> u8 {
    ((u32::from(v.min(127)) * 100 + 63) / 127) as u8
}

pub fn absolute(pct: u8) -> u16 {
    ((u32::from(pct.min(100)) * 127 + 50) / 100) as u16
}

impl Avrcp {
    /// The track's position now: BlueZ's last, run on while playing, within the duration.
    pub fn position_ms(&self, now: Instant) -> u64 {
        let (at, read) = self.position;
        let run = if self.status == "playing" { read.map_or(0, |r| now.saturating_duration_since(r).as_millis() as u64) } else { 0 };
        let p = at + run;
        if self.track.duration_ms > 0 { p.min(self.track.duration_ms) } else { p }
    }

    /// Follows `device` from now (a new stream's phone): what was known of another goes. True if it is new.
    pub fn follow(&mut self, device: &str) -> bool {
        if self.device == device {
            return false;
        }
        *self = Avrcp { device: device.to_string(), want: std::mem::take(&mut self.want), ..Avrcp::default() };
        true
    }

    pub fn device(&self) -> &str {
        &self.device
    }

    /// The transport's volume as just read: a change that isn't OneAuto's own echo is the phone's.
    pub fn volume_read(&mut self, v: u16) {
        let v = v.min(127);
        if self.volume == Some(v) {
            return;
        }
        if self.wrote.take() != Some(v) && self.volume.is_some() {
            self.volume_seq += 1;
        }
        self.volume = Some(v);
    }

    /// The wireless thread's tick: the player found and read, the UI's commands and volume carried out.
    pub fn tick(&mut self, conn: &Connection, transport: Option<&str>, now: Instant) {
        if self.device.is_empty() {
            return;
        }
        if let (Some(v), Some(t)) = (self.want_volume.take(), transport) {
            let set = conn.call_method(Some(BLUEZ), t, Some(PROPS), "Set", &("org.bluez.MediaTransport1", "Volume", Value::from(v)));
            match set {
                Ok(_) => (self.wrote, self.volume) = (Some(v), Some(v)),
                Err(e) => log::info!("music: absolute volume {v}: {e}"),
            }
        }
        if self.player.is_none() && self.looked.is_none_or(|t| now.saturating_duration_since(t) >= FIND_EVERY) {
            self.looked = Some(now);
            self.player = find_player(conn, &self.device);
        }
        let Some(player) = self.player.clone() else {
            self.want.clear(); // no player: nothing to send them to
            return;
        };
        if self.seek_until.is_some_and(|t| now >= t) {
            self.seek_until = None;
            self.send(conn, &player, "Play");
        }
        for c in std::mem::take(&mut self.want) {
            let method = match c {
                MusicCmd::Play => "Play",
                MusicCmd::Pause => "Pause",
                MusicCmd::Stop => "Stop",
                MusicCmd::Next => "Next",
                MusicCmd::Previous => "Previous",
                MusicCmd::SeekBy(ms) => {
                    self.seek_until = Some(now + SEEK_HOLD);
                    if ms >= 0 { "FastForward" } else { "Rewind" }
                }
            };
            self.send(conn, &player, method);
        }
        match conn.call_method(Some(BLUEZ), player.as_str(), Some(PROPS), "GetAll", &(PLAYER,)).and_then(|r| r.body().deserialize::<HashMap<String, OwnedValue>>()) {
            Ok(p) => self.read(&p, now),
            Err(e) => {
                log::info!("music: the phone's player {player}: {e}");
                self.player = None;
            }
        }
    }

    fn send(&self, conn: &Connection, player: &str, method: &str) {
        if let Err(e) = conn.call_method(Some(BLUEZ), player, Some(PLAYER), method, &()) {
            log::info!("music: {method} on the phone: {e}");
        }
    }

    /// `MediaPlayer1`'s properties: status, position, name and track.
    pub fn read(&mut self, p: &HashMap<String, OwnedValue>, now: Instant) {
        let status = text(p.get("Status"));
        let position = number(p.get("Position"));
        if status != self.status || self.position.0 != position {
            self.position = (position, Some(now));
        }
        self.status = status;
        self.app = text(p.get("Name"));
        let Some(track) = p.get("Track").and_then(|v| HashMap::<String, OwnedValue>::try_from(v.try_clone().ok()?).ok()) else { return };
        self.track = Track { title: text(track.get("Title")), artist: text(track.get("Artist")), album: text(track.get("Album")), duration_ms: number(track.get("Duration")) };
    }
}

/// The device's player: the first object under it with `MediaPlayer1` (BlueZ names them `player0`, ...).
fn find_player(conn: &Connection, device: &str) -> Option<String> {
    let om = zbus::blocking::fdo::ObjectManagerProxy::new(conn, BLUEZ, "/").ok()?;
    let objects = om.get_managed_objects().ok()?;
    let under = format!("{device}/");
    let mut found: Vec<String> =
        objects.iter().filter(|(p, ifaces)| p.as_str().starts_with(&under) && ifaces.keys().any(|i| i.as_str() == PLAYER)).map(|(p, _)| p.to_string()).collect();
    found.sort();
    found.into_iter().next()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_maps_both_ways() {
        assert_eq!((percent(0), percent(127), percent(64), percent(500)), (0, 100, 50, 100));
        assert_eq!((absolute(0), absolute(100), absolute(50), absolute(200)), (0, 127, 64, 127));
        // 128 steps on the phone, 101 here: a round trip lands within one step.
        for v in 0..=127 {
            assert!(absolute(percent(v)).abs_diff(v) <= 1, "{v}");
        }
        for p in 0..=100 {
            assert_eq!(percent(absolute(p)), p, "{p}");
        }
    }

    #[test]
    fn the_phones_change_counts_and_our_echo_doesnt() {
        let mut a = Avrcp::default();
        a.volume_read(64);
        assert_eq!(a.volume_seq, 0, "the first reading is where it is, not a change");
        a.volume_read(80);
        assert_eq!((a.volume, a.volume_seq), (Some(80), 1));
        a.wrote = Some(100);
        a.volume_read(100);
        assert_eq!(a.volume_seq, 1, "OneAuto's own write");
        a.volume_read(100);
        a.volume_read(90);
        assert_eq!(a.volume_seq, 2);
    }

    #[test]
    fn the_position_runs_on_while_playing() {
        let t0 = Instant::now();
        let mut a = Avrcp { track: Track { duration_ms: 10_000, ..Track::default() }, ..Avrcp::default() };
        let p: HashMap<String, OwnedValue> = HashMap::from([
            ("Status".to_string(), OwnedValue::try_from(Value::from("playing")).unwrap()),
            ("Position".to_string(), OwnedValue::try_from(Value::from(9_000u32)).unwrap()),
        ]);
        a.read(&p, t0);
        assert_eq!(a.position_ms(t0 + Duration::from_millis(500)), 9_500);
        assert_eq!(a.position_ms(t0 + Duration::from_secs(5)), 10_000, "never past the end");
        a.status = "paused".into();
        assert_eq!(a.position_ms(t0 + Duration::from_secs(5)), 9_000);
    }

    #[test]
    fn untrusted_text_is_cut_and_cleaned() {
        let long: String = "x\u{7}".repeat(300);
        let v = OwnedValue::try_from(Value::from(long.as_str())).unwrap();
        assert_eq!(text(Some(&v)), "x".repeat(TEXT_MAX));
        assert_eq!(number(Some(&OwnedValue::try_from(Value::from("no")).unwrap())), 0);
    }
}
