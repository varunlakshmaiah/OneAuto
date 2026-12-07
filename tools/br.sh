#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Parallel branches: ONEAUTO_BR_VOLUME names another volume (default oneauto-br), and MAKEFLAGS="BR2_JOBS=3" caps the jobs.
# Drives Buildroot (R69) in the oneauto-buildroot container. Its tree and outputs live in the oneauto-br named volume,
# and the repo's buildroot/ external tree is mounted read-only. Outputs: /build/out-car and /build/out-dev (R71).
# A dev build takes the dev user's SSH public key (one authorized_keys line) from $ONEAUTO_DEV_PUBKEY. A build fails
# without the head-unit certificate pair in the repo's secrets/ unless ONEAUTO_NO_CERT=1 (post-build.sh). build also
# cross-builds OneAuto from the repo, mounted read-only (tools/build-br-app.sh, R74); release writes dist/ (R75).
# app and kernel rebuild only OneAuto or only the kernel, for tools/dev-push.sh (R103).
# Usage: tools/br.sh fetch | config [dev] | check-kernel [dev] | build [dev] | app [dev] | kernel [dev] | release [dev] | shell
set -euo pipefail
BR_VERSION=2025.02.20
BR_SHA256=fa79fa606387b3d485a6cfd30eb2302b2cc30775ffb668f2a1269ff4c9674b6b
image=oneauto-buildroot:trixie

# On the host: rerun this script inside the container.
if [ "${BR_INNER:-}" != 1 ]; then
  root="$(cd "$(dirname "$0")/.." && pwd)"
  docker build -q -t "$image" -f "$root/tools/docker/Dockerfile.buildroot" "$root/tools/docker" >/dev/null
  tty=-i; [ -t 0 ] && [ -t 1 ] && tty=-it
  mkdir -p "$root/dist"
  # A git worktree's .git is a file naming the main repo's: mount that at its own path too, so build and release can
  # read the commit.
  gitdir=(); [ ! -f "$root/.git" ] || { c=$(git -C "$root" rev-parse --path-format=absolute --git-common-dir); gitdir=(-v "$c:$c:ro"); }
  # shellcheck disable=SC2086  # ONEAUTO_DOCKER_ARGS and ONEAUTO_NICE are word lists (tools/ci.sh)
  exec docker run --rm --name "oneauto-br-$$" "$tty" ${ONEAUTO_DOCKER_ARGS:-} -v "${ONEAUTO_BR_VOLUME:-oneauto-br}:/build" -v "$root/buildroot:/src/buildroot:ro" -v "$root:/src/oneauto:ro" \
    ${gitdir[@]+"${gitdir[@]}"} \
    -v "$root/dist:/dist" -v "$root/tools/br.sh:/usr/local/bin/br.sh:ro" \
    -e BR_INNER=1 -e BR2_EXTERNAL=/src/buildroot -e ONEAUTO_DEV_PUBKEY -e ONEAUTO_NO_CERT -e ONEAUTO_FAST_KERNEL -e ONEAUTO_FAST_BOOT -e ONEAUTO_GPU -e MAKEFLAGS "$image" ${ONEAUTO_NICE:-} br.sh "$@"
fi

usage() { echo "usage: tools/br.sh fetch | config [dev] | check-kernel [dev] | build [dev] | app [dev] | kernel [dev] | release [dev] | shell" >&2; exit 2; }
src=/build/buildroot-$BR_VERSION
board=/src/buildroot/board/oneauto
repo=/src/oneauto dist=/dist
case "${2:-car}" in car | dev) profile=${2:-car} ;; *) usage ;; esac
out=/build/out-$profile
# OPT IN (docs/design/boot-6s.md): ONEAUTO_FAST_KERNEL=1 adds linux-fast.fragment, ONEAUTO_FAST_BOOT=1 the fast boot files
# (post-image.sh), ONEAUTO_GPU=1 buildroot/configs/oneauto_gpu.fragment and linux-gpu.fragment. Each builds in its own
# output, so the default one is never touched.
# Each opt-in has its own suffix (the kernel's and the boot files' builds differ), and the release's name carries it too,
# so an opt-in build never overwrites the default build's dist/ files.
sfx=
[ "${ONEAUTO_FAST_KERNEL:-0}" != 1 ] || sfx=$sfx-fastkernel
[ "${ONEAUTO_FAST_BOOT:-0}" != 1 ] || sfx=$sfx-fastboot
[ "${ONEAUTO_GPU:-0}" != 1 ] || sfx=$sfx-gpu
out=$out$sfx
extra_kernel=() # the kernel fragments those add, after linux.fragment (and linux-dev.fragment)
[ "${ONEAUTO_FAST_KERNEL:-0}" != 1 ] || extra_kernel+=(linux-fast.fragment)
[ "${ONEAUTO_GPU:-0}" != 1 ] || extra_kernel+=(linux-gpu.fragment)

# The kernel tree has names that differ only by case, and a Docker Desktop bind mount is case-insensitive
# and slow (research §5.5): refuse an O= that is not in the volume.
guard() {
  mkdir -p "$out"
  case "$(findmnt -no FSTYPE -T "$out")" in fakeowner | virtiofs | 9p | fuse* | grpcfuse | nfs* | cifs)
    echo "br.sh: $out is on a bind mount; build in the oneauto-br volume" >&2; exit 1 ;;
  esac
  touch "$out/.case-probe"
  [ ! -e "$out/.CASE-PROBE" ] || { echo "br.sh: $out is case-insensitive; build in the oneauto-br volume" >&2; exit 1; }
}

fetch() {
  local tar=/build/buildroot-$BR_VERSION.tar.xz
  [ -f "$tar" ] || { wget -nv -O "$tar.part" "https://buildroot.org/downloads/${tar##*/}" && mv "$tar.part" "$tar"; }
  echo "$BR_SHA256  $tar" | sha256sum -c - || { rm -f "$tar"; echo "br.sh: bad hash; tarball removed" >&2; exit 1; }
  [ -e "$src/.extracted" ] || { rm -rf "$src" && tar -xf "$tar" -C /build && touch "$src/.extracted"; }
}

# A package's patches (BR2_GLOBAL_PATCH_DIR) apply only when it is extracted, so a patch added under an existing output
# would change nothing (S-M3's kernel patch): a package whose patches differ from those it was built with is cleaned,
# once, and builds afresh.
patches_fresh() {
  local d p sum
  for d in "$board"/patches/*/; do
    p=${d%/}; p=${p##*/}
    ls "$d"*.patch >/dev/null 2>&1 || continue
    sum=$(cat "$d"*.patch | sha256sum | cut -d' ' -f1)
    [ "$(cat "$out/.patches-$p" 2>/dev/null)" != "$sum" ] || continue
    make -s -C "$src" O="$out" "$p-dirclean"
    echo "$sum" >"$out/.patches-$p"
    echo "br.sh: $p's patches changed: it builds afresh"
  done
}

config() {
  local def=/src/buildroot/configs/oneauto_rpi4_defconfig
  guard
  if [ "$profile" = dev ]; then
    awk -f "$board/merge-fragment.awk" "$def" "$board/dev.fragment" >"$out/oneauto_rpi4_dev_defconfig"
    def=$out/oneauto_rpi4_dev_defconfig
  fi
  if [ "${ONEAUTO_GPU:-0}" = 1 ]; then
    awk -f "$board/merge-fragment.awk" "$def" /src/buildroot/configs/oneauto_gpu.fragment >"$out/oneauto_rpi4_gpu_defconfig"
    def=$out/oneauto_rpi4_gpu_defconfig
  fi
  if [ ${#extra_kernel[@]} -gt 0 ]; then
    local f add=
    for f in "${extra_kernel[@]}"; do add="$add \$(BR2_EXTERNAL_ONEAUTO_PATH)/board/oneauto/$f"; done
    sed "s|^\(BR2_LINUX_KERNEL_CONFIG_FRAGMENT_FILES=\".*\)\"\$|\1$add\"|" "$def" >"$out/oneauto_rpi4_extra_defconfig"
    def=$out/oneauto_rpi4_extra_defconfig
  fi
  make -C "$src" O="$out" BR2_DEFCONFIG="$def" defconfig
  patches_fresh
  # The defconfig's second overlay: a plain make (tools/br.sh shell) needs it before build-br-app.sh fills it.
  mkdir -p "$out/oneauto-overlay"
  sh "$board/check-config.sh" "$def" "$out/.config" "$profile"
  # pins.mk works only while Buildroot reads BR2_PACKAGE_OVERRIDE_FILE before its packages (R70).
  local pin got
  pin=$(sed -n 's/^.*RPI_FIRMWARE_VERSION = //p' "$board/pins.mk")
  got=$(make -s -C "$src" O="$out" printvars VARS=RPI_FIRMWARE_VERSION)
  [ "$got" = "RPI_FIRMWARE_VERSION=$pin" ] || { echo "br.sh: rpi-firmware is $got, not the pinned $pin" >&2; exit 1; }
  echo "br.sh: rpi-firmware pinned at $pin"
  [ "$profile" = car ] && [ "${ONEAUTO_GPU:-0}" != 1 ] || return 0 # the GPU image's packages are the car's and Mesa
  # R79a: the car image's target packages are exactly car-packages.txt; review a change there against spec 7.10.
  make -s -C "$src" O="$out" printvars VARS=PACKAGES | sed 's/^PACKAGES=//' | tr ' ' '\n' | grep -v -e '^$' -e '^host-' |
    LC_ALL=C sort >"$out/packages.txt"
  grep -v '^#' "$board/car-packages.txt" | diff -u - "$out/packages.txt" >&2 ||
    { echo "br.sh: the car packages (+) are not car-packages.txt's (-)" >&2; exit 1; }
  echo "br.sh: car packages match car-packages.txt"
}

# The kernel's .config needs the cross compiler (Kconfig probes it), so the first run builds the toolchain. The DT
# audit needs the built DTB, the kernel's dtc and fdtoverlay, and the firmware's overlays, so it builds the kernel too.
check_kernel() {
  config
  make -C "$src" O="$out" linux rpi-firmware
  local cfg=$out/build/linux-custom/.config frag=$board/linux.fragment cfgtxt=$board/config.txt dev=()
  # The dev kernel adds packet sockets and the USB gadget (linux-dev.fragment); dev's config.txt adds config-dev.txt's
  # lines (post-image.sh), and its module list modules.dev's (post-build.sh).
  if [ "$profile" = dev ]; then
    awk -f "$board/merge-fragment.awk" "$frag" "$board/linux-dev.fragment" >"$out/linux-dev.fragment" && frag=$out/linux-dev.fragment
    dev=("$board/config-dev.txt")
  fi
  local f
  for f in ${extra_kernel[@]+"${extra_kernel[@]}"}; do
    awk -f "$board/merge-fragment.awk" "$frag" "$board/$f" >"$out/$f" && frag=$out/$f
  done
  sh "$board/check-config.sh" "$frag" "$cfg"
  bash /src/oneauto/tools/br-dt-audit.sh "$out" "$cfgtxt" "${dev[@]}"
  # R111, R134: the modules built are exactly the list the explicit modprobe calls load (or skip, with "!").
  local ml=$board/rootfs-overlay/etc/oneauto/modules
  sed 's|.*/||; s|\.k\?o$||; s|-|_|g' "$out/build/linux-custom/modules.order" | LC_ALL=C sort >"$out/modules.built"
  { grep -v '^#' "$ml"; [ "$profile" != dev ] || grep -v '^#' "$board/modules.dev"; } | sed 's|^!||; s|-|_|g' | LC_ALL=C sort |
    diff -u - "$out/modules.built" >&2 || { echo "br.sh: the kernel's modules (+) are not etc/oneauto/modules' (-)" >&2; return 1; }
  echo "br.sh: kernel $(sed -n 's/^# Linux.* \([0-9.]*\) Kernel Configuration$/\1/p' "$cfg"):" \
    "$(grep -c '=y$' "$cfg") built in, $(wc -l <"$out/modules.built") modules, as etc/oneauto/modules lists them"
}

# R74: Buildroot first (the app needs its toolchain and staging), then OneAuto into OUT/oneauto-overlay (the
# defconfig's second overlay), then make again, which repacks the root filesystem and the image with it.
build() {
  config
  make -C "$src" O="$out"
  bash /src/oneauto/tools/build-br-app.sh "$out"
  # The commit OneAuto was built from, -dirty if the tree differed: release ships that commit's source.
  { git -C "$repo" rev-parse HEAD | tr -d '\n'; git -C "$repo" diff --quiet HEAD -- || printf -- -dirty; echo; } >"$out/oneauto-commit"
  make -C "$src" O="$out"
}

# R103: for tools/dev-push.sh, on an output a build has made (its toolchain, staging and kernel tree), no image: OneAuto
# alone into dist/dev-push/oneauto, or the kernel alone, its fragments merged again, into dist/dev-push/Image and
# Image.gz (gzipped as post-image.sh does). Each file is written as .part and renamed once whole.
push_out() { # NAME CMD...: CMD's output as dist/dev-push/NAME
  local f=$dist/dev-push/$1; shift
  mkdir -p "${f%/*}" && "$@" >"$f.part" && mv -f "$f.part" "$f" && ls -l "$f"
}
app() {
  bash /src/oneauto/tools/build-br-app.sh "$out"
  push_out oneauto cat "$out/oneauto-overlay/usr/bin/oneauto"
}
kernel() {
  patches_fresh
  make -C "$src" O="$out" linux-reconfigure
  push_out Image cat "$out/images/Image"
  push_out Image.gz gzip -9 -n -c "$out/images/Image"
}

# R75: the product files, in the repo's dist/ (mounted at /dist): the image xz-compressed for Raspberry Pi Imager, its
# sha256, and the licence tar. That holds Buildroot's legal-info (the licences and sources of everything Buildroot put
# in the image) with Buildroot's own source, OneAuto's source, and its Rust crates' (NOTE-ONEAUTO.txt says what each
# is). Nothing is released from an image without OneAuto, or from a tree that differs from HEAD, whose source the tar
# would not hold. legal-info goes first, and each file is written as .part, renamed only once all of them are made.
release() {
  local img=$out/images/sdcard.img l=$out/oneauto-legal v name commit h f
  [ -f "$img" ] || { echo "br.sh: no $img: run tools/br.sh build $profile first" >&2; exit 1; }
  unsquashfs -l "$out/images/rootfs.squashfs" | grep -x squashfs-root/usr/bin/oneauto >/dev/null ||
    { echo "br.sh: $out/images/rootfs.squashfs has no usr/bin/oneauto: run tools/br.sh build $profile" >&2; exit 1; }
  git -C "$repo" diff --quiet HEAD -- ||
    { echo "br.sh: the working tree differs from HEAD: commit, rebuild, then release" >&2; exit 1; }
  commit=$(git -C "$repo" rev-parse HEAD)
  [ "$(cat "$out/oneauto-commit" 2>/dev/null)" = "$commit" ] ||
    { echo "br.sh: $out was built from $(cat "$out/oneauto-commit" 2>/dev/null || echo 'an unknown commit'), not HEAD $commit: rebuild" >&2; exit 1; }
  v=$(sed -n '/^version = /{s/^version = "\(.*\)"$/\1/p;q}' "$repo/Cargo.toml")
  name=oneauto-$v-rpi4; [ "$profile" = car ] || name=$name-dev; name=$name$sfx
  make -C "$src" O="$out" legal-info
  rm -rf "$l" && mkdir -p "$l"
  CARGO_HOME=$out/cargo/home cargo vendor --locked --manifest-path "$repo/Cargo.toml" "$l/vendor" >/dev/null
  tar -C "$l" -cf - vendor | xz -T0 >"$l/oneauto-$v-cargo-vendor.tar.xz"
  rm -rf "$l/vendor"
  # The toolchain's whole notice directory: its layout changes between releases (1.100 has COPYRIGHT-library.html and
  # licenses/, older ones COPYRIGHT and LICENSE-*), and an empty copy fails the release.
  cp -r "$(rustc --print sysroot)/share/doc/rust" "$l/rust-std" && [ -n "$(ls "$l/rust-std")" ]
  git -C "$repo" archive --prefix="oneauto-$v/" HEAD | xz -T0 >"$l/oneauto-$v-src.tar.xz"
  cat >"$l/NOTE-ONEAUTO.txt" <<EOF
OneAuto $v, $name.img.xz, built from commit $commit: what this tar holds besides Buildroot's legal-info/.

- oneauto-$v-src.tar.xz: OneAuto's source (GPL-3.0-or-later), git archive of commit $commit, from which
  the image was built.
- oneauto-$v-cargo-vendor.tar.xz: cargo vendor --locked of that commit's Cargo.lock: every Rust crate the workspace
  locks, at the version built, with its licence and notice files (MIT, Apache-2.0 and others) and its source.
  Slint is among them, under GPL-3.0. To build from these, unpack both and point Cargo at vendor/
  ([source.crates-io] replace-with = "vendored-sources", [source.vendored-sources] directory = "vendor").
- rust-std/: the Rust toolchain's copyright notices and licences (COPYRIGHT-library.html and licenses/ in this
  toolchain), which cover its standard library (std, core, alloc), statically linked into oneauto. It comes with the toolchain, not Cargo.lock, so vendor/ lacks it.
- buildroot-$BR_VERSION.tar.xz: Buildroot's own source, the release tarball the image was built with. legal-info/README
  says "WARNING: the Buildroot source code has not been saved": legal-info saves it only from a git checkout, so it is
  here instead, and that warning does not apply.
EOF
  xz -T0 -c "$img" >"$dist/$name.img.xz.part"
  h=$(sha256sum <"$dist/$name.img.xz.part")
  echo "${h%% *}  $name.img.xz" >"$dist/$name.img.xz.sha256.part"
  tar -C "$out" -cf "$dist/$name.legal-info.tar.part" legal-info -C /build "buildroot-$BR_VERSION.tar.xz" \
    -C "$l" NOTE-ONEAUTO.txt "oneauto-$v-src.tar.xz" "oneauto-$v-cargo-vendor.tar.xz" rust-std
  for f in img.xz img.xz.sha256 legal-info.tar; do mv "$dist/$name.$f.part" "$dist/$name.$f"; done
  ls -l "$dist/$name".*
}

case "${1:-}" in
  fetch) [ $# = 1 ] || usage; fetch ;;
  config) config ;;
  check-kernel) check_kernel ;;
  build) build ;;
  app) app ;;
  kernel) kernel ;;
  release) release ;;
  shell) [ $# = 1 ] || usage; cd /build && exec bash ;;
  *) usage ;;
esac
