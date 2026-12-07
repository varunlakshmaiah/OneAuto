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
/// `flip` is the reverse camera's (mirror, flip): the clips stay as the camera gives them, the shared appsink branch (the
/// reverse view's picture while recording) is turned as the `[camera]` settings say, as the reverse pipeline would.
/// The shared picture is 640x360, not the reverse view's own 720p: the price of opening the camera once for both.
pub fn dash_pipeline(device: &str, s: &Settings, audio: Option<&str>, (mirror, flip): (bool, bool)) -> Result<String, String> {
    if !oneauto_camera::valid_device(device) {
        return Err(if device.is_empty() { "no camera found".into() } else { format!("{device:?} is not a camera device") });
    }
    let (w, h) = if s.hd { (1920, 1080) } else { (1280, 720) };
    let src = oneauto_camera::source_desc(device, true, (w, h)).ok_or("the camera is not chosen yet (automatic is resolved first)")?;
    let dir = oneauto_camera::flip_dir(mirror, flip);
    let turn = if dir == "identity" { String::new() } else { format!("videoflip video-direction={dir} ! ") };
    let mut d = format!(
        "{src} ! videoconvert ! videoscale ! video/x-raw,format=NV12,width={w},height={h},framerate=30/1 ! tee name=t \
         t. ! queue max-size-buffers=8 leaky=downstream ! v4l2h264enc extra-controls=\"controls,video_bitrate={},h264_i_frame_period=30,h264_profile=4,h264_level=11\" ! h264parse config-interval=-1 ! mux.video \
         t. ! queue max-size-buffers=1 leaky=downstream ! videoscale ! video/x-raw,width=640,height=360 ! {turn}videoconvert ! video/x-raw,format=I420 ! appsink name={} max-buffers=2 drop=true sync=false \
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
        let p = dash_pipeline("csi", &s, None, (false, false)).unwrap();
        assert!(p.starts_with("libcamerasrc ! video/x-raw,width=1280,height=720,framerate=30/1 ! videoconvert"), "{p}");
        for part in ["v4l2h264enc", "h264_i_frame_period=30", "video_bitrate=6000000", "muxer-factory=mpegtsmux", "max-size-time=60000000000", "appsink name=cam", "splitmuxsink name=mux"] {
            assert!(p.contains(part), "{part} in {p}");
        }
        assert!(!p.contains("alsasrc") && !p.contains("decodebin") && !p.contains("videoflip"), "no sound unless asked, no auto-plugging, no turn");
        let usb = dash_pipeline("/dev/video0", &Settings { hd: true, segment_s: 120, ..s.clone() }, None, (false, false)).unwrap();
        assert!(usb.starts_with("v4l2src device=/dev/video0 ! image/jpeg ! v4l2jpegdec ! videoconvert") && usb.contains("width=1920,height=1080") && usb.contains("video_bitrate=12000000") && usb.contains("max-size-time=120000000000"));
        assert_eq!(s.segment_bytes(), 6_000_000 / 8 * 60);
    }

    #[test]
    fn sound_and_devices_are_checked_before_they_reach_the_parser() {
        let s = Settings::default();
        assert!(dash_pipeline("csi", &s, Some("plughw:1,0"), (false, false)).unwrap().contains("alsasrc device=plughw:1,0 ! audio/x-raw,rate=48000,channels=1 ! audioconvert ! audioresample ! voaacenc"));
        assert!(dash_pipeline("csi", &s, Some("plughw:CARD=Device,DEV=0"), (false, false)).is_ok(), "the Sound setting's card name");
        for bad in ["", "hw:1 ! filesink location=/x", "a b", "x\"y", &"a".repeat(40)] {
            assert!(dash_pipeline("csi", &s, Some(bad), (false, false)).is_err(), "{bad:?}");
        }
        for bad in ["", "auto", "/dev/video0 ! fakesink", "../x"] {
            assert!(dash_pipeline(bad, &s, None, (false, false)).is_err(), "{bad:?}");
        }
    }

    /// The reverse view reads the recording's appsink while recording, so that branch (and only that one: the clips are as
    /// the camera gives them) is mirrored and flipped as the reverse camera's settings say.
    #[test]
    fn the_shared_branch_is_mirrored_and_flipped_but_the_recording_is_not() {
        let s = Settings::default();
        for ((m, f), dir) in [((true, false), "horiz"), ((false, true), "vert"), ((true, true), "180")] {
            let p = dash_pipeline("/dev/video0", &s, None, (m, f)).unwrap();
            let (rec, shared) = p.split_once("t. ! queue max-size-buffers=1").unwrap();
            assert!(shared.contains(&format!("videoscale ! video/x-raw,width=640,height=360 ! videoflip video-direction={dir} ! videoconvert")), "{dir}: {p}");
            assert!(!rec.contains("videoflip"), "the clip is not turned: {p}");
        }
        let hd = dash_pipeline("csi", &Settings { hd: true, ..s }, None, (false, false)).unwrap();
        assert!(hd.starts_with("libcamerasrc ! video/x-raw,width=1920,height=1080,framerate=30/1 !"), "the CSI camera gives 1080p itself: {hd}");
    }
}
