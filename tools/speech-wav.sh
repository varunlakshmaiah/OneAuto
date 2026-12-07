#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Listens to the spoken prompts of every language: oneauto-speech's phrases (all of them, per language) rendered with the
# espeak-ng the image uses (1.52 in Buildroot; a Debian container's own here, a stand-in for the same engine and data) to
# 16 kHz mono WAVs in target-renders/languages/wav/<lang>-<key>.wav. Needs docker and network for apt in a throwaway
# container; nothing is installed on the host. Run after: ONEAUTO_RENDER_DIR=/src/target-renders tools/ci.sh -p
# oneauto-speech -- --ignored write_every_phrase_for_listening (the phrase file it makes is the input).
# Usage: tools/speech-wav.sh [phrases.txt]
set -euo pipefail
cd "$(dirname "$0")/.."
in=${1:-target-renders/languages/phrases.txt}
[ -f "$in" ] || { echo "no $in: write the phrases first (see the header)" >&2; exit 1; }
mkdir -p target-renders/languages/wav
docker run --rm -v "$PWD/target-renders/languages:/work" -w /work debian:trixie-slim sh -c '
  apt-get update -qq >/dev/null && apt-get install -y -qq --no-install-recommends espeak-ng >/dev/null 2>&1 &&
  espeak-ng --version &&
  while IFS="|" read -r lang key text; do
    espeak-ng -v "$lang" -s 150 -w "wav/$lang-$key.wav" "$text" || echo "FAILED $lang $key"
  done < "$(basename "'"$in"'")"
  ls wav | wc -l'
