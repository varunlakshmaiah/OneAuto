#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Tests tools/publish-release.sh with a fake gh: it refuses on a missing tag, a missing file and a bad checksum, and on
# success passes every asset and the notes to gh and checks the asset list.
set -euo pipefail
cd "$(dirname "$0")/.."
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
t=setup
fail() { echo "FAIL $t: $*" >&2; exit 1; }
# A repository of its own for the tag (the checkout may be a worktree the container cannot read).
export GIT_DIR=$tmp/repo.git
git init -q
commit=$(git -c user.name=t -c user.email=t@t commit-tree "$(git hash-object -t tree -w /dev/null)" -m t)
mkdir -p "$tmp/bin" "$tmp/dist" "$tmp/ota"
cat >"$tmp/bin/gh" <<STUB
#!/bin/sh
echo "\$@" >>$tmp/log
case \$2 in
  create) while [ \$# -gt 0 ]; do [ "\$1" = --notes-file ] && cp "\$2" $tmp/notes; shift; done ;;
  view) cat $tmp/assets ;;
esac
STUB
chmod +x "$tmp/bin/gh"
for k in rpi4 rpi4-dev; do
  b=oneauto-9.9.9-$k
  echo img >"$tmp/dist/$b.img.xz"; echo src >"$tmp/dist/$b.legal-info.tar"
  (cd "$tmp/dist" && sha256sum "$b.img.xz" >"$b.img.xz.sha256")
done
for k in car dev; do echo b >"$tmp/ota/oneauto-9.9.9-$k.oaupd"; echo i >"$tmp/ota/oneauto-$k.idx"; done
{ ls "$tmp/dist"; ls "$tmp/ota"; } | sort >"$tmp/assets"
printf '# Changelog\n\n## v9.9.9 — 1 January 2030\n\nA test entry.\n\n## v0.1.0 — old\n\nOld.\n' >"$tmp/CHANGELOG.md"
run() { PATH="$tmp/bin:$PATH" ONEAUTO_RELEASE_REPO=o/r ONEAUTO_CHANGELOG="$tmp/CHANGELOG.md" bash tools/publish-release.sh 9.9.9 "$tmp/dist" "$tmp/ota" 2>&1; }

t=no-tag
out=$(run) && fail "published without the tag"; grep -q 'tag v9.9.9 does not exist' <<<"$out" || fail "$out"
[ ! -e "$tmp/log" ] || fail "gh ran"
git tag v9.9.9 "$commit"
t=missing-file
mv "$tmp/dist/oneauto-9.9.9-rpi4.legal-info.tar" "$tmp/x"
out=$(run) && fail "published without the source archive"; grep -q 'legal-info.tar' <<<"$out" || fail "$out"
mv "$tmp/x" "$tmp/dist/oneauto-9.9.9-rpi4.legal-info.tar"
t=bad-sum
echo tampered >>"$tmp/dist/oneauto-9.9.9-rpi4-dev.img.xz"
out=$(run) && fail "published a bad checksum"; grep -q 'checksum mismatch' <<<"$out" || fail "$out"
(cd "$tmp/dist" && sha256sum oneauto-9.9.9-rpi4-dev.img.xz >oneauto-9.9.9-rpi4-dev.img.xz.sha256)
[ ! -e "$tmp/log" ] || fail "gh ran on a refusal"
t=ok
run >/dev/null || fail "$(run)"
grep -qF 'release create v9.9.9 --repo o/r' "$tmp/log" || fail "no create"
for f in oneauto-9.9.9-rpi4.legal-info.tar oneauto-9.9.9-rpi4-dev.legal-info.tar oneauto-9.9.9-car.oaupd oneauto-dev.idx; do
  grep -qF "/$f" "$tmp/log" || fail "$f not uploaded"
done
grep -q 'A test entry' "$tmp/notes" || fail "notes: the entry"
grep -q 'legal-info.tar' "$tmp/notes" || fail "notes: the source paragraph"
if grep -q Old "$tmp/notes"; then fail "notes: the next entry"; fi
t=list-differs
sed -i.bak '1d' "$tmp/assets"
out=$(run) && fail "accepted a short asset list"; grep -q 'asset list differs' <<<"$out" || fail "$out"
echo "test-publish-release: ok"
