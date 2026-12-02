#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Tests tools/release-ota.sh's work in the container (--inner) with a stand-in oneauto-release and an extracted root
# (no Docker, no squashfs): the private-key refusal by name and by content with the head-unit pair's key allowed, the
# key check against the image's update-keys, the files it carries named, the outputs and the gh commands it prints.
set -euo pipefail
cd "$(dirname "$0")/.."
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
t=setup
fail() { echo "FAIL $t: $*" >&2; exit 1; }
pub=$(printf 'ab%.0s' $(seq 32))
mkdir -p "$tmp/bin" "$tmp/out" "$tmp/images"
cat >"$tmp/bin/oneauto-release" <<STUB
#!/bin/sh
echo "\$@" >>$tmp/calls
case \$1 in
  pubkey) echo $pub ;;
  pack) echo bundle >"\$5" ;;
  index) echo index >"\$6" ;;
esac
STUB
chmod +x "$tmp/bin/oneauto-release"
echo 'seed-never-printed' >"$tmp/seed"; echo 'New.' >"$tmp/notes"
# tree NAME: an extracted dev root with the head-unit pair, the dev SSH key and the release files.
tree() {
  local r=$tmp/$1
  mkdir -p "$r/etc/oneauto" "$r/root/.ssh" "$r/usr/bin"
  printf -- '-----BEGIN PRIVATE KEY-----\nMII\n-----END PRIVATE KEY-----\n' >"$r/etc/oneauto/headunit.key"
  echo cert >"$r/etc/oneauto/headunit.crt"; echo 'ssh-ed25519 AAAA dev' >"$r/root/.ssh/authorized_keys"
  printf 'version 0.10.0\nbuild 8c3eeb9\nkind dev\nfrom 0.1.0\n' >"$r/etc/oneauto/release"
  echo "$pub" >"$r/etc/oneauto/update-keys"
  printf '\0\1binary PRIVATE KEY in a library\0' >"$r/usr/bin/tool"
  echo "$r"
}
run() {
  : >"$tmp/calls"
  ONEAUTO_RELEASE_BIN=$tmp/bin/oneauto-release ONEAUTO_RELEASE_TREE=$1 IMAGES=$tmp/images OUT=$tmp/out SEED=$tmp/seed \
    NOTES=$tmp/notes ONEAUTO_RELEASE_REPO=o/r bash tools/release-ota.sh --inner >"$tmp/log" 2>&1
}

t=packs_with_the_head_unit_pair_and_prints_gh # the maintainer's ruling: that pair may be public; it is named, not refused
r=$(tree ok)
run "$r" || fail "$(cat "$tmp/log")"
{ [ -s "$tmp/out/oneauto-0.10.0-dev.oaupd" ] && [ -s "$tmp/out/oneauto-dev.idx" ]; } || fail "no bundle or index: $(ls "$tmp/out")"
grep -qx "index $tmp/out/oneauto-0.10.0-dev.oaupd https://github.com/o/r/releases/download/v0.10.0/oneauto-0.10.0-dev.oaupd $tmp/notes $tmp/seed $tmp/out/oneauto-dev.idx" "$tmp/calls" ||
  fail "index: $(cat "$tmp/calls")"
grep -qx "verify $tmp/out/oneauto-0.10.0-dev.oaupd $r/etc/oneauto/update-keys" "$tmp/calls" || fail "the bundle isn't verified"
for f in etc/oneauto/headunit.crt etc/oneauto/headunit.key root/.ssh/authorized_keys; do
  grep -qx "release-ota: the root image carries $f" "$tmp/log" || fail "$f not named"
done
{ grep -qF 'gh release create v0.10.0 --repo o/r --target main' "$tmp/log" && grep -qF -- '--latest' "$tmp/log"; } || fail "no gh command"
! grep -q -e 'seed-never-printed' -e 'BEGIN PRIVATE' "$tmp/log" || fail "a key printed"
echo "ok $t"

t=refuses_any_other_private_key # by name (an SSH host key, a seed) and by content (a PEM key under any name)
for plant in etc/dropbear/dropbear_ed25519_host_key root/.ssh/id_ed25519 etc/oneauto/ota-release.seed usr/share/notes.txt; do
  r=$(tree "bad-${plant//\//-}")
  mkdir -p "$(dirname "$r/$plant")"
  printf -- '-----BEGIN OPENSSH PRIVATE KEY-----\nsecret\n' >"$r/$plant"
  ! run "$r" || fail "$plant was packed"
  grep -qF "$plant" "$tmp/log" || fail "$plant not named: $(cat "$tmp/log")"
  ! grep -q 'secret' "$tmp/log" || fail "a key's contents printed"
  ! grep -q '^pack' "$tmp/calls" || fail "packed before the check"
done
echo "ok $t"

t=refuses_an_image_without_the_release_key # updated units could never update again
r=$(tree nokey); echo "cd$(printf 'cd%.0s' $(seq 31))" >"$r/etc/oneauto/update-keys"
! run "$r" || fail "packed"; grep -q "doesn't trust the release key" "$tmp/log" || fail "$(cat "$tmp/log")"
r=$(tree norel); rm "$r/etc/oneauto/release"
! run "$r" || fail "packed"; grep -q 'no /etc/oneauto/release' "$tmp/log" || fail "$(cat "$tmp/log")"
echo "ok $t"

t=usage
rc=0; bash tools/release-ota.sh >/dev/null 2>&1 || rc=$?
[ $rc = 2 ] || fail "no arguments: exit $rc"
grep -qx 'secrets/' .gitignore || fail "secrets/ is not git-ignored"
echo "ok $t"

t=seeds_never_beside_the_build # L7 (security review 0.10.0): cargo builds with secrets/ masked and no seed; the seed is
# used (keygen, pack, sign) in a container with no network, secrets/ masked there too, the seed alone mounted read-only.
s=tools/release-ota.sh
mask='--mount type=tmpfs,dst=/src/secrets'
runs=$(grep -c 'docker run --rm --name "oneauto-release' "$s")
[ "$runs" = 3 ] || fail "$runs release containers, not the build, the keygen and the release"
[ "$(grep -c -- "$mask" "$s")" = 3 ] || fail "secrets/ visible in a release container"
[ "$(grep -c -- '--network none' "$s")" = 2 ] || fail "a container with a seed has the network"
! grep -n 'cargo build' "$s" | grep -v -- '--inner' | grep -q seed || fail "cargo builds where a seed is mounted"
grep -q 'ONEAUTO_RELEASE_BIN=/target/release/oneauto-release' "$s" || fail "the release container builds again"
echo "ok $t"
