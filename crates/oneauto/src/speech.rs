// SPDX-License-Identifier: GPL-3.0-or-later
//! Offline spoken directions, OneAuto's side (crate `oneauto-speech`): the guidance engine hands a manoeuvre and the
//! distance to it to `Voice`, which says it once, in the user's units, through the audio sink's Speech stream: the one
//! the phone's own guidance prompts use, which the mixer already ducks the music under (`Mixer::fill`), so there is no
//! second audio path. Tier 3: the player thread and the helper (root starts it on the first prompt, `Request::StartSpeech`)
//! exist only after the first prompt, and not at all with `[speech] voice = false`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use oneauto_speech::navtypes::Maneuver;
use oneauto_speech::phrases::{self, Language, Units};
use oneauto_speech::proto::SOCKET;
use oneauto_speech::queue::{Priority, Prompt, Pushed};
use oneauto_speech::speaker::{HelperClient, Output, REAL_TIME, Speaker};

use crate::audio::{AudioSink, Stream};
use crate::settings::Settings;
use crate::units::Dist;

/// The audio sink's Speech stream as the speaker's output (16 kHz mono S16LE, which is what the mixer takes).
struct SpeechStream(AudioSink);

impl Output for SpeechStream {
    fn start(&self) {
        self.0.start(Stream::Speech);
    }
    fn data(&self, pcm: Vec<u8>) {
        self.0.data(Stream::Speech, pcm);
    }
    fn stop(&self) {
        self.0.stop(Stream::Speech);
    }
}

pub struct Voice {
    speaker: Speaker,
    /// The prompts' language, `[speech] language` (a tag of `phrases::for_lang`); changes with the setting.
    tag: std::sync::Mutex<&'static str>,
}

/// The user's distance unit, as the phrases take it.
pub fn units_of(d: Dist) -> Units {
    match d {
        Dist::Km => Units::Metric,
        Dist::Mi => Units::Imperial,
    }
}

impl Voice {
    /// The image's: the helper's socket, root asked for it on demand through the power FIFO.
    pub fn new(audio: AudioSink, s: &Settings) -> Voice {
        Voice::with(Box::new(move || Box::new(HelperClient::new(PathBuf::from(SOCKET), Box::new(ask_root)))), Arc::new(SpeechStream(audio)), s)
    }

    pub fn with(make: Box<dyn FnOnce() -> Box<dyn oneauto_speech::speaker::Renderer> + Send>, out: Arc<dyn Output>, s: &Settings) -> Voice {
        let speaker = Speaker::new(make, out, REAL_TIME, s.speech.voice, s.speech.volume);
        Voice { speaker, tag: std::sync::Mutex::new(phrases::for_lang(&s.speech.language).map_or("en", |l| l.tag())) }
    }

    /// The language now: its phrases and the voice's tag (English where the setting names none).
    fn lang(&self) -> (&'static dyn Language, &'static str) {
        let tag = *self.tag.lock().unwrap_or_else(|e| e.into_inner());
        (phrases::for_lang(tag).unwrap_or(&phrases::English), tag)
    }

    /// The settings changed: voice on or off, and the level.
    pub fn apply(&self, s: &Settings) {
        self.speaker.configure(s.speech.voice, s.speech.volume);
        *self.tag.lock().unwrap_or_else(|e| e.into_inner()) = phrases::for_lang(&s.speech.language).map_or("en", |l| l.tag());
    }

    /// Manoeuvre `m`, `to_m` metres ahead, at `speed_mps`: said when it is within its first stage, once per stage.
    pub fn maneuver(&self, m: &Maneuver, to_m: f64, speed_mps: f64) -> Option<Pushed> {
        let (lang, tag) = self.lang();
        let said = phrases::for_maneuver(lang, m, to_m, speed_mps, units_of(crate::units::cur().dist))?;
        Some(self.speaker.say(Prompt::of(said, tag)))
    }

    /// "Recalculating", at once: it cuts guidance for the route that is gone.
    pub fn recalculating(&self) -> Pushed {
        let (lang, tag) = self.lang();
        let mut p = Prompt::of(phrases::recalculating(lang), tag);
        p.priority = Priority::Urgent;
        self.speaker.say(p)
    }

    /// "You have arrived" (the guidance's `Prompt::Arrived`), at once.
    pub fn arrived(&self) -> Pushed {
        let (lang, tag) = self.lang();
        let text = lang.now(oneauto_speech::navtypes::Turn::Arrive, None);
        self.speaker.say(Prompt::of(phrases::Spoken { key: "arrived".into(), text, stage: phrases::Stage::Now }, tag))
    }

    /// An intermediate stop was reached, at once.
    pub fn stop_reached(&self) -> Pushed {
        let (lang, tag) = self.lang();
        let mut p = Prompt::of(phrases::stop_reached(lang), tag);
        p.priority = Priority::Urgent;
        self.speaker.say(p)
    }

    /// Over the posted limit (`limit_kmh`, said in the speed unit the user chose).
    pub fn speeding(&self, limit_kmh: u16) -> Pushed {
        let shown = crate::units::cur().speed(f64::from(limit_kmh)).round() as u16;
        let (lang, tag) = self.lang();
        self.speaker.say(Prompt::of(phrases::speeding(lang, shown), tag))
    }

    /// The route ended or was cancelled: nothing more is said.
    pub fn cancel(&self) {
        self.speaker.cancel();
    }

    pub fn started(&self) -> bool {
        self.speaker.started()
    }
}

fn ask_root() {
    let _ = crate::power::request(Path::new(crate::power::REQUEST_PATH), crate::power::Request::StartSpeech);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::AudioMsg;
    use oneauto_speech::navtypes::Turn;
    use oneauto_speech::proto::Pcm;
    use oneauto_speech::speaker::Renderer;

    struct Tone;
    impl Renderer for Tone {
        fn render(&mut self, _: &str, _: &str) -> Result<Pcm, String> {
            Ok(Pcm { rate: 16_000, samples: vec![1000; 1600] })
        }
    }

    fn maneuver() -> Maneuver {
        Maneuver { turn: Turn::Left, at: 3, distance_m: 0.0, street: Some("MG Road".into()) }
    }

    /// The prompt goes to the mixer's Speech stream, started and stopped around its PCM at the setting's level, which
    /// is the stream that ducks the music; and the second ask for the same stage is not said.
    #[test]
    fn a_prompt_plays_on_the_speech_stream_once() {
        let (audio, rx) = AudioSink::new();
        let mut s = Settings::default();
        s.speech.volume = 50;
        let v = Voice::with(Box::new(|| Box::new(Tone)), Arc::new(SpeechStream(audio)), &s);
        assert!(!v.started(), "nothing before the first prompt");
        assert_eq!(v.maneuver(&maneuver(), 5_000.0, 14.0), None, "too far: not even queued");
        assert!(!v.started());
        assert_eq!(v.maneuver(&maneuver(), 400.0, 14.0), Some(Pushed::Queued));
        assert_eq!(v.maneuver(&maneuver(), 390.0, 14.0), Some(Pushed::Duplicate));
        std::thread::sleep(std::time::Duration::from_millis(500));
        let got: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        let first = 500i16.to_le_bytes();
        assert_eq!(got.first(), Some(&AudioMsg::Start(Stream::Speech)));
        assert_eq!(got.last(), Some(&AudioMsg::Stop(Stream::Speech)));
        let pcm: Vec<u8> = got.iter().filter_map(|m| if let AudioMsg::Data(Stream::Speech, d) = m { Some(d.clone()) } else { None }).flatten().collect();
        assert_eq!(pcm.len(), 3200, "one 100 ms prompt of 1600 samples, once");
        assert_eq!(&pcm[..2], &first, "at 50 %");
    }

    #[test]
    fn switched_off_nothing_starts_and_the_distance_unit_follows_the_setting() {
        let (audio, rx) = AudioSink::new();
        let mut s = Settings::default();
        s.speech.voice = false;
        let v = Voice::with(Box::new(|| Box::new(Tone)), Arc::new(SpeechStream(audio)), &s);
        assert_eq!(v.maneuver(&maneuver(), 400.0, 14.0), Some(Pushed::Duplicate));
        assert!(!v.started() && rx.try_recv().is_err());
        assert_eq!((units_of(Dist::Km), units_of(Dist::Mi)), (Units::Metric, Units::Imperial));
        s.speech.voice = true;
        v.apply(&s);
        assert_eq!(v.maneuver(&maneuver(), 400.0, 14.0), Some(Pushed::Queued));
        v.cancel();
    }
}
