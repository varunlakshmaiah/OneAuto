// SPDX-License-Identifier: GPL-3.0-or-later
//! f-radio: the Radio page (Media › Radio): its controls in the knob's order, its list (the presets, or the stations
//! the last scan of this band found), what a tap does, and what RadioData shows. The radio itself is
//! crate::radio's; this is only the page.

use slint::{ComponentHandle, Model, ModelRc, VecModel};

use super::app::{self, ButtonId, MediaRow};
use super::UiAction;
use crate::radio::{RadioCmd, RadioSettings, RadioView, Station, freq_text};
use oneauto_radio::arbiter::Mode;
use oneauto_radio::bands::Plan;

/// The page's own state and what it shows of the radio.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Page {
    /// The list shows the stations a scan found, not the presets.
    pub stations: bool,
    /// Editing the presets, and the one selected.
    pub edit: bool,
    pub sel: Option<usize>,
    pub view: RadioView,
    pub settings: RadioSettings,
    /// The radio is the source (tuned here), and wanted heard.
    pub source: Option<Mode>,
    pub playing: bool,
    /// Radio › Tools: the spectrum's centre.
    pub centre: u32,
    /// Apps › Emergency: the group open (`MEMORIES`: the memories), and the group whose licence question is up.
    pub group: Option<usize>,
    pub ask: Option<usize>,
}

/// The RDS programme types (the European table, which India's stations use).
const PTY: [&str; 32] = [
    "", "News", "Current affairs", "Information", "Sport", "Education", "Drama", "Culture", "Science", "Varied", "Pop music", "Rock music", "Easy listening", "Light classical",
    "Serious classical", "Other music", "Weather", "Finance", "Children's programmes", "Social affairs", "Religion", "Phone-in", "Travel", "Leisure", "Jazz music", "Country music",
    "National music", "Oldies music", "Folk music", "Documentary", "Alarm test", "Alarm",
];

impl Page {
    /// The station tuned, or the last one.
    pub fn tuned(&self) -> Mode {
        self.source.filter(|m| !crate::radio::is_hobby(*m)).unwrap_or(self.settings.last)
    }

    fn band(&self) -> Plan {
        Plan::of(self.tuned())
    }

    /// The list's entries: the presets, or the band's stations (a scan's as it finds them).
    fn list(&self) -> Vec<Station> {
        if !self.stations {
            return self.settings.presets.clone();
        }
        let band = self.band();
        if self.view.scanning && !self.view.seeking {
            return self.view.found.iter().map(|f| Station { mode: band.mode(f.0), name: String::new() }).collect();
        }
        // Those heard where the car is now (stations by place) first.
        let mut list: Vec<Station> = self.settings.stations.iter().filter(|s| Plan::of(s.mode) == band).cloned().collect();
        list.sort_by_key(|s| !self.here(s.mode));
        list
    }

    /// A scan found it where the car is now.
    fn here(&self, m: Mode) -> bool {
        m.hz().is_some_and(|hz| self.view.here.contains(&hz))
    }

    pub fn rows(&self) -> Vec<MediaRow> {
        let tuned = self.tuned();
        self.list()
            .into_iter()
            .enumerate()
            .map(|(i, s)| {
                let (f, unit) = freq_text(s.mode);
                let freq = format!("{f} {unit}");
                let (text, mut note) = if s.name.is_empty() { (freq, String::new()) } else { (s.name.clone(), freq) };
                if self.stations && self.here(s.mode) {
                    note = if note.is_empty() { "heard here".into() } else { format!("{note} · heard here") };
                }
                let current = if self.edit { self.sel == Some(i) } else { s.mode == tuned };
                MediaRow { text: text.into(), note: note.into(), current, ..Default::default() }
            })
            .collect()
    }

    /// The page's controls, top to bottom and left to right; the list's rows follow them.
    pub fn controls(&self) -> Vec<ButtonId> {
        let head = [ButtonId::Back, ButtonId::RadioBand, ButtonId::RadioScan, ButtonId::RadioRewind, ButtonId::RadioLive, ButtonId::RadioRecord];
        let foot = [ButtonId::RadioSeekDown, ButtonId::RadioPlay, ButtonId::RadioSeekUp, ButtonId::RadioSave];
        let side: &[ButtonId] = if self.edit {
            &[ButtonId::RadioRename, ButtonId::RadioUp, ButtonId::RadioDown, ButtonId::RadioDelete, ButtonId::RadioDone]
        } else {
            &[ButtonId::RadioList, ButtonId::RadioEdit, ButtonId::RadioTools]
        };
        head.into_iter().chain(foot).chain(side.iter().copied()).collect()
    }

    /// A button of the page; `None` when it only changes the page (or the keyboard is the caller's: Rename).
    pub fn press(&mut self, b: ButtonId) -> Option<UiAction> {
        let cmd = match b {
            ButtonId::RadioBand => RadioCmd::Band,
            ButtonId::RadioScan => {
                self.stations = true;
                RadioCmd::Scan
            }
            ButtonId::RadioSeekDown | ButtonId::RadioSeekUp => RadioCmd::Seek(b == ButtonId::RadioSeekUp),
            ButtonId::RadioPlay => RadioCmd::Toggle,
            ButtonId::RadioRewind => RadioCmd::Rewind,
            ButtonId::RadioLive => RadioCmd::Live,
            ButtonId::RadioRecord => RadioCmd::Record,
            ButtonId::RadioSave => RadioCmd::Save,
            ButtonId::RadioList => {
                (self.stations, self.edit, self.sel) = (!self.stations, false, None);
                return None;
            }
            ButtonId::RadioEdit => {
                (self.stations, self.edit, self.sel) = (false, true, None);
                return None;
            }
            ButtonId::RadioDone => {
                (self.edit, self.sel) = (false, None);
                return None;
            }
            ButtonId::RadioTools => {
                self.centre = self.tuned().hz().unwrap_or(98_000_000);
                return Some(UiAction::OpenRadioTools(self.centre));
            }
            // Radio › Tools.
            ButtonId::SpecDown | ButtonId::SpecUp => {
                let c = if b == ButtonId::SpecUp { self.centre.saturating_add(1_000_000) } else { self.centre.saturating_sub(1_000_000) };
                self.centre = c.clamp(1_000_000, 1_766_000_000);
                RadioCmd::View(Some(self.centre))
            }
            ButtonId::SpecTune => RadioCmd::Tune(self.strongest()?),
            ButtonId::RadioCal => RadioCmd::Calibrate,
            ButtonId::RadioCalSave => RadioCmd::SaveCal,
            ButtonId::RadioUp | ButtonId::RadioDown => {
                let i = self.sel?;
                let up = b == ButtonId::RadioUp;
                let j = if up { i.checked_sub(1)? } else { i + 1 };
                if j >= self.settings.presets.len() {
                    return None;
                }
                self.sel = Some(j);
                RadioCmd::Move(i, up)
            }
            ButtonId::RadioDelete => {
                let i = self.sel.take()?;
                RadioCmd::Delete(i)
            }
            _ => return None,
        };
        Some(UiAction::Radio(cmd))
    }

    /// A tap on row `i`: a preset or a station is tuned; while editing, a preset is selected.
    pub fn tap(&mut self, i: usize) -> Option<UiAction> {
        if self.edit {
            self.sel = (i < self.settings.presets.len()).then_some(i);
            return None;
        }
        Some(UiAction::Radio(RadioCmd::Tune(self.list().get(i)?.mode)))
    }

    /// Radio › Tools' controls.
    pub fn tools_controls(&self) -> Vec<ButtonId> {
        vec![ButtonId::Back, ButtonId::SpecDown, ButtonId::SpecUp, ButtonId::SpecTune, ButtonId::RadioCal, ButtonId::RadioCalSave, ButtonId::RadioHobby]
    }

    /// The strongest signal in the latest spectrum row, on its band's raster (FM or AM), if it is in one.
    pub fn strongest(&self) -> Option<Mode> {
        let row = self.view.spectrum.first()?;
        let i = (0..row.len()).max_by_key(|&i| row[i])?;
        let span = f64::from(oneauto_radio::arbiter::SPECTRUM_RATE);
        let hz = (f64::from(self.view.spec_hz) + (i as f64 + 0.5 - row.len() as f64 / 2.0) * span / row.len() as f64) as u32;
        let plan = oneauto_radio::bands::PLANS.into_iter().find(|p| (p.first..=p.last).contains(&hz))?;
        Some(plan.mode(plan.snap(hz)))
    }

    /// The selected preset's name, for the keyboard.
    pub fn sel_name(&self) -> Option<(usize, String)> {
        let i = self.sel?;
        Some((i, self.settings.presets.get(i)?.name.clone()))
    }

    /// What the bottom bar and Home's card show while the radio is the source: the station, its text, the band line.
    pub fn now(&self) -> (String, String, String) {
        // A hobby mode (the Hobby page's): its name and frequency, and what it heard.
        if let Some(m) = self.source.filter(|m| crate::radio::is_hobby(*m)) {
            let (f, unit) = freq_text(m);
            let (name, text) = match m {
                Mode::Aprs { .. } => ("APRS", format!("{} stations heard", self.view.aprs.len())),
                Mode::Sonde { .. } => ("Radiosondes", format!("{} heard", self.view.sondes.len())),
                _ => ("DRM", self.view.drm.as_ref().map_or(String::new(), |d| d.label.clone())),
            };
            return (name.to_string(), text, format!("{name} {f} {unit}"));
        }
        let m = self.tuned();
        let (f, unit) = freq_text(m);
        let here = self.view.hz == m.hz().unwrap_or(0);
        let preset = self.settings.presets.iter().find(|p| p.mode == m).map(|p| p.name.clone()).filter(|n| !n.is_empty());
        let name = preset.or_else(|| (here && !self.view.ps.is_empty()).then(|| self.view.ps.clone())).unwrap_or_else(|| format!("{f} {unit}"));
        let text = if here { self.view.rt.clone() } else { String::new() };
        // The general receiver's channels (Emergency) are no broadcast band and never stereo.
        let (band, stereo) = match m {
            Mode::General { demod, .. } => (demod.name().to_uppercase(), false),
            _ => (self.band().name.to_string(), here && self.view.stereo > 50),
        };
        (name, text, format!("{band} {f} {unit}{}", if stereo { " · stereo" } else { "" }))
    }
}


// --- Apps › Emergency: the general-coverage receiver over the channel groups (§12) ---

/// "My channels": the general receiver's memories, after the groups.
pub const MEMORIES: usize = oneauto_radio::emergency::GROUPS.len();

impl Page {
    /// The general-coverage channel tuned, if the radio is on one.
    fn channel(&self) -> Option<Mode> {
        self.source.filter(|m| matches!(m, Mode::General { .. }))
    }

    /// The open group's channels (a group the maintainer switched on, or the memories), with their names.
    fn channels(&self) -> Vec<(String, Mode)> {
        match self.group {
            Some(MEMORIES) => self.settings.memories.iter().map(|m| (m.name.clone(), m.mode)).collect(),
            Some(g) => oneauto_radio::emergency::GROUPS.get(g).filter(|g| self.on(g.id)).map_or_else(Vec::new, |g| g.channels.iter().map(|c| (c.name.to_string(), c.mode)).collect()),
            None => Vec::new(),
        }
    }

    fn on(&self, id: &str) -> bool {
        self.settings.licensed.iter().any(|x| x == id)
    }

    pub fn emergency_controls(&self) -> Vec<ButtonId> {
        if self.ask.is_some() {
            return vec![ButtonId::EmerAgree, ButtonId::EmerCancel];
        }
        vec![ButtonId::Back, ButtonId::EmerScan, ButtonId::EmerSquelch, ButtonId::RadioRecord, ButtonId::EmerPrev, ButtonId::RadioPlay, ButtonId::EmerNext, ButtonId::EmerSave]
    }

    pub fn emergency_rows(&self) -> Vec<MediaRow> {
        let row = |text: String, note: String, current: bool| MediaRow { text: text.into(), note: note.into(), current, ..Default::default() };
        if self.ask.is_some() {
            return Vec::new();
        }
        let Some(g) = self.group else {
            let mut rows: Vec<MediaRow> = oneauto_radio::emergency::GROUPS
                .iter()
                .map(|g| row(g.name.into(), if self.on(g.id) { format!("{} channels", g.channels.len()) } else { "Off: tap to switch on".into() }, false))
                .collect();
            rows.push(row("My channels".into(), format!("{} saved", self.settings.memories.len()), false));
            return rows;
        };
        let tuned = self.channel();
        let mut rows = vec![row("All groups".into(), String::new(), false)];
        rows.extend(self.channels().into_iter().map(|(name, m)| {
            let (f, unit) = freq_text(m);
            let demod = if let Mode::General { demod, .. } = m { demod.name().to_uppercase() } else { "AM".into() };
            row(if name.is_empty() { format!("{f} {unit}") } else { name }, format!("{f} {unit} {demod}"), Some(m) == tuned)
        }));
        if g < MEMORIES {
            rows.push(row("Switch this group off".into(), String::new(), false));
        }
        rows
    }

    /// A tap on the Emergency page's row `i`.
    pub fn emergency_tap(&mut self, i: usize) -> Option<UiAction> {
        let groups = &oneauto_radio::emergency::GROUPS;
        let Some(g) = self.group else {
            match groups.get(i) {
                Some(gr) if !self.on(gr.id) => self.ask = Some(i),
                Some(_) => self.group = Some(i),
                None if i == MEMORIES => self.group = Some(MEMORIES),
                None => {}
            }
            return None;
        };
        let ch = self.channels();
        match i {
            0 => {
                self.group = None;
                None
            }
            i if i <= ch.len() => Some(UiAction::Radio(RadioCmd::Tune(ch[i - 1].1))),
            _ if g < MEMORIES => {
                self.group = None;
                Some(UiAction::Radio(RadioCmd::Licence(groups[g].id.into(), false)))
            }
            _ => None,
        }
    }

    /// An Emergency page button.
    pub fn emergency_press(&mut self, b: ButtonId) -> Option<UiAction> {
        let ch: Vec<Mode> = self.channels().into_iter().map(|c| c.1).collect();
        let here = self.channel().and_then(|m| ch.iter().position(|c| *c == m));
        let cmd = match b {
            ButtonId::EmerAgree => {
                let g = self.ask.take()?;
                self.group = Some(g);
                RadioCmd::Licence(oneauto_radio::emergency::GROUPS.get(g)?.id.into(), true)
            }
            ButtonId::EmerCancel => {
                self.ask = None;
                return None;
            }
            ButtonId::EmerScan if self.view.chan_scan => RadioCmd::ChanScan(None),
            ButtonId::EmerScan => RadioCmd::ChanScan(Some(ch)),
            ButtonId::EmerSquelch => RadioCmd::Squelch,
            ButtonId::EmerPrev | ButtonId::EmerNext if !ch.is_empty() => {
                let n = ch.len();
                let i = match (here, b == ButtonId::EmerNext) {
                    (Some(i), true) => (i + 1) % n,
                    (Some(i), false) => (i + n - 1) % n,
                    (None, _) => 0,
                };
                RadioCmd::Tune(ch[i])
            }
            ButtonId::EmerSave => {
                let name = self.channels().into_iter().find(|c| Some(c.1) == self.channel()).map_or_else(|| freq_text(self.channel().unwrap_or(Mode::Off)).0, |c| c.0);
                RadioCmd::Memorize(name)
            }
            _ => return self.press(b),
        };
        Some(UiAction::Radio(cmd))
    }
}

/// EmergencyData from the page.
pub fn sync_emergency(app: &app::App, p: &Page) {
    let d = app.global::<app::EmergencyData>();
    let v = &p.view;
    let tuned = p.channel();
    let name = tuned.and_then(|m| {
        let all = oneauto_radio::emergency::GROUPS.iter().flat_map(|g| g.channels.iter().map(|c| (c.name.to_string(), c.mode)));
        all.chain(p.settings.memories.iter().map(|m| (m.name.clone(), m.mode))).find(|c| c.1 == m).map(|c| c.0)
    });
    d.set_channel(name.unwrap_or_else(|| if tuned.is_some() { "Tuned by hand".into() } else { "No channel tuned".into() }).into());
    d.set_freq(tuned.map_or(String::new(), |m| {
        let (f, unit) = freq_text(m);
        let demod = if let Mode::General { demod, .. } = m { demod.name().to_uppercase() } else { String::new() };
        format!("{f} {unit} {demod}")
    }).into());
    let here = tuned.is_some_and(|m| m.hz() == Some(v.hz));
    d.set_signal(if here && v.level != 0.0 && v.snr >= 0.0 { format!("{:.0} dB over the noise", v.snr) } else { String::new() }.into());
    d.set_open(here && v.open);
    d.set_squelch(if p.settings.squelch == 0 { "Sq open".to_string() } else { format!("Sq {}", p.settings.squelch) }.into());
    d.set_scanning(v.chan_scan);
    d.set_playing(p.playing && tuned.is_some() && !v.held);
    d.set_recording(v.recording.map_or(String::new(), |s| format!("{}:{:02}", s / 60, s % 60)).into());
    d.set_position(match v.position {
        Some((lat, lon)) => format!("Position {:.4}° {}, {:.4}° {}", lat.abs(), if lat < 0.0 { "S" } else { "N" }, lon.abs(), if lon < 0.0 { "W" } else { "E" }),
        None => "No position: no GNSS fix".into(),
    }.into());
    d.set_note(if !v.recorded.is_empty() { format!("Saved: {}", v.recorded) } else if v.link.starts_with("No radio") { v.link.clone() } else { "Receive only: nothing here transmits".into() }.into());
    d.set_list_title(match p.group {
        None => "Groups".into(),
        Some(MEMORIES) => "My channels".into(),
        Some(g) => oneauto_radio::emergency::GROUPS.get(g).map_or("", |g| g.name).into(),
    });
    d.set_ask(p.ask.and_then(|g| oneauto_radio::emergency::GROUPS.get(g)).map_or(String::new(), oneauto_radio::emergency::licence_text).into());
    let rows = p.emergency_rows();
    if !d.get_rows().iter().eq(rows.iter().cloned()) {
        d.set_rows(ModelRc::new(VecModel::from(rows)));
    }
}

/// RadioData from the page.
pub fn sync(app: &app::App, p: &Page) {
    let d = app.global::<app::RadioData>();
    let m = p.tuned();
    let (f, unit) = freq_text(m);
    let v = &p.view;
    let here = v.hz == m.hz().unwrap_or(0) && v.mode != "off";
    d.set_freq(f.into());
    d.set_unit(unit.into());
    d.set_band(p.band().name.into());
    d.set_name(if here { v.ps.as_str() } else { "" }.into());
    d.set_text(if here { v.rt.as_str() } else { "" }.into());
    d.set_pty(v.pty.filter(|_| here).map_or("", |n| PTY[usize::from(n) & 31]).into());
    let reading = here && v.level != 0.0;
    d.set_bars(if reading { ((v.snr - 4.0) / 6.0).clamp(0.0, 5.0) as i32 } else { -1 });
    d.set_signal(if reading { format!("C/N {:.0} dB", v.snr) } else { String::new() }.into());
    d.set_stereo(here && v.stereo > 50);
    d.set_playing(p.playing && p.source.is_some() && !v.held);
    d.set_shift(match (v.held, v.behind_s) {
        (true, s) => format!("Paused · {s} s behind live"),
        (false, 0) => String::new(),
        (false, s) => format!("{s} s behind live"),
    }.into());
    d.set_recording(v.recording.map_or(String::new(), |s| format!("{}:{:02}", s / 60, s % 60)).into());
    let (note, warn) = if v.scanning {
        (if v.seeking { "Seeking…".to_string() } else { format!("Scanning {}… {} found", p.band().name, v.found.len()) }, false)
    } else if !v.note.is_empty() {
        (v.note.clone(), false)
    } else if v.state == "absent" || v.link.starts_with("No radio") {
        (if v.state == "absent" { v.state_text.clone() } else { v.link.clone() }, true)
    } else if p.source.is_none() {
        ("Press play to listen".to_string(), false)
    } else {
        (String::new(), false)
    };
    d.set_note(note.into());
    d.set_warn(warn);
    d.set_list_title(if p.stations { "Stations" } else { "Presets" }.into());
    d.set_empty(
        if p.stations { "No stations yet: Scan finds them" } else if p.edit { "No presets to edit" } else { "No presets yet: + saves the station" }.into(),
    );
    d.set_edit(p.edit);
    d.set_selected(p.sel.is_some());
    let rows = p.rows();
    if !d.get_rows().iter().eq(rows.iter().cloned()) {
        d.set_rows(ModelRc::new(VecModel::from(rows)));
    }
}


// --- Radio › Tools: the spectrum, its waterfall, the calibration ---

/// The picture's size: the bins across; the trace's and the waterfall's heights.
pub const PIC_W: u32 = oneauto_radio::proto::BINS as u32;
const TRACE_H: u32 = 64;
const FALL_H: u32 = 48;
/// The trace's range, dBFS per bin.
const DB_LO: f32 = -100.0;
const DB_HI: f32 = -20.0;

/// A level, 0 to 1, as the waterfall's colour: dark blue, cyan, yellow, red.
fn heat(t: f32) -> slint::Rgb8Pixel {
    let t = t.clamp(0.0, 1.0);
    let stops = [(0.0, [0u8, 0, 40]), (0.33, [0, 140, 200]), (0.66, [250, 200, 0]), (1.0, [255, 40, 40])];
    let i = stops.iter().position(|s| s.0 >= t).unwrap_or(3).max(1);
    let ((a, ca), (b, cb)) = (stops[i - 1], stops[i]);
    let f = (t - a) / (b - a);
    let mix = |k: usize| (f32::from(ca[k]) + (f32::from(cb[k]) - f32::from(ca[k])) * f) as u8;
    slint::Rgb8Pixel { r: mix(0), g: mix(1), b: mix(2) }
}

/// The spectrum's latest row as a trace over its waterfall (newest at the top), one pixel a bin.
pub fn picture(rows: &[Vec<u8>]) -> slint::Image {
    let mut buf = slint::SharedPixelBuffer::<slint::Rgb8Pixel>::new(PIC_W, TRACE_H + FALL_H);
    let level = |b: u8| (oneauto_radio::proto::byte_db(b) - DB_LO) / (DB_HI - DB_LO);
    let px = buf.make_mut_slice();
    for p in px.iter_mut() {
        *p = slint::Rgb8Pixel { r: 8, g: 10, b: 14 };
    }
    if let Some(top) = rows.first() {
        for (x, &b) in top.iter().enumerate().take(PIC_W as usize) {
            let h = (level(b).clamp(0.0, 1.0) * TRACE_H as f32) as u32;
            for y in TRACE_H - h..TRACE_H {
                px[(y * PIC_W) as usize + x] = slint::Rgb8Pixel { r: 0, g: 200, b: 230 };
            }
        }
    }
    for (r, row) in rows.iter().take(FALL_H as usize).enumerate() {
        for (x, &b) in row.iter().enumerate().take(PIC_W as usize) {
            px[((TRACE_H + r as u32) * PIC_W) as usize + x] = heat(level(b));
        }
    }
    slint::Image::from_rgb8(buf)
}

/// ToolsData from the page.
pub fn sync_tools(app: &app::App, p: &Page) {
    let d = app.global::<app::ToolsData>();
    let v = &p.view;
    d.set_picture(picture(&v.spectrum));
    d.set_centre(if v.spec_hz == 0 { "Waiting for the spectrum".to_string() } else { format!("{:.1} MHz, 2.4 MHz wide", f64::from(v.spec_hz) / 1e6) }.into());
    let note = if v.calibrating {
        "Calibrating: about a minute; the radio is busy meanwhile".to_string()
    } else if v.link.starts_with("No radio") {
        v.link.clone()
    } else {
        String::new()
    };
    d.set_note(note.into());
    d.set_calibrating(v.calibrating);
    d.set_can_save(!v.calibrating && v.cal.iter().any(|c| c.2 >= 900.0));
    let rows = tools_rows(v);
    if !d.get_rows().iter().eq(rows.iter().cloned()) {
        d.set_rows(ModelRc::new(VecModel::from(rows)));
    }
}

/// The calibration's results, then the noise floor by band (the radio's health).
pub fn tools_rows(v: &RadioView) -> Vec<MediaRow> {
    let info = |text: String, note: String| MediaRow { text: text.into(), note: note.into(), info: true, ..Default::default() };
    let mut rows = Vec::new();
    for (what, value, score) in &v.cal {
        rows.push(match (what.as_str(), *score >= 900.0) {
            ("fm", _) if *value < 0.0 => info("No FM station to calibrate on".into(), String::new()),
            ("fm", true) => info(format!("FM gain: {value:.1} dB, the best"), "Save keeps it".into()),
            ("fm", false) => info(format!("FM at {value:.1} dB"), format!("C/N {score:.0} dB")),
            ("ppm", _) => info(format!("Frequency correction: {value:+.0} ppm"), "Save keeps it".into()),
            _ => continue,
        });
    }
    for (mhz, db) in &v.noise {
        rows.push(info(format!("Noise at {mhz} MHz"), format!("{db:.0} dB")));
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page() -> Page {
        let mut p = Page::default();
        p.settings.presets = vec![Station { mode: Mode::Fm { hz: 91_100_000 }, name: "SURYA".into() }, Station { mode: Mode::Fm { hz: 98_300_000 }, name: String::new() }];
        p.settings.stations = vec![Station { mode: Mode::Fm { hz: 104_000_000 }, name: "CITY 104".into() }, Station { mode: Mode::Am { hz: 648_000 }, name: String::new() }];
        p.source = Some(Mode::Fm { hz: 98_300_000 });
        p
    }

    #[test]
    fn the_list_the_taps_and_the_editing() {
        let mut p = page();
        let rows = p.rows();
        assert_eq!((rows[0].text.as_str(), rows[0].note.as_str()), ("SURYA", "91.1 MHz"));
        assert_eq!((rows[1].text.as_str(), rows[1].current), ("98.3 MHz", true));
        assert_eq!(p.tap(0), Some(UiAction::Radio(RadioCmd::Tune(Mode::Fm { hz: 91_100_000 }))));
        assert_eq!(p.press(ButtonId::RadioList), None);
        assert_eq!(p.rows().len(), 1, "the FM stations only");
        assert_eq!(p.tap(0), Some(UiAction::Radio(RadioCmd::Tune(Mode::Fm { hz: 104_000_000 }))));
        p.press(ButtonId::RadioEdit);
        assert!(p.controls().contains(&ButtonId::RadioRename) && !p.stations);
        assert_eq!(p.tap(1), None);
        assert_eq!(p.press(ButtonId::RadioUp), Some(UiAction::Radio(RadioCmd::Move(1, true))));
        assert_eq!(p.sel, Some(0), "the selection follows");
        assert_eq!(p.press(ButtonId::RadioUp), None, "the first stays first");
        assert_eq!(p.press(ButtonId::RadioDelete), Some(UiAction::Radio(RadioCmd::Delete(0))));
        assert_eq!(p.press(ButtonId::RadioDone), None);
        assert!(!p.edit);
        assert_eq!(p.press(ButtonId::RadioSeekUp), Some(UiAction::Radio(RadioCmd::Seek(true))));
        assert_eq!(p.press(ButtonId::RadioRewind), Some(UiAction::Radio(RadioCmd::Rewind)));
        assert_eq!(p.press(ButtonId::RadioRecord), Some(UiAction::Radio(RadioCmd::Record)));
        // Stations by place: the one heard here first, and said so.
        p.settings.stations.insert(0, Station { mode: Mode::Fm { hz: 91_100_000 }, name: String::new() });
        p.view.here = vec![104_000_000];
        p.press(ButtonId::RadioList);
        let rows = p.rows();
        assert_eq!((rows[0].text.as_str(), rows[0].note.as_str()), ("CITY 104", "104.0 MHz · heard here"));
        p.press(ButtonId::RadioList);
        assert_eq!(p.now(), ("98.3 MHz".into(), String::new(), "FM 98.3 MHz".into()));
        // An Emergency channel, its squelch open: its demodulator, not MW, and no stereo.
        p.source = Some(Mode::General { hz: 156_800_000, demod: oneauto_radio::arbiter::Demod::Nfm });
        (p.view.hz, p.view.stereo) = (156_800_000, 100);
        assert_eq!(p.now().2, "NFM 156.800 MHz");
    }

    #[test]
    fn the_emergency_page_asks_first_then_lists_and_scans() {
        let mut p = page();
        let rows = p.emergency_rows();
        assert_eq!(rows.len(), oneauto_radio::emergency::GROUPS.len() + 1);
        assert_eq!(rows[1].note.as_str(), "Off: tap to switch on");
        // Marine VHF: the licence question first.
        assert_eq!(p.emergency_tap(1), None);
        assert_eq!(p.emergency_controls(), [ButtonId::EmerAgree, ButtonId::EmerCancel]);
        assert_eq!(p.emergency_press(ButtonId::EmerAgree), Some(UiAction::Radio(RadioCmd::Licence("marine".into(), true))));
        p.settings.licensed.push("marine".into());
        let rows = p.emergency_rows();
        assert_eq!((rows[1].text.as_str(), rows[1].note.as_str()), ("Ch 16 distress and calling", "156.800 MHz NFM"), "channel 16 first");
        let ch16 = Mode::General { hz: 156_800_000, demod: oneauto_radio::arbiter::Demod::Nfm };
        assert_eq!(p.emergency_tap(1), Some(UiAction::Radio(RadioCmd::Tune(ch16))));
        p.source = Some(ch16);
        assert_eq!(p.emergency_press(ButtonId::EmerNext), Some(UiAction::Radio(RadioCmd::Tune(Mode::General { hz: 156_300_000, demod: oneauto_radio::arbiter::Demod::Nfm }))));
        assert!(matches!(p.emergency_press(ButtonId::EmerScan), Some(UiAction::Radio(RadioCmd::ChanScan(Some(l)))) if l.len() == 6 && l[0] == ch16));
        assert_eq!(p.emergency_press(ButtonId::EmerSave), Some(UiAction::Radio(RadioCmd::Memorize("Ch 16 distress and calling".into()))));
        // Its last row switches the group off.
        let last = p.emergency_rows().len() - 1;
        assert_eq!(p.emergency_tap(last), Some(UiAction::Radio(RadioCmd::Licence("marine".into(), false))));
    }

    #[test]
    fn the_tools_page_moves_tunes_and_saves() {
        let mut p = page();
        assert_eq!(p.press(ButtonId::RadioTools), Some(UiAction::OpenRadioTools(98_300_000)));
        assert_eq!(p.press(ButtonId::SpecUp), Some(UiAction::Radio(RadioCmd::View(Some(99_300_000)))));
        // A row with its peak 300 kHz above the centre: 98.6 MHz from a 98.3 MHz centre (bin 64 + 16).
        let mut row = vec![20u8; 128];
        row[80] = 150;
        (p.view.spectrum, p.view.spec_hz) = (vec![row], 98_300_000);
        assert_eq!(p.strongest(), Some(Mode::Fm { hz: 98_600_000 }));
        assert_eq!(p.press(ButtonId::SpecTune), Some(UiAction::Radio(RadioCmd::Tune(Mode::Fm { hz: 98_600_000 }))));
        p.view.cal = vec![("fm".into(), 20.7, 31.0), ("fm".into(), 29.7, 999.0), ("ppm".into(), -2.0, 999.0)];
        p.view.noise = vec![(80, -74.5)];
        let rows = tools_rows(&p.view);
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[1].text.as_str(), "FM gain: 29.7 dB, the best");
        assert_eq!(rows[2].text.as_str(), "Frequency correction: -2 ppm");
        let pic = picture(&p.view.spectrum);
        assert_eq!((pic.size().width, pic.size().height), (128, 112));
    }

}
