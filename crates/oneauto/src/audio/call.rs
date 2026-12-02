// SPDX-License-Identifier: GPL-3.0-or-later
//! A Bluetooth call's audio in OneAuto (docs/design/bluetooth-calls-and-music.md 4.4, RB8): the bridge's 16 kHz downlink goes to the
//! mixer's `Call` stream, and the call takes the mic thread's tap. Tier 3: nothing here runs until a call's SCO link.

use std::sync::mpsc::SyncSender;

use aa_wireless::CallAudio;

use super::mic::Mic;
use super::{AudioSink, Stream};

pub struct CarCall {
    pub audio: AudioSink,
    pub mic: Mic,
}

impl CallAudio for CarCall {
    fn start(&self) {
        self.audio.start(Stream::Call);
    }
    fn play(&self, pcm: &[i16]) {
        self.mic.far(pcm);
        self.audio.data(Stream::Call, pcm.iter().flat_map(|s| s.to_le_bytes()).collect());
    }
    fn stop(&self) {
        self.audio.stop(Stream::Call);
    }
    fn mic(&self, tap: Option<SyncSender<Vec<i16>>>) {
        self.mic.call(tap);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::AudioMsg;
    use crate::outbox::Outbox;
    use crate::screen::FirstCommit;

    #[test]
    fn the_call_plays_on_its_own_stream() {
        let (audio, rx) = AudioSink::new();
        let call = CarCall { audio, mic: Mic::spawn(Outbox::new(), Some("null".into()), FirstCommit::new(), None) };
        call.start();
        call.play(&[1, -2]);
        call.stop();
        let got: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        assert_eq!(got, [AudioMsg::Start(Stream::Call), AudioMsg::Data(Stream::Call, vec![1, 0, 0xfe, 0xff]), AudioMsg::Stop(Stream::Call)]);
    }
}
