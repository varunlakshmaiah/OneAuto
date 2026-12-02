#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# check-config.sh WANT CONFIG [car|dev]: Kconfig quietly drops unknown symbols and ones whose dependencies are unmet, so
# every NAME=value line of WANT (a defconfig or a kernel fragment) must be in CONFIG, and every "# NAME is not set" line
# must have no NAME= there. Only the GStreamer plugins WANT names may be on; many default to y (research §5.3).
# car (R79): CONFIG must also have no network service, getty, root login or DHCP. M5's AP stack is allowed (R110, R113):
# BlueZ with no client, monitor, tool, OBEX, test or plugin but the audio one (O-3, Bluetooth music), dbus, hostapd without WPS, nftables, the radio firmware
# and wireless-regdb; no BlueALSA, bluez-tools or wireless-tools. N-1's wpa_supplicant (nl80211, its control socket,
# WPA3) for the network helper, with no wireless extensions, CLI, WPS, D-Bus, AP mode, EAP or mesh.
# Run by tools/br.sh config and check-kernel; tested by tools/test-br-config.sh.
set -u
want=$1 cfg=$2 bad=0
while IFS= read -r l; do
  case $l in
    [A-Z]*=*) grep -qxF -- "$l" "$cfg" || { echo "check-config: $cfg lacks $l" >&2; bad=1; } ;;
    "# "*" is not set") s=${l#\# }; s=${s%% *}; ! grep -q "^$s=" "$cfg" || { echo "check-config: $cfg still sets $s" >&2; bad=1; } ;;
  esac
done <"$want"
extra=$(grep -E '^BR2_PACKAGE_GST1_PLUGINS_[A-Z]+_PLUGIN_[A-Z0-9_]+=y' "$cfg" | grep -vxFf "$want" | tr '\n' ' ')
[ -z "$extra" ] || { echo "check-config: GStreamer plugins on by default: $extra" >&2; bad=1; }
if [ "${3:-}" = car ]; then
  net='DROPBEAR|OPENSSH|LIBSSH|IFUPDOWN|DHCP|NETWORK_MANAGER|CONNMAN|IWD|IPROUTE2|IPTABLES|AVAHI|NTP|CHRONY|TELNET|INETD|LIGHTTPD|NGINX|DNSMASQ|SAMBA|NFS|RPCBIND|OPENVPN|WIREGUARD|MOSQUITTO|BLUEZ_ALSA|BLUEZ_TOOLS|WIRELESS_TOOLS'
  deny=$(grep -E "^BR2_PACKAGE_[A-Z0-9_]*($net)[A-Z0-9_]*=|^BR2_PACKAGE_BLUEZ5_UTILS_(CLIENT|MONITOR|TOOLS|DEPRECATED|EXPERIMENTAL|OBEX|TEST|PLUGINS_[A-Z]+)=y|^BR2_PACKAGE_HOSTAPD_WPS=y|^BR2_PACKAGE_WPA_SUPPLICANT_(WEXT|CLI|WPS|DBUS[A-Z_]*|AP_SUPPORT|WIFI_DISPLAY|MESH_NETWORKING|EAP|HOTSPOT|PASSPHRASE|DEBUG_SYSLOG)=y|^BR2_TARGET_GENERIC_GETTY=y|^BR2_TARGET_ENABLE_ROOT_LOGIN=y|^BR2_SYSTEM_DHCP=\"[^\"]" "$cfg" | grep -vx 'BR2_PACKAGE_BLUEZ5_UTILS_PLUGINS_AUDIO=y' | tr '\n' ' ')
  [ -z "$deny" ] || { echo "check-config: not allowed in the car image: $deny" >&2; bad=1; }
fi
[ "$bad" = 1 ] || echo "check-config: $cfg matches ${want##*/}"
exit "$bad"
