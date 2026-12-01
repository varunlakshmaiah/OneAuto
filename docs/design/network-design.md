# Wi-Fi internet (fix-list N-1): design

The maintainer asked to choose and join a Wi-Fi network from Settings, typing on the on-screen keyboard, with internet for
the whole system (the updater first, maps later). This page records each decision and its reason. Decisions are
numbered **N1…N18**. The maintainer answered the open ones on 30 November: N5 as designed, no USB adapters and no WPA3 yet
(both later, together), a random MAC address per network, the country on the Network page.

## 1. The radio policy

The built-in CYW43455 can run one client link and one access point at once, but on **one channel only**
(`iw list`: `#{ managed } <= 1, #{ AP } <= 1, … #channels <= 1`, measured on the maintainer's Pi). Wireless Android Auto
needs the access point (the hotspot) on 5 GHz.

- **N1. Wireless Android Auto first.** A running wireless session's channel never moves, and it never goes to
  2.4 GHz for internet. When the two can't share the radio, internet pauses and the UI says so ("Internet paused:
  wireless Android Auto has the Wi-Fi"); it resumes when the session ends.
- **N2. Which interface.** The hotspot keeps `wlan0` exactly as M5 verified it. The client gets its own interface:
  - wireless Android Auto off this boot: the client is `wlan0` itself;
  - wireless Android Auto on this boot: a second interface, `wlcli0`, made on the same chip
    (`iw dev wlan0 interface add wlcli0 type managed`), beside the access point.
  Reason: this leaves the verified hotspot path (hostapd, udhcpd, the firewall, `ap-ready`) untouched. The other
  arrangement, the client on `wlan0` and the hotspot on a new `uap0` (the recipe RaspAP uses), is the fallback if the
  hardware check shows brcmfmac can't add a station beside its AP (hardware check H3).
- **N3. Shareable channels.** A network can share the radio with the hotspot only if it is on 5 GHz, on a channel the
  hotspot may use in the country set (UNII-1 36–48 or UNII-3 149–165, as iw reports them usable), and not DFS or
  no-IR. DFS is out: hostapd would have to run a 60 s radar check first, and a radar event would move the session.
- **N4 (pre2, the maintainer's ruling, 30 November): the router's channel wins, in one strict order.** Hardware evidence
  (0.10.0-pre1): the helper's first look said "no hotspot" (its machine started with `Hotspot::None` and was told of
  the radios before the hotspot), so wpa_supplicant started on the AP's own `wlan0`; the AP dropped, hostapd
  restarted, `wlcli0`'s add met `EBUSY` (-16), and the 43455's firmware (7.45.241) crashed (`brcmf_fw_crashed`, the SDIO
  card removed and re-added), once per Connect press. Reports agree that brcmfmac's AP and client must share one
  channel (`-16` otherwise) and that 43455 AP+STA is fragile on recent kernels (raspberrypi/linux#7092), and that scans
  beside an AP drop its clients' beacons. So: the machine waits until the hotspot is known and up (ap-ready 3 s old);
  only 5 GHz is listed and scanned; a network on another hotspot channel moves the hotspot in this order, each step done
  before the next: wireless Android Auto paused (OneAuto asks the phone to end the session, then calls it back), the
  client's wpa_supplicant stopped and `wlcli0` removed, root's move (refused while `wlcli0` exists), the AP up and
  settled, `wlcli0` added (three tries), wpa_supplicant on it on that one frequency (`freq_list`, `scan_freq`), join,
  DHCP. One live move a press; a vanished interface stops Wi-Fi internet for the boot (the hotspot first) and the page
  offers Restart, at which the hotspot starts directly on the chosen network's channel (the helper's hint, validated by
  root). A radar/forbidden channel: not joined while the hotspot runs; the page says to use the cable with wireless AA
  off, or change the router's channel (a client-only mode with the hotspot stopped is not built).
- **N4 (before pre2). Who moves: the hotspot follows the client, between sessions only.** When the client wants a shareable network
  on another channel and no phone is on the hotspot, `oneauto-net` asks root's hotspot launcher to restart the
  hotspot on that channel (`/run/oneauto-wireless/move`, 80, 40 then 20 MHz, as at boot), then joins. Root checks for
  itself that no station is associated before it moves anything, and goes back to channel 36 if the new channel
  fails. While a phone is on the hotspot the client only joins a network on the hotspot's own channel.
- **N5. A network the hotspot can't share** (2.4 GHz, DFS, or a channel the country forbids for an AP): the client
  joins it only while wireless Android Auto is off this boot, or through a USB adapter (N6). **This narrows the
  design decision** ("with no session, any channel"). Reason: the hotspot is up all the time while wireless
  Android Auto is on, because that is what lets the phone reconnect by itself when the car starts (the 20 s
  ignition-to-projection gate). Taking it down whenever no session runs would make every wireless start wait for
  hostapd to come back (2–10 s, more on its fallback ladder), and wireless Android Auto has no signal yet that says
  "a phone is about to connect" early enough to bring it back. The row says why it can't join and what would let it.
  **The maintainer accepted this** (30 November).
- **N6. A second Wi-Fi adapter on USB: later** (the maintainer, 30 November: "we add USB adapter later if required").
  Nothing of it is in the image. What stays, dormant and small: the helper notices a USB Wi-Fi interface
  (`/sys/class/net/*/device` on the USB bus) and the machine moves the client to it, with its tests; with no driver
  no such interface ever appears. To add it, re-add, measured once on this branch (commit aff1355):
  - `linux.fragment`: `CONFIG_MAC80211=m` (mesh and debugfs off; the drivers' LEDs select mac80211's), the drivers
    (`CONFIG_RT2X00`/`RT2800USB` and its chip options, `CONFIG_MT7601U`, `CONFIG_MT7921U`);
  - `etc/oneauto/modules`: their 20 modules as `!` lines (ctr, ccm, gf128mul, ghash_generic, gcm, libarc4, mac80211,
    crc_ccitt, rt2x00lib, rt2x00usb, rt2800lib, rt2800usb, mt76, mt76_usb, mt7601u, mt76_connac_lib, mt792x_lib,
    mt792x_usb, mt7921_common, mt7921u);
  - `oneauto-modules`, with internet on: `load ctr ccm ghash-generic gcm cmac mac80211 rt2800usb mt7601u mt7921u`
    (mac80211 asks for ccm(aes), gcm(aes) and cmac(aes) by name, and nothing loads by itself);
  - the defconfig: `BR2_PACKAGE_LINUX_FIRMWARE` with `_RALINK_RT2XX`, `_MEDIATEK_MT7601U`, `_MEDIATEK_MT7921`, and
    `linux-firmware` in car-packages.txt;
  - the UI's "needs wireless Android Auto switched off" lines then name the adapter as the other way.
  Chipsets that set covers: Ralink/MediaTek RT2770–RT5572 (the RT5572 dual-band), MT7601U, MT7921AU (Wi-Fi 6).

### What happens when

| Built-in radio | No session | Wireless AA session running |
|---|---|---|
| AA off this boot | client on `wlan0`, any network | (no hotspot) |
| AA on, network on the hotspot's channel | joined | stays joined |
| AA on, shareable 5 GHz, other channel | hotspot moves to it, then joined | paused until the session ends |
| AA on, 2.4 GHz / DFS / not allowed | not joined (N5), the row says why | paused |
| USB adapter in (later, N6) | client on the adapter, any network | unaffected |

A client already joined when a session starts: on the hotspot's channel it stays; otherwise (only possible if the
network itself changed channel) it is disconnected for the session (N1).

## 2. Other ways in

- **N7. Ethernet:** the dev image has it (`eth0`, DHCP by ifup); the car image has no Ethernet driver (GENET is off, R
  m4c K1), and that stays. Not included.
- **N8. USB tethering from a phone:** not on the same cable as wired Android Auto (the phone's USB is in accessory
  mode). A second phone over USB would need `rndis_host`/`cdc_ncm` modules. Not included now.
- **N9. Bluetooth tethering (PAN):** BlueZ's network plugin is off and would need `bnep`; a phone shares its data
  over Bluetooth at about 1–2 Mbit/s. Not included now; a candidate for the maps work.

## 3. The system side

### 3.1 Processes and privilege

- **N10. A small helper with a fixed command set, not wpa_supplicant's control socket.** The control socket accepts
  any command, including ones that load libraries or rewrite the configuration (the class of CVE-2024-5290); giving
  it to OneAuto would make a compromised OneAuto a network administrator. Instead:
  - **`oneauto-net`** (Rust, `crates/oneauto-net`), **its own uid `net` (1003)**, never root and never `oneauto`.
    Root's `oneauto-power` starts it on OneAuto's request (a new FIFO byte, `w`), as it starts the OBD broker. It
    starts as root only long enough to drop to `net` keeping exactly `CAP_NET_ADMIN`, `CAP_NET_RAW`,
    `CAP_NET_BIND_SERVICE` (ambient, for its children) and `CAP_SYS_TIME` (its own, for the clock), with no new
    privileges and the system-call filter. A hostile network that breaks wpa_supplicant or udhcpc gets those, not
    root.
  - It runs **wpa_supplicant** (control socket in its own `0700` directory) and **BusyBox udhcpc**, and talks to
    OneAuto over one Unix socket in `/run/oneauto-net` (`net:oneauto 0750`): `scan`, `join`, `connect`, `forget`,
    `session`, `country`, `off`. Every argument is validated; a name is hex, a passphrase 8–63 printable ASCII
    characters or 64 hex digits.
  - OneAuto reads the state from `/run/oneauto-net/status` (`0644`, written whole and renamed): codes and hex only,
    no free text from the network. OneAuto keeps no `CAP_NET_ADMIN`, and its filter is unchanged.
- **The dev image's wifi.txt client** (`oneauto-wifi`) keeps the built-in radio when it runs; the helper then uses
  only a USB adapter, and the page says so.
- **N11. Tiers.** Nothing before the first frame. With Wi-Fi internet off (the default) nothing new starts: no
  process, no module, no file. With it on: ui-up says `internet=on`, `oneauto-modules` loads the Wi-Fi modules
  (tier 2, after the first frame, as for the hotspot), and OneAuto asks for the helper after ui-up (tier 3).
  Switching Wi-Fi internet on later in a boot where no Wi-Fi module was loaded (wireless AA off and internet off at
  start-up) can't load them (module loading is locked, R111): the page says "Wi-Fi starts at the next start-up" and
  offers Restart.

### 3.2 Saved networks

- **N12.** Root's wireless state directory (`/var/lib/oneauto/wireless`, root `0700`, bound at sysinit before OneAuto
  runs, R138) gets a `net/` directory owned by `net`, `0700`; root binds it at `/run/oneauto-net/state` when it starts
  the helper. The store is one file there, `0600`, written whole, synced and renamed; at most 32 networks. OneAuto
  can add, connect to, forget and list names; it can never read a passphrase back (the store isn't readable by it,
  and no command returns one). Passphrases go from OneAuto to the helper over its socket, and from the helper to
  wpa_supplicant over its private control socket: never on a command line, in a file OneAuto can read, or in a log.
  No network name is logged either: the logs say "the network" or "saved network 3".

### 3.3 Addresses, names, routes

- **N13. DHCP:** BusyBox `udhcpc`, run by the helper, with the helper itself as its script (`oneauto-net dhcp
  <event>`): every value a server sends is validated in Rust before use (one IPv4 address, a prefix of 8–30, a
  router inside that subnet, at most three DNS servers, each a unicast IPv4 address; nothing else is read). A lease
  overlapping the hotspot's 10.77.0.0/24 is refused. The address and a default route go on the client interface;
  DNS goes to `/run/oneauto-dns/resolv.conf` (root's directory, net's file written in place: security review M3), which `/etc/resolv.conf` now links to (it pointed at `/tmp`, which
  OneAuto can write). No hostname and no vendor string are sent.
- **N14. IPv6: off.** The `ipv6` module stays unloaded (as today). Every host OneAuto needs has an IPv4 address, and
  this keeps router advertisements and a second firewall family out of the picture.

### 3.4 Firewall

- **N15.** nftables (the kernel's, already used by the hotspot; there is no iptables). The helper loads its own table,
  `inet oneauto_net`, before the client interface comes up: inbound on the client interface only `established,related`
  (DHCP's renewals, DNS and NTP replies, TCP replies), everything else dropped; forwarding dropped; no NAT anywhere, so
  a phone on the hotspot never reaches the internet through the car (wireless Android Auto doesn't need it). It is a
  separate table so it composes with the hotspot's (`inet oneauto`): a packet must pass both. The dev image adds SSH
  on the client interface.

### 3.5 Time

- **N16.** Once online the helper asks `pool.ntp.org` (SNTP over UDP, one 48-byte request, a 3 s timeout, up to 3
  servers), accepts a reply only if it answers its own request (origin timestamp), is from a synchronised server
  (stratum 1–15, leap indicator not 3), and lands between the image's build time and 10 years after it (the same
  bounds as `oneauto-power`). Then it sets the clock and writes `network` to `/run/oneauto-net/clock`; OneAuto shows
  the time as verified. Again every 12 hours while connected.

### 3.6 HTTPS and reachability

- **N17.** `oneauto_net::https::get(url, limits)` for every feature that needs the internet: HTTPS only, rustls (in
  the tree for Android Auto) with the system CA bundle (`/etc/ssl/certs/ca-certificates.crt`, the
  `ca-certificates` package, about 220 KB), the name checked against the certificate, a connect timeout, a total
  deadline, a size limit, and no redirects to plain HTTP. It asks in HTTP/1.0, so no chunked body needs decoding
  (shortcut: upgrade to 1.1 if a server refuses 1.0). It returns a bounded reader, so the updater can stream into its
  slot; a body without a length ends only at TLS's close_notify, so a cut connection is an error, not a short file. `oneauto_net::online()` says whether the client link has an address and the last time check succeeded;
  `oneauto_net::reachable(host)` makes one TCP connection with a 3 s timeout. Nothing calls them unless a feature
  is used.

### 3.7 Privacy

- **N18. No connection unless the maintainer switches Wi-Fi internet on** (off by default), no telemetry, no background
  checks. Every host the system contacts:
  - the network's DHCP server and the DNS servers it names;
  - `pool.ntp.org` (UDP 123): at each join and every 12 hours while joined;
  - nothing else, until a feature the maintainer uses asks (the updater's host, later maps), each named in that feature's
    design.
  The radio scans (probe requests) only while Wi-Fi internet is on; a hidden network's name is probed for only while
  joining it.
- **N19. A random MAC address per network** (the maintainer, 30 November). Never the Pi's own on a joined network: each
  network gets its own locally administered address, stable for it (routers' device lists stay sane), HMAC-SHA256
  of its SSID under a random key the helper keeps beside the saved networks (`state/mac-key`, net 0600). wpa_supplicant
  sets it before it associates (the network's `mac_addr 3` and `mac_value`; it takes the interface down, sets the
  address, and up again, which brcmfmac allows on a down interface). Scans use a new random address each time the
  helper starts wpa_supplicant (the interface's address set before it comes up). Hardware check H4b.
- **N20. WPA2 only for now** (the maintainer: WPA3 later, together with the USB adapter). wpa_supplicant is built
  without WPA3/SAE on its internal crypto, so the image has no OpenSSL. A WPA3-only network is listed as "Needs WPA3,
  not supported yet" and can't be joined; a WPA2/WPA3 (transition) network joins with WPA2; a hidden network offers
  Open or WPA2. To add WPA3: `BR2_PACKAGE_WPA_SUPPLICANT_WPA3=y` (which selects OpenSSL; `openssl` and `libopenssl`
  into car-packages.txt), `sae_pwe=2` in `wpa-net.conf`, `wpa::WPA3 = true` and the SAE lines in
  `wpa::join_commands` (key_mgmt `WPA-PSK SAE` or `SAE`, `sae_password` hex, `ieee80211w 2` for SAE only), and WPA3
  in the hidden network's panel. HTTPS doesn't change: it is rustls (already in the image for Android Auto) and the
  CA bundle.

## 4. The UI

Settings › Phone and wireless gets a **Network** row (it replaces the Wi-Fi country row, which moves into the Network
page: the country governs the hotspot and the client alike). The Network page has:
- Back; the Wi-Fi internet switch; the Wi-Fi country;
- a status line: the network, its address and signal, "internet reachable" (the time check), or why internet is
  paused;
- the scanned networks: signal bars, a lock for a secured one, the band, and "Connected", "Saved", "Wrong password"
  or why it can't be joined; a row opens the join panel (a new network) or the saved panel (Connect, Forget);
- "Hidden network…" at the end of the list: name, then security, then passphrase.

The passphrase is typed on the existing on-screen keyboard, extended with caps lock (Shift twice) and a Show/Hide key
when the text is secret; the field shows dots until Show. The status bar gets an internet icon (a globe), separate
from the hotspot's Wi-Fi icon. Everything is reachable by touch and by the four arrow keys.

## 5. What only hardware can show

- Joining a real network on the CYW43455 (with `feature_disable=0x2000`, the dev client's fix) and on a USB adapter.
- Whether brcmfmac adds `wlcli0` beside its access point, and what the firmware does when the client and the hotspot
  want different channels (hardware check H3–H5).
- The hotspot move with a phone present and absent; a live session while the client is joined.
- Throughput, and WPA3 (SAE) on this firmware.

## 6. Cost

- Image: wpa_supplicant on its internal crypto, the CA bundle (about 0.2 MB) and the helper; no OpenSSL, no USB
  drivers or firmware (N6, N20). The report has the measured squashfs size.
- Boot: none before the first frame (section 3.1, N11); with Wi-Fi internet off, none at all.
