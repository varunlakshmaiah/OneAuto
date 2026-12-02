// SPDX-License-Identifier: GPL-3.0-or-later
//! R152: which decoder a video stream gets (pure). H.264 and 8-bit HEVC go to the Pi's hardware blocks when they fit
//! them, everything else to a software decoder, and software is refused above 1920×1088 (either way round: a phone's
//! portrait 1080×1920 is the same number of macroblocks). Tier 3: used only once a video is opened.

/// A video stream as the parser's caps describe it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StreamInfo {
    /// "h264", "hevc", "mpeg4", "vp9"…: `pipeline::stream_info`'s names.
    pub codec: String,
    /// The caps' profile ("high", "main-10"), if they give one.
    pub profile: Option<String>,
    /// "4:2:0", "4:2:2"…, if the caps give it.
    pub chroma: Option<String>,
    pub bits: u8,
    pub w: u32,
    pub h: u32,
    pub fps: (i32, i32),
    pub par: (i32, i32),
}

#[derive(Debug, PartialEq)]
pub enum VideoPath {
    /// `h264parse ! v4l2h264dec`, the Android Auto path's pieces (bcm2835-codec).
    HwH264,
    /// `h265parse ! v4l2slh265dec` (rpi-hevc-dec, R153).
    HwHevc,
    /// The software decoder element; `max-threads=3`, its thread at nice 5.
    Soft(&'static str),
}

/// What the H.264 block takes (R152; bcm2835-codec's V4L2 profile menu, R95).
const H264_PROFILES: [&str; 4] = ["constrained-baseline", "baseline", "main", "high"];

/// Fits `long`×`short` in either orientation.
fn fits(s: &StreamInfo, long: u32, short: u32) -> bool {
    s.w.max(s.h) <= long && s.w.min(s.h) <= short
}

/// R152's choice. `hevc_hw`: `v4l2slh265dec` is registered (the module and R153's plugin, with a device).
pub fn video_path(s: &StreamInfo, hevc_hw: bool) -> Result<VideoPath, String> {
    let plain = s.bits == 8 && s.chroma.as_deref().is_none_or(|c| c == "4:2:0");
    match s.codec.as_str() {
        "h264" if plain && s.profile.as_deref().is_some_and(|p| H264_PROFILES.contains(&p)) && fits(s, 1920, 1088) => return Ok(VideoPath::HwH264),
        "hevc" if hevc_hw && plain && fits(s, 4096, 2304) => return Ok(VideoPath::HwHevc),
        _ => {}
    }
    let element = soft_decoder(&s.codec).ok_or_else(|| not_supported(&s.codec))?;
    if !fits(s, 1920, 1088) {
        return Err(format!("{}×{} is too large for software decoding on the Pi", s.w, s.h));
    }
    Ok(VideoPath::Soft(element))
}

/// gst-libav's element per codec: the FFmpeg decoders R162 and R115 keep. H.263 is there because FFmpeg's MPEG-4
/// decoder needs it; VC-1/WMV, Flash, MS-MPEG4 and Theora were dropped for the system partition (R115), and AV1 waits
/// for Phase 3's dav1d.
fn soft_decoder(codec: &str) -> Option<&'static str> {
    Some(match codec {
        "h264" => "avdec_h264",
        "hevc" => "avdec_h265",
        "mpeg4" => "avdec_mpeg4",
        "h263" => "avdec_h263",
        "mpeg1" => "avdec_mpeg1video",
        "mpeg2" => "avdec_mpeg2video",
        "vp8" => "avdec_vp8",
        "vp9" => "avdec_vp9",
        _ => return None,
    })
}

/// R115: why a video can't be played, by a name people know: "format not supported: VC-1 video".
pub fn not_supported(codec: &str) -> String {
    let label = match codec {
        "vc1" => "VC-1",
        "wmv1" | "wmv2" | "wmv3" => "WMV",
        "flv1" | "vp6f" => "Flash",
        "msmpeg4v1" | "msmpeg4v2" => "MS-MPEG4",
        "msmpeg4v3" => "DivX 3",
        "theora" => "Theora",
        "av1" => "AV1",
        "hevc" => "HEVC",
        other => return format!("format not supported: {} video", other.to_uppercase()),
    };
    format!("format not supported: {label} video")
}
