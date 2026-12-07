// SPDX-License-Identifier: GPL-3.0-or-later
//! The engine with the simulator's dongle: tyres as oneauto-sensors gave them, the hand-over's statuses, a retune
//! inside the window, and everything off when OneAuto goes.

use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use oneauto_radio::arbiter::Mode;
use oneauto_radio::engine::{In, Out, spawn};
use oneauto_radio::proto::{Cmd, Event};
use oneauto_radio::sim::SimDongle;
use oneauto_sensors::chan::Line;

fn no_wait(_: Duration) {}

/// An engine whose DRM decoder is `dream` (a path that need not exist), in run directory `dir`.
fn spawn_with(dream: &std::path::Path, dir: &std::path::Path) -> (std::sync::mpsc::SyncSender<In>, Receiver<Out>) {
    let r = oneauto_radio::engine::spawn_with_dream(SimDongle::new(false), Some(no_wait), dream.to_string_lossy().into(), dir.into());
    std::thread::sleep(Duration::from_millis(100));
    r
}

/// The lines out until `until` matches one (or 10 s pass).
fn until(out: &Receiver<Out>, what: &str, f: impl Fn(&Event) -> bool) -> Vec<Event> {
    let end = Instant::now() + Duration::from_secs(10);
    let mut seen = Vec::new();
    while Instant::now() < end {
        if let Ok(Out::Line(l)) = out.recv_timeout(Duration::from_millis(100)) {
            let e = Event::decode(&l).unwrap_or_else(|| panic!("undecodable: {l}"));
            let done = f(&e);
            seen.push(e);
            if done {
                return seen;
            }
        }
    }
    panic!("no {what} in {seen:?}");
}

fn status(e: &Event, sensor: &str, state: &str) -> bool {
    matches!(e, Event::Sensor(Line::Status { sensor: s, state: st, .. }) if s == sensor && st == state)
}

#[test]
fn tyres_then_fm_then_a_retune_then_gone() {
    let (tx, out) = spawn(SimDongle::new(false), Some(no_wait));
    tx.send(In::Cmd(Cmd::Use { tyres: Some(false) })).unwrap();
    let seen = until(&out, "a tyre line", |e| matches!(e, Event::Sensor(Line::Tpms { .. })));
    assert!(seen.iter().any(|e| status(e, "radio", "switching")), "{seen:?}");
    assert!(seen.iter().any(|e| status(e, "tpms", "detected")), "{seen:?}");
    assert!(seen.iter().any(|e| status(e, "tpms", "data")), "{seen:?}");
    assert!(seen.iter().any(|e| matches!(e, Event::Sensor(Line::Tpms { id, .. }) if id == "Toyota-1c2d3e4f")));
    // The radio becomes the source and is heard: FM, in process.
    tx.send(In::Cmd(Cmd::Source(Some(Mode::Fm { hz: 98_300_000 })))).unwrap();
    tx.send(In::Cmd(Cmd::Audible(true))).unwrap();
    let seen = until(&out, "a signal report", |e| matches!(e, Event::Signal { .. }));
    assert!(seen.iter().any(|e| matches!(e, Event::Mode { name, hz: 98_300_000, .. } if name == "fm")), "{seen:?}");
    assert!(seen.iter().any(|e| status(e, "tpms", "detected")), "the tyres say where the dongle went: {seen:?}");
    // 100 kHz up: a retune, no switching.
    tx.send(In::Cmd(Cmd::Source(Some(Mode::Fm { hz: 98_400_000 })))).unwrap();
    let seen = until(&out, "the new mode", |e| matches!(e, Event::Mode { hz: 98_400_000, .. }));
    assert!(!seen.iter().any(|e| status(e, "radio", "switching")), "a retune: {seen:?}");
    // Paused: a gap, tyres again.
    tx.send(In::Cmd(Cmd::Audible(false))).unwrap();
    until(&out, "tyres at the gap", |e| matches!(e, Event::Mode { name, .. } if name == "tyres"));
    // OneAuto goes: off.
    tx.send(In::Gone).unwrap();
    until(&out, "off", |e| status(e, "radio", "off"));
}

#[test]
fn fm_plays_only_while_heard() {
    let (tx, out) = spawn(SimDongle::new(false), Some(no_wait));
    tx.send(In::Cmd(Cmd::Source(Some(Mode::Fm { hz: 98_300_000 })))).unwrap();
    tx.send(In::Cmd(Cmd::Audible(true))).unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    let mut frames = 0;
    while frames < 48_000 && Instant::now() < end {
        if let Ok(Out::Pcm(p)) = out.recv_timeout(Duration::from_millis(100)) {
            frames += p.len() / 2;
        }
    }
    assert!(frames >= 48_000, "a second of audio: {frames}");
    tx.send(In::Cmd(Cmd::Check(oneauto_radio::arbiter::TyreCheck::Off))).unwrap();
    tx.send(In::Cmd(Cmd::Audible(false))).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    while out.try_recv().is_ok() {}
    std::thread::sleep(Duration::from_millis(300));
    assert!(!std::iter::from_fn(|| out.try_recv().ok()).any(|o| matches!(o, Out::Pcm(_))), "paused: still tuned, silent");
}

#[test]
fn detect_answers_for_the_tyres() {
    let (tx, out) = spawn(SimDongle::new(false), Some(no_wait));
    tx.send(In::Cmd(Cmd::Detect)).unwrap();
    let seen = until(&out, "Detect's answer", |e| status(e, "tpms", "found"));
    assert!(matches!(seen.last(), Some(Event::Sensor(Line::Status { text, .. })) if text == "simulated RTL-SDR; rtl_433 ready"));
}

#[test]
fn a_scan_finds_the_band_and_a_seek_the_next_station() {
    let (tx, out) = spawn(SimDongle::new(false), Some(no_wait));
    tx.send(In::Cmd(Cmd::Source(Some(Mode::Fm { hz: 98_300_000 })))).unwrap();
    tx.send(In::Cmd(Cmd::Audible(true))).unwrap();
    tx.send(In::Cmd(Cmd::Scan)).unwrap();
    let seen = until(&out, "the scan's end", |e| matches!(e, Event::Scanned(_)));
    let found: Vec<u32> = seen.iter().filter_map(|e| if let Event::Found { hz, .. } = e { Some(*hz) } else { None }).collect();
    assert_eq!(found, [91_100_000, 93_500_000, 98_300_000, 100_100_000, 102_600_000, 104_000_000], "{seen:?}");
    assert!(matches!(seen.last(), Some(Event::Scanned(6))));
    until(&out, "FM again", |e| matches!(e, Event::Mode { name, .. } if name == "fm"));
    tx.send(In::Cmd(Cmd::Seek(true))).unwrap();
    let seen = until(&out, "the seek's end", |e| matches!(e, Event::Scanned(_)));
    assert!(seen.iter().any(|e| matches!(e, Event::Found { hz: 100_100_000, .. })), "{seen:?}");
    until(&out, "tuned there", |e| matches!(e, Event::Mode { hz: 100_100_000, .. }));
    tx.send(In::Cmd(Cmd::Source(Some(Mode::Fm { hz: 100_100_000 })))).unwrap();
    tx.send(In::Cmd(Cmd::Seek(false))).unwrap();
    let seen = until(&out, "the seek down", |e| matches!(e, Event::Scanned(_)));
    assert!(seen.iter().any(|e| matches!(e, Event::Found { hz: 98_300_000, .. })), "{seen:?}");
    // From the top of the band, up wraps to the bottom.
    tx.send(In::Cmd(Cmd::Source(Some(Mode::Fm { hz: 107_900_000 })))).unwrap();
    tx.send(In::Cmd(Cmd::Seek(true))).unwrap();
    let seen = until(&out, "the wrapped seek", |e| matches!(e, Event::Scanned(_)));
    assert!(seen.iter().any(|e| matches!(e, Event::Found { hz: 91_100_000, .. })), "{seen:?}");
}

#[test]
fn medium_wave_plays_and_a_scan_finds_it() {
    let (tx, out) = spawn(SimDongle::new(false), Some(no_wait));
    tx.send(In::Cmd(Cmd::Source(Some(Mode::Am { hz: 1_035_000 })))).unwrap();
    tx.send(In::Cmd(Cmd::Audible(true))).unwrap();
    let seen = until(&out, "a carrier", |e| matches!(e, Event::Signal { hz: 1_035_000, snr, .. } if *snr > 15.0));
    assert!(seen.iter().any(|e| matches!(e, Event::Mode { name, .. } if name == "am")));
    tx.send(In::Cmd(Cmd::Scan)).unwrap();
    let seen = until(&out, "the scan's end", |e| matches!(e, Event::Scanned(_)));
    let found: Vec<u32> = seen.iter().filter_map(|e| if let Event::Found { hz, .. } = e { Some(*hz) } else { None }).collect();
    assert_eq!(found, [648_000, 1_035_000], "{seen:?}");
    // Shortwave: the 31 m band's station, on its 5 kHz raster.
    tx.send(In::Cmd(Cmd::Source(Some(Mode::Am { hz: 9_650_000 })))).unwrap();
    tx.send(In::Cmd(Cmd::Scan)).unwrap();
    let seen = until(&out, "the 31 m scan", |e| matches!(e, Event::Scanned(_)));
    assert!(seen.iter().any(|e| matches!(e, Event::Found { hz: 9_870_000, .. })), "{seen:?}");
}

#[test]
fn the_spectrum_view_and_the_calibration() {
    let (tx, out) = spawn(SimDongle::new(false), Some(no_wait));
    tx.send(In::Cmd(Cmd::View(Some(Mode::Spectrum { hz: 98_000_000 })))).unwrap();
    let seen = until(&out, "a spectrum row", |e| matches!(e, Event::Spectrum { .. }));
    let Some(Event::Spectrum { hz, span, bins }) = seen.last() else { unreachable!() };
    assert_eq!((*hz, *span, bins.len()), (98_000_000, 2_400_000, 128));
    // 98.3 MHz: a quarter of the rate (300 kHz) above the centre is bin 64 + 16.
    let peak = (0..128).max_by_key(|&i| bins[i]).unwrap();
    assert!((79..=81).contains(&peak), "the station's bin: {peak}");
    tx.send(In::Cmd(Cmd::View(None))).unwrap();
    tx.send(In::Cmd(Cmd::Calibrate)).unwrap();
    let seen = until(&out, "the frequency correction", |e| matches!(e, Event::Cal { what, .. } if what == "ppm"));
    let noise = seen.iter().filter(|e| matches!(e, Event::Noise { mhz, .. } if *mhz != 98)).count();
    assert_eq!(noise, 26, "80 to 1100 MHz every 40 MHz (the FM windows only look for the station)");
    let steps: Vec<(f32, f32)> = seen.iter().filter_map(|e| if let Event::Cal { what, value, score } = e { (what == "fm" && *score < 900.0).then_some((*value, *score)) } else { None }).collect();
    assert!(steps.len() >= 8, "about 3 dB steps: {steps:?}");
    let best = seen.iter().find_map(|e| if let Event::Cal { what, value, score } = e { (what == "fm" && *score >= 900.0).then_some(*value) } else { None }).unwrap();
    let (lo, hi) = (steps.first().unwrap().1, steps.iter().map(|s| s.1).fold(f32::MIN, f32::max));
    assert!(hi > lo + 3.0 && best > 10.0 && best < 49.0, "the best gain is neither end: {best} {steps:?}");
    assert!(matches!(seen.last(), Some(Event::Cal { value, .. }) if value.abs() <= 2.0), "the simulator is on frequency: {:?}", seen.last());
}

#[test]
fn the_layers_bring_aircraft_and_vessels() {
    let (tx, out) = spawn(SimDongle::new(false), Some(no_wait));
    tx.send(In::Cmd(Cmd::Layers { aircraft: false, ships: true })).unwrap();
    let seen = until(&out, "a vessel", |e| matches!(e, Event::Target(t) if t.id == "419000456"));
    assert!(seen.iter().any(|e| matches!(e, Event::Mode { name, .. } if name == "ships")));
    tx.send(In::Cmd(Cmd::Layers { aircraft: true, ships: false })).unwrap();
    let seen = until(&out, "an aircraft", |e| matches!(e, Event::Target(t) if t.id == "800abc"));
    assert!(seen.iter().any(|e| matches!(e, Event::Mode { name, .. } if name == "aircraft")));
}

/// DRM without the decoder installed: the mode tunes (a medium-wave frequency, the narrow rate) and reports the
/// signal, saying it is not decoded.
#[test]
fn drm_without_dream_measures_and_says_so() {
    let (tx, out) = spawn_with(std::path::Path::new("/nonexistent/dream"), std::path::Path::new("/nonexistent"));
    tx.send(In::Cmd(Cmd::Source(Some(Mode::Drm { hz: 1_035_000 })))).unwrap();
    tx.send(In::Cmd(Cmd::Audible(true))).unwrap();
    let seen = until(&out, "a signal report", |e| matches!(e, Event::Signal { hz: 1_035_000, .. }));
    assert!(seen.iter().any(|e| matches!(e, Event::Mode { name, note, .. } if name == "drm" && note == oneauto_radio::arbiter::DRM_NOTE)), "{seen:?}");
    assert!(!std::iter::from_fn(|| out.try_recv().ok()).any(|o| matches!(o, Out::Pcm(_))), "no audio");
}

/// The hobby decoders through the engine with the simulated band: the APRS channel's packets and the sonde's frames,
/// from 8-bit I/Q through the real receivers (narrow FM, GFSK) to protocol lines.
#[test]
fn aprs_stations_and_a_radiosonde_are_decoded_from_simulated_iq() {
    let (tx, out) = spawn(SimDongle::new(false), Some(no_wait));
    tx.send(In::Cmd(Cmd::Source(Some(Mode::Aprs { hz: 145_825_000 })))).unwrap();
    tx.send(In::Cmd(Cmd::Audible(true))).unwrap();
    let seen = until(&out, "an APRS station", |e| matches!(e, Event::Station(s) if s.call == "VU3DEM-9"));
    assert!(seen.iter().any(|e| matches!(e, Event::Mode { name, .. } if name == "aprs")), "{seen:?}");
    assert!(matches!(seen.last(), Some(Event::Station(s)) if (s.lat - 13.0867).abs() < 1e-3 && s.comment.starts_with("OneAuto")), "{seen:?}");
    tx.send(In::Cmd(Cmd::Source(Some(Mode::Sonde { hz: 403_000_000 })))).unwrap();
    let seen = until(&out, "a radiosonde", |e| matches!(e, Event::Sonde(f) if f.serial == "N1230001"));
    let Some(Event::Sonde(f)) = seen.last() else { panic!() };
    assert!((f.lat - 13.2).abs() < 0.01 && (f.alt_m - 9000.0).abs() < 100.0, "{f:?}");
}

/// DRM with a stand-in for Dream (a script): the engine starts it, feeds it I/Q, and turns its screen and its audio
/// into protocol lines and PCM. (Decoding a DRM signal itself is not tested: no fixture exists.)
#[cfg(unix)]
#[test]
fn drm_with_a_decoder_reports_its_status_and_plays_its_audio() {
    let dir = std::env::temp_dir().join(format!("oneauto-drm-engine-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let fake = dir.join("dream");
    std::fs::write(dir.join("hdr"), oneauto_radio::drm::test_wav_header()).unwrap();
    std::fs::write(&fake, "#!/bin/sh\nprintf '\\033[H        IO:O  Time:O  Frame:O  FAC:O  SDC:O  MSC:O\\033[K\\n                        SNR: 15.0 dB\\033[K\\n       DRM Mode / Bandwidth: A / 10 kHz\\n\\nService:\\n>1 | 4001 | AIR TEST | EEP | Audio 20 kbps\\n\\nHello\\033[J'\n( cat \"$(dirname \"$0\")/hdr\"; head -c 4000 /dev/zero ) > \"$6\" &\nhead -c 100000 \"$4\" > /dev/null\nsleep 30\n").unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let (tx, out) = spawn_with(&fake, &dir);
    tx.send(In::Cmd(Cmd::Source(Some(Mode::Drm { hz: 1_035_000 })))).unwrap();
    tx.send(In::Cmd(Cmd::Audible(true))).unwrap();
    let seen = until(&out, "the decoder's status", |e| matches!(e, Event::Drm(s) if s.label == "AIR TEST" && s.snr == Some(15.0)));
    assert!(seen.iter().any(|e| matches!(e, Event::Mode { name, note, .. } if name == "drm" && note.is_empty())), "{seen:?}");
    let mut pcm = 0;
    let end = Instant::now() + Duration::from_secs(5);
    while pcm == 0 && Instant::now() < end {
        if let Ok(Out::Pcm(p)) = out.recv_timeout(Duration::from_millis(100)) {
            pcm += p.len();
        }
    }
    assert!(pcm > 0, "the decoder's audio reaches the sink");
    tx.send(In::Gone).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A decoder script `body` in a fresh directory, with the WAV header file beside it.
#[cfg(unix)]
fn decoder(tag: &str, body: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("oneauto-drm-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("hdr"), oneauto_radio::drm::test_wav_header()).unwrap();
    let fake = dir.join("dream");
    std::fs::write(&fake, format!("#!/bin/sh\n{body}")).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    (fake, dir)
}

/// A decoder that dies is "stopped", not "not installed" (which would send the user to install what is installed).
#[cfg(unix)]
#[test]
fn a_crashed_decoder_says_stopped_not_missing() {
    let (fake, dir) = decoder("crash", "sleep 1\nexit 1\n");
    let (tx, out) = spawn_with(&fake, &dir);
    tx.send(In::Cmd(Cmd::Source(Some(Mode::Drm { hz: 1_035_000 })))).unwrap();
    tx.send(In::Cmd(Cmd::Audible(true))).unwrap();
    let seen = until(&out, "the stopped note", |e| matches!(e, Event::Mode { name, note, .. } if name == "drm" && note == oneauto_radio::arbiter::DRM_STOPPED));
    assert!(!seen.iter().any(|e| matches!(e, Event::Mode { note, .. } if note.contains("not installed"))), "{seen:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The simulator, but the tyre decoder refuses to start while `fail` is set.
struct Flaky(SimDongle, std::sync::Arc<std::sync::atomic::AtomicBool>);

impl oneauto_radio::engine::Dongle for Flaky {
    fn present(&mut self) -> Result<String, String> {
        self.0.present()
    }
    fn has(&self, bin: &str) -> bool {
        self.0.has(bin)
    }
    fn start(&mut self, bin: &'static str, args: &[String]) -> std::io::Result<oneauto_radio::engine::Worker> {
        if bin.ends_with("rtl_433") && self.1.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(std::io::Error::other("refused"));
        }
        self.0.start(bin, args)
    }
    fn aircraft_json(&mut self) -> Option<Vec<u8>> {
        self.0.aircraft_json()
    }
}

/// Leaving DRM for a mode whose worker will not start must still stop Dream (it used to keep running unseen).
#[cfg(unix)]
#[test]
fn a_failed_start_after_drm_stops_the_decoder() {
    let (fake, dir) = decoder("spawnerr", "echo $$ > \"$(dirname \"$0\")/pid\"\nprintf '\\033[H IO:O FAC:O SDC:O MSC:O\\033[J'\nsleep 30\n");
    let fail = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (tx, out) = oneauto_radio::engine::spawn_with_dream(Flaky(SimDongle::new(false), fail.clone()), Some(no_wait), fake.to_string_lossy().into(), dir.clone());
    tx.send(In::Cmd(Cmd::Source(Some(Mode::Drm { hz: 1_035_000 })))).unwrap();
    tx.send(In::Cmd(Cmd::Audible(true))).unwrap();
    until(&out, "the decoder's status", |e| matches!(e, Event::Drm(_)));
    let pid: i32 = std::fs::read_to_string(dir.join("pid")).unwrap().trim().parse().unwrap();
    // SAFETY: signal 0 only tests for the pid's existence.
    assert_eq!(unsafe { libc::kill(pid, 0) }, 0, "running");
    fail.store(true, std::sync::atomic::Ordering::SeqCst);
    tx.send(In::Cmd(Cmd::Use { tyres: Some(false) })).unwrap();
    tx.send(In::Cmd(Cmd::Source(None))).unwrap();
    until(&out, "the failed start", |e| status(e, "tpms", "absent"));
    std::thread::sleep(Duration::from_millis(500));
    // SAFETY: as above. The shell is killed and reaped by the engine, so the pid is gone.
    assert_ne!(unsafe { libc::kill(pid, 0) }, 0, "Dream still runs");
    let _ = std::fs::remove_dir_all(&dir);
}
