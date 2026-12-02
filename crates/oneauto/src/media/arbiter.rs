// SPDX-License-Identifier: GPL-3.0-or-later
//! One music source at a time (R149): local music, the phone's over Android Auto, or Bluetooth music (O-3). Pure: the session's events and the player's in,
//! what to do about them out; the media thread carries them out.

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::time::{Duration, Instant};

/// How long the phone gets to stop its music after the unsolicited focus loss, before the pause key.
const LOSS_GRACE: Duration = Duration::from_secs(1);
/// R149's fallback key: `KEYCODE_MEDIA_PAUSE`.
pub const MEDIA_PAUSE_KEY: u32 = 127;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Owner {
    None,
    Phone,
    Local,
    /// O-3: a phone's A2DP stream (a phone or tablet without Android Auto, or another phone than the one projecting).
    Bluetooth,
    /// f-radio (0.12 integration): the radio, through the local stream. When another source takes the music the display
    /// thread, which watches `MusicOwner`, stops the radio (its station kept).
    Radio,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArbIn {
    /// Local music starts or resumes: a tap, a media key while Local owns, or resume at start.
    LocalPlay,
    LocalPause,
    LocalStop,
    /// The phone's audio focus request, by type: 1 gain, 2 and 3 transient (prompts), 4 release.
    PhoneFocus(i32),
    /// The phone's media channel started (true) or stopped.
    PhoneMedia(bool),
    /// A voice session (control id 17) started or ended.
    Voice(bool),
    /// A session came up (after service discovery) or ended.
    Session(bool),
    /// O-3: a Bluetooth music stream started playing (true) or stopped.
    Bluetooth(bool),
    /// f-radio (0.12 integration): the radio starts playing (a pause keeps it the maintainer, as local's).
    Radio,
    Tick(Instant),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArbOut {
    /// `aa_channels::audio_focus_loss_message`, through the outbox.
    SendFocusLoss,
    /// `MEDIA_PAUSE_KEY` down and up, through the outbox.
    SendMediaPause,
    /// Pause local music, keeping its position.
    PauseLocal,
    ResumeLocal,
    /// `AudioSink::phone_media_muted`.
    MutePhoneMedia(bool),
    /// A session came up while local plays: if its rate is not 48 kHz, rebuild the pipeline at the position at 48 kHz.
    Rebuild48k,
    /// O-3: AVRCP pause or play to the Bluetooth music phone.
    PauseBluetooth,
    ResumeBluetooth,
    /// g-batch: the voice assistant started (true) or ended while the radio has the music: `Radio::voice` pauses it
    /// and resumes it (a pause the maintainer made stays).
    RadioVoice(bool),
}

#[derive(Debug)]
pub struct Arbiter {
    owner: Owner,
    /// Local music is playing (not paused).
    playing: bool,
    session: bool,
    phone_media: bool,
    /// A voice session paused local music: its end resumes it.
    voice_paused: bool,
    /// The focus loss was sent: `None` until the next tick dates it.
    loss_sent: bool,
    loss_at: Option<Instant>,
    /// O-3: Bluetooth music streams now.
    bt_playing: bool,
}

impl Default for Arbiter {
    fn default() -> Self {
        Arbiter { owner: Owner::None, playing: false, session: false, phone_media: false, voice_paused: false, loss_sent: false, loss_at: None, bt_playing: false }
    }
}

impl Arbiter {
    pub fn owner(&self) -> Owner {
        self.owner
    }

    pub fn step(&mut self, i: ArbIn) -> Vec<ArbOut> {
        match i {
            ArbIn::LocalPlay if self.owner == Owner::Local && self.playing => vec![],
            ArbIn::LocalPlay => {
                let mut out = if self.owner == Owner::Local { vec![] } else { vec![ArbOut::MutePhoneMedia(true)] };
                // Local music taken up yields nothing to Bluetooth: Bluetooth pauses (the phone keeps its place).
                if self.owner == Owner::Bluetooth && self.bt_playing {
                    out.push(ArbOut::PauseBluetooth);
                }
                (self.owner, self.playing, self.voice_paused) = (Owner::Local, true, false);
                if self.session {
                    out.push(self.focus_loss());
                }
                out
            }
            ArbIn::LocalPause => {
                (self.playing, self.voice_paused) = (false, false);
                vec![]
            }
            ArbIn::LocalStop => {
                self.playing = false;
                self.take_from_local(Owner::None)
            }
            // A gain is the phone taking the music back; a transient (a prompt, the assistant) only ducks (spec 7.7).
            ArbIn::PhoneFocus(1) => self.phone_takes(),
            ArbIn::PhoneFocus(_) => vec![],
            ArbIn::PhoneMedia(on) => {
                self.phone_media = on;
                if on { self.phone_takes() } else { vec![] }
            }
            ArbIn::Voice(true) if self.owner == Owner::Bluetooth && self.bt_playing => {
                self.voice_paused = true;
                vec![ArbOut::PauseBluetooth]
            }
            ArbIn::Voice(false) if self.voice_paused && self.owner == Owner::Bluetooth => {
                self.voice_paused = false;
                vec![ArbOut::ResumeBluetooth]
            }
            ArbIn::Voice(true) if self.owner == Owner::Local && self.playing => {
                (self.playing, self.voice_paused) = (false, true);
                vec![ArbOut::PauseLocal]
            }
            ArbIn::Voice(false) if self.voice_paused && self.owner == Owner::Local => {
                (self.playing, self.voice_paused) = (true, false);
                vec![ArbOut::ResumeLocal]
            }
            ArbIn::Voice(on) if self.owner == Owner::Radio => vec![ArbOut::RadioVoice(on)],
            ArbIn::Voice(_) => vec![],
            // The new session's mixer is not muted yet; the phone is told only while local plays.
            ArbIn::Session(true) => {
                self.session = true;
                match (self.owner, self.playing) {
                    (Owner::Local, true) => vec![ArbOut::MutePhoneMedia(true), self.focus_loss(), ArbOut::Rebuild48k],
                    (Owner::Local, false) => vec![ArbOut::MutePhoneMedia(true)],
                    // O-3: another phone's Bluetooth music plays on; the projecting phone is told it hasn't the music.
                    (Owner::Bluetooth, _) if self.bt_playing => vec![ArbOut::MutePhoneMedia(true), self.focus_loss()],
                    (Owner::Bluetooth, _) => vec![ArbOut::MutePhoneMedia(true)],
                    (Owner::Radio, _) => vec![ArbOut::MutePhoneMedia(true), self.focus_loss()],
                    _ => vec![],
                }
            }
            // A session's end never starts local music.
            ArbIn::Session(false) => {
                (self.session, self.phone_media, self.loss_sent, self.loss_at) = (false, false, false, None);
                if self.owner == Owner::Phone {
                    self.owner = Owner::None;
                }
                vec![]
            }
            // O-3: the newest to start playing has the music: local pauses, Android Auto's phone loses its focus.
            ArbIn::Bluetooth(true) => {
                self.bt_playing = true;
                self.newest(Owner::Bluetooth)
            }
            // f-radio: the same rule for the radio.
            ArbIn::Radio => self.newest(Owner::Radio),
            // A pause on the phone or in the car: Bluetooth keeps the music (as local's pause keeps it).
            ArbIn::Bluetooth(false) => {
                self.bt_playing = false;
                vec![]
            }
            ArbIn::Tick(now) => {
                if !self.loss_sent {
                    return vec![];
                }
                let at = *self.loss_at.get_or_insert(now);
                if now.saturating_duration_since(at) < LOSS_GRACE {
                    return vec![];
                }
                (self.loss_sent, self.loss_at) = (false, None);
                if self.phone_media && matches!(self.owner, Owner::Local | Owner::Bluetooth | Owner::Radio) { vec![ArbOut::SendMediaPause] } else { vec![] }
            }
        }
    }

    fn focus_loss(&mut self) -> ArbOut {
        (self.loss_sent, self.loss_at) = (true, None);
        ArbOut::SendFocusLoss
    }

    /// The newest source to start playing has the music (O-3): local or Bluetooth music pauses where it is, Android
    /// Auto's phone is told it lost the music and its media is muted.
    fn newest(&mut self, to: Owner) -> Vec<ArbOut> {
        if self.owner == to {
            return vec![];
        }
        let mut out = if matches!(self.owner, Owner::None | Owner::Phone) { vec![ArbOut::MutePhoneMedia(true)] } else { vec![] };
        if self.owner == Owner::Local && self.playing {
            out.push(ArbOut::PauseLocal);
        }
        if self.owner == Owner::Bluetooth && self.bt_playing {
            out.push(ArbOut::PauseBluetooth);
        }
        (self.owner, self.playing, self.voice_paused) = (to, false, false);
        if self.session {
            out.push(self.focus_loss());
        }
        out
    }

    /// The phone takes the music: local pauses where it is (R149).
    fn phone_takes(&mut self) -> Vec<ArbOut> {
        if self.owner == Owner::Radio {
            (self.owner, self.voice_paused, self.loss_sent) = (Owner::Phone, false, false);
            return vec![ArbOut::MutePhoneMedia(false)];
        }
        if self.owner == Owner::Bluetooth {
            let mut out = if self.bt_playing { vec![ArbOut::PauseBluetooth] } else { vec![] };
            out.push(ArbOut::MutePhoneMedia(false));
            (self.owner, self.voice_paused, self.loss_sent) = (Owner::Phone, false, false);
            return out;
        }
        if self.owner != Owner::Local {
            self.owner = Owner::Phone;
            return vec![];
        }
        let mut out = if self.playing { vec![ArbOut::PauseLocal] } else { vec![] };
        (self.playing, self.voice_paused, self.loss_sent) = (false, false, false);
        out.extend(self.take_from_local(Owner::Phone));
        out
    }

    fn take_from_local(&mut self, to: Owner) -> Vec<ArbOut> {
        let was = std::mem::replace(&mut self.owner, to);
        if was == Owner::Local { vec![ArbOut::MutePhoneMedia(false)] } else { vec![] }
    }
}

/// The session's events for the arbiter, over a bounded channel: never blocks the session (as `AudioSink`).
#[derive(Clone)]
pub struct MediaEvents(SyncSender<ArbIn>);

impl MediaEvents {
    pub fn channel() -> (MediaEvents, Receiver<ArbIn>) {
        let (tx, rx) = sync_channel(64);
        (MediaEvents(tx), rx)
    }

    pub fn send(&self, i: ArbIn) {
        // Full only with 64 events waiting: the media thread is stuck. Gone: there is no local music to arbitrate.
        if let Err(TrySendError::Full(i)) = self.0.try_send(i) {
            log::error!("media thread stuck: {i:?} was lost");
        }
    }
}

/// The music owner, published by the media thread for the media keys (R159).
#[derive(Clone, Default)]
pub struct MusicOwner(Arc<AtomicU8>);

impl MusicOwner {
    pub fn get(&self) -> Owner {
        match self.0.load(Relaxed) {
            1 => Owner::Phone,
            2 => Owner::Local,
            3 => Owner::Bluetooth,
            4 => Owner::Radio,
            _ => Owner::None,
        }
    }

    pub fn set(&self, o: Owner) {
        self.0.store(o as u8, Relaxed);
    }
}
