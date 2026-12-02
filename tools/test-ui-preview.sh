#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Tests tools/ui-preview.sh with stub docker, uname and open: it runs only the render test, with ci.sh's cargo settings
# and target volume (so the build is shared, not redone), and opens the PNGs on a Mac only. No Docker (ci-shell.sh).
# shellcheck disable=SC2016  # the stubs are written literally
set -euo pipefail
cd "$(dirname "$0")/.."
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
t=setup
fail() { echo "FAIL $t: $*" >&2; exit 1; }
mkdir -p "$tmp/repo/tools" "$tmp/bin"
cp tools/ui-preview.sh "$tmp/repo/tools/"
# docker run "renders" a screen into the mounted target-renders; everything is logged.
cat >"$tmp/bin/docker" <<'EOF'
#!/bin/sh
echo "docker $*" >>"$LOG"
[ "$1" = run ] && : >target-renders/home-800x480.png
exit 0
EOF
printf '#!/bin/sh\necho "open $*" >>"$LOG"\n' >"$tmp/bin/open"
printf '#!/bin/sh\necho "${UNAME:-Darwin}"\n' >"$tmp/bin/uname"
chmod +x "$tmp/bin/"*
preview() {
  : >"$tmp/log"
  (cd "$tmp/repo" && LOG=$tmp/log PATH="$tmp/bin:$PATH" bash tools/ui-preview.sh >"$tmp/out" 2>&1) || fail "exited non-zero: $(cat "$tmp/out")"
}

t=renders_in_the_build_image # the render test alone, PNGs into target-renders, old ones gone, opened on a Mac
mkdir -p "$tmp/repo/target-renders" && : >"$tmp/repo/target-renders/old-screen.png"
ONEAUTO_TARGET_VOLUME=oneauto-target-x preview
run=$(grep '^docker run ' "$tmp/log")
for w in '-v oneauto-target-x:/target' '-e ONEAUTO_RENDER_DIR=/src/target-renders' \
  'cargo test -p oneauto --test render -- --ignored render_'; do
  grep -qF -- "$w" <<<"$run" || fail "no '$w' in: $run"
done
# ci.sh's cargo settings, so the target volume's build is reused, not redone.
for e in $(grep -oE -- '-e CARGO_[A-Z_]+=[^ ]+' tools/ci.sh | tr ' ' '='); do
  grep -qF -- "${e/=/ }" <<<"$run" || fail "not ci.sh's ${e/=/ }: $run"
done
[ ! -e "$tmp/repo/target-renders/old-screen.png" ] || fail "an old PNG is left"
grep -qx "open target-renders/home-800x480.png" "$tmp/log" || fail "not opened: $(cat "$tmp/log")"
echo "ok $t"

t=no_open_off_a_mac # on Linux (the server) it only lists them
UNAME=Linux preview
! grep -q '^open ' "$tmp/log" || fail "opened on Linux"
grep -qx 'target-renders/home-800x480.png' "$tmp/out" || fail "not listed: $(cat "$tmp/out")"
echo "ok $t"
