// SPDX-License-Identifier: GPL-3.0-or-later
//! AAC for Bluetooth music (O-3, RB15): the phone's MPEG-4 LATM frames (A2DP 1.3 4.5.4: one `AudioMuxElement` with
//! its configuration in band, per packet) through GStreamer's FFmpeg AAC decoder, `avdec_aac_latm`, which the image
//! already has for local music (gst-libav, FFmpeg's LGPL `aac_latm` decoder). Each element goes in with a LOAS header
//! (ISO 14496-3 1.7.2, an 11-bit sync word and a 13-bit length), the framing that decoder reads.
//!
//! Tier 3: GStreamer is initialised at the first AAC stream. Unlike SBC this path allocates (a GStreamer buffer per
//! packet). M5 (security review 0.12.0): FFmpeg's decoder parses the phone's bytes here, in the restricted
//! `oneauto-btaudio` process (its own uid, no network), never in OneAuto's.

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app::{AppSink, AppSrc};
use oneauto_btmusic::Codec;

/// Decoded audio waits for the reader at most this long after each packet (the decoder runs on its own thread).
const PULL_WAIT: gst::ClockTime = gst::ClockTime::from_mseconds(5);

pub struct GstAac {
    pipeline: gst::Pipeline,
    src: AppSrc,
    sink: AppSink,
    errors: u64,
}

impl GstAac {
    /// A decoder for a stream at `rate`, its output interleaved stereo S16 at that rate; why not, without GStreamer or
    /// its AAC decoder.
    pub fn new(rate: u32) -> Result<GstAac, String> {
        gst::init().map_err(|e| format!("no GStreamer: {e}"))?;
        // The decoder wants framed LOAS with its rate and channels said (as aacparse would say them).
        let desc = format!(
            "appsrc name=src format=time caps=audio/mpeg,mpegversion=4,stream-format=loas,framed=true,rate={rate},channels=2 \
             ! avdec_aac_latm ! audioconvert ! audioresample ! audio/x-raw,format=S16LE,layout=interleaved,channels=2,rate={rate} \
             ! appsink name=sink sync=false"
        );
        let pipeline = gst::parse::launch(&desc).map_err(|e| format!("no AAC decoder (gst-libav's avdec_aac_latm): {e}"))?;
        let pipeline = pipeline.downcast::<gst::Pipeline>().map_err(|_| "not a pipeline".to_string())?;
        let src = pipeline.by_name("src").and_then(|e| e.downcast::<AppSrc>().ok()).ok_or("no appsrc")?;
        let sink = pipeline.by_name("sink").and_then(|e| e.downcast::<AppSink>().ok()).ok_or("no appsink")?;
        // A decoder that stops taking packets blocks the push (and so the stream's loop: its watchdog) instead of
        // queueing without end.
        src.set_max_bytes(256 * 1024);
        src.set_block(true);
        pipeline.set_state(gst::State::Playing).map_err(|e| format!("can't play: {e}"))?;
        Ok(GstAac { pipeline, src, sink, errors: 0 })
    }
}

impl Drop for GstAac {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

/// One `AudioMuxElement` with its LOAS header, or `None` past LOAS's 13-bit length.
pub fn loas(element: &[u8]) -> Option<Vec<u8>> {
    let n = element.len();
    (n > 0 && n < 1 << 13).then(|| [&[0x56, 0xe0 | (n >> 8) as u8, n as u8][..], element].concat())
}

impl Codec for GstAac {
    fn decode(&mut self, payload: &[u8], out: &mut dyn FnMut(&[i16])) {
        // shortcut: one packet is one AudioMuxElement (phones keep a frame under the MTU); join fragments by the RTP
        // marker if a phone is seen splitting them.
        // What the decoder has ready is taken whatever this payload is: it decodes on its own thread, a packet behind.
        let mut wait = gst::ClockTime::ZERO;
        match loas(payload).map(|f| self.src.push_buffer(gst::Buffer::from_slice(f))) {
            Some(Ok(_)) => wait = PULL_WAIT,
            _ => self.errors += 1,
        }
        while let Some(sample) = self.sink.try_pull_sample(wait) {
            wait = gst::ClockTime::ZERO;
            let Some(map) = sample.buffer().and_then(|b| b.map_readable().ok()) else { continue };
            let (pairs, _) = map.as_slice().as_chunks::<2>();
            // shortcut: a Vec per decoded chunk; decode into a buffer kept by the codec if this shows up in a profile.
            let pcm: Vec<i16> = pairs.iter().map(|&b| i16::from_le_bytes(b)).collect();
            out(&pcm);
        }
    }

    fn errors(&self) -> u64 {
        self.errors
    }

    fn name(&self) -> &'static str {
        "AAC"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loas_header_carries_the_length() {
        assert_eq!(loas(&[1, 2, 3]), Some(vec![0x56, 0xe0, 3, 1, 2, 3]));
        assert_eq!(loas(&[0; 300]).unwrap()[..3], [0x56, 0xe1, 0x2c]);
        assert_eq!(loas(&[]), None);
        assert_eq!(loas(&vec![0; 8192]), None);
    }
}
