// SPDX-License-Identifier: GPL-3.0-or-later
//! The recording's GStreamer description: the camera (the reverse camera's own source text), the Pi 4's hardware H.264
//! encoder (`v4l2h264enc`, /dev/video11 of bcm2835-codec), `splitmuxsink` cutting MPEG-TS segments, and a second branch
//! into the same `appsink name=cam` the reverse view reads, so the camera is opened once and serves both.
//!
//! MPEG-TS is the container because it has no index to write at the end: every packet stands alone, so a power cut
//! costs the packets not yet on the drive and the file plays up to there. (An MP4 needs its `moov` at the end; the
//! fragmented kind survives too, but needs more muxer code to be trusted and no player here needs it.)

use crate::Settings;

/// Video bits per second.
pub fn bitrate(s: &Settings) -> u64 {
    if s.hd { 12_000_000 } else { 6_000_000 }
}

/// An ALSA device name for the microphone: letters, digits and `:,_-=` only (`plughw:CARD=id,DEV=0`) (the setting is a file the maintainer can edit).
pub fn valid_audio(d: &str) -> bool {
    !d.is_empty() && d.len() <= 32 && d.bytes().all(|b| b.is_ascii_alphanumeric() || b":,_-=".contains(&b))
}

/// The description for `device` (already resolved: not "auto"), with `audio` the microphone's ALSA name if sound is on.
pub fn dash_pipeline(device: &str, s: &Settings, audio: Option<&str>) -> Result<String, String> {
    if !oneauto_camera::valid_device(device) {
        return Err(if device.is_empty() { "no camera found".into() } else { format!("{device:?} is not a camera device") });
    }
    let src = oneauto_camera::source_desc(device, true).ok_or("the camera is not chosen yet (automatic is resolved first)")?;
    let (w, h) = if s.hd { (1920, 1080) } else { (1280, 720) };
    let mut d = format!(
        "{src} ! videoconvert ! videoscale ! video/x-raw,format=NV12,width={w},height={h},framerate=30/1 ! tee name=t \
         t. ! queue max-size-buffers=8 leaky=downstream ! v4l2h264enc extra-controls=\"controls,video_bitrate={},h264_i_frame_period=30,h264_profile=4,h264_level=11\" ! h264parse config-interval=-1 ! mux.video \
         t. ! queue max-size-buffers=1 leaky=downstream ! videoscale ! video/x-raw,width=640,height=360 ! videoconvert ! video/x-raw,format=I420 ! appsink name={} max-buffers=2 drop=true sync=false \
         splitmuxsink name=mux muxer-factory=mpegtsmux max-size-time={} async-finalize=false",
        bitrate(s),
        oneauto_camera::SINK,
        u64::from(s.segment_s) * 1_000_000_000
    );
    if let Some(a) = audio {
        if !valid_audio(a) {
            return Err(format!("{a:?} is not a sound device"));
        }
        d += &format!(" alsasrc device={a} ! audio/x-raw,rate=48000,channels=1 ! audioconvert ! audioresample ! voaacenc bitrate=64000 ! aacparse ! queue ! mux.audio_0");
    }
    Ok(d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pipeline_records_ts_segments_and_feeds_the_reverse_view() {
        let s = Settings::default();
        let p = dash_pipeline("csi", &s, None).unwrap();
        assert!(p.starts_with("libcamerasrc ! video/x-raw,width=1280,height=720,framerate=30/1 ! videoconvert"), "{p}");
        for part in ["v4l2h264enc", "h264_i_frame_period=30", "video_bitrate=6000000", "muxer-factory=mpegtsmux", "max-size-time=60000000000", "appsink name=cam", "splitmuxsink name=mux"] {
            assert!(p.contains(part), "{part} in {p}");
        }
        assert!(!p.contains("alsasrc") && !p.contains("decodebin"), "no sound unless asked, no auto-plugging");
        let usb = dash_pipeline("/dev/video0", &Settings { hd: true, segment_s: 120, ..s.clone() }, None).unwrap();
        assert!(usb.starts_with("v4l2src device=/dev/video0 ! image/jpeg ! v4l2jpegdec ! videoconvert") && usb.contains("width=1920,height=1080") && usb.contains("video_bitrate=12000000") && usb.contains("max-size-time=120000000000"));
        assert_eq!(s.segment_bytes(), 6_000_000 / 8 * 60);
    }

    #[test]
    fn sound_and_devices_are_checked_before_they_reach_the_parser() {
        let s = Settings::default();
        assert!(dash_pipeline("csi", &s, Some("plughw:1,0")).unwrap().contains("alsasrc device=plughw:1,0 ! audio/x-raw,rate=48000,channels=1 ! audioconvert ! audioresample ! voaacenc"));
        assert!(dash_pipeline("csi", &s, Some("plughw:CARD=Device,DEV=0")).is_ok(), "the Sound setting's card name");
        for bad in ["", "hw:1 ! filesink location=/x", "a b", "x\"y", &"a".repeat(40)] {
            assert!(dash_pipeline("csi", &s, Some(bad)).is_err(), "{bad:?}");
        }
        for bad in ["", "auto", "/dev/video0 ! fakesink", "../x"] {
            assert!(dash_pipeline(bad, &s, None).is_err(), "{bad:?}");
        }
    }
}
