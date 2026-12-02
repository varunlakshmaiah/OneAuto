#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Creates the GitHub release for tag vVERSION with every asset, then checks the asset list.
# Usage: tools/publish-release.sh VERSION DIST_DIR OTA_DIR
#   DIST_DIR  tools/br.sh release's dist/: both images, their .sha256 and both .legal-info.tar (the GPL source)
#   OTA_DIR   tools/release-ota.sh's dist/ota/: both .oaupd and both .idx
# Refuses if the tag is missing, a file is missing or a checksum differs. Notes: the CHANGELOG entry plus the footer.
# ONEAUTO_RELEASE_REPO (default varunlakshmaiah/OneAuto) names the repository, as tools/release-ota.sh.
set -euo pipefail
cd "$(dirname "$0")/.."
fail() { echo "publish-release: $*" >&2; exit 1; }
[ $# = 3 ] || fail "usage: $0 VERSION DIST_DIR OTA_DIR"
v=$1 dist=$2 ota=$3
repo=${ONEAUTO_RELEASE_REPO:-varunlakshmaiah/OneAuto}
git rev-parse -q --verify "refs/tags/v$v" >/dev/null || fail "tag v$v does not exist"
files=()
for k in rpi4 rpi4-dev; do
  b=oneauto-$v-$k
  files+=("$dist/$b.img.xz" "$dist/$b.img.xz.sha256" "$dist/$b.legal-info.tar")
done
for k in car dev; do files+=("$ota/oneauto-$v-$k.oaupd" "$ota/oneauto-$k.idx"); done
for f in "${files[@]}"; do [ -s "$f" ] || fail "missing or empty: $f"; done
for k in rpi4 rpi4-dev; do
  (cd "$dist" && sha256sum -c "oneauto-$v-$k.img.xz.sha256" >/dev/null 2>&1) || fail "checksum mismatch: oneauto-$v-$k.img.xz"
done
notes=$(mktemp); trap 'rm -f "$notes"' EXIT
awk -v h="## v$v " 'index($0, h) == 1 {on=1; next} /^## / {on=0} on' "${ONEAUTO_CHANGELOG:-CHANGELOG.md}" >"$notes"
grep -q '[^[:space:]]' "$notes" || fail "no CHANGELOG entry for v$v"
cat >>"$notes" <<'FOOTER'

The GPL corresponding source of each image (Buildroot's licences and sources, this repository at the release commit, the vendored crates) is attached as its `.legal-info.tar`.

Update from the unit: Settings › System › Software update. Not affiliated with or endorsed by Google. Android Auto is a trademark of Google LLC.
FOOTER
gh release create "v$v" --repo "$repo" --title "OneAuto $v" --notes-file "$notes" --latest --verify-tag "${files[@]}"
want=$(for f in "${files[@]}"; do basename "$f"; done | sort)
got=$(gh release view "v$v" --repo "$repo" --json assets -q '.assets[].name' | sort)
[ "$want" = "$got" ] || fail "asset list differs after upload: expected $(echo "$want" | wc -l), got $(echo "$got" | wc -l)"
echo "publish-release: v$v published with $(echo "$want" | wc -l) assets"
