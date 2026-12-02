#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# DT driver audit (R81): every enabled node of the Pi 4 B's device tree, with config.txt's overlays applied, needs a
# built-in driver. A node without one fails unless ALLOW below says why. A module driver passes only for the nodes in
# MODULES below: the radios' (R111, R136) and the HEVC decoder's (R153), which oneauto-wireless and oneauto-modules load
# after ui-up, and the dev image's USB-C port, which oneauto-usb loads; each module is listed in etc/oneauto/modules (or
# dev's modules.dev). An overlay with a .dtso beside config.txt is the board's own (post-image.sh compiles it for p1);
# the rest are the firmware's.
# For each enabled node with a compatible (status absent or okay, and every ancestor too) it finds the kernel sources
# whose match table names one of its compatibles, the Kconfig symbols that build them (through the Makefiles) and
# their values in the kernel's .config.
# Not covered: the firmware's own DT edits at boot, overlay parameters and dtparam= lines (on this board
# dtparam=audio=on only changes bootargs), and a parent directory's obj-$(CONFIG_X) += dir/ condition: conds() reads
# only the object's own Makefile (Task 4 review Minor 7). Run by tools/br.sh check-kernel; tested by tools/test-br-dt-audit.sh.
# Usage: br-dt-audit.sh OUT CONFIG_TXT [MORE...]   (OUT: a Buildroot output with the kernel and rpi-firmware built;
#        MORE: lines post-image.sh adds to config.txt, as the dev image's config-dev.txt)
set -euo pipefail
out=$1 cfgtxt=$2
shift 2
k=$out/build/linux-custom
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
ovs=()
while read -r o; do
  src=$(dirname "$cfgtxt")/$o.dtso
  if [ -f "$src" ]; then
    "$k/scripts/dtc/dtc" -@ -q -I dts -O dtb -o "$tmp/$o.dtbo" "$src" && ovs+=("$tmp/$o.dtbo")
  else
    ovs+=("$out/images/rpi-firmware/overlays/$o.dtbo")
  fi
done < <(sed -n 's/^dtoverlay=\([^,]*\).*/\1/p' "$cfgtxt" "$@")
"$k/scripts/dtc/fdtoverlay" -i "$out/images/bcm2711-rpi-4-b.dtb" -o "$tmp/final.dtb" "${ovs[@]}"
"$k/scripts/dtc/dtc" -q -I dtb -O dts -o "$tmp/final.dts" "$tmp/final.dtb"
python3 -I - "$tmp/final.dts" "$k" "$k/.config" <<'EOF'
import os, re, subprocess, sys

dts, tree, cfgpath = sys.argv[1:4]
# Enabled nodes that may have no built-in driver, by full path, and why.
ALLOW = {
    r'/soc/gpiomem': 'userspace GPIO (/dev/gpiomem); OneAuto uses none',
    r'/v3dbus/v3d@7ec04000': 'the 3D GPU; Slint renders in software (CONFIG_DRM_V3D off in linux.fragment)',
    r'/cpus/cpu@[0-9]+': 'only EDAC error reporting matches; PSCI brings the CPUs up',
    r'/cpus/l2-cache0': 'no driver: core code reads it for cacheinfo',
    r'/soc/mmcnr@7e300000/wifi@1': 'Wi-Fi: brcmfmac (a module) binds by SDIO ID and only reads this node (not by compatible)',
    r'/scb/ethernet@7d580000': 'Ethernet: GENET is off in the car kernel (0.19 s of boot, with the MDIO bus only it creates); dev builds it in',
}
# Enabled nodes whose driver may be a module, loaded after ui-up, and why. Any other node with a module driver fails.
MODULES = {
    r'/soc/serial@7e201000/bluetooth': 'Bluetooth: hci_uart binds the PL011 serdev child after ui-up (R111)',
    r'/soc/mmcnr@7e300000': 'the Wi-Fi SDIO host: bcm2835-mmc after ui-up, so the chip is not enumerated during boot (R136)',
    r'/soc/usb@7e980000': 'dev image only: the USB-C port in device mode (dtoverlay=dwc2), dwc2 loaded by oneauto-usb after ui-up',
    r'/scb/codec@7eb10000': 'the HEVC decoder: rpi-hevc-dec after ui-up, for local video (R153)',
    r'/onewire@0': 'drive: the DS18B20 probe on GPIO 4 (config.txt dtoverlay=w1-gpio): w1-gpio after ui-up',
}
cfg = {}
for l in open(cfgpath):
    m = re.match(r'(CONFIG_\w+)=(.*)', l)
    if m:
        cfg[m.group(1)] = m.group(2)

# dtc -O dts output: one node or property per line.
nodes, stack = [], []
for line in open(dts):
    s = line.strip()
    m = re.match(r'^(?:[\w-]+:\s*)*([^\s{]+)\s*\{$', s)
    if m:
        name = m.group(1)
        path = '/' if name == '/' else (stack[-1]['path'].rstrip('/') + '/' + name)
        n = {'path': path, 'compat': [], 'status': None, 'parent': stack[-1] if stack else None}
        stack.append(n); nodes.append(n); continue
    if s == '};':
        stack.pop(); continue
    m = re.match(r'^compatible = (.*);$', s)
    if m and stack:
        stack[-1]['compat'] = re.findall(r'"([^"]*)"', m.group(1))
    m = re.match(r'^status = "([^"]*)";$', s)
    if m and stack:
        stack[-1]['status'] = m.group(1)

def enabled(n):
    while n:
        if n['status'] not in (None, 'okay', 'ok'):
            return False
        n = n['parent']
    return True

skip = ('/__symbols__', '/__overrides__', '/__fixups__', '/__local_fixups__', '/aliases', '/chosen')
live = [n for n in nodes if n['compat'] and n['path'] != '/' and enabled(n) and not n['path'].startswith(skip)]
compats = sorted({c for n in live for c in n['compat']})

# One grep for every compatible, quoted, in the C sources that can be built for arm64.
pat = os.path.join(os.path.dirname(dts), 'compat.pat')
open(pat, 'w').write(''.join(f'"{c}"\n' for c in compats))
dirs = [d for d in ('drivers', 'sound', 'kernel', 'mm', 'arch/arm64', 'net', 'lib', 'fs', 'block')
        if os.path.isdir(os.path.join(tree, d))]
out = subprocess.run(['grep', '-rnF', '--include=*.c', '-f', pat] + dirs, cwd=tree, capture_output=True,
                     text=True).stdout
srcs = {}
for l in out.splitlines():
    f, _, text = l.split(':', 2)
    # Only a match table entry or an early-init declaration binds a driver; other mentions are quirk lists.
    if not re.search(r'\.compatible\s*=|_DECLARE\s*\(|IRQCHIP_MATCH\s*\(', text):
        continue
    for c in re.findall(r'"([^"]*)"', text):
        if c in compats:
            srcs.setdefault(c, set()).add(f)

mkcache = {}
def makefile(d):
    if d not in mkcache:
        txt = ''
        for name in ('Makefile', 'Kbuild'):
            p = os.path.join(tree, d, name)
            if os.path.exists(p):
                txt += open(p).read().replace('\\\n', ' ') + '\n'
        mkcache[d] = txt.splitlines()
    return mkcache[d]

def conds(d, obj):
    """Kconfig symbols that must be set for obj in dir d (or listed as sub/dir/obj in a parent's Makefile)."""
    r = conds1(d, obj, 0)
    up, rel = d, obj
    while r is None and '/' in up:
        up, last = up.rsplit('/', 1)
        rel = last + '/' + rel
        r = conds1(up, rel, 0)
    return r

def conds1(d, obj, depth):
    if depth > 4:
        return None
    for line in makefile(d):
        m = re.match(r'\s*([\w-]+)-(\$\((CONFIG_\w+)\)|y|objs)\s*[:+]?=\s*(.*)', line)
        if not m or obj not in m.group(4).split():
            continue
        c = [m.group(3)] if m.group(3) else []
        if m.group(1) == 'obj':
            return c
        # A composite object's part: the composite's own conditions.
        up = conds1(d, m.group(1) + '.o', depth + 1)
        if up is not None:
            return c + up
    return None

val = lambda c: cfg.get(c, 'n')
built = modules = allowed = missing = 0
for n in live:
    cands = []
    for c in n['compat']:
        for f in sorted(srcs.get(c, ())):
            cs = conds(os.path.dirname(f), os.path.basename(f)[:-2] + '.o')
            cands.append((c, f, cs, cs is not None and all(val(x) == 'y' for x in cs)))
    if any(ok for *_, ok in cands):
        built += 1
        continue
    mod = next(((c, f, cs) for c, f, cs, _ in cands if cs and all(val(x) in ('y', 'm') for x in cs)), None)
    why = next((w for p, w in MODULES.items() if re.fullmatch(p, n['path'])), None)
    if mod and why:
        modules += 1
        print(f"module | {n['path']} | {mod[0]} | {mod[1]} | {' && '.join(f'{x}={val(x)}' for x in mod[2])} | {why}")
        continue
    if mod:
        missing += 1
        print(f"MISSING | {n['path']} | {mod[0]} | {mod[1]} | {' && '.join(f'{x}={val(x)}' for x in mod[2])} (a module)")
        continue
    if cands:
        c, f, cs, _ = cands[0]
        detail = f"{c} | {f} | {' && '.join(f'{x}={val(x)}' for x in (cs or [])) or 'unresolved Makefile'}"
    else:
        detail = f"{','.join(n['compat'])} | no driver in tree"
    why = next((w for p, w in ALLOW.items() if re.fullmatch(p, n['path'])), None)
    if why:
        allowed += 1
        print(f"allowed | {n['path']} | {detail} | {why}")
    else:
        missing += 1
        print(f"MISSING | {n['path']} | {detail}")
print(f"br-dt-audit: {len(live)} enabled nodes: {built} built in, {modules} as modules, {allowed} allowed, {missing} missing a driver")
sys.exit(1 if missing else 0)
EOF
