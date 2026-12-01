#!/usr/bin/env bash
# Writes clip-1080p.h264: a generated test pattern (GStreamer videotestsrc, moving SMPTE bars), H.264 High profile,
# 1920x1080 at 60 fps, 60 frames, no B-frames, an access unit delimiter before every frame, IDR frames at 0 and 30
# only, and 4-byte start codes on every NAL unit
# (tests/decode.rs and src/video/decode.rs check all of this). Needs gst-launch-1.0 with x264enc (gstreamer1.0-plugins-ugly), as in
# tools/docker/Dockerfile.trixie:
#   docker run --rm -v "$PWD":/src -w /src oneauto-build:trixie bash crates/oneauto/tests/fixtures/make-clip.sh
set -euo pipefail
out=${1:-$(dirname "$0")/clip-1080p.h264}
gst-launch-1.0 -q videotestsrc pattern=smpte horizontal-speed=8 num-buffers=60 \
  ! video/x-raw,format=I420,width=1920,height=1080,framerate=60/1 \
  ! x264enc bframes=0 key-int-max=30 aud=true byte-stream=true speed-preset=medium bitrate=2000 \
      option-string="scenecut=0:min-keyint=30" \
  ! video/x-h264,profile=high,stream-format=byte-stream,alignment=au \
  ! filesink location="$out"
# x264 writes 3-byte start codes after the parameter sets; make every one 4 bytes, as phones send them.
python3 -c 'import re,sys; p=sys.argv[1]; d=open(p,"rb").read(); open(p,"wb").write(re.sub(rb"(?<!\x00)\x00\x00\x01", b"\x00\x00\x00\x01", d))' "$out"
