// SPDX-License-Identifier: GPL-3.0-or-later
//! M6 Task 16: R152's decoder choice, and the SAND128 modifier the HEVC block's frames need on vc4 (R153). Pure.

use oneauto::media::vchoice::{StreamInfo, VideoPath, video_path};
use oneauto::video::decode::sand128_with_height;

fn s(codec: &str, profile: Option<&str>, bits: u8, chroma: &str, w: u32, h: u32) -> StreamInfo {
    StreamInfo { codec: codec.into(), profile: profile.map(Into::into), chroma: Some(chroma.into()), bits, w, h, fps: (30, 1), par: (1, 1) }
}

#[test]
fn video_path_table() {
    use VideoPath::*;
    let h264 = |p, bits, chroma, w, h| video_path(&s("h264", Some(p), bits, chroma, w, h), true);
    assert_eq!(h264("high", 8, "4:2:0", 1920, 1080), Ok(HwH264), "high 1080p60");
    assert_eq!(h264("main", 8, "4:2:0", 1280, 720), Ok(HwH264));
    assert_eq!(h264("constrained-baseline", 8, "4:2:0", 640, 360), Ok(HwH264));
    assert_eq!(h264("high", 8, "4:2:0", 1920, 1088), Ok(HwH264), "the full-height clip");
    assert_eq!(h264("high", 8, "4:2:0", 1080, 1920), Ok(HwH264), "a phone's portrait video");
    assert_eq!(h264("high-10", 10, "4:2:0", 1920, 1080), Ok(Soft("avdec_h264")), "Hi10P");
    assert_eq!(h264("high-4:2:2", 8, "4:2:2", 1920, 1080), Ok(Soft("avdec_h264")), "4:2:2");
    assert!(h264("high", 8, "4:2:0", 3840, 2160).is_err_and(|e| e.contains("too large for software decoding")), "4K H.264: refused");
    assert_eq!(video_path(&StreamInfo { profile: None, ..s("h264", None, 8, "4:2:0", 640, 360) }, true), Ok(Soft("avdec_h264")), "no profile");

    let hevc = |p, bits, hw, w, h| video_path(&s("hevc", Some(p), bits, "4:2:0", w, h), hw);
    assert_eq!(hevc("main", 8, true, 3840, 2160), Ok(HwHevc), "8-bit 4K");
    assert_eq!(hevc("main", 8, true, 4096, 2304), Ok(HwHevc));
    assert_eq!(hevc("main-10", 10, true, 1920, 1080), Ok(Soft("avdec_h265")), "10-bit: software (R153)");
    assert_eq!(hevc("main", 8, false, 1920, 1080), Ok(Soft("avdec_h265")), "no v4l2slh265dec");
    assert!(hevc("main", 8, false, 3840, 2160).is_err(), "4K without the block");
    assert!(hevc("main-10", 10, true, 3840, 2160).is_err(), "4K 10-bit");

    assert_eq!(video_path(&s("vp9", Some("0"), 8, "4:2:0", 1920, 1080), true), Ok(Soft("avdec_vp9")));
    assert!(video_path(&s("vp9", Some("0"), 8, "4:2:0", 3840, 2160), true).is_err(), "VP9 4K refused");
    for (codec, element) in [("mpeg4", "avdec_mpeg4"), ("mpeg2", "avdec_mpeg2video"), ("mpeg1", "avdec_mpeg1video"), ("vp8", "avdec_vp8"), ("h263", "avdec_h263")] {
        assert_eq!(video_path(&s(codec, None, 8, "4:2:0", 720, 576), true), Ok(Soft(element)), "{codec}");
    }
    // R115: the rarely used formats have no decoder in the image; each says so, by a name people know.
    for (codec, label) in [
        ("vc1", "VC-1"), ("wmv1", "WMV"), ("wmv2", "WMV"), ("wmv3", "WMV"), ("flv1", "Flash"), ("vp6f", "Flash"), ("msmpeg4v1", "MS-MPEG4"),
        ("msmpeg4v2", "MS-MPEG4"), ("msmpeg4v3", "DivX 3"), ("theora", "Theora"), ("av1", "AV1"), ("prores", "PRORES"),
    ] {
        assert_eq!(video_path(&s(codec, None, 8, "4:2:0", 720, 576), true), Err(format!("format not supported: {label} video")), "{codec}");
    }
}

/// `DRM_FORMAT_MOD_BROADCOM_SAND128_COL_HEIGHT(v)` = `fourcc_mod_broadcom_code(4, v)` (drm_fourcc.h): the height in
/// bits 8 to 55, the vendor (7) above, the code (4) below.
#[test]
fn sand128_col_height_modifier() {
    const SAND128: u64 = 0x0700_0000_0000_0004;
    assert_eq!(sand128_with_height(SAND128, 1632), 0x0700_0000_0006_6004);
    assert_eq!(sand128_with_height(SAND128, 0), SAND128);
    assert_eq!(sand128_with_height(sand128_with_height(SAND128, 96), 1632), 0x0700_0000_0006_6004, "an old height is replaced");
    assert_eq!(sand128_with_height(SAND128, u32::MAX) >> 56, 7, "the vendor survives any height");
}
