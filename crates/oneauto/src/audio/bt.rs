// SPDX-License-Identifier: GPL-3.0-or-later
//! Bluetooth music in OneAuto (O-3): the A2DP stream's feed goes to the mixer, which plays it as music, and the media
//! thread's view of it (`BtSource`): the wireless side's, or the simulated phone's (`SimMusic`, `ONEAUTO_BT_SIM=1`).
//! Tier 3: nothing here runs until a phone streams (or the simulator is asked for).

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use aa_wireless::{MusicAudio, MusicCmd, MusicView, Track, Wireless};
use oneauto_btmusic::Feed;

use super::AudioSink;

/// Where the media thread finds Bluetooth music, and sends its controls.
pub trait BtSource: Send + Sync {
    fn music(&self) -> Option<MusicView>;
    fn send(&self, c: MusicCmd);
}

impl BtSource for OnceLock<Wireless> {
    fn music(&self) -> Option<MusicView> {
        self.get().and_then(Wireless::music)
    }
    fn send(&self, c: MusicCmd) {
        match self.get() {
            Some(w) => w.music_cmd(c),
            None => log::info!("music: no Bluetooth for {c:?}"),
        }
    }
}

const SIM_TRACKS: [(&str, u64); 3] = [("Simulated song", 200_000), ("Second simulated song", 180_000), ("Third simulated song", 240_000)];
const SIM_RATE: u32 = 44_100;

/// `ONEAUTO_BT_SIM=1`: a phone that streams Bluetooth music, with no hardware: a tune through a real feed into the
/// mixer (the phone's clock 200 ppm fast, its packets in 20 ms bursts), AVRCP's track and status, and its play, pause,
/// stop, next and previous. Badged: its name is "Simulated phone".
pub struct SimMusic {
    audio: AudioSink,
    state: Arc<Mutex<Sim>>,
}

#[derive(Default)]
struct Sim {
    playing: bool,
    track: usize,
    /// The position when it last started or paused, and since when it runs.
    pos_ms: u64,
    since: Option<Instant>,
    feed: Option<Feed>,
    stop: Option<Arc<AtomicBool>>,
}

impl SimMusic {
    pub fn new(audio: AudioSink) -> SimMusic {
        log::info!("music: the simulated Bluetooth phone (ONEAUTO_BT_SIM)");
        let m = SimMusic { audio, state: Arc::default() };
        m.send(MusicCmd::Play);
        m
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Sim> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The simulated phone's sender: 20 ms of the track's tune at a time, a little fast, until `stop`.
fn sim_send(feed: Feed, track: usize, stop: Arc<AtomicBool>) {
    let (start, mut sent) = (Instant::now(), 0u64);
    let hz = [440.0, 554.4, 659.3][track % 3];
    while !stop.load(Relaxed) {
        let due = (start.elapsed().as_secs_f64() * f64::from(SIM_RATE) * 1.000_2) as u64;
        let pcm: Vec<i16> = (sent..due).flat_map(|i| [((i as f64 * hz / f64::from(SIM_RATE) * std::f64::consts::TAU).sin() * 6000.0) as i16; 2]).collect();
        feed.push(&pcm);
        sent = due;
        std::thread::sleep(Duration::from_millis(20));
    }
    feed.end();
}

impl BtSource for SimMusic {
    fn music(&self) -> Option<MusicView> {
        let s = self.lock();
        let (title, duration_ms) = SIM_TRACKS[s.track];
        let pos = (s.pos_ms + s.since.map_or(0, |t| t.elapsed().as_millis() as u64)) % duration_ms;
        Some(MusicView {
            address: "00:00:00:00:00:00".into(),
            format: "SBC · 44.1 kHz".into(),
            streaming: s.playing,
            stats: s.feed.as_ref().map(Feed::stats).unwrap_or_default(),
            name: "Simulated phone".into(),
            app: "Simulator".into(),
            status: if s.playing { "playing" } else { "paused" }.into(),
            track: Track { title: title.into(), artist: "OneAuto".into(), album: "Bluetooth demo".into(), duration_ms },
            position_ms: pos,
            volume: None,
            volume_seq: 0,
        })
    }

    fn send(&self, c: MusicCmd) {
        let mut s = self.lock();
        let pos = s.pos_ms + s.since.map_or(0, |t| t.elapsed().as_millis() as u64);
        match c {
            MusicCmd::Play if !s.playing => {
                let (feed, stop) = (Feed::new(SIM_RATE), Arc::new(AtomicBool::new(false)));
                let (f, t, h) = (feed.clone(), s.track, stop.clone());
                if std::thread::Builder::new().name("bt-sim".into()).spawn(move || sim_send(f, t, h)).is_ok() {
                    self.audio.bluetooth(Some(feed.clone()));
                    (s.playing, s.since, s.feed, s.stop) = (true, Some(Instant::now()), Some(feed), Some(stop));
                }
            }
            MusicCmd::Pause | MusicCmd::Stop if s.playing => {
                s.stop.take().iter().for_each(|h| h.store(true, Relaxed));
                self.audio.bluetooth(None);
                (s.playing, s.pos_ms, s.since) = (false, if c == MusicCmd::Stop { 0 } else { pos }, None);
            }
            MusicCmd::Next | MusicCmd::Previous => {
                let n = SIM_TRACKS.len();
                s.track = if c == MusicCmd::Next { (s.track + 1) % n } else { (s.track + n - 1) % n };
                (s.pos_ms, s.since) = (0, s.since.map(|_| Instant::now()));
            }
            MusicCmd::SeekBy(ms) => s.pos_ms = (pos as i64 + ms).max(0) as u64,
            _ => {}
        }
    }
}

pub struct CarMusic {
    pub audio: AudioSink,
    /// Root's request FIFO (oneauto-power), to start the decoder process.
    pub request: std::path::PathBuf,
}

impl MusicAudio for CarMusic {
    fn start(&self, feed: Feed) {
        self.audio.bluetooth(Some(feed));
    }
    fn stop(&self) {
        self.audio.bluetooth(None);
    }
    /// gst-libav is in the image (the FFmpeg AAC decoder local music uses) and the decoder process that runs it: files'
    /// presence, nothing loaded.
    fn aac_offered(&self) -> bool {
        std::path::Path::new(GST_LIBAV).exists() && std::path::Path::new(super::btaudio::BINARY).exists()
    }
    /// M5: decoded in the restricted oneauto-btaudio process, never here.
    fn decode(&self, transport: std::os::fd::OwnedFd, config: oneauto_btmusic::caps::Config, feed: Feed) -> Result<Box<dyn aa_wireless::Decoding>, String> {
        super::btaudio::decode(std::path::Path::new(oneauto_btaudio::SOCKET), &self.request, transport, config, feed)
    }
}

/// gst-libav on the image (Buildroot's GStreamer plugin directory).
const GST_LIBAV: &str = "/usr/lib/gstreamer-1.0/libgstlibav.so";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::AudioMsg;

    /// The simulator plays through a feed, pauses, skips tracks: what Now Playing and the mixer get with no phone.
    #[test]
    fn the_simulated_phone_plays_pauses_and_skips() {
        let (audio, rx) = AudioSink::new();
        let sim = SimMusic::new(audio);
        let m = sim.music().unwrap();
        assert_eq!((m.streaming, m.track.title.as_str(), m.name.as_str()), (true, "Simulated song", "Simulated phone"));
        let Ok(AudioMsg::Bluetooth(Some(feed))) = rx.try_recv() else { panic!("a feed for the mixer") };
        std::thread::sleep(Duration::from_millis(200));
        assert!(feed.stats().fill_ms >= 100, "{:?}", feed.stats());
        sim.send(MusicCmd::Next);
        assert_eq!(sim.music().unwrap().track.title, "Second simulated song");
        sim.send(MusicCmd::Pause);
        assert_eq!(rx.try_recv().ok(), Some(AudioMsg::Bluetooth(None)));
        assert!(!sim.music().unwrap().streaming);
    }

    #[test]
    fn the_stream_reaches_the_audio_thread() {
        let (audio, rx) = AudioSink::new();
        let feed = Feed::new(44_100);
        let m = CarMusic { audio, request: "/nonexistent".into() };
        m.start(feed.clone());
        m.stop();
        let got: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        assert_eq!(got, [AudioMsg::Bluetooth(Some(feed)), AudioMsg::Bluetooth(None)]);
    }
}
