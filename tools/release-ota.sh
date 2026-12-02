#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# N-2 (docs/design/ota-design.md §8): an update bundle and its signed index from a build's images/, on the maintainer's Mac, where
# the signing key lives. Publishes nothing: it prints the gh commands.
# Usage: tools/release-ota.sh IMAGES_DIR NOTES_FILE
#   IMAGES_DIR  a build's images/, copied from the server (rootfs.squashfs, slot/, rpi-firmware/start4.elf, fixup4.dat):
#               public files only; the key never goes to the server
#   NOTES_FILE  what's new, one line each: at most 24 lines of at most 160 characters, shown on the unit as plain text
# Writes dist/ota/oneauto-VERSION-KIND.oaupd and dist/ota/oneauto-KIND.idx. ONEAUTO_RELEASE_REPO (default
# varunlakshmaiah/OneAuto) is the repository whose GitHub Releases hold them; the image's update-url must agree.
# First run: makes secrets/ota-release.seed and secrets/ota-recovery.seed (0600, never printed) and writes their public
# keys to buildroot/board/oneauto/update-keys. Commit that file and rebuild: a bundle is made only from an image that
# trusts the release key, or updated units could never update again. Then move ota-recovery.seed offline.
# Refuses a root image holding any private key but the head-unit pair's (etc/oneauto/headunit.key, the Desktop Head
# Unit's published pair: the maintainer's ruling), by name and by content; prints file names only.
# The work runs in the oneauto-buildroot container (cargo, unsquashfs). L7 (security review 0.10.0): cargo builds the
# tool in one container with secrets/ masked and no seed; the seed is used in another with no network, secrets/ masked
# there too, the one seed mounted read-only: no dependency's build script or proc-macro ever runs beside a seed.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
image=oneauto-buildroot:trixie
repo=${ONEAUTO_RELEASE_REPO:-varunlakshmaiah/OneAuto}
fail() { echo "release-ota: $*" >&2; exit 1; }

if [ "${1:-}" = --inner ]; then
  # In the container: /images, /notes, /seed (read-only), /out. ONEAUTO_RELEASE_BIN and ONEAUTO_RELEASE_TREE (an
  # extracted root in place of /images/rootfs.squashfs) are the shell test's.
  tool=${ONEAUTO_RELEASE_BIN:-}
  if [ -z "$tool" ]; then
    cargo build -q --locked --release -p oneauto-update --bin oneauto-release
    tool=$CARGO_TARGET_DIR/release/oneauto-release
  fi
  images=${IMAGES:-/images} out=${OUT:-/out} seed=${SEED:-/seed} notes=${NOTES:-/notes}
  tree=${ONEAUTO_RELEASE_TREE:-}
  if [ -z "$tree" ]; then
    tree=$(mktemp -d)/root
    unsquashfs -q -n -d "$tree" "$images/rootfs.squashfs" >/dev/null || fail "could not read $images/rootfs.squashfs"
  fi
  # Private keys, by name and by content; the head-unit pair's key is the one allowed (by path).
  bad=$(cd "$tree" || exit 1
    { find . -type f \( -name '*.key' -o -name '*_key' -o -name 'id_*' -o -name '*.seed' -o -name 'ota-*' \) ! -name '*.pub'
      grep -rlI -e 'PRIVATE KEY' . || true; } | sed 's|^\./||' | sort -u | { grep -vx 'etc/oneauto/headunit.key' || true; })
  [ -z "$bad" ] || fail "the root image holds a private key; refused: $(tr '\n' ' ' <<<"$bad")"
  for f in etc/oneauto/headunit.crt etc/oneauto/headunit.key root/.ssh/authorized_keys home/dev/.ssh/authorized_keys; do
    [ ! -e "$tree/$f" ] || echo "release-ota: the root image carries $f"
  done
  rel=$tree/etc/oneauto/release keys=$tree/etc/oneauto/update-keys
  [ -f "$rel" ] || fail "the root image has no /etc/oneauto/release: a build from before N-2"
  pub=$("$tool" pubkey "$seed")
  grep -qx "$pub" "$keys" 2>/dev/null ||
    fail "the image doesn't trust the release key ($pub): commit buildroot/board/oneauto/update-keys, rebuild, run again"
  v=$(sed -n 's/^version //p' "$rel") kind=$(sed -n 's/^kind //p' "$rel")
  case $kind in car | dev) ;; *) fail "the image's release file names no kind" ;; esac
  name=oneauto-$v-$kind.oaupd
  "$tool" pack "$rel" "$images" "$seed" "$out/$name"
  "$tool" index "$out/$name" "https://github.com/$repo/releases/download/v$v/$name" "$notes" "$seed" "$out/oneauto-$kind.idx"
  "$tool" verify "$out/$name" "$keys"
  "$tool" verify "$out/oneauto-$kind.idx" "$keys"
  cat <<EOF
release-ota: dist/ota/$name and dist/ota/oneauto-$kind.idx are ready. Nothing is published. To publish, as a full
release (not a draft or pre-release: the unit reads the latest one), from main:
  gh release create v$v --repo $repo --target main --title "OneAuto $v" --notes-file NOTES_FILE --latest dist/ota/$name dist/ota/oneauto-$kind.idx
or, when v$v already exists (the other image's files):
  gh release upload v$v --repo $repo --clobber dist/ota/$name dist/ota/oneauto-$kind.idx
EOF
  exit 0
fi

[ $# = 2 ] || { sed -n '4,9p' "$0" | sed 's/^# //' >&2; exit 2; }
images=$(cd "$1" && pwd) notes=$(cd "$(dirname "$2")" && pwd)/$(basename "$2")
{ [ -f "$images/rootfs.squashfs" ] && [ -d "$images/slot" ]; } || fail "$images is not a build's images/ with slot/ (a build from before N-2?)"
[ -f "$notes" ] || fail "$notes: no such file"
docker build -q -t "$image" -f "$root/tools/docker/Dockerfile.buildroot" "$root/tools/docker" >/dev/null
s=$root/secrets keys=$root/buildroot/board/oneauto/update-keys
# A new named volume is root's, and the container's user is not: make it writable once (found on the first real run).
docker run --rm -u 0 -v "${ONEAUTO_TARGET_VOLUME:-oneauto-target-release}:/target" "$image" chmod 1777 /target
target=(-v "${ONEAUTO_TARGET_VOLUME:-oneauto-target-release}:/target" -e CARGO_TARGET_DIR=/target)
# The tool, built with the network and without the seeds (secrets/ masked by an empty tmpfs).
docker run --rm --name "oneauto-release-build-$$" -v "$root:/src:ro" --mount type=tmpfs,dst=/src/secrets -v oneauto-cargo:/root/.cargo/registry \
  "${target[@]}" -w /src "$image" cargo build -q --locked --release -p oneauto-update --bin oneauto-release
if [ ! -f "$s/ota-release.seed" ]; then
  # First run: both seeds made in a fresh directory under secrets/, then moved beside the others; none is printed.
  [ ! -e "$s/ota-recovery.seed" ] || fail "$s has ota-recovery.seed but no ota-release.seed: restore the release key first"
  mkdir -p "$s" && chmod 0700 "$s"
  new=$(mktemp -d "$s/.keygen.XXXXXX")
  trap 'rm -rf "$new"' EXIT
  pubs=$(docker run --rm --name "oneauto-release-$$" --network none -v "$root:/src:ro" --mount type=tmpfs,dst=/src/secrets -v "$new:/new" \
    "${target[@]}" -w /src "$image" sh -c \
    't=/target/release/oneauto-release && $t keygen /new/ota-release.seed && $t keygen /new/ota-recovery.seed')
  mv -n "$new/ota-release.seed" "$new/ota-recovery.seed" "$s/"
  { echo "# N-2: the public keys any of which may sign an update (docs/design/ota-design.md §8): the release key, then the recovery key."
    echo "$pubs"; } >"$keys"
  echo "release-ota: made secrets/ota-release.seed and secrets/ota-recovery.seed; their public keys are in $keys."
  echo "release-ota: now (1) commit $keys, (2) rebuild the images, which then trust both keys, (3) move"
  echo "             secrets/ota-recovery.seed to offline storage and delete it here, (4) run this again on the new build."
  exit 0
fi
mkdir -p "$root/dist/ota"
exec docker run --rm --name "oneauto-release-$$" --network none -v "$root:/src:ro" --mount type=tmpfs,dst=/src/secrets \
  "${target[@]}" -e ONEAUTO_RELEASE_REPO="$repo" -e ONEAUTO_RELEASE_BIN=/target/release/oneauto-release \
  -v "$images:/images:ro" -v "$notes:/notes:ro" -v "$s/ota-release.seed:/seed:ro" -v "$root/dist/ota:/out" \
  -w /src "$image" bash tools/release-ota.sh --inner
