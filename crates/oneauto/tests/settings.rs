// SPDX-License-Identifier: GPL-3.0-or-later
use oneauto::settings::{SettingChange, Settings, SettingsHub, load, save, tier_for};
use std::path::PathBuf;

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("oneauto-settings-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn defaults_match_spec() {
    let s = Settings::default();
    assert_eq!((s.dpi, s.volume, s.night), (160, 80, false));
    assert_eq!((s.video_tier.as_str(), s.display_mode.as_str()), ("auto", "auto"));
    assert!(s.audio_out == "auto" && s.mic.is_empty());
}

#[test]
fn round_trip() {
    let p = dir("rt").join("settings.toml");
    let s = Settings { display_mode: "1280x720".into(), video_tier: "720p".into(), dpi: 200, volume: 33, night: true, audio_out: "usb".into(), mic: "y".into(), ..Default::default() };
    save(&p, &s).unwrap();
    assert_eq!(load(&p), s);
}

#[test]
fn bad_settings_file_falls_back_to_defaults() {
    let d = dir("bad");
    let p = d.join("settings.toml");
    assert_eq!(load(&p), Settings::default()); // missing
    for body in ["", "dpi = 1", "dpi = \"x\"\nvolume = 7"] {
        std::fs::write(&p, body).unwrap();
        let s = load(&p);
        assert_eq!(s.dpi, if body == "dpi = 1" { 120 } else { 160 });
    }
    std::fs::write(&p, "dpi = \"x\"\nvolume = 7\nnight = 3\nwhat = 1").unwrap();
    let s = load(&p);
    assert_eq!((s.dpi, s.volume, s.night), (160, 7, false));
    std::fs::write(&p, "dpi = 200\nvolume = [").unwrap(); // truncated
    assert_eq!(load(&p), Settings::default());
    std::fs::write(&p, format!("mic = \"{}\"", "a".repeat(10 << 20))).unwrap();
    assert_eq!(load(&p), Settings::default());
    std::fs::write(&p, format!("mic = \"{}\"", "a".repeat(1000))).unwrap();
    assert_eq!(load(&p).mic, "");
    std::fs::write(&p, "video_tier = \"4k\"\ndisplay_mode = \"big\"").unwrap();
    assert_eq!(load(&p), Settings::default());
    // R97: audio_out is one of four words; a device name (as before R97) or an empty string is "auto".
    for bad in ["hw:CARD=x", "", "USB"] {
        std::fs::write(&p, format!("audio_out = \"{bad}\"")).unwrap();
        assert_eq!(load(&p).audio_out, "auto", "{bad:?}");
    }
    std::fs::write(&p, "audio_out = \"headphones\"").unwrap();
    assert_eq!(load(&p).audio_out, "headphones");
}

/// A settings path that is not a regular file gives the defaults at once: opening a FIFO would wait
/// for a writer for ever, and the display thread waits for the settings.
#[test]
fn non_regular_file_gives_defaults() {
    use rustix::fs::{CWD, FileType, Mode, mknodat};
    let d = dir("fifo");
    let fifo = d.join("settings.toml");
    mknodat(CWD, &fifo, FileType::Fifo, Mode::from_raw_mode(0o600), 0).unwrap();
    let subdir = d.join("dir.toml");
    std::fs::create_dir(&subdir).unwrap();
    for p in [fifo, subdir] {
        let (tx, rx) = std::sync::mpsc::channel();
        let q = p.clone();
        std::thread::spawn(move || drop(tx.send(load(&q))));
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(2)), Ok(Settings::default()), "{}", p.display());
    }
}

#[test]
fn out_of_range_is_clamped() {
    let p = dir("clamp").join("settings.toml");
    for (body, dpi, vol) in [("dpi = 500", 240, 80), ("dpi = 50", 120, 80), ("volume = 300", 160, 100), ("volume = -5", 160, 0)] {
        std::fs::write(&p, body).unwrap();
        let s = load(&p);
        assert_eq!((s.dpi, s.volume), (dpi, vol), "{body}");
    }
}

#[test]
fn save_is_atomic_and_survives_a_crash_between_write_and_rename() {
    let d = dir("atomic");
    let p = d.join("settings.toml");
    let old = Settings { volume: 10, ..Settings::default() };
    save(&p, &old).unwrap();
    // A crash after writing the temp file, before the rename: the target is still the old content.
    std::fs::write(d.join("settings.toml.tmp"), "volume = 99\ngarbage").unwrap();
    assert_eq!(load(&p), old);
    let new = Settings { volume: 20, ..Settings::default() };
    save(&p, &new).unwrap();
    assert_eq!(load(&p), new);
    assert!(!d.join("settings.toml.tmp").exists());
}

#[test]
fn bench_is_never_saved() {
    let d = dir("bench");
    let p = d.join("settings.toml");
    let hub = SettingsHub::new(Settings::default(), p.clone());
    hub.set_bench(true);
    assert!(hub.bench());
    hub.update(|s| s.volume = 5);
    assert!(!std::fs::read_to_string(&p).unwrap().contains("bench"));
    assert_eq!(load(&p).volume, 5);
    assert!(!SettingsHub::new(load(&p), p).bench());
}

#[test]
fn update_bumps_version_only_on_change() {
    let d = dir("ver");
    let hub = SettingsHub::new(Settings::default(), d.join("settings.toml"));
    assert_eq!(hub.version(), 0);
    hub.update(|s| s.volume = 80);
    assert_eq!(hub.version(), 0);
    let h2 = hub.clone();
    h2.update(|s| s.volume = 81);
    assert_eq!((hub.version(), hub.get().volume), (1, 81));
    // An unwritable path: the value stays, nothing panics.
    let bad = SettingsHub::new(Settings::default(), d.join("no/such/dir/settings.toml"));
    bad.update(|s| s.night = true);
    assert!(bad.get().night);
}

/// A volume key's step is in memory at once (the audio thread follows the version), and on disk
/// within about a second, in one write for all the steps of that second: a USB knob sends dozens of
/// steps a second, and each write is two fsyncs. Writes are counted as renames onto the file (inotify).
#[test]
fn volume_keys_coalesce_saves() {
    use rustix::fs::inotify::{self, CreateFlags, ReadFlags, WatchFlags};
    use std::time::{Duration, Instant};
    let d = dir("knob");
    let p = d.join("settings.toml");
    let hub = SettingsHub::new(Settings::default(), p.clone());
    let watch = inotify::init(CreateFlags::NONBLOCK).unwrap();
    // CREATE too, for the temp file each write makes: inotify merges an event identical to the one before it.
    inotify::add_watch(&watch, &d, WatchFlags::CREATE | WatchFlags::MOVED_TO).unwrap();
    let start = Instant::now();
    for _ in 0..20 {
        hub.apply_deferred(SettingChange::VolumeStep(-1));
    }
    assert_eq!((hub.get().volume, hub.version()), (60, 20), "in memory at once");
    while load(&p).volume != 60 {
        assert!(start.elapsed() < Duration::from_millis(1500), "not on disk within 1.5 s");
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(1200)); // a second write, if any, comes within a second
    let mut buf = [std::mem::MaybeUninit::uninit(); 4096];
    let mut events = inotify::Reader::new(&watch, &mut buf);
    let mut writes = 0;
    while let Ok(e) = events.next() {
        writes += usize::from(e.events().contains(ReadFlags::MOVED_TO) && e.file_name().is_some_and(|n| n.to_bytes() == b"settings.toml"));
    }
    assert!((1..=2).contains(&writes), "{writes} file writes for 20 steps");
    assert_eq!(load(&p).volume, 60);
}

#[test]
fn tier_for_examples() {
    let mut s = Settings::default();
    assert_eq!(tier_for(&s, (1024, 600)), (1280, 720));
    s.video_tier = "480p".into();
    assert_eq!(tier_for(&s, (1024, 600)), (800, 480));
    s.video_tier = "1080p".into();
    assert_eq!(tier_for(&s, (800, 480)), (1920, 1080));
}

/// The warnings `load` logs, captured for the R126 tests.
static LOGS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
struct Capture;
impl log::Log for Capture {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }
    fn log(&self, r: &log::Record) {
        LOGS.lock().unwrap().push(r.args().to_string());
    }
    fn flush(&self) {}
}

/// R126: wireless on, country IN (the maintainer's).
#[test]
fn wireless_defaults_on_country_in() {
    let s = Settings::default();
    assert!(s.wireless);
    assert_eq!(s.wifi_country, "IN");
}

/// R126: the country goes into hostapd.conf: two capitals or the default, with a log line.
#[test]
fn wifi_country_must_be_two_capitals() {
    let _ = log::set_logger(&Capture).map(|()| log::set_max_level(log::LevelFilter::Info));
    let p = dir("country").join("settings.toml");
    for bad in ["in", "IND", "I N", "X\n", "", "I1"] {
        LOGS.lock().unwrap().clear();
        std::fs::write(&p, format!("wifi_country = {:?}", bad)).unwrap();
        assert_eq!(load(&p).wifi_country, "IN", "{bad:?}");
        assert!(LOGS.lock().unwrap().iter().any(|l| l.contains("wifi_country")), "{bad:?} not logged");
    }
    std::fs::write(&p, "wifi_country = \"DE\"\nwireless = false").unwrap();
    let s = load(&p);
    assert_eq!((s.wifi_country.as_str(), s.wireless), ("DE", false));
    std::fs::write(&p, "wireless = 1").unwrap();
    assert!(load(&p).wireless, "wrong type: the default");
}

#[test]
fn settings_roundtrip_with_wireless_fields() {
    let p = dir("rt-wireless").join("settings.toml");
    let s = Settings { wireless: false, wifi_country: "US".into(), ..Default::default() };
    save(&p, &s).unwrap();
    assert_eq!(load(&p), s);
    assert!(oneauto::settings::check_strict(&p).is_ok());
}

/// Power and clock (docs/design/power-clock.md): a five-minute grace, power off at its end, India's zone, the software dim
/// at full by day and half by night.
#[test]
fn power_clock_defaults() {
    let s = Settings::default();
    assert_eq!((s.grace_s, s.shutdown.as_str(), s.time_zone.as_str()), (300, "poweroff", "Asia/Kolkata"));
    assert_eq!((s.brightness_day, s.brightness_night, s.backlight.as_str()), (100, 50, "software"));
}

#[test]
fn power_clock_fields_are_checked() {
    let p = dir("power").join("settings.toml");
    let d = Settings::default();
    for (body, want) in [
        ("grace_s = 7200", Settings { grace_s: 3600, ..d.clone() }),
        ("grace_s = -1", Settings { grace_s: 0, ..d.clone() }),
        ("grace_s = \"60\"", d.clone()),
        ("shutdown = \"stay\"", Settings { shutdown: "stay".into(), ..d.clone() }),
        ("shutdown = \"halt\"", d.clone()),
        ("time_zone = \"Europe/London\"", Settings { time_zone: "Europe/London".into(), ..d.clone() }),
        ("time_zone = \"<+0545>-5:45\"", Settings { time_zone: "<+0545>-5:45".into(), ..d.clone() }),
        ("time_zone = \"Mars/Olympus\"", d.clone()),
        ("time_zone = \"EST5EDT\"", d.clone()),
        ("brightness_day = 0\nbrightness_night = 101", Settings { brightness_day: 5, brightness_night: 100, ..d.clone() }),
        ("backlight = \"pwm\"", Settings { backlight: "pwm".into(), ..d.clone() }),
        ("backlight = \"laser\"", d.clone()),
        // R108: oneauto gets no DDC bus, so DDC/CI is no output; and no GPIO chip, so no ignition pin (review P-I1, P-I2).
        ("backlight = \"ddc\"", d.clone()),
        ("ignition = \"gpio:17\"", d.clone()),
    ] {
        std::fs::write(&p, body).unwrap();
        assert_eq!(load(&p), want, "{body}");
    }
    let s = Settings { grace_s: 90, shutdown: "stay".into(), time_zone: "UTC".into(), brightness_day: 70, brightness_night: 20, backlight: "pwm".into(), ..d };
    save(&p, &s).unwrap();
    assert_eq!(load(&p), s);
    assert!(oneauto::settings::check_strict(&p).is_ok());
}

#[test]
fn power_clock_changes_clamp_and_validate() {
    let hub = SettingsHub::new(Settings::default(), dir("power-hub").join("settings.toml"));
    hub.apply(SettingChange::GraceStep(-600));
    assert_eq!(hub.get().grace_s, 0);
    hub.apply(SettingChange::GraceStep(5000));
    assert_eq!(hub.get().grace_s, 3600);
    hub.apply(SettingChange::Shutdown("stay".into()));
    hub.apply(SettingChange::Shutdown("explode".into()));
    assert_eq!(hub.get().shutdown, "stay");
    hub.apply(SettingChange::TimeZone("Asia/Tokyo".into()));
    hub.apply(SettingChange::TimeZone("Nowhere".into()));
    assert_eq!(hub.get().time_zone, "Asia/Tokyo");
    hub.apply(SettingChange::BrightnessStep { night: true, by: -90 });
    hub.apply(SettingChange::BrightnessStep { night: false, by: -10 });
    assert_eq!((hub.get().brightness_day, hub.get().brightness_night), (90, 5));
}

/// Tier 3: OBD-II polling waits for the Vehicle screen unless the user asked for it at start.
#[test]
fn vehicle_connect_at_start_defaults_off_and_round_trips() {
    assert!(!Settings::default().vehicle_connect_at_start);
    let p = dir("rt-vehicle").join("settings.toml");
    std::fs::write(&p, "vehicle_connect_at_start = true").unwrap();
    assert!(load(&p).vehicle_connect_at_start);
    assert!(oneauto::settings::check_strict(&p).is_ok());
    std::fs::write(&p, "vehicle_connect_at_start = \"yes\"").unwrap();
    assert!(!load(&p).vehicle_connect_at_start, "wrong type: the default");
    let hub = SettingsHub::new(Settings::default(), p.clone());
    hub.apply(SettingChange::VehicleConnectAtStart(true));
    assert!(load(&p).vehicle_connect_at_start, "saved");
}

/// w2-ui-shell: the UI theme, "oneauto" unless the file says "race"; saved like the rest, and checked on load.
#[test]
fn backlight_row_sets_the_output() {
    // w1-sys: Settings › Display's backlight row steps the existing `backlight` setting (power::backlight::OUTPUTS),
    // which the power thread opens again on its next tick.
    let p = dir("backlight").join("settings.toml");
    assert_eq!(Settings::default().backlight, "software");
    let hub = SettingsHub::new(Settings::default(), p.clone());
    hub.apply(SettingChange::Backlight("pwm".into()));
    assert_eq!((hub.get().backlight.as_str(), load(&p).backlight.as_str()), ("pwm", "pwm"));
    hub.apply(SettingChange::Backlight("ddc".into()));
    assert_eq!(hub.get().backlight, "pwm", "an output there is none of is ignored");
    hub.apply(SettingChange::Backlight("software".into()));
    assert_eq!(load(&p).backlight, "software");
}

#[test]
fn look_is_saved_checked_and_migrated() {
    let p = dir("theme").join("settings.toml");
    assert_eq!((Settings::default().core.as_str(), Settings::default().scheme.as_str()), ("main", "amber"));
    let hub = SettingsHub::new(Settings::default(), p.clone());
    hub.apply(SettingChange::Core("mosaic".into()));
    hub.apply(SettingChange::Scheme("daylight".into()));
    assert_eq!((load(&p).core.as_str(), load(&p).scheme.as_str()), ("mosaic", "daylight"));
    assert!(oneauto::settings::check_strict(&p).is_ok());
    hub.apply(SettingChange::Core("neon".into()));
    hub.apply(SettingChange::Scheme("Race".into()));
    assert_eq!((hub.get().core.as_str(), hub.get().scheme.as_str()), ("mosaic", "daylight"), "a look we don't have is ignored");
    // The old `theme` key: "race" is Race × Race, anything else Main × Amber; `core` and `scheme` win once written.
    for (old, look) in [("race", ("race", "race")), ("oneauto", ("main", "amber")), ("neon", ("main", "amber"))] {
        std::fs::write(&p, format!("theme = {old:?}")).unwrap();
        assert_eq!((load(&p).core.as_str(), load(&p).scheme.as_str()), look, "{old:?}");
    }
    std::fs::write(&p, "theme = \"race\"\ncore = \"cockpit\"\nscheme = \"volt\"").unwrap();
    assert_eq!((load(&p).core.as_str(), load(&p).scheme.as_str()), ("cockpit", "volt"));
}

/// w2-ui-shell: the mute key is held in memory like bench mode: never saved, off at every boot. It moves the
/// version, so the audio thread takes it, and a volume step (the keys, the bar) unmutes.
#[test]
fn mute_is_never_saved_and_a_volume_step_unmutes() {
    let p = dir("mute").join("settings.toml");
    let hub = SettingsHub::new(Settings::default(), p.clone());
    hub.apply(SettingChange::VolumeStep(50)); // 100, saved
    let v = hub.version();
    hub.apply(SettingChange::Mute(true));
    assert!(hub.muted() && hub.version() > v, "the audio thread sees it");
    assert!(!std::fs::read_to_string(&p).unwrap().contains("mute"), "never saved");
    let v = hub.version();
    hub.apply(SettingChange::VolumeStep(5)); // at 100 already: the value does not move, the mute still goes
    assert!(!hub.muted() && hub.version() > v);
    let v = hub.version();
    hub.apply(SettingChange::Mute(true));
    hub.apply(SettingChange::Mute(true));
    assert_eq!(hub.version(), v + 1, "the same state twice moves it once");
    assert!(!SettingsHub::new(load(&p), p).muted(), "off at every boot");
}

/// R114: the rail's pinned slot holds Vehicle unless the file names another app that may be pinned; saved and checked.
#[test]
fn pinned_app_is_saved_and_checked() {
    let p = dir("pinned").join("settings.toml");
    assert_eq!(Settings::default().pinned, "vehicle");
    let hub = SettingsHub::new(Settings::default(), p.clone());
    hub.apply(SettingChange::Pinned("diagnostics".into()));
    assert_eq!(load(&p).pinned, "diagnostics");
    assert!(oneauto::settings::check_strict(&p).is_ok());
    hub.apply(SettingChange::Pinned("phone".into()));
    assert_eq!(hub.get().pinned, "diagnostics", "the rail has its own Phone key");
    for bad in ["radio", "", "Vehicle", "auto"] {
        std::fs::write(&p, format!("pinned = {bad:?}")).unwrap();
        assert_eq!(load(&p).pinned, "vehicle", "{bad:?}");
    }
}

/// Round 2 (B): after unplugging the cable, wait until the user connects (the maintainer's choice, the default), or reconnect
/// wirelessly. Read, checked, saved and stepped.
#[test]
fn after_unplug_waits_by_default() {
    let d = Settings::default();
    assert_eq!(d.after_unplug, "wait");
    let p = dir("after-unplug").join("settings.toml");
    for (body, want) in [("after_unplug = \"reconnect\"", "reconnect"), ("after_unplug = \"sometimes\"", "wait")] {
        std::fs::write(&p, body).unwrap();
        assert_eq!(load(&p).after_unplug, want, "{body}");
    }
    let s = Settings { after_unplug: "reconnect".into(), ..d };
    save(&p, &s).unwrap();
    assert_eq!(load(&p), s);
    let hub = SettingsHub::new(Settings::default(), dir("after-unplug-hub").join("settings.toml"));
    hub.apply(SettingChange::AfterUnplug("reconnect".into()));
    hub.apply(SettingChange::AfterUnplug("never".into()));
    assert_eq!(hub.get().after_unplug, "reconnect");
}

/// g-batch: Messages › Radio's "Share my position", off by default. Read, checked, saved and stepped.
#[test]
fn mesh_share_is_off_by_default() {
    let d = Settings::default();
    assert_eq!(d.mesh_share, "off");
    let p = dir("mesh-share").join("settings.toml");
    for (body, want) in [("mesh_share = \"periodic\"", "periodic"), ("mesh_share = \"always\"", "off")] {
        std::fs::write(&p, body).unwrap();
        assert_eq!(load(&p).mesh_share, want, "{body}");
    }
    let s = Settings { mesh_share: "request".into(), ..d };
    save(&p, &s).unwrap();
    assert_eq!(load(&p), s);
    let hub = SettingsHub::new(Settings::default(), dir("mesh-share-hub").join("settings.toml"));
    hub.apply(SettingChange::MeshShare("request".into()));
    hub.apply(SettingChange::MeshShare("loud".into()));
    assert_eq!(hub.get().mesh_share, "request");
}

/// f-radio hobby modes: the APRS and sonde frequencies, the TLE file and DRM on or off: defaults, range, a file name that
/// can never be a path, saved and stepped.
#[test]
fn hobby_radio_settings() {
    let d = Settings::default();
    assert_eq!((d.aprs_hz, d.sonde_hz, d.tle.as_str(), d.drm), (145_825_000, 403_000_000, "auto", true));
    let p = dir("hobby").join("settings.toml");
    std::fs::write(&p, "aprs_hz = 144390000\nsonde_hz = 410000000\ntle = \"../etc/passwd\"\ndrm = false").unwrap();
    let s = load(&p);
    assert_eq!((s.aprs_hz, s.sonde_hz, s.tle.as_str(), s.drm), (144_390_000, 406_000_000, "auto", false), "out of band clamps, a path is refused");
    let s = Settings { aprs_hz: 144_950_000, sonde_hz: 404_500_000, tle: "weather-1".into(), drm: false, ..d };
    save(&p, &s).unwrap();
    assert_eq!(load(&p), s);
    let hub = SettingsHub::new(Settings::default(), dir("hobby-hub").join("settings.toml"));
    hub.apply(SettingChange::AprsHz(144_800_000));
    hub.apply(SettingChange::AprsHz(150_000_000));
    hub.apply(SettingChange::SondeHz(401_500_000));
    hub.apply(SettingChange::SondeHz(1));
    hub.apply(SettingChange::Tle("amateur".into()));
    hub.apply(SettingChange::Tle("a/b".into()));
    hub.apply(SettingChange::Drm(false));
    let g = hub.get();
    assert_eq!((g.aprs_hz, g.sonde_hz, g.tle.as_str(), g.drm), (144_800_000, 401_500_000, "amateur", false));
}

/// Security audit M1: the hotspot password changes when a phone is forgotten (the default), or at every start (the
/// stricter choice). Read, checked, saved and stepped.
#[test]
fn hotspot_password_new_after_forget_by_default() {
    let d = Settings::default();
    assert_eq!(d.hotspot_password, "forget");
    let p = dir("hotspot").join("settings.toml");
    for (body, want) in [("hotspot_password = \"start\"", "start"), ("hotspot_password = \"never\"", "forget"), ("hotspot_password = 1", "forget")] {
        std::fs::write(&p, body).unwrap();
        assert_eq!(load(&p).hotspot_password, want, "{body}");
    }
    let s = Settings { hotspot_password: "start".into(), ..d };
    save(&p, &s).unwrap();
    assert_eq!(load(&p), s);
    let hub = SettingsHub::new(Settings::default(), dir("hotspot-hub").join("settings.toml"));
    hub.apply(SettingChange::HotspotPassword("start".into()));
    hub.apply(SettingChange::HotspotPassword("always".into()));
    assert_eq!(hub.get().hotspot_password, "start");
}

// The DSP's settings (w2-dsp): the `[dsp]` table, read as anyone may have written it.

use oneauto::settings::DspSettings;
use oneauto_dsp::{Cmd, Field, Kind};

#[test]
fn dsp_is_off_by_default() {
    let s = Settings::default();
    assert!(!s.dsp.on, "off: the bit-perfect path");
    assert_eq!(s.dsp.preset, "Flat");
    let p = dir("dsp-default").join("settings.toml");
    std::fs::write(&p, "volume = 50").unwrap();
    assert_eq!(load(&p).dsp, DspSettings::default(), "a file from before the DSP");
}

/// Everything a DSP screen sets survives the file: on, the preset, every kind of band value, a channel's alignment
/// and crossover, loudness and the user presets. `--check-settings` takes the file as written.
#[test]
fn dsp_round_trip() {
    let p = dir("dsp-rt").join("settings.toml");
    let mut s = Settings { volume: 40, ..Default::default() };
    for c in [
        Cmd::On(true),
        Cmd::Preset("Vocal".into()),
        Cmd::Set(Field::Gain(3), -4.5),
        Cmd::Set(Field::Freq(3), 330.0),
        Cmd::Set(Field::Q(3), 2.3),
        Cmd::Kind(0, Kind::LowShelf),
        Cmd::SavePreset("Drive".into()),
        Cmd::Set(Field::Delay(0), 2.35),
        Cmd::Set(Field::ChannelGain(1), -1.5),
        Cmd::Set(Field::Highpass(0), 80.0),
        Cmd::Set(Field::Lowpass(1), 12_000.0),
        Cmd::Loudness(true),
        Cmd::Preset("Bass".into()),
        Cmd::SavePreset("Boom".into()),
    ] {
        s.dsp.apply(c);
    }
    assert_eq!((s.dsp.user_presets.len(), s.dsp.preset.as_str()), (2, "Boom"));
    save(&p, &s).unwrap();
    assert_eq!(load(&p), s);
    assert!(oneauto::settings::check_strict(&p).is_ok(), "{:?}", oneauto::settings::check_strict(&p));
}

/// A `[dsp]` table with values out of range, NaN or infinite is held in range; one of the wrong shape is the default;
/// either way the rest of the file stands.
#[test]
fn bad_dsp_values_are_held_in_range() {
    let p = dir("dsp-bad").join("settings.toml");
    let mut s = Settings::default();
    s.dsp.on = true;
    save(&p, &s).unwrap();
    let text = std::fs::read_to_string(&p).unwrap();
    let bad = text.replacen("gain_db = 0.0", "gain_db = nan", 1).replacen("delay_ms = 0.0", "delay_ms = 1e300", 1).replacen("q = 1.41", "q = -5.0", 1).replace("preset = \"Flat\"", "preset = \"gone\"");
    assert_ne!(bad, text);
    std::fs::write(&p, bad.replace("volume = 80", "volume = 33")).unwrap();
    let got = load(&p);
    assert_eq!(got.volume, 33);
    assert!(got.dsp.on);
    assert_eq!((got.dsp.bands[0].gain_db, got.dsp.bands[0].q, got.dsp.channels[0].delay_ms), (0.0, 0.2, 20.0));
    assert_eq!(got.dsp.preset, "", "an unknown preset is Custom");
    for wrong in ["[dsp]\nbands = 3", "[dsp]\non = \"yes\"", "dsp = 1", "[dsp]\nbands = [{ kind = \"notch\" }]", "[[dsp.bands]]\nfreq = 1.0"] {
        std::fs::write(&p, format!("volume = 33\n{wrong}")).unwrap();
        let got = load(&p);
        assert_eq!((got.volume, &got.dsp), (33, &DspSettings::default()), "{wrong:?}");
    }
}

/// Random `[dsp]` tables (keys of the right names, values of any type and size): `load` never panics, and what it
/// gives is in range (sanitizing it again changes nothing).
#[test]
fn random_dsp_tables_never_panic() {
    let p = dir("dsp-random").join("settings.toml");
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let keys = ["on", "preset", "loudness", "kind", "freq", "gain_db", "q", "delay_ms", "highpass_hz", "lowpass_hz", "name", "x"];
    let values = ["true", "1", "-1", "1e308", "-1e308", "nan", "inf", "-inf", "0.0", "\"Bass\"", "\"peak\"", "\"lowshelf\"", "[]", "{}", "\"\u{0}\""];
    for i in 0..2000 {
        let mut body = String::from("[dsp]\n");
        let mut pick = |from: &[&'static str]| from[next() as usize % from.len()];
        for _ in 0..pick(&["0", "1", "3"]).parse::<usize>().unwrap() {
            body += &format!("{} = {}\n", pick(&keys), pick(&values));
        }
        for table in ["bands", "channels", "user_presets"] {
            let n = [0, 1, 2, 10, 11][next() as usize % 5];
            for _ in 0..n {
                body += &format!("[[dsp.{table}]]\n");
                for _ in 0..next() % 4 {
                    body += &format!("{} = {}\n", keys[next() as usize % keys.len()], values[next() as usize % values.len()]);
                }
            }
        }
        if i % 10 == 0 {
            let cut = next() as usize % body.len();
            body.truncate(body.floor_char_boundary(cut));
        }
        std::fs::write(&p, &body).unwrap();
        let mut got = load(&p).dsp;
        assert!(!got.sanitize(), "in range after load: {body}");
    }
}

/// A DSP command from the screen bumps the version (the audio thread follows it) and is saved.
#[test]
fn dsp_change_applies_and_saves() {
    let p = dir("dsp-apply").join("settings.toml");
    let hub = SettingsHub::new(Settings::default(), p.clone());
    hub.apply(SettingChange::Dsp(Cmd::On(true)));
    hub.apply(SettingChange::Dsp(Cmd::Step(Field::Gain(0), 2)));
    assert_eq!(hub.version(), 2);
    let on_disk = load(&p).dsp;
    assert!(on_disk.on && on_disk.bands[0].gain_db == 1.0 && on_disk.preset.is_empty());
    hub.apply(SettingChange::Dsp(Cmd::Set(Field::Gain(0), 1.0)));
    assert_eq!(hub.version(), 2, "no change, no bump");
}

/// pre2: the output and the microphone are saved as cards by their ALSA id, and the External DSP profile per card with
/// its start-up level (30 %) and ceiling (70 %): checked when read, and the ceiling holds for every change.
#[test]
fn audio_roles_and_the_external_dsp_profile() {
    let s = Settings::default();
    assert_eq!((s.external_dsp.len(), s.volume_start, s.volume_max), (0, 30, 70));
    let p = dir("roles").join("settings.toml");
    let s = Settings { audio_out: "card:PO100".into(), mic: "card:Device".into(), external_dsp: vec!["PO100".into()], volume_start: 25, volume_max: 60, ..Default::default() };
    save(&p, &s).unwrap();
    assert_eq!(load(&p), s);
    assert!(oneauto::settings::check_strict(&p).is_ok());
    std::fs::write(&p, "audio_out = \"card:../x\"\nexternal_dsp = [\"PO100\", 7]\nvolume_max = 5\n").unwrap();
    let bad = load(&p);
    assert_eq!((bad.audio_out.as_str(), bad.external_dsp.len(), bad.volume_max), ("auto", 0, 10), "a bad card id, a bad list, the ceiling held at 10");
    // At start-up the start level, never above the ceiling; without the profile the saved volume as before.
    let mut s = Settings { volume: 90, external_dsp: vec!["PO100".into()], volume_start: 80, ..Default::default() };
    oneauto::settings::at_start(&mut s);
    assert_eq!(s.volume, 70);
    let mut plain = Settings { volume: 90, ..Default::default() };
    oneauto::settings::at_start(&mut plain);
    assert_eq!(plain.volume, 90);
    // The ceiling: the volume keys stop there, turning the profile on or lowering the ceiling brings the volume down.
    let hub = SettingsHub::new(Settings { volume: 90, ..Default::default() }, dir("roles-hub").join("settings.toml"));
    hub.apply(SettingChange::ExternalDsp("PO100".into(), true));
    assert_eq!((hub.get().external_dsp.clone(), hub.get().volume), (vec!["PO100".to_string()], 70));
    hub.apply(SettingChange::VolumeStep(20));
    assert_eq!(hub.get().volume, 70);
    hub.apply(SettingChange::VolumeMaxStep(-20));
    assert_eq!((hub.get().volume_max, hub.get().volume), (50, 50));
    hub.apply(SettingChange::ExternalDsp("PO100".into(), false));
    hub.apply(SettingChange::VolumeStep(20));
    assert_eq!(hub.get().volume, 70, "no card has the profile: no ceiling");
    hub.apply(SettingChange::AudioOut("card:PO100".into()));
    hub.apply(SettingChange::AudioOut("card:a b".into()));
    hub.apply(SettingChange::Mic("plughw:CARD=x".into()));
    assert_eq!((hub.get().audio_out.as_str(), hub.get().mic.as_str()), ("card:PO100", ""), "only cards, or automatic");
}

#[test]
fn devices_round_trip_and_bad_values_are_held() {
    use oneauto::settings::{DriveChange as D, DriveSettings};
    let mut d = DriveSettings::default();
    for c in [D::Added("imu".into(), true), D::Added("adc".into(), true), D::Added("nope".into(), true), D::Added("tpms".into(), true), D::Probe("28-0316a2794bff".into(), "outside".into()), D::AnalogName(1, 1), D::AnalogUnit(1, 1), D::AnalogScale(1, 2), D::AnalogZero(1, 0.5), D::TankStep(-1), D::TyreUnit(1)] {
        d.apply(c);
    }
    assert_eq!(d.added, ["adc", "imu"]);
    assert!(d.tpms && d.has("tpms") && d.has("imu") && !d.has("gnss"));
    assert_eq!((d.analog[1].name.as_str(), d.analog[1].unit.as_str(), d.analog[1].scale, d.analog[1].zero_v), ("Oil pressure", "bar", 2.5, 0.5));
    assert_eq!(d.analog[1].value(4.5), 10.0, "0.5 to 4.5 V is 0 to 10 bar");
    assert_eq!((d.tank_l, d.tyre_unit.as_str()), (40, "kPa"));
    // A second probe named outside takes the name from the first.
    d.apply(D::Probe("28-0316a2794b00".into(), "outside".into()));
    assert_eq!(d.probes.len(), 1);
    // Pins: a step never lands on another role's pin; the amplifier may have none.
    let mut p = DriveSettings::default();
    for _ in 0..30 {
        p.apply(D::PinStep(0, 1));
        assert!(!p.pins_clash() && p.pin_ignition != 0);
    }
    p.apply(D::PinStep(2, -1));
    p.apply(D::PinStep(2, -1));
    assert!(p.pin_remote == 0 || oneauto::settings::PINS.contains(&p.pin_remote));
    // Through the file: kept; and planted junk is held to the defaults.
    let path = dir("devices").join("settings.toml");
    let s = Settings { drive: d.clone(), ..Default::default() };
    save(&path, &s).unwrap();
    assert_eq!(load(&path).drive, d);
    std::fs::write(&path, "[drive]\nadded = [\"imu\", \"x\"]\npin_ignition = 2\npin_latch = 17\nanalog = [{ name = \"rm\", unit = \"V\", zero_v = 0.0, scale = 1.0 }]\ntank_l = 9999\ntyre_unit = \"atm\"\n[drive.probes]\n\"../x\" = \"outside\"\n").unwrap();
    let l = load(&path).drive;
    assert_eq!(l.added, ["imu"]);
    assert_eq!([l.pin_ignition, l.pin_latch, l.pin_remote, l.pin_reverse, l.pin_lights], oneauto::settings::DEFAULT_PINS, "pin 2 is I2C, and 17 twice clashes");
    assert_eq!((l.analog.len(), l.analog[0].name.as_str(), l.tank_l, l.tyre_unit.as_str(), l.probes.len()), (4, "", 120, "bar", 0));
}

/// f-install: the camera's table round-trips, and a file's bad values are held in range (a device that could reach
/// GStreamer's parser as anything but a camera node is none).
#[test]
fn camera_round_trip_and_bad_values_are_held() {
    let p = dir("camera").join("settings.toml");
    let s = Settings { camera: oneauto_camera::Settings { device: "/dev/video2".into(), mirror: true, keep_s: 7, guide_width: 80, ..Default::default() }, ..Default::default() };
    save(&p, &s).unwrap();
    assert_eq!(load(&p), s);
    std::fs::write(&p, "[camera]\ndevice = \"/dev/video0 ! filesink location=/x\"\nguide_width = 1000\nkeep_s = 99\n").unwrap();
    let c = load(&p).camera;
    assert_eq!((c.device.as_str(), c.guide_width, c.keep_s), ("", oneauto_camera::WIDTH.1, oneauto_camera::KEEP_MAX_S));
    std::fs::write(&p, "[camera]\nmirror = \"yes\"\n").unwrap();
    assert_eq!(load(&p).camera, oneauto_camera::Settings::default(), "a wrong type: the defaults");
}

/// f-install: the battery cut-off is off by default, steps through its values and back to off, and a file's value
/// not among them is off.
#[test]
fn low_battery_cut_off_defaults_off_and_steps() {
    let d = dir("lowbatt");
    let hub = SettingsHub::new(Settings::default(), d.join("settings.toml"));
    assert_eq!(hub.get().low_battery_dv, 0);
    let mut seen = Vec::new();
    for _ in 0..oneauto::settings::LOW_BATTERY.len() {
        hub.apply(SettingChange::LowBatteryNext);
        seen.push(hub.get().low_battery_dv);
    }
    assert_eq!(seen.last(), Some(&0), "back to off");
    assert_eq!(seen[0], 110);
    let p = d.join("file.toml");
    std::fs::write(&p, "low_battery_dv = 116\n").unwrap();
    assert_eq!(load(&p).low_battery_dv, 116);
    std::fs::write(&p, "low_battery_dv = 50\n").unwrap();
    assert_eq!(load(&p).low_battery_dv, 0);
}

/// f-install: the display setup's table round-trips, and a calibration that isn't sane is none at load.
#[test]
fn screen_round_trip_and_a_bad_calibration_is_none() {
    let p = dir("screen").join("settings.toml");
    let s = Settings { screen: oneauto_screen::Settings { touch_cal: vec![-1.0, 0.0, 799.0, 0.0, 1.0, 10.0], night_by: oneauto_screen::NightBy::Sun, night_by_clock: None, night_from_h: 20, night_to_h: 7, hdmi_off_with_ignition: true, second: oneauto_screen::second::Second { mode: oneauto_screen::second::SecondMode::Cluster, rotation: 90, ..Default::default() } }, ..Default::default() };
    save(&p, &s).unwrap();
    assert_eq!(load(&p), s);
    std::fs::write(&p, "[screen]\ntouch_cal = [0.0, 0.0, 0.0, 0.0, 0.0, 0.0]\nnight_from_h = 30\n").unwrap();
    let c = load(&p).screen;
    assert!(c.touch_cal.is_empty() && c.night_from_h == 6, "{c:?}");
    // 0.15.0: the old switch becomes the choice (on: by hours), and is not written again.
    std::fs::write(&p, "[screen]\nnight_by_clock = true\nnight_from_h = 21\n").unwrap();
    let c = load(&p).screen;
    assert!(c.night_by == oneauto_screen::NightBy::Hours && c.night_from_h == 21 && c.night_by_clock.is_none(), "{c:?}");
    let s = Settings { screen: c, ..Default::default() };
    save(&p, &s).unwrap();
    assert!(!std::fs::read_to_string(&p).unwrap().contains("night_by_clock"));
}

/// Night mode: Auto, Day or Night. A file from before it takes the `night` flag (true: Night, else Day); Day and
/// Night set night now, choosing Auto starts as Day (the lights input sets it after, ui::Ui::lights); saved and checked.
#[test]
fn night_mode_is_migrated_saved_and_checked() {
    let p = dir("night_mode").join("settings.toml");
    for (old, mode) in [("night = true", "night"), ("night = false", "day"), ("", "day")] {
        std::fs::write(&p, old).unwrap();
        let s = load(&p);
        assert_eq!((s.night_mode.as_str(), s.night), (mode, mode == "night"), "{old:?}");
    }
    std::fs::write(&p, "night = true\nnight_mode = \"auto\"").unwrap();
    assert_eq!((load(&p).night_mode.as_str(), load(&p).night), ("auto", true), "Auto's last state, until the lights input says");
    assert!(oneauto::settings::check_strict(&p).is_ok());
    let hub = SettingsHub::new(Settings::default(), p.clone());
    hub.apply(SettingChange::NightMode("night".into()));
    assert_eq!((load(&p).night_mode.as_str(), load(&p).night), ("night", true));
    hub.apply(SettingChange::NightMode("auto".into()));
    assert_eq!((hub.get().night_mode.as_str(), hub.get().night), ("auto", false));
    hub.apply(SettingChange::Night(true));
    assert_eq!((hub.get().night_mode.as_str(), hub.get().night), ("auto", true), "the lights input in Auto");
    hub.apply(SettingChange::NightMode("dusk".into()));
    assert_eq!(hub.get().night_mode, "auto", "a mode we don't have is ignored");
}

/// Units: a file without `[units]` (every file before this) shows what it always showed: the tyre unit for pressures, the
/// layout's clock; a bad value is held to its default; a preset sets every unit and a single unit makes it "custom"; the
/// thresholds stay metric whatever is shown.
#[test]
fn units_migrate_default_save_and_step() {
    use oneauto::units::{Press, Speed};
    let p = dir("units").join("settings.toml");
    std::fs::write(&p, "core = \"race\"\n[drive]\ntyre_unit = \"psi\"\ncoolant_c = 100\ntyre_low_kpa = 200\n").unwrap();
    let s = load(&p);
    let u = s.units();
    assert_eq!((u.press, u.h24, u.speed), (Press::Psi, true, Speed::Kmh), "an old file: its tyre unit, its layout's clock, metric");
    assert_eq!(s.units.preset, "metric");
    std::fs::write(&p, "core = \"main\"\n[units]\npreset = \"us\"\nspeed = \"mph\"\ntemperature = \"warp\"\ntime = \"24h\"\n").unwrap();
    let s = load(&p);
    assert_eq!((s.units.speed.as_str(), s.units.temperature.as_str(), s.units().h24), ("mph", "c", true), "a bad value takes its default; a chosen clock wins");
    assert!(oneauto::settings::check_strict(&p).is_err(), "a value not accepted as written is reported");

    let hub_path = dir("units-hub").join("settings.toml");
    let hub = SettingsHub::new(Settings::default(), hub_path.clone());
    hub.apply(SettingChange::UnitPreset("us".into()));
    let u = hub.get().units();
    assert_eq!((u.speed.key(), u.temp.key(), u.press.key(), u.econ.key(), u.date.key(), u.h24), ("mph", "f", "psi", "mpg_us", "mdy", false));
    hub.apply(SettingChange::Unit("speed", "kmh".into()));
    let s = hub.get();
    assert_eq!((s.units.preset.as_str(), s.units.speed.as_str(), s.units.temperature.as_str()), ("custom", "kmh", "f"), "one unit: the rest kept, the preset custom");
    hub.apply(SettingChange::Unit("speed", "knots".into()));
    hub.apply(SettingChange::Unit("colour", "red".into()));
    hub.apply(SettingChange::UnitPreset("martian".into()));
    assert_eq!(hub.get(), s, "a bad choice changes nothing");
    // Thresholds are stored metric: stepping in °F and psi moves the stored °C and kPa, and the file holds those.
    let u = hub.get().units();
    hub.apply(SettingChange::Drive(oneauto::settings::DriveChange::CoolantStep(u.temp_step(105, 1))));
    hub.apply(SettingChange::Drive(oneauto::settings::DriveChange::TyreStep(u.press_step(190, 1))));
    let d = hub.get().drive;
    assert_eq!((d.coolant_c, d.tyre_low_kpa), (106, 193), "1 °C and 3 kPa: the next 1 °F-grid and psi points");
    let back = load(&hub_path);
    assert_eq!((back.drive.coolant_c, back.units.preset.as_str()), (106, "custom"));
}

/// Performance: off by default, read, checked, saved and stepped.
#[test]
fn performance_is_off_by_default() {
    assert_eq!(Settings::default().performance, "off");
    let p = dir("performance").join("settings.toml");
    for (body, want) in [("performance = \"dedicated\"", "dedicated"), ("performance = \"turbo\"", "off"), ("performance = true", "off")] {
        std::fs::write(&p, body).unwrap();
        assert_eq!(load(&p).performance, want, "{body}");
    }
    let hub = SettingsHub::new(Settings::default(), p.clone());
    hub.apply(SettingChange::Performance("dedicated".into()));
    hub.apply(SettingChange::Performance("turbo".into()));
    assert_eq!(load(&p).performance, "dedicated");
}

/// The power button's pin: off by default, steps through the free pins no other role has, and junk or a clash is off.
#[test]
fn power_button_pin_steps_and_holds_to_free_pins() {
    use oneauto::settings::{DriveChange as D, DriveSettings};
    let mut d = DriveSettings::default();
    assert_eq!(d.pin_button, 0);
    let seen: Vec<u8> = (0..4).map(|_| { d.apply(D::PinStep(5, 1)); d.pin_button }).collect();
    assert_eq!(seen, [5, 19, 21, 0], "off, then each free pin, round");
    d.apply(D::PinStep(5, 2));
    assert_eq!(d.pin_button, 19, "a pick two along is two steps");
    d.pin_reverse = 19;
    d.sanitize();
    assert_eq!(d.pin_button, 0, "a role took the pin: the button is off");
    d.pin_button = 24; // the fan's
    d.sanitize();
    assert_eq!(d.pin_button, 0);
    d.apply(D::PinStep(5, 1));
    assert_eq!(d.pin_button, 5);
    d.apply(D::PinStep(0, 1)); // the ignition's step never takes the button's pin
    assert_ne!(d.pin_ignition, 5);
    assert_eq!(oneauto::vehicle::hw_line(&d).split(' ').count(), 8);
}

/// `[media] isolate_decode`: off by default (until the image has run it) and in every file before it; on when the file says so; a wrong type keeps the default.
#[test]
fn media_isolate_decode_defaults_off() {
    let p = dir("media").join("settings.toml");
    assert!(!Settings::default().media.isolate_decode);
    std::fs::write(&p, "core = \"main\"\n").unwrap();
    assert!(!load(&p).media.isolate_decode, "an old file");
    std::fs::write(&p, "[media]\nisolate_decode = true\n").unwrap();
    assert!(load(&p).media.isolate_decode);
    assert!(oneauto::settings::check_strict(&p).is_ok());
    std::fs::write(&p, "[media]\nisolate_decode = \"no\"\n").unwrap();
    assert!(!load(&p).media.isolate_decode, "a wrong type: the default");
}

/// `[speech] language` (English by default) and `[map] label_language` (auto): read, validated, set through the hub.
#[test]
fn speech_and_map_label_languages() {
    let d = dir("languages");
    let p = d.join("settings.toml");
    let s = Settings::default();
    assert_eq!((s.speech.language.as_str(), s.map.label_language.as_str()), ("en", "auto"));
    std::fs::write(&p, "[speech]\nlanguage = \"kn\"\n[map]\nlabel_language = \"local\"\n").unwrap();
    let l = load(&p);
    assert_eq!((l.speech.language.as_str(), l.speech.volume, l.map.label_language.as_str()), ("kn", 80, "local"));
    assert!(oneauto::settings::check_strict(&p).is_ok());
    std::fs::write(&p, "[speech]\nlanguage = \"xx\"\n[map]\nlabel_language = \"klingon\"\n").unwrap();
    let l = load(&p);
    assert_eq!((l.speech.language.as_str(), l.map.label_language.as_str()), ("en", "auto"), "not a choice: the defaults");
    let hub = SettingsHub::new(Settings::default(), p.clone());
    hub.apply(SettingChange::SpeechLanguage("ta".into()));
    hub.apply(SettingChange::MapLabelLanguage("english".into()));
    hub.apply(SettingChange::SpeechLanguage("fr".into()));
    hub.apply(SettingChange::MapLabelLanguage("x".into()));
    let g = hub.get();
    assert_eq!((g.speech.language.as_str(), g.map.label_language.as_str()), ("ta", "english"));
}

/// `call_mic_eq`: flat (empty) by default; a valid seven-band text is kept; nonsense keeps the default.
#[test]
fn call_mic_eq_is_flat_by_default_and_validated() {
    let p = dir("miceq").join("settings.toml");
    assert_eq!(Settings::default().call_mic_eq, "");
    std::fs::write(&p, "call_mic_eq = \"0,-3,2,0,4,0,0\"\n").unwrap();
    assert_eq!(load(&p).call_mic_eq, "0,-3,2,0,4,0,0");
    for bad in ["1,2", "0,0,0,0,0,0,40", "loud"] {
        std::fs::write(&p, format!("call_mic_eq = \"{bad}\"\n")).unwrap();
        assert_eq!(load(&p).call_mic_eq, "", "{bad}");
    }
}

/// `[speech]`: spoken directions on at 80 % by default and in every file before it; the file's values held in range; the
/// hub's switch and steps save; a wrong type keeps the defaults.
#[test]
fn speech_voice_and_volume() {
    let d = dir("speech");
    let p = d.join("settings.toml");
    let s = Settings::default();
    assert!(s.speech.voice && s.speech.volume == 80);
    std::fs::write(&p, "core = \"main\"\n").unwrap();
    assert_eq!(load(&p).speech, s.speech, "an old file");
    std::fs::write(&p, "[speech]\nvoice = false\nvolume = 55\n").unwrap();
    let l = load(&p);
    assert!(!l.speech.voice && l.speech.volume == 55);
    assert!(oneauto::settings::check_strict(&p).is_ok());
    std::fs::write(&p, "[speech]\nvolume = 900\n").unwrap();
    assert_eq!(load(&p).speech.volume, 100, "held in range");
    std::fs::write(&p, "[speech]\nvolume = 0\n").unwrap();
    assert_eq!(load(&p).speech.volume, 10, "never silent by the slider: the switch is off for that");
    std::fs::write(&p, "[speech]\nvoice = \"yes\"\n").unwrap();
    assert_eq!(load(&p).speech, s.speech, "a wrong type: the defaults");
    let off = Settings { speech: oneauto::settings::SpeechSettings { voice: false, volume: 30, language: "en".into() }, ..Default::default() };
    save(&p, &off).unwrap();
    assert!(std::fs::read_to_string(&p).unwrap().contains("[speech]\nvoice = false\nvolume = 30"));
    assert_eq!(load(&p), off);
    let hub = SettingsHub::new(Settings::default(), p.clone());
    hub.apply(SettingChange::SpeechVoice(false));
    hub.apply(SettingChange::SpeechVolumeStep(-5));
    assert_eq!((hub.get().speech.voice, hub.get().speech.volume), (false, 75));
    assert_eq!(load(&p).speech, hub.get().speech, "saved");
    hub.apply(SettingChange::SpeechVolumeStep(1000));
    assert_eq!(hub.get().speech.volume, 100);
    hub.apply(SettingChange::SpeechVolumeStep(-1000));
    assert_eq!(hub.get().speech.volume, 10);
}

/// `[navigation] speed_alert`: off by default and in every file before it; read, saved, strictly checked; the hub's switch.
#[test]
fn navigation_speed_alert() {
    let d = dir("navigation");
    let p = d.join("settings.toml");
    assert!(!Settings::default().navigation.speed_alert);
    std::fs::write(&p, "core = \"main\"\n").unwrap();
    assert!(!load(&p).navigation.speed_alert, "an old file");
    std::fs::write(&p, "[navigation]\nspeed_alert = true\n").unwrap();
    assert!(load(&p).navigation.speed_alert);
    assert!(oneauto::settings::check_strict(&p).is_ok());
    std::fs::write(&p, "[navigation]\nspeed_alert = \"yes\"\n").unwrap();
    assert!(!load(&p).navigation.speed_alert, "a wrong type: the default");
    let on = Settings { navigation: oneauto::settings::NavigationSettings { speed_alert: true }, ..Default::default() };
    save(&p, &on).unwrap();
    assert!(std::fs::read_to_string(&p).unwrap().contains("[navigation]\nspeed_alert = true"));
    assert_eq!(load(&p), on);
    let hub = SettingsHub::new(Settings::default(), p.clone());
    hub.apply(SettingChange::SpeedAlert(true));
    assert!(hub.get().navigation.speed_alert && load(&p).navigation.speed_alert, "saved");
}

/// `[perf] renderer`: software by default and in every older file; "gpu" is accepted (and runs software in a build without
/// the GPU path); an unknown word or a wrong type keeps the default.
#[test]
fn perf_renderer() {
    let d = dir("perf");
    let p = d.join("settings.toml");
    assert_eq!(Settings::default().perf.renderer, "software");
    std::fs::write(&p, "core = \"main\"\n").unwrap();
    assert_eq!(load(&p).perf.renderer, "software");
    std::fs::write(&p, "[perf]\nrenderer = \"gpu\"\n").unwrap();
    let l = load(&p);
    assert_eq!((l.perf.renderer.as_str(), l.perf.effective()), ("gpu", "software"));
    assert!(oneauto::settings::check_strict(&p).is_ok());
    std::fs::write(&p, "[perf]\nrenderer = \"vulkan\"\n").unwrap();
    assert_eq!(load(&p).perf.renderer, "software");
    std::fs::write(&p, "[perf]\nrenderer = 3\n").unwrap();
    assert_eq!(load(&p).perf.renderer, "software");
    save(&p, &l).unwrap();
    assert!(std::fs::read_to_string(&p).unwrap().contains("[perf]\nrenderer = \"gpu\""));
}

/// `SettingChange::CallMicEq` (the calibration page's result and Reset): a valid seven-band text is kept and saved, an
/// invalid one is ignored, the empty text resets.
#[test]
fn call_mic_eq_changes_are_validated() {
    let p = dir("miceq-change").join("settings.toml");
    let hub = SettingsHub::new(Settings::default(), p.clone());
    hub.apply(SettingChange::CallMicEq("0,2,0,-2,-4,-6,0".into()));
    hub.apply(SettingChange::CallMicEq("40,0,0,0,0,0,0".into()));
    hub.apply(SettingChange::CallMicEq("loud".into()));
    assert_eq!(hub.get().call_mic_eq, "0,2,0,-2,-4,-6,0");
    assert_eq!(load(&p).call_mic_eq, "0,2,0,-2,-4,-6,0", "saved");
    hub.apply(SettingChange::CallMicEq(String::new()));
    assert_eq!(hub.get().call_mic_eq, "");
}
