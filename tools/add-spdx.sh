#!/usr/bin/env bash
# The SPDX licence line on every source file: `// SPDX-License-Identifier: GPL-3.0-or-later` first in each .rs and .slint
# under crates/, and `# SPDX-License-Identifier: GPL-3.0-or-later` right after the shebang of each shell script under
# tools/ and buildroot/board/oneauto/. Test fixtures are skipped. Safe to run again: a file that has the line is left alone.
# Usage: tools/add-spdx.sh          add the line where it is missing
#        tools/add-spdx.sh --check  list the files that lack it, exit 1 if any (tools/ci-shell.sh)
set -euo pipefail
cd "$(dirname "$0")/.."
id='SPDX-License-Identifier: GPL-3.0-or-later'
check=0; [ "${1:-}" = --check ] && check=1
missing=0
fix() { # FILE: add the line after the shebang (shell) or first (source)
  local f=$1 tmp
  tmp=$(mktemp)
  case $f in
    *.rs | *.slint) { echo "// $id"; cat "$f"; } >"$tmp" ;;
    *) { head -n1 "$f"; echo "# $id"; tail -n +2 "$f"; } >"$tmp" ;;
  esac
  cat "$tmp" >"$f" # keeps the mode
  rm -f "$tmp"
}
while IFS= read -r f; do
  case $f in
    *.rs | *.slint) want=$id ;;
    *) case $(head -n1 "$f") in '#!'*sh*) want=$id ;; *) continue ;; esac ;;
  esac
  head -n2 "$f" | grep -qF "$want" && continue
  missing=$((missing + 1))
  if [ $check = 1 ]; then echo "no SPDX line: $f"; else fix "$f"; fi
done < <(find crates tools buildroot/board/oneauto -type f ! -path '*/fixtures/*' ! -path '*/target/*' \
  \( -path 'crates/*' -a \( -name '*.rs' -o -name '*.slint' \) -o ! -path 'crates/*' \) | LC_ALL=C sort)
[ $check = 0 ] || [ $missing = 0 ] || exit 1
[ $check = 1 ] || echo "add-spdx: $missing files changed"
