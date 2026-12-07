#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Tests tools/build-br-app.sh (R74) with a stub cargo and a stand-in Buildroot output: the cross-build environment,
# the target, the binary_needs_only_target_libs check and the install into the overlay. No Buildroot needed
# (tools/ci-shell.sh). tools/br.sh build runs the real thing.
# shellcheck disable=SC2016  # the defconfig line holds Make's $(...) literally
set -euo pipefail
cd "$(dirname "$0")/.."
app=tools/build-br-app.sh
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
t=setup
fail() { echo "FAIL $t: $*" >&2; exit 1; }
out=$tmp/out cross=$tmp/out/host/bin/aarch64-buildroot-linux-gnu-
mkdir -p "$out/host/bin" "$out/target/lib" "$out/target/usr/lib" "$tmp/stub" "$tmp/elf"
printf '#!/bin/sh\nexit 0\n' >"${cross}gcc"
cp "${cross}gcc" "${cross}ar"; cp "${cross}gcc" "$out/host/bin/pkg-config"
printf '#!/bin/sh\necho "$@" >>%s/strip.args\n' "$tmp" >"${cross}strip"
# readelf -d|-V FILE prints FILE.d or FILE.V.
printf '#!/bin/sh\ncat "$2.${1#-}"\n' >"${cross}readelf"
# cargo records its arguments, environment and directory, and "builds" both binaries with $tmp/elf's readelf output
# (the helper's own, $tmp/elf/storage.d, when there is one).
cat >"$tmp/stub/cargo" <<EOF
#!/bin/sh
echo "\$@" >$tmp/cargo.args; env >$tmp/cargo.env; pwd >$tmp/cargo.pwd
r=\$CARGO_TARGET_DIR/aarch64-unknown-linux-gnu/release
mkdir -p "\$r" && for b in oneauto oneauto-storage oneauto-obd oneauto-net oneauto-update oneauto-sensors oneauto-can oneauto-mesh oneauto-radio oneauto-maps oneauto-btaudio oneauto-mediad oneauto-hdmi oneauto-speechd oneauto-navd oneauto-sandbox-probe; do echo elf >"\$r/\$b" && cp $tmp/elf/d "\$r/\$b.d" && cp $tmp/elf/V "\$r/\$b.V"; done
[ ! -f $tmp/elf/storage.d ] || cp $tmp/elf/storage.d "\$r/oneauto-storage.d"
EOF
chmod +x "$out/host/bin/"* "$tmp/stub/cargo"
touch "$out/target/lib/libc.so.6" "$out/target/lib/libgcc_s.so.1" "$out/target/usr/lib/libgstreamer-1.0.so.0"
printf '  0x0010:   Name: GLIBC_2.%s  Flags: none  Version: 2\n' 17 34 41 >"$out/target/lib/libc.so.6.V"
needed() { for l; do printf ' 0x0000000000000001 (NEEDED)             Shared library: [%s]\n' "$l"; done; }
good() {
  needed libgstreamer-1.0.so.0 libgcc_s.so.1 libc.so.6 >"$tmp/elf/d"
  printf '  0x0010:   Name: GLIBC_2.%s  Flags: none  Version: 3\n' 17 39 >"$tmp/elf/V"
}
run() { rm -rf "$out/oneauto-overlay"; PATH="$tmp/stub:$PATH" bash "$app" "$@" >"$tmp/log" 2>&1; }

t=cross_build_environment
good
run "$out" || fail "$(cat "$tmp/log")"
[ "$(cat "$tmp/cargo.args")" = "build --locked --release --target aarch64-unknown-linux-gnu -p oneauto -p oneauto-storage -p oneauto-obd -p oneauto-net -p oneauto-update -p oneauto-sensors -p oneauto-can -p oneauto-mesh -p oneauto-radio -p oneauto-btaudio -p oneauto-mediad -p oneauto-mapread -p oneauto-screen -p oneauto-speech -p oneauto-navd" ] ||
  fail "cargo $(cat "$tmp/cargo.args")"
for l in "PKG_CONFIG=$out/host/bin/pkg-config" PKG_CONFIG_ALLOW_CROSS=1 \
  "CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=${cross}gcc" "CC_aarch64_unknown_linux_gnu=${cross}gcc" \
  "AR_aarch64_unknown_linux_gnu=${cross}ar" \
  "CARGO_TARGET_DIR=$out/cargo/target" "CARGO_HOME=$out/cargo/home"; do
  grep -qxF -- "$l" "$tmp/cargo.env" || fail "cargo ran without $l"
done
[ "$(cat "$tmp/cargo.pwd")" = "$PWD" ] || fail "cargo ran in $(cat "$tmp/cargo.pwd"), not the workspace"
# R103: oneauto --version names the commit (git describe, or "unknown" without git).
grep -qE '^ONEAUTO_DESCRIBE=.' "$tmp/cargo.env" || fail "cargo ran without ONEAUTO_DESCRIBE"
# O-18: About's build date, a day.
grep -qE '^ONEAUTO_BUILD_DATE=[0-9]{4}-[0-9]{2}-[0-9]{2}$' "$tmp/cargo.env" || fail "cargo ran without ONEAUTO_BUILD_DATE"
grep -qF 'option_env!("ONEAUTO_BUILD_DATE")' crates/oneauto/src/about.rs || fail "about.rs does not read ONEAUTO_BUILD_DATE"
grep -qF 'option_env!("ONEAUTO_DESCRIBE")' crates/oneauto/src/main.rs || fail "main.rs does not read ONEAUTO_DESCRIBE"
echo "ok $t"

t=installs_stripped_into_overlay
ov=$out/oneauto-overlay/usr/bin/oneauto
[ "$(stat -c %a "$ov" 2>/dev/null)" = 755 ] || fail "$ov not installed 0755"
grep -qxF "$ov" "$tmp/strip.args" || fail "not stripped with ${cross}strip"
grep -qxF 'BR2_ROOTFS_OVERLAY="$(BR2_EXTERNAL_ONEAUTO_PATH)/board/oneauto/rootfs-overlay $(BASE_DIR)/oneauto-overlay"' \
  buildroot/configs/oneauto_rpi4_defconfig || fail "the defconfig's BR2_ROOTFS_OVERLAY lacks \$(BASE_DIR)/oneauto-overlay"
echo "ok $t"

t=binary_needs_only_target_libs
good; needed libgstreamer-1.0.so.0 libfoo.so.1 >"$tmp/elf/d"
! run "$out" || fail "a NEEDED library missing from the target passes"
grep -q 'needs libfoo.so.1' "$tmp/log" || fail "no message naming libfoo.so.1: $(cat "$tmp/log")"
[ ! -e "$ov" ] || fail "installed although the check failed"
good; echo '  0x0010:   Name: GLIBC_2.42  Flags: none  Version: 4' >>"$tmp/elf/V"
! run "$out" || fail "a GLIBC_2.42 requirement passes against glibc 2.41"
grep -q 'needs GLIBC_2.42; the target glibc has GLIBC_2.41' "$tmp/log" || fail "$(cat "$tmp/log")"
good; echo ' 0x000000000000001d (RUNPATH)            Library runpath: [/build/out-car/host/lib]' >>"$tmp/elf/d"
! run "$out" || fail "an RPATH into the host passes"
echo "ok $t"

t=storage_helper_built_and_gated # R145: /usr/sbin/oneauto-storage, stripped, 0755, under the same library check
rm -f "$tmp/elf/storage.d" "$tmp/strip.args"; good
run "$out" || fail "$(cat "$tmp/log")"
sh=$out/oneauto-overlay/usr/sbin/oneauto-storage
[ "$(stat -c %a "$sh" 2>/dev/null)" = 755 ] || fail "$sh not installed 0755"
grep -qxF "$sh" "$tmp/strip.args" || fail "the helper is not stripped"
# N-2: the update helper, the same way.
uh=$out/oneauto-overlay/usr/sbin/oneauto-update
{ [ "$(stat -c %a "$uh" 2>/dev/null)" = 755 ] && grep -qxF "$uh" "$tmp/strip.args"; } || fail "$uh not installed 0755 and stripped"
needed libc.so.6 libfoo.so.1 >"$tmp/elf/storage.d"
! run "$out" || fail "a helper NEEDing a library the target lacks passes"
grep -q 'oneauto-storage needs libfoo.so.1' "$tmp/log" || fail "no message naming the helper: $(cat "$tmp/log")"
if [ -e "$sh" ] || [ -e "$ov" ]; then fail "installed although the helper's check failed"; fi
rm -f "$tmp/elf/storage.d"
echo "ok $t"

t=sandbox_probe_in_dev_only # the car's cargo line and overlay are unchanged; out-dev adds the probe (QEMU smoke's sandbox checks)
[ ! -e "$out/oneauto-overlay/usr/sbin/oneauto-sandbox-probe" ] || fail "the car overlay has the probe"
grep -q sandbox-probe "$tmp/cargo.args" && fail "the car's cargo line names the probe"
rm -rf "$tmp/out-dev"; cp -a "$out" "$tmp/out-dev"
run "$tmp/out-dev" || fail "$(cat "$tmp/log")"
grep -q -- '-p oneauto-navd -p oneauto-sandbox-probe$' "$tmp/cargo.args" || fail "cargo $(cat "$tmp/cargo.args")"
[ "$(stat -c %a "$tmp/out-dev/oneauto-overlay/usr/sbin/oneauto-sandbox-probe" 2>/dev/null)" = 755 ] || fail "the dev overlay lacks the probe"
# The opt-in dev builds (out-dev-fastboot, out-dev-gpu...) are dev images too; an opt-in car build is not.
rm -rf "$tmp/out-dev-fastboot" "$tmp/out-car-fastboot"; cp -a "$out" "$tmp/out-dev-fastboot"; cp -a "$out" "$tmp/out-car-fastboot"
run "$tmp/out-dev-fastboot" || fail "$(cat "$tmp/log")"
grep -q -- '-p oneauto-navd -p oneauto-sandbox-probe$' "$tmp/cargo.args" || fail "out-dev-fastboot: cargo $(cat "$tmp/cargo.args")"
run "$tmp/out-car-fastboot" || fail "$(cat "$tmp/log")"
grep -q sandbox-probe "$tmp/cargo.args" && fail "out-car-fastboot got the probe"
echo "ok $t"

t=needs_buildroot_first
rm "${cross}gcc"
! run "$out" || fail "ran without Buildroot's toolchain"
grep -q "run Buildroot's make first" "$tmp/log" || fail "$(cat "$tmp/log")"
echo "ok $t"

t=br_sh_build_runs_make_app_make # R74
br=tools/br.sh
grep -qE '^[[:space:]]*build\) build ;;$' $br || fail "br.sh build does not run build()"
got=$(sed -n '/^build() {$/,/^}$/p' $br | grep -E 'make |build-br-app' | sed 's/^[[:space:]]*//')
want='make -C "$src" O="$out"
bash /src/oneauto/tools/build-br-app.sh "$out"
make -C "$src" O="$out"'
[ "$got" = "$want" ] || fail "build() runs: $got"
grep -qF -- '-v "$root:/src/oneauto:ro"' $br || fail "br.sh does not mount the repo read-only"
echo "ok $t"

# release() as br.sh runs it (set -euo pipefail), in its own bash, with stub make, unsquashfs, cargo, git, xz and tar
# that log their arguments and can be made to fail; dist/ and the output are in $tmp.
br=tools/br.sh
mkdir -p "$tmp/rel/stub" "$tmp/rel/out/images" && r=$tmp/rel
echo img >"$r/out/images/sdcard.img"; echo sq >"$r/out/images/rootfs.squashfs"; echo 0123abcd >"$r/out/oneauto-commit"
{ echo 'set -euo pipefail'; sed -n '/^release() {$/,/^}$/p' $br; echo release; } >"$r/release.sh"
cat >"$r/stub/make" <<EOF
#!/bin/sh
echo "make \$*" >>$r/log; [ "\${LEGAL_FAILS:-}" != 1 ] || exit 2; mkdir -p $r/out/legal-info
EOF
cat >"$r/stub/unsquashfs" <<EOF
#!/bin/sh
echo "unsquashfs \$*" >>$r/log; printf 'squashfs-root\nsquashfs-root/usr\nsquashfs-root/usr/bin\n%s\n' "\${BIN-squashfs-root/usr/bin/oneauto}"
EOF
cat >"$r/stub/cargo" <<EOF
#!/bin/sh
echo "cargo \$* CARGO_HOME=\$CARGO_HOME" >>$r/log; for a; do d=\$a; done; mkdir -p "\$d"
EOF
cat >"$r/stub/git" <<EOF
#!/bin/sh
echo "git \$*" >>$r/log
case \$3 in diff) exit "\${DIRTY:-0}" ;; rev-parse) echo 0123abcd ;; archive) echo source ;; esac
EOF
mkdir -p "$r/sysroot/share/doc/rust"
for f in COPYRIGHT LICENSE-APACHE LICENSE-MIT; do echo "rust $f" >"$r/sysroot/share/doc/rust/$f"; done
printf '#!/bin/sh\n[ "$*" = "--print sysroot" ] && echo %s\n' "$r/sysroot" >"$r/stub/rustc"
cat >"$r/stub/xz" <<EOF
#!/bin/sh
echo "xz \$*" >>$r/log; if [ "\$2" = -c ]; then cat "\$3"; else cat; fi
EOF
# tar -cf - writes to stdout, tar -cf FILE writes FILE; TAR_FAILS=1 fails the last one, the licence tar.
cat >"$r/stub/tar" <<EOF
#!/bin/sh
echo "tar \$*" >>$r/log; [ "\$3" = -cf ] && [ "\$4" = - ] && { echo tar; exit 0; }
[ "\${TAR_FAILS:-}" != 1 ] || exit 2; echo tar >"\$4"
EOF
chmod +x "$r/stub/"*
rel() { # PROFILE: runs release(); sets rc
  rm -rf "$r/dist" "$r/out/oneauto-legal" "$r/out/legal-info" && mkdir "$r/dist" && : >"$r/log"
  rc=0
  PATH="$r/stub:$PATH" out=$r/out src=$r/br dist=$r/dist repo=$PWD profile=$1 sfx=${2:-} BR_VERSION=2025.02.20 \
    bash "$r/release.sh" >"$r/out.txt" 2>&1 || rc=$?
}
v=$(sed -n '/^version = /{s/^version = "\(.*\)"$/\1/p;q}' Cargo.toml)
[[ $v =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$ ]] || fail "no x.y.z or x.y.z-pre version in Cargo.toml"
line() { grep -nF -- "$1" "$r/log" | head -n 1 | cut -d: -f1; }

t=br_sh_release_files # R75, Task 4 review Minor 2 and 3
grep -qx 'dist/' .gitignore || fail "dist/ is not git-ignored"
rel car
[ "$rc" = 0 ] || fail "release failed: $(cat "$r/out.txt")"
n=oneauto-$v-rpi4
# B3: an opt-in build's release carries its suffix, so it cannot overwrite the default build's files.
rel car -fastboot
[ "$rc" = 0 ] || fail "opt-in release failed: $(cat "$r/out.txt")"
# shellcheck disable=SC2012
[ "$(ls "$r/dist" | head -n 1)" = "$n-fastboot.img.xz" ] || fail "an opt-in release is named like the default: $(ls "$r/dist")"
rel car
[ "$rc" = 0 ] || fail "release failed: $(cat "$r/out.txt")"
[ "$(ls "$r/dist")" = "$(printf '%s\n' "$n.img.xz" "$n.img.xz.sha256" "$n.legal-info.tar")" ] || fail "dist holds: $(ls "$r/dist")"
[ "$(cat "$r/dist/$n.img.xz")" = img ] || fail "the image was not compressed into $n.img.xz"
(cd "$r/dist" && sha256sum -c --quiet "$n.img.xz.sha256") || fail "the .sha256 does not check: $(cat "$r/dist/$n.img.xz.sha256")"
grep -qxF "make -C $r/br O=$r/out legal-info" "$r/log" || fail "no legal-info: $(cat "$r/log")"
[ "$(line legal-info)" -lt "$(line "xz -T0 -c $r/out/images/sdcard.img")" ] || fail "the image was compressed before legal-info"
l=$r/out/oneauto-legal
grep -qxF "tar -C $r/out -cf $r/dist/$n.legal-info.tar.part legal-info -C /build buildroot-2025.02.20.tar.xz -C $l NOTE-ONEAUTO.txt oneauto-$v-src.tar.xz oneauto-$v-cargo-vendor.tar.xz rust-std" "$r/log" ||
  fail "the licence tar: $(grep '^tar' "$r/log")"
# The crates as Cargo.lock pins them (Buildroot's Cargo home from the build), and OneAuto at HEAD.
grep -qxF "cargo vendor --locked --manifest-path $PWD/Cargo.toml $l/vendor CARGO_HOME=$r/out/cargo/home" "$r/log" ||
  fail "cargo vendor: $(grep '^cargo' "$r/log")"
grep -qxF "git -C $PWD archive --prefix=oneauto-$v/ HEAD" "$r/log" || fail "no git archive of HEAD"
for f in "oneauto-$v-src.tar.xz" "oneauto-$v-cargo-vendor.tar.xz"; do [ -s "$l/$f" ] || fail "no $f"; done
grep -qF 'git archive of commit 0123abcd' "$l/NOTE-ONEAUTO.txt" || fail "NOTE-ONEAUTO.txt lacks the commit"
# Task 6a minor 3: the Rust standard library OneAuto links statically comes from the toolchain, not Cargo.lock.
for f in COPYRIGHT LICENSE-APACHE LICENSE-MIT; do
  [ "$(cat "$l/rust-std/$f" 2>/dev/null)" = "rust $f" ] || fail "no rust-std/$f"
done
grep -qF 'rust-std/' "$l/NOTE-ONEAUTO.txt" || fail "NOTE lacks rust-std/"
# Task 6a minor 5: the 700 MB vendor tree goes once it is in its tarball.
[ ! -e "$l/vendor" ] || fail "vendor/ left in the output"
grep -qF 'WARNING: the Buildroot source code has not been saved' "$l/NOTE-ONEAUTO.txt" || fail "NOTE lacks the WARNING"
rel dev
[ "$rc" = 0 ] || fail "dev: $(cat "$r/out.txt")"
for f in img.xz img.xz.sha256 legal-info.tar; do [ -f "$r/dist/$n-dev.$f" ] || fail "dev: no $n-dev.$f"; done
echo "ok $t"

t=br_sh_release_order # a failure leaves no image in dist/: legal-info first, and the .part files renamed last
LEGAL_FAILS=1 rel car
[ "$rc" != 0 ] || fail "released although legal-info failed"
[ -z "$(ls "$r/dist")" ] || fail "legal-info failed, and dist holds: $(ls "$r/dist")"
TAR_FAILS=1 rel car
[ "$rc" != 0 ] || fail "released although the licence tar failed"
[ -z "$(find "$r/dist" -type f ! -name '*.part')" ] || fail "the licence tar failed, and dist holds: $(ls "$r/dist")"
echo "ok $t"

t=br_sh_release_refuses # no image without OneAuto, and no tar whose source is not the tree built
BIN=squashfs-root/usr/bin/oneauto-run rel car
[ "$rc" != 0 ] || fail "released a squashfs without usr/bin/oneauto"
[ -z "$(ls "$r/dist")" ] || fail "refused, and dist holds: $(ls "$r/dist")"
grep -q 'has no usr/bin/oneauto' "$r/out.txt" || fail "$(cat "$r/out.txt")"
! grep -q '^make' "$r/log" || fail "ran legal-info first"
for built in 0123abcd-dirty 89abcdef; do # built from a dirty tree, or from another commit than HEAD
  echo "$built" >"$r/out/oneauto-commit"
  rel car
  [ "$rc" != 0 ] || fail "released an image built from $built, HEAD 0123abcd"
  grep -q "built from $built, not HEAD 0123abcd" "$r/out.txt" || fail "$(cat "$r/out.txt")"
  [ -z "$(ls "$r/dist")" ] || fail "refused, and dist holds: $(ls "$r/dist")"
done
echo 0123abcd >"$r/out/oneauto-commit"
DIRTY=1 rel car
[ "$rc" != 0 ] || fail "released from a tree that differs from HEAD"
[ -z "$(ls "$r/dist")" ] || fail "refused, and dist holds: $(ls "$r/dist")"
grep -q 'differs from HEAD' "$r/out.txt" || fail "$(cat "$r/out.txt")"
echo "ok $t"

t=br_sh_build_records_commit # the commit release compares with HEAD
sed -n '/^build() {$/,/^}$/p' $br | grep -qF '>"$out/oneauto-commit"' || fail "build() does not record the commit"
echo "ok $t"

t=br_sh_config_makes_overlay # Task 4 review Minor 8: a plain make from br.sh shell works on a fresh output
sed -n '/^config() {$/,/^}$/p' $br | grep -qxF '  mkdir -p "$out/oneauto-overlay"' || fail "config() does not make oneauto-overlay"
echo "ok $t"

t=br_sh_app_and_kernel_for_dev_push # R103: OneAuto alone or the kernel alone, into dist/dev-push, no image
for c in app kernel; do grep -qE "^[[:space:]]*$c\\) $c ;;\$" $br || fail "br.sh has no $c command"; done
got=$(sed -n '/^app() {$/,/^}$/p' $br | sed '1d;$d;s/^[[:space:]]*//')
want='bash /src/oneauto/tools/build-br-app.sh "$out"
push_out oneauto cat "$out/oneauto-overlay/usr/bin/oneauto"'
[ "$got" = "$want" ] || fail "app() runs: $got"
# kernel() with a stub make, which "builds" Image; push_out writes each file whole, as .part first.
k=$tmp/kernel && mkdir -p "$k/stub" "$k/out/images" "$k/dist"
printf '#!/bin/sh\necho "make $*" >>%s/log\necho kernel-image >%s/out/images/Image\n' "$k" "$k" >"$k/stub/make"; chmod +x "$k/stub/make"
# patches_fresh (S-M3) with a board that has no patches: it does nothing here.
{ echo 'set -euo pipefail'; sed -n '/^patches_fresh() {/,/^}$/p;/^push_out() {/,/^}$/p;/^kernel() {$/,/^}$/p' $br; echo kernel; } >"$k/kernel.sh"
PATH="$k/stub:$PATH" board=$k/board out=$k/out src=$k/br dist=$k/dist bash "$k/kernel.sh" >"$k/out.txt" 2>&1 || fail "kernel(): $(cat "$k/out.txt")"
[ "$(cat "$k/log")" = "make -C $k/br O=$k/out linux-reconfigure" ] || fail "kernel() ran: $(cat "$k/log")"
[ "$(cat "$k/dist/dev-push/Image")" = kernel-image ] || fail "no dist/dev-push/Image"
[ "$(gzip -dc "$k/dist/dev-push/Image.gz")" = kernel-image ] || fail "dist/dev-push/Image.gz is not Image gzipped"
[ -z "$(find "$k/dist" -name '*.part')" ] || fail ".part files left: $(ls "$k/dist/dev-push")"
# A failed gzip leaves no Image.gz.
rm -rf "$k/dist/dev-push"; printf '#!/bin/sh\nexit 1\n' >"$k/stub/gzip"; chmod +x "$k/stub/gzip"
! PATH="$k/stub:$PATH" board=$k/board out=$k/out src=$k/br dist=$k/dist bash "$k/kernel.sh" >"$k/out.txt" 2>&1 || fail "kernel() passed a failed gzip"
[ ! -e "$k/dist/dev-push/Image.gz" ] || fail "a failed gzip left an Image.gz"
echo "ok $t"
