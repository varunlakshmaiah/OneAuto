# awk -f merge-fragment.awk DEFCONFIG FRAGMENT: DEFCONFIG (or a kernel fragment) with each FRAGMENT line replacing, in place, the line that sets
# or unsets the same symbol; the fragment's other lines (new symbols, comments) are appended. tools/br.sh config dev
# writes oneauto_rpi4_dev_defconfig (R71) with it, and check-kernel dev the dev kernel's fragment, so there is no committed copy to drift; tools/test-br-config.sh tests it.
{ k = FILENAME ":" FNR }
/^(BR2|CONFIG)_[A-Za-z0-9_]+=/ || /^# (BR2|CONFIG)_[A-Za-z0-9_]+ is not set$/ { match($0, /(BR2|CONFIG)_[A-Za-z0-9_]+/); k = substr($0, RSTART, RLENGTH) }
!(k in v) { o[++n] = k }
{ v[k] = $0 }
END { for (i = 1; i <= n; i++) print v[o[i]] }
