#!/bin/sh
# Compiles Dream's console build: dream-build.sh <source dir> <sources.txt>. CC, CXX, CFLAGS, CXXFLAGS, LDFLAGS and JOBS
# come from the package. Each object is named after its source with / turned into _.
set -eu
cd "$1"
list=$2
cat >.cc.sh <<'CC'
f=$1
o=$(echo "$f" | tr / _).o
case $f in
  *.c) $CC $CFLAGS -w -DHAVE_LIBZ -Isrc -c "$f" -o "$o" ;;
  *) $CXX $CXXFLAGS -DHAVE_LIBZ -DUSE_CONSOLEIO -DHAVE_STDINT_H -DHAVE_INTTYPES_H -DHAVE_UNISTD_H -Isrc -Isrc/GUI-QT -Isrc/linux -Isrc/sound -c "$f" -o "$o" ;;
esac
CC
export CC CXX CFLAGS CXXFLAGS
(cat "$list"; echo src/GUI-QT/main.cpp) | xargs -P "${JOBS:-2}" -n1 sh .cc.sh
# shellcheck disable=SC2086  # LDFLAGS is a list of words
$CXX $LDFLAGS -o dream ./*.o -lfftw3 -lz -lpthread -ldl # -ldl: glibc before 2.34 keeps dlopen (Dream loads libfaad_drm) in libdl
