#!/bin/sh
# Makes the SBC fixtures (run in the CI image, tools/docker/Dockerfile.trixie: FFmpeg and GStreamer's sbc plugin, which
# is BlueZ's libsbc): for each configuration, 0.1 s of two tones (500 Hz left, 3100 Hz right) encoded by libsbc
# (NAME.sbc), and libsbc's own decode of it (NAME.raw, S16LE interleaved), which tests/sbc.rs compares ours with.
# Usage: sh make.sh DIR
set -eu
out=$1
mk() { # name rate channels caps
  ffmpeg -loglevel error -y -f lavfi -i "sine=f=500:r=$2:d=0.1" -f lavfi -i "sine=f=3100:r=$2:d=0.1" \
    -filter_complex "[0][1]amerge=inputs=2,volume=0.8[a]" -map "[a]" -ac "$3" "$out/$1.wav"
  gst-launch-1.0 -q filesrc location="$out/$1.wav" ! wavparse ! audioconvert ! "audio/x-raw,format=S16LE,rate=$2,channels=$3" \
    ! sbcenc ! "audio/x-sbc,$4" ! filesink location="$out/$1.sbc"
  gst-launch-1.0 -q filesrc location="$out/$1.sbc" ! sbcparse ! sbcdec ! "audio/x-raw,format=S16LE" ! filesink location="$out/$1.raw"
  rm "$out/$1.wav"
}
mk j44 44100 2 "channel-mode=joint,blocks=16,subbands=8,allocation-method=loudness,bitpool=53"
mk s48 48000 2 "channel-mode=stereo,blocks=16,subbands=8,allocation-method=snr,bitpool=35"
mk d32 32000 2 "channel-mode=dual,blocks=8,subbands=4,allocation-method=loudness,bitpool=20"
mk m16 16000 1 "channel-mode=mono,blocks=4,subbands=4,allocation-method=snr,bitpool=12"
# AAC as a phone sends it over A2DP (A2DP 1.3 4.5.4: MPEG-4 LATM, its StreamMuxConfig in band): 0.5 s of a 1 kHz tone,
# stereo 44.1 kHz at 128 kbit/s, as FFmpeg's LOAS/LATM muxer writes it (a 3-byte LOAS header before each element),
# for OneAuto's GStreamer AAC decoder test (crates/oneauto-btaudio/tests/aac.rs).
ffmpeg -loglevel error -y -f lavfi -i "sine=f=1000:r=44100:d=0.5" -ac 2 -c:a aac -b:a 128k -f latm -smc-interval 1 "$out/aac44.loas"
