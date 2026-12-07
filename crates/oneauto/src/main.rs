// SPDX-License-Identifier: GPL-3.0-or-later
//! OneAuto M1: show the splash, wait for a phone, run the Android Auto session over TLS and put
//! its video on the screen, its audio on the speakers, and the car's mic, touchscreen and mouse to the phone.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::AtomicU8;
use std::sync::atomic::Ordering::Relaxed;
use std::thread::sleep;

use aa_channels::{HeadUnitConfig, Projection};
use aa_session::tls::{CERT_PATH, KEY_PATH, TlsClient, TlsError};
use aa_transport::usb::{Link, PhoneFinder};
use aa_wireless::{Wireless, WirelessConfig, WirelessStatus};
use oneauto::audio::call::CarCall;
use oneauto::audio::mic::Mic;
use oneauto::audio::{self, AudioSink};
use oneauto::boot::{UI_UP, since_boot, write_ui_up};
use oneauto::diagnostics::{BootTimes, CERT_BAD, CERT_MISMATCH, CERT_OK, DiagSources};
use oneauto::display;
use oneauto::display::run::UiLink;
use oneauto::input;
use oneauto::input::route::Router;
use oneauto::input::keys::MusicKeys;
use oneauto::m1::{SessionIo, run_m1};
use oneauto::media::arbiter::{MediaEvents, MusicOwner};
use oneauto::media::run::{MediaIo, Paths};
use oneauto::metadata::Metadata;
use oneauto::outbox::Outbox;
use oneauto::panics::restarting;
use oneauto::phones::Phones;
use oneauto::settings::{self, SETTINGS_PATH, SettingsHub};
use oneauto::screen::{CursorPos, FirstCommit, SPLASH_WAIT, ScreenSize, SessionProjection};
use oneauto::session::{SessionError, run_once, with_bluetooth};
use oneauto::vehicle::{Vehicle, VehicleConfig};
use oneauto::video::{FileSink, PipelineSink, VideoSink};

/// Under systemd's RuntimeDirectory=oneauto; written only with ONEAUTO_CAPTURE=1.
const CAPTURE_PATH: &str = "/run/oneauto/capture.h264";

/// The data partition's pair, which the Buildroot image imports from the boot partition (R84).
const P3_CERT: &str = "/var/lib/oneauto/headunit.crt";
const P3_KEY: &str = "/var/lib/oneauto/headunit.key";

/// oneauto-import-cert's outcome, left on the data partition when p1 held a certificate or key: the car has no shell for dmesg.
const IMPORT_NOTE: &str = "/var/lib/oneauto/import-cert.txt";

/// Logs the import's note once, then deletes it. The import runs beside OneAuto, so each session looks again.
fn log_import_note(path: &Path) {
    if let Ok(note) = oneauto::data::read_text(path, 4096) {
        log::info!("{}", note.trim());
        let _ = std::fs::remove_file(path);
    }
}

/// The certificate and key for this session: ONEAUTO_CERT and ONEAUTO_KEY when set and not empty; else the data partition's pair when
/// both files are there (R84, so an import is used from the next connection), else /etc/oneauto's (R77, R89).
fn cert_paths(get: impl Fn(&str) -> Option<String>, exists: impl Fn(&Path) -> bool) -> (String, String) {
    let (c, k) = if exists(Path::new(P3_CERT)) && exists(Path::new(P3_KEY)) { (P3_CERT, P3_KEY) } else { (CERT_PATH, KEY_PATH) };
    let pick = |var, default: &str| get(var).filter(|p| !p.is_empty()).unwrap_or_else(|| default.to_string());
    (pick("ONEAUTO_CERT", c), pick("ONEAUTO_KEY", k))
}

fn current_cert_paths() -> (String, String) {
    cert_paths(|v| std::env::var(v).ok(), Path::exists)
}

/// Loads the pair, and tells Home whether that failed (R88).
/// The pair is read through `data::read`: a FIFO or a link planted at the data partition's pair fails at once, as a bad certificate.
fn load_tls(cert: &str, key: &str, state: &AtomicU8) -> Result<TlsClient, TlsError> {
    let tls = TlsClient::from_files_with(cert, key, |p| oneauto::data::read(Path::new(p), 64 << 10));
    state.store(match &tls { Ok(_) => CERT_OK, Err(TlsError::KeyMismatch) => CERT_MISMATCH, Err(_) => CERT_BAD }, Relaxed);
    tls
}

/// Reloads the certificate every round, so fixing the files needs no restart.
/// The config is for the display open now, or 1920x1080 if none is, with the settings' tier and DPI (R39).
#[allow(clippy::too_many_arguments)] // the session's whole context, passed once
fn session(
    link: &mut Box<dyn Link>,
    sink: &mut PipelineSink,
    capture: bool,
    size: &ScreenSize,
    current: &SessionProjection,
    outbox: &Outbox,
    audio: &AudioSink,
    mic: &Mic,
    metadata: &Metadata,
    hub: &SettingsHub,
    native_focus: bool,
    cert_state: &AtomicU8,
    wireless: &OnceLock<Wireless>,
    media: &MediaEvents,
) -> Result<(), SessionError> {
    // rustls errors (a key that does not match the certificate, say) name no file: log both.
    log_import_note(Path::new(IMPORT_NOTE));
    let (cert, key) = current_cert_paths();
    log::info!("head-unit certificate {cert} / key {key}");
    let tls = load_tls(&cert, &key, cert_state).inspect_err(|e| log::error!("head-unit certificate {cert} / key {key}: {e}"))?;
    let cfg = HeadUnitConfig { native_focus, ..settings::session_config(&hub.get(), size.get().unwrap_or((1920, 1080))) };
    let cfg = with_bluetooth(cfg, link.wireless(), wireless.get().and_then(Wireless::address));
    let (outbox, projection, audio, mic, media) = (outbox.clone(), current.clone(), Some(audio.clone()), Some(mic.clone()), Some(media.clone()));
    if !capture {
        return run_m1(link, tls, cfg, &mut SessionIo { video: sink, outbox, projection, audio, mic, settings: Some(hub.clone()), metadata: metadata.clone(), media });
    }
    let mut file = FileSink::new(Path::new(CAPTURE_PATH)).map_err(|e| SessionError::Capture(format!("{CAPTURE_PATH}: {e}")))?;
    run_m1(link, tls, cfg, &mut SessionIo { video: &mut Tee(sink, &mut file), outbox, projection, audio, mic, settings: Some(hub.clone()), metadata: metadata.clone(), media })
}

/// The video to the screen and, for debugging, to the capture file too.
struct Tee<'a>(&'a mut dyn VideoSink, &'a mut dyn VideoSink);

impl VideoSink for Tee<'_> {
    fn start(&mut self, p: &Projection) {
        self.0.start(p);
        self.1.start(p);
    }
    fn config(&mut self, codec_config: &[u8]) {
        self.0.config(codec_config);
        self.1.config(codec_config);
    }
    fn frame(&mut self, pts_us: u64, h264: &[u8]) {
        self.0.frame(pts_us, h264);
        self.1.frame(pts_us, h264);
    }
    fn stop(&mut self) {
        self.0.stop();
        self.1.stop();
    }
    fn native(&mut self) {
        self.0.native();
        self.1.native();
    }
    fn projected(&mut self) {
        self.0.projected();
        self.1.projected();
    }
}

fn main() {
    // G6's check: no logging, display or threads; exits before any of them start.
    let mut args = std::env::args().skip(1);
    let first = args.next();
    // R103: the dev launcher logs this for a pushed binary; build-br-app.sh sets ONEAUTO_DESCRIBE (git describe).
    if first.as_deref() == Some("--version") {
        let describe = option_env!("ONEAUTO_DESCRIBE").unwrap_or("no git describe");
        println!("oneauto {} ({describe})", env!("CARGO_PKG_VERSION"));
        return;
    }
    if first.as_deref() == Some("--check-settings") {
        let path = args.next().unwrap_or_else(|| SETTINGS_PATH.to_string());
        if let Err(e) = settings::check_strict(Path::new(&path)) {
            eprintln!("settings: {e}");
            std::process::exit(1);
        }
        return;
    }
    // M6: decodes each file as local music plays and prints a line for each; like --check-settings, before anything starts.
    if first.as_deref() == Some("--media-check") {
        std::process::exit(oneauto::media::pipeline::media_check(args));
    }
    // S-M6: the system-call filter, before the first thread (the log file's writer), so every thread has it. The dev
    // image's switch (oneauto-run.dev, /run/oneauto-dev/no-sandbox) leaves it off; the car's launcher unsets it.
    #[cfg(target_os = "linux")]
    let sandbox = (std::env::var("ONEAUTO_SANDBOX").as_deref() != Ok("off")).then(oneauto::sandbox::install);
    let log_ring = oneauto::logging::init(Some(PathBuf::from(oneauto::logging::LOG_PATH)));
    oneauto::panics::log_panics();
    #[cfg(target_os = "linux")]
    match sandbox {
        Some(Ok(())) => log::info!("sandbox: the system-call filter is on"),
        Some(Err(e)) => log::warn!("sandbox: no system-call filter: {e}"),
        None => log::warn!("sandbox: off (ONEAUTO_SANDBOX=off)"),
    }
    let diag = DiagSources::new(log_ring, Metadata::new(), PathBuf::from("/")); // the sessions fill the metadata, the diagnostics page reads it
    BootTimes::mark(&diag.boot.started);
    match since_boot() {
        Some(t) => log::info!("oneauto started {:.2}s after boot", t.as_secs_f64()),
        None => log::info!("oneauto started (uptime unknown)"),
    }
    log_import_note(Path::new(IMPORT_NOTE));
    let (cert, key) = current_cert_paths(); // each session resolves it again
    log::info!("head-unit certificate {cert} / key {key} at start");
    let t = std::time::Instant::now();
    let mut loaded = settings::load(Path::new(SETTINGS_PATH));
    settings::at_start(&mut loaded); // pre2: the External DSP profile's start-up level (a min, nothing loaded)
    log::info!("settings loaded in {} ms", t.elapsed().as_millis());
    if loaded.perf.renderer != loaded.perf.effective() {
        log::warn!("perf: renderer {:?} asked for, but this build has only the software renderer", loaded.perf.renderer);
    }
    let isolate_decode = loaded.media.isolate_decode;
    let hub = SettingsHub::new(loaded, PathBuf::from(SETTINGS_PATH)); // the display, input, audio, mic and session threads share it
    // The display thread first, so the splash is drawn as early as it can be; the phone search
    // below runs alongside it, not after it.
    let (mut sink, rx) = PipelineSink::new();
    let size = ScreenSize::new();
    let published = size.clone();
    let first_commit = FirstCommit::new();
    let opened = first_commit.clone();
    let cursor = CursorPos::new(); // the mouse threads move it, the display thread draws it (R22)
    let drawn = cursor.clone();
    let outbox = Outbox::new(); // the input and mic threads, and the UI's Android Auto button, send through it
    let current = SessionProjection::new(); // touches are mapped with it, as the video is cropped (R31)
    let (router, ui_input) = Router::new(); // the display thread sets the screen, input follows it (R41)
    let native_focus = std::env::var("ONEAUTO_NATIVE_FOCUS").as_deref() != Ok("0"); // R40's fallback: M1's always projected
    // R112, R125: the wireless handle, set once ui-up is written; the UI pairs with it and shows its status.
    let (wireless, wireless_status) = (std::sync::Arc::new(OnceLock::new()), WirelessStatus::default());
    // M6 (Task 13): the media thread's ends: the media screens' and keys' commands, the sessions' events for the music
    // arbiter, the view it publishes, and the maintainer the keys follow (R159). It starts after the first frame, below.
    let (media_tx, media_rx) = std::sync::mpsc::sync_channel(32);
    let (media_events, media_events_rx) = MediaEvents::channel();
    let (media_status, music_owner) = (oneauto::ui::MediaStatus::default(), MusicOwner::default());
    // R151: a local video's frames and state, from the media thread to the display thread (empty until one plays).
    let local_video = oneauto::video::local::LocalVideoLink::default();
    // Tier 3: OBD-II telemetry; nothing runs until the Vehicle screen opens or ui-up says connect at start.
    let vehicle = Vehicle::new(VehicleConfig::default());
    let wired = vehicle.ignition(); // devices: the ignition from a GPIO input, for the power thread
    let button = vehicle.button(); // the power button, for its thread
    // N-1, tier 3: Wi-Fi internet; nothing runs before ui-up, and nothing at all while it is off.
    let net = oneauto::net::Net::default();
    // N-2, tier 3: the Software update page's worker; no thread until the page opens or "check when online" asks.
    let update = oneauto::update::UpdateLink::default();
    // The mixer's queue is made here: the spoken directions' voice (tier 3: no thread, no helper before its first prompt) and
    // the audio thread below share it.
    let (audio, audio_rx) = AudioSink::new();
    // Waits for the splash like audio; the mic setting or ONEAUTO_MIC names the device, else the first capture card.
    let mic = Mic::spawn(outbox.clone(), std::env::var("ONEAUTO_MIC").ok(), first_commit.clone(), Some(hub.clone()));
    let link = UiLink {
        router: router.clone(),
        input: ui_input,
        outbox: outbox.clone(),
        session: current.clone(),
        native_focus,
        hub: hub.clone(),
        diag: diag.clone(),
        wireless: wireless.clone(),
        wireless_status: wireless_status.clone(),
        media: display::run::MediaLink { cmds: Some(media_tx.clone()), status: media_status.clone(), video: local_video.clone(), owner: music_owner.clone() },
        vehicle: vehicle.clone(),
        net: net.clone(),
        update: update.clone(),
        speech: Some(std::sync::Arc::new(oneauto::speech::Voice::new(audio.clone(), &hub.get()))),
        mic: Some(mic.clone()),
    };
    let screen = std::thread::Builder::new()
        .name("display".into())
        .spawn(move || display::run::run(rx, published, opened, drawn, link))
        .expect("start the display thread");
    std::thread::spawn(move || display::run::watch(screen, |code| std::process::exit(code)));
    oneauto::diagnostics::spawn_helper(diag.clone()); // after the display: only the settings load comes before it (G1)
    // G1: audio starts once the splash is on screen, or after 3 s without a display; the sink's
    // bounded queue holds what a session sends meanwhile. The phone search does not wait.
    vehicle.radio().set_audio(audio.clone()); // f-radio: the radio's audio into the mixer, as local music's
    let (device, gate, audio_hub) = (audio::out::output_device(), first_commit.clone(), hub.clone());
    // R150, R151: the session flag and the device's rates shared with the media thread, and the media clock.
    let (out_shared, media_clock) = (audio::OutShared::default(), audio::MediaClock::default());
    let (shared, clock) = (out_shared.clone(), media_clock.clone());
    let start_audio = move || {
        if !gate.wait(SPLASH_WAIT) {
            log::warn!("no frame on screen within {SPLASH_WAIT:?}; starting audio anyway");
        }
        // The queue outlives a panic, so the session's audio still has somewhere to go. A new opener each restart.
        restarting("audio", || audio::out::run_with(&audio_rx, &device, Some(&audio_hub), shared.clone(), clock.clone(), Box::new(audio::out::open)))
    };
    std::thread::Builder::new().name("audio".into()).spawn(start_audio).expect("start the audio thread");
    // M6: the media thread, after the first frame like audio (G1); GStreamer only at the first play or a due resume.
    // O-3: Bluetooth music from the wireless side, or with ONEAUTO_BT_SIM=1 the simulated phone (no hardware).
    let bt_source: std::sync::Arc<dyn oneauto::audio::bt::BtSource> = match std::env::var("ONEAUTO_BT_SIM").as_deref() {
        Ok("1") => std::sync::Arc::new(oneauto::audio::bt::SimMusic::new(audio.clone())),
        _ => wireless.clone(),
    };
    let media_io = MediaIo {
        cmds: media_rx,
        cmd_tx: media_tx.clone(),
        events: media_events_rx,
        audio: audio.clone(),
        shared: out_shared,
        clock: media_clock,
        outbox: outbox.clone(),
        status: media_status,
        owner: music_owner.clone(),
        paths: Paths::default(),
        video: local_video,
        bt: bt_source,
        radio: Some(vehicle.radio().clone()), // g-batch: the assistant pauses it
    };
    let gate = first_commit.clone();
    // Decoder isolation: local audio files decode in oneauto-mediad (the image has it; `[media] isolate_decode = false`
    // or a build without it decodes in process). Read once, here: a change takes effect at the next boot.
    #[cfg(target_os = "linux")]
    let engine = if isolate_decode { oneauto::media::remote::isolating(oneauto::media::run::gstreamer(), oneauto::media::remote::Helper::image()) } else { oneauto::media::run::gstreamer() };
    #[cfg(not(target_os = "linux"))]
    let engine = {
        let _ = isolate_decode;
        oneauto::media::run::gstreamer()
    };
    let start_media = move || oneauto::media::run::run(gate, media_io, engine);
    std::thread::Builder::new().name("media".into()).spawn(start_media).expect("start the media thread");
    let metadata = diag.metadata.clone();
    let phone_at = diag.boot.phone_connected.clone();
    let cert_state = diag.cert.clone();
    // Touchscreens, mice and keyboards, once the splash is up like audio and mic.
    let (to_phone, screen_size, projection, gate, keys_hub, keys_vehicle) = (outbox.clone(), size.clone(), current.clone(), first_commit.clone(), hub.clone(), vehicle.clone());
    let start_input = move || {
        if !gate.wait(SPLASH_WAIT) {
            log::warn!("no frame on screen within {SPLASH_WAIT:?}; starting input anyway");
        }
        let send = move |c| {
            // f-radio: while the radio is the source, the transport keys are its own (as the display thread's routing).
            if let Some(r) = oneauto::radio::RadioCmd::from_media(&c).filter(|_| keys_vehicle.radio().is_source()) {
                return keys_vehicle.radio().command(r);
            }
            if media_tx.try_send(c).is_err() {
                log::warn!("media: the media thread took no key");
            }
        };
        let music = MusicKeys { owner: music_owner, send: std::sync::Arc::new(send) };
        input::devices::run(to_phone, screen_size, projection, cursor, router, keys_hub, Some(music))
    };
    std::thread::Builder::new().name("input-scan".into()).spawn(start_input).expect("start the input thread");
    let capture = std::env::var("ONEAUTO_CAPTURE").as_deref() == Ok("1");
    let mut splash = Some(sink.clone());
    // No listener until the wireless side opens one, so without Wi-Fi each round is USB only, as before M5.
    let mut phones = Phones::new(Box::new(PhoneFinder::default()));
    // R112: after the first frame (or SPLASH_WAIT without a display), the health layer starts (tier 2: the crash
    // counts, the watchdog), then ui-up tells the root launcher to bring up the radios, and the wireless thread starts,
    // unless the `wireless` setting is off (R126) or a crash loop put OneAuto in safe mode.
    let (gate, side, slot, wireless_hub, updates) = (first_commit.clone(), phones.wireless_side(), wireless.clone(), hub.clone(), update.clone());
    // M5b (RB8): a Bluetooth call plays on the mixer and takes the mic; nothing of it runs until a call.
    let call = std::sync::Arc::new(CarCall { audio: audio.clone(), mic: mic.clone() });
    let music_audio = audio.clone();
    let start_wireless = move || {
        let safe = oneauto::health::start_after(&gate, oneauto::health::Config::on_the_pi());
        let s = wireless_hub.get(); // load validated the country: it goes into hostapd.conf
        // N-2: a trial boot's healthy report (nothing outside a trial), and the once-a-boot check when online.
        oneauto::update::report_healthy(safe, s.audio_out.clone());
        if s.update_check_online {
            updates.check_when_online(&s.update_url);
        }
        let wireless = s.wireless && !safe;
        let internet = s.wifi_internet && !safe;
        match write_ui_up(Path::new(UI_UP), wireless, &s.wifi_country, s.hotspot_password == "start", internet) {
            Ok(()) => log::info!("{UI_UP} written"),
            Err(e) => log::warn!("{UI_UP}: {e}"),
        }
        if wireless {
            let music = std::sync::Arc::new(oneauto::audio::bt::CarMusic { audio: music_audio, request: oneauto::power::REQUEST_PATH.into() });
            let cfg = WirelessConfig { call_audio: Some(call), music_audio: Some(music), ..WirelessConfig::default() };
            let w = Wireless::spawn(cfg, side, wireless_status);
            w.after_cable(s.after_unplug != "reconnect"); // the display thread follows later changes
            let _ = slot.set(w);
        }
        vehicle.drive_settings(&s.drive); // devices: what is added starts with ui-up
        vehicle.can_settings(&s.can, &s.drive); // vehnet: likewise
        vehicle.ui_up(s.vehicle_connect_at_start);
        // M2: root starts the network helper only in a boot whose ui-up said internet=on; switched on later, it waits
        // for the next start-up (the Network page says so and offers it).
        net.ui_up(internet, internet, &s.wifi_country);
    };
    std::thread::Builder::new().name("ui-up".into()).spawn(start_wireless).expect("start the ui-up thread");
    // Tier 2: ignition, backlight and the clock, once the splash is up (docs/design/power-clock.md).
    oneauto::power::button::spawn(diag.power.clone(), button);
    oneauto::power::spawn(first_commit.clone(), hub.clone(), diag.power.clone(), audio.clone(), wired);
    loop {
        oneauto::health::SESSION.beat(); // a round: looking for a phone, or after a session; m1's reads beat within one
        let wait = run_once(
            || {
                let link = phones.connect();
                // The first round of looking for a phone is over, phone or not: leave the splash.
                if let Some(mut s) = splash.take() {
                    s.stop();
                }
                link
            },
            |link| {
                BootTimes::mark(&phone_at);
                session(link, &mut sink, capture, &size, &current, &outbox, &audio, &mic, &metadata, &hub, native_focus, &cert_state, &wireless, &media_events)
            },
        );
        oneauto::session::rest(&oneauto::health::SESSION, wait, sleep); // idle for the watchdog: a wait, not a hang
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env<'a>(vars: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| vars.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string())
    }
    fn files<'a>(present: &'a [&'a str]) -> impl Fn(&Path) -> bool + 'a {
        move |p| present.iter().any(|f| Path::new(f) == p)
    }
    fn pair(c: &str, k: &str) -> (String, String) {
        (c.to_string(), k.to_string())
    }
    const P3: [&str; 2] = ["/var/lib/oneauto/headunit.crt", "/var/lib/oneauto/headunit.key"];

    /// R88: a failed load raises Home's certificate message, and the next good load clears it.
    #[test]
    fn load_tls_flags_a_missing_certificate() {
        let state = AtomicU8::new(CERT_OK);
        assert!(load_tls("/nonexistent/headunit.crt", "/nonexistent/headunit.key", &state).is_err());
        assert_eq!(state.load(Relaxed), CERT_BAD);
        let fixtures = concat!(env!("CARGO_MANIFEST_DIR"), "/../aa-session/tests/fixtures");
        let (c, k) = (format!("{fixtures}/headunit-v1.crt"), format!("{fixtures}/headunit-v1.key.txt"));
        assert!(load_tls(&c, &k, &state).is_ok());
        assert_eq!(state.load(Relaxed), CERT_OK);
        // M10: a key of the same kind that is not the certificate's says so, not "missing".
        assert!(load_tls(&c, &format!("{fixtures}/other-rsa.key.txt"), &state).is_err());
        assert_eq!(state.load(Relaxed), CERT_MISMATCH);
    }

    /// R-I2: a FIFO planted at the data partition's pair or at the import note fails at once; the session thread never waits on it.
    #[test]
    fn a_fifo_on_data_never_blocks_a_session() {
        use rustix::fs::{CWD, FileType, Mode, mknodat};
        let d = std::env::temp_dir().join(format!("oneauto-main-fifo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        for f in ["headunit.crt", "headunit.key", "import-cert.txt"] {
            mknodat(CWD, d.join(f), FileType::Fifo, Mode::from_raw_mode(0o600), 0).unwrap();
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let p = d.clone();
        std::thread::spawn(move || {
            let state = AtomicU8::new(CERT_OK);
            let bad = load_tls(p.join("headunit.crt").to_str().unwrap(), p.join("headunit.key").to_str().unwrap(), &state).is_err();
            log_import_note(&p.join("import-cert.txt"));
            tx.send((bad, state.load(Relaxed))).unwrap();
        });
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(2)), Ok((true, CERT_BAD)));
    }

    #[test]
    fn import_note_is_taken_once() {
        let p = std::env::temp_dir().join(format!("oneauto-import-note-{}", std::process::id()));
        std::fs::write(&p, "oneauto-import-cert: imported\n").unwrap();
        log_import_note(&p);
        assert!(!p.exists());
        log_import_note(&p); // no note: nothing to do
    }

    #[test]
    fn cert_paths_data_pair_wins() {
        assert_eq!(cert_paths(env(&[]), files(&P3)), pair(P3[0], P3[1]));
    }

    #[test]
    fn cert_paths_one_data_file_is_etc() {
        assert_eq!(cert_paths(env(&[]), files(&P3[..1])), pair(CERT_PATH, KEY_PATH));
        assert_eq!(cert_paths(env(&[]), files(&P3[1..])), pair(CERT_PATH, KEY_PATH));
    }

    #[test]
    fn cert_paths_nothing_on_data_is_etc() {
        assert_eq!(cert_paths(env(&[]), files(&[])), pair(CERT_PATH, KEY_PATH));
    }

    #[test]
    fn cert_paths_env_overrides_both() {
        let vars = [("ONEAUTO_CERT", "/x.crt"), ("ONEAUTO_KEY", "/x.key")];
        assert_eq!(cert_paths(env(&vars), files(&P3)), pair("/x.crt", "/x.key"));
        assert_eq!(cert_paths(env(&vars), files(&[])), pair("/x.crt", "/x.key"));
    }

    #[test]
    fn cert_paths_empty_env_is_unset() {
        let vars = [("ONEAUTO_CERT", ""), ("ONEAUTO_KEY", "")];
        assert_eq!(cert_paths(env(&vars), files(&P3)), pair(P3[0], P3[1]));
        assert_eq!(cert_paths(env(&vars), files(&[])), pair(CERT_PATH, KEY_PATH));
    }
}
