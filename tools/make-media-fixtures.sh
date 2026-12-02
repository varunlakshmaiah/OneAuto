#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# The CI audio and video fixtures for M6 (plan, "Sample media for CI"): synthetic, from FFmpeg's lavfi sources, licence-clean,
# made at test time and never committed. tools/ci.sh runs it into /target/media-fixtures when this script changes.
# The lossless files are made from one PCM source per rate, also written as raw S32LE (src-<rate>.s32) for the
# tests to compare against: 16-bit content at 44.1 kHz, 24-bit at the higher rates.
# Usage: tools/make-media-fixtures.sh DIR
set -euo pipefail
d=${1:?usage: $0 DIR}
mkdir -p "$d"
ff() { ffmpeg -v error -nostdin -y "$@"; }
# Two seconds of stereo, a different tone per channel (a swap shows) and a little noise (the low bits matter).
tones='0.5*sin(2*PI*440*t)+0.01*(2*random(0)-1)|0.5*sin(2*PI*660*t)+0.01*(2*random(1)-1)'

src() { # name rate bits
  ff -f lavfi -i "aevalsrc=$tones:s=$2:d=2" -c:a "pcm_s$3le" "$d/src-$1.wav"
  ff -i "$d/src-$1.wav" -f s32le -c:a pcm_s32le "$d/src-$1.s32"
}
src 44k1 44100 16
src 88k2 88200 24
src 96k 96000 24
src 176k4 176400 24
src 192k 192000 24

cp "$d/src-44k1.wav" "$d/pcm-s16-44k1.wav"
cp "$d/src-96k.wav" "$d/pcm-s24-96k.wav"
ff -i "$d/src-44k1.wav" -c:a pcm_s16be "$d/pcm-s16-44k1.aiff"
ff -i "$d/src-44k1.wav" -c:a flac "$d/flac-s16-44k1.flac"
for r in 88k2 96k 176k4 192k; do
  ff -i "$d/src-$r.wav" -c:a flac -sample_fmt s32 -bits_per_raw_sample 24 "$d/flac-s24-$r.flac"
done
ff -i "$d/src-44k1.wav" -c:a alac "$d/alac-s16-44k1.m4a"
ff -i "$d/src-96k.wav" -c:a alac -sample_fmt s32p "$d/alac-s24-96k.m4a"

# Lossy, from the 44.1 kHz source; an MP3 with ID3v2 tags and a cover.
ff -f lavfi -i "color=c=red:s=64x64" -frames:v 1 "$d/cover.png"
ff -i "$d/src-44k1.wav" -i "$d/cover.png" -map 0:a -map 1:v -c:a libmp3lame -b:a 128k -c:v copy -disposition:v attached_pic \
  -id3v2_version 3 -metadata title="Fixture Tone" -metadata artist="OneAuto CI" -metadata album="Synthetic" "$d/mp3-128.mp3"
ff -i "$d/src-44k1.wav" -c:a aac -b:a 128k "$d/aac-lc.m4a"
# O-12: embedded covers in the other two tag kinds, each its own colour: a FLAC PICTURE block (green) and an MP4 covr
# atom (blue); the MP3's ID3 APIC above is red.
ff -f lavfi -i "color=c=lime:s=64x64" -frames:v 1 "$d/cover-green.png"
ff -f lavfi -i "color=c=blue:s=64x64" -frames:v 1 "$d/cover-blue.png"
ff -i "$d/src-44k1.wav" -i "$d/cover-green.png" -map 0:a -map 1:v -c:a flac -c:v copy -disposition:v attached_pic "$d/art-flac.flac"
ff -i "$d/src-44k1.wav" -i "$d/cover-blue.png" -map 0:a -map 1:v -c:a aac -b:a 128k -c:v copy -disposition:v attached_pic "$d/art-aac.m4a"
ff -i "$d/src-44k1.wav" -c:a aac -b:a 128k -f adts "$d/aac-lc.aac"
ff -i "$d/src-44k1.wav" -c:a libvorbis "$d/vorbis.ogg"
ff -i "$d/src-44k1.wav" -c:a libopus "$d/opus.opus"
ff -i "$d/src-44k1.wav" -c:a wmav2 "$d/wmav2.wma"
# 5.1 at 48 kHz, downmixed to stereo by the pipeline.
six='0.3*sin(2*PI*300*t)|0.3*sin(2*PI*400*t)|0.3*sin(2*PI*500*t)|0.03*sin(2*PI*60*t)|0.3*sin(2*PI*600*t)|0.3*sin(2*PI*700*t)'
ff -f lavfi -i "aevalsrc=$six:s=48000:d=2:c=5.1" -c:a ac3 "$d/ac3-51.ac3"
ff -i "$d/ac3-51.ac3" -c:a eac3 "$d/eac3-51.eac3"
ff -i "$d/ac3-51.ac3" -c:a dca -strict -2 "$d/dts-51.dts"

# Gapless (R150): one 2 s sine split at a sample that is no MP3 frame boundary (1152), each half encoded alone by
# LAME, whose tag holds the encoder delay and padding (FFmpeg's "Lavc" tag is not read by GStreamer's parser).
ff -f lavfi -i "sine=f=440:r=44100:d=2" -ac 2 "$d/gapless-src.wav"
ff -i "$d/gapless-src.wav" -af "atrim=end_sample=44223" "$d/gapless-1.wav"
ff -i "$d/gapless-src.wav" -af "atrim=start_sample=44223,asetpts=PTS-STARTPTS" "$d/gapless-2.wav"
for i in 1 2; do lame --quiet -b 192 "$d/gapless-$i.wav" "$d/gapless-$i.mp3" && rm "$d/gapless-$i.wav"; done

# Video (Phase 2, Tasks 16-19): 2 s of testsrc2 at 640x360 and 30 fps with a 440 Hz tone, one key frame a second
# (-g 30) so a key-unit seek has somewhere to land. Small and quick: the set's video part is about 2 MB.
vid="testsrc2=s=640x360:r=30:d=2"
tone="sine=f=440:r=48000:d=2"
vv() { # out video-codec-args... (with the tone as AAC unless the args say otherwise)
  o=$1; shift
  ff -f lavfi -i "$vid" -f lavfi -i "$tone" -shortest -g 30 "$@" "$d/$o"
}
vv h264-high-360p.mp4 -c:v libx264 -profile:v high -pix_fmt yuv420p -c:a aac
vv h264-main-360p.mov -c:v libx264 -profile:v main -pix_fmt yuv420p -c:a aac
vv h264.ts -c:v libx264 -pix_fmt yuv420p -c:a aac -f mpegts
vv h264.flv -c:v libx264 -pix_fmt yuv420p -c:a aac
vv h264.avi -c:v libx264 -pix_fmt yuv420p -c:a libmp3lame
vv h264-hi10p.mkv -c:v libx264 -profile:v high10 -pix_fmt yuv420p10le -c:a aac
vv hevc-main.mp4 -c:v libx265 -x265-params log-level=error -pix_fmt yuv420p -tag:v hvc1 -c:a aac
vv hevc-main10.mkv -c:v libx265 -x265-params log-level=error -pix_fmt yuv420p10le -c:a aac
vv mpeg4-xvid.avi -c:v mpeg4 -vtag xvid -q:v 4 -c:a libmp3lame
vv msmpeg4v3.avi -c:v msmpeg4 -c:a libmp3lame
vv mpeg2.ts -c:v mpeg2video -c:a mp2 -f mpegts
vv mpeg2.mpg -c:v mpeg2video -c:a mp2 -f mpeg
vv vp8.webm -c:v libvpx -b:v 300k -c:a libvorbis
vv vp9.webm -c:v libvpx-vp9 -b:v 300k -deadline realtime -c:a libopus
vv theora.ogv -c:v libtheora -q:v 5 -c:a libvorbis
# R115: formats the image has no decoder for, which must fail cleanly: WMV 8 in ASF, and Flash's Sorenson H.263.
vv wmv2.wmv -c:v wmv2 -c:a wmav2
vv flv1.flv -c:v flv -c:a libmp3lame
ff -f lavfi -i "$vid" -g 30 -c:v libx264 -pix_fmt yuv420p "$d/h264-noaudio.mp4"
# O-13: one key frame in 6 s (no scene cuts either), as the maintainer's clips have one in 8 s: a seek must land where asked.
ff -f lavfi -i "testsrc2=s=320x240:r=25:d=6" -f lavfi -i "sine=f=440:r=48000:d=6" -shortest -c:v libx264 \
  -x264-params keyint=1000:min-keyint=1000:scenecut=0 -pix_fmt yuv420p -c:a aac "$d/h264-one-key.mp4"
# A DVD's shape: 720x480 stored, 16:9 shown (R152's pixel aspect ratio).
ff -f lavfi -i "testsrc2=s=720x480:r=30:d=1" -vf setsar=32/27 -g 30 -c:v libx264 -pix_fmt yuv420p "$d/anamorphic.mkv"
# Too large for software decoding (R152): VP9 at 2560x1440, a few frames.
ff -f lavfi -i "testsrc2=s=2560x1440:r=30:d=0.2" -c:v libvpx-vp9 -deadline realtime "$d/vp9-1440p.webm"
# Two audio tracks (eng 440 Hz, fra 660 Hz) and two subtitle tracks (SRT, ASS), 4 s at 25 fps, a key frame a
# second; and the same with the second audio track flagged as the default.
printf '1\r\n00:00:00,500 --> 00:00:01,500\r\n<i>First</i> cue\r\n\r\n2\r\n00:00:02,000 --> 00:00:03,000\r\nSecond & last\r\n' >"$d/tracks.srt"
printf '[Script Info]\nScriptType: v4.00+\n\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize\nStyle: Default,Arial,20\n\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\nDialogue: 0,0:00:00.50,0:00:01.50,Default,,0,0,0,,{\\i1}ASS one, with a comma\n' >"$d/tracks.ass"
tracks() { # out extra-args...
  o=$1; shift
  ff -f lavfi -i "testsrc2=s=320x240:r=25:d=4" -f lavfi -i "sine=f=440:r=48000:d=4" -f lavfi -i "sine=f=660:r=48000:d=4" \
    -i "$d/tracks.srt" -i "$d/tracks.ass" -map 0:v -map 1:a -map 2:a -map 3 -map 4 -g 25 -c:v libx264 -pix_fmt yuv420p \
    -c:a aac -c:s:0 srt -c:s:1 ass -metadata:s:a:0 language=eng -metadata:s:a:1 language=fra -metadata:s:s:0 language=eng \
    "$@" "$d/$o"
}
tracks tracks-subs.mkv
tracks tracks-default.mkv -disposition:a:0 0 -disposition:a:1 default
head -c 4000 "$d/h264-high-360p.mp4" >"$d/bad-truncated.mp4"

# Damaged (R148): a truncated M4A, and noise named .mp3 (deterministic: a seeded noise source as raw bytes).
head -c 4000 "$d/aac-lc.m4a" >"$d/bad-truncated.m4a"
ff -f lavfi -i "anoisesrc=d=1:r=65536:seed=7" -f u8 -c:a pcm_u8 "$d/bad-random.mp3"
rm -f "$d"/cover.png "$d"/cover-*.png "$d"/src-*.wav "$d"/gapless-src.wav "$d"/tracks.srt "$d"/tracks.ass # the .s32 sources stay; pcm-*.wav are two of the .wav
ls -l "$d"
