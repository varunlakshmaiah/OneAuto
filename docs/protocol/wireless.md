# M5 protocol notes: wireless Android Auto

These notes are the single source for M5's wire values and for the bring-up order: Bluetooth, then Wi-Fi, then TCP, then the same Android Auto session as USB. Written on 28 Nov 2026. They extend `docs/protocol/transport-and-session.md`, `docs/protocol/input-audio-and-focus.md` and `docs/protocol/sensors-navigation-and-media.md`. The frame layer, the TLS handshake, discovery and the channel tables are not repeated here: over TCP they are byte for byte the same as over USB (§5).

As before, everything is described in our own words. Nothing is pasted from the references (spec §4). Our `.proto` files follow the references' field numbers, because wire compatibility needs them.

## Sources

- **LIVI** (GPL-3.0, primary): a read-only clone at commit `f976a06`. Paths are under `native/crates/`:
  - `L:wpp` is `livi-aa/src/wpp.rs`;
  - `L:wproto` is `livi-aa-proto/proto/wireless_setup.proto`;
  - `L:aa` is `livi-helper/src/aa.rs`;
  - `L:bt` is `livi-helper-stack/src/bt.rs`;
  - `L:wireless` is `livi-helper/src/wireless.rs`;
  - `L:reconnect` is `livi-helper-stack/src/reconnect.rs`;
  - `L:hfp` is `livi-hfp/src/lib.rs`, and `L:sco` is `livi-hfp/src/sco.rs`;
  - `L:ap` is `livi-wifi/src/ap_config.rs`, and `L:apbase` is `scripts/firmware/rootfs/etc/hostapd.conf` at the repo root;
  - `L:wifiap` is `livi-helper-stack/src/wifi_ap.rs`;
  - `L:server` is `livi-aa/src/server.rs`, and `L:disc` is `livi-aa-stack/src/discovery.rs`;
  - `L:consts` is `livi-aa-proto/src/consts.rs`;
  - `L:proto` is `livi-aa-stack/src/protocol.rs`;
  - `L:btd` is `livi-helper-stack/src/bluetoothd.rs`.
- **aasdk** (GPL, cross-check): `A:` plus the path from the clone's repo root, at `9bf6adf`. aasdk has no RFCOMM side. It has the older aawgd-era messages and the in-session Wi-Fi projection channel.
- **Research notes:** `research_notes/Premium head unit capabilities 2026/pi4_feasibility.md` (`F:` below), on WirelessAndroidAutoDongle, aa-proxy-rs and LIVI's native wireless.
- **Buildroot 2025.02.20**, the tree pinned by R69 (`BR:package/...`): BlueZ 5.79, hostapd 2.12, dbus 1.14.10.
- **[unverified]** marks background knowledge with no source read in this pass. Each such item is a hardware-checklist item or an open question in §10.

## 1. The bring-up, end to end

```
 head unit (OneAuto)                                    phone (Android Auto, "wireless" on)
 ── after the first frame: radios' modules load, dbus + bluetoothd, hostapd (5 GHz) + udhcpd ──
 1. BR/EDR page, ConnectProfile(HFP AG 0x111f) ─────────────────►  HFP audio gateway
 2. HFP service-level connection (AT+BRSF … +CMER) ◄──────────►    (calls stay on the phone in M5)
 3.                                    ◄──────── RFCOMM connect to UUID 4de17a00-…, channel 8
 4. WPP VersionRequest (4)  ──────────────────────────────────►
 5.                                    ◄──────── WPP VersionResponse (5): serial, device id
 6. WPP StartRequest (1) {10.77.0.1, 5277} ───────────────────►
 7.                                    ◄──────── WPP InfoRequest (2)
 8. WPP InfoResponse (3) {SSID, passphrase, BSSID, WPA2} ─────►
 9.                                    ◄──────── WPP StartResponse (7), ConnectStatus (6) = 0
10.                        phone joins the AP (WPA2-PSK), DHCP from udhcpd
11.                                    ◄──────── TCP connect 10.77.0.1:5277
12. VersionRequest → TLS 1.2 in channel-0 frames → AuthComplete → discovery → channels   (same as USB)
```

This is LIVI's order (`L:aa:203-277`, report §4). Steps 1–2 are LIVI's wake-up (`L:wireless:139-147`, `L:reconnect:198-222`), and step 3 is the phone's answer to it. §2.5 explains why the head unit pages the phone rather than waiting for it.

## 2. Bluetooth

### 2.1 Profiles OneAuto registers (BlueZ `ProfileManager1.RegisterProfile`)

| Profile | UUID | Role | RFCOMM channel | Why |
|---|---|---|---|---|
| Android Auto wireless | `4de17a00-52cb-11e6-bdf4-0800200c9a66` | server | 8 | The phone connects here to run WPP (`L:bt:17-18, 510-532`) |
| HFP hands-free (HF) | `0000111e-0000-1000-8000-00805f9b34fb` | client | BlueZ's choice | The phone's AA service starts on an HFP link. LIVI pages the phone's AG and runs the SLC itself (`L:bt:536-590`, `L:wireless:144`, `L:hfp`) |

- **The SDP record for the AA profile** (`L:bt:21-31`) is short:
  - 0x0001 ServiceClassIDList: the AA UUID;
  - 0x0004 ProtocolDescriptorList: L2CAP (0x0100), RFCOMM (0x0003) channel 8;
  - 0x0005 BrowseGroupList: the public root (0x1002);
  - 0x0100 ServiceName: "Android Auto Wireless".

  BlueZ builds the same record from `Channel`, `Role` and `Name` when no `ServiceRecord` is passed. OneAuto passes these options and no XML.
- **HFP options** in LIVI: `Role=client`, `RequireAuthentication=true`, `Features=0x009c`, `Version=0x0108` (HFP 1.8) (`L:bt:580-586`). OneAuto takes the version and the role, and its own feature bits (§2.4).
- **Authentication.** LIVI registers the AA profile with `RequireAuthentication=false` (`L:bt:529`). **OneAuto requires it (R115):** the WPA2 passphrase travels over this link, so it must go only to a bonded phone, over an encrypted link. *Open question 10.1:* does the phone open the AA RFCOMM before encryption is up? If BlueZ rejects it, the phone retries after encryption **[unverified]**.
- **Not registered:** HSP. WirelessAndroidAutoDongle used a "fake HSP" profile before v0.4.0. Its dongle mode dropped it (`F:` "Release v0.4.0 … does not need a fake HSP Bluetooth profile"). LIVI uses HFP, not HSP. A2DP, AVRCP, PAN, SAP, MIDI and the rest are off at build time (§8.2).
- **BLE.** LIVI also advertises the AA UUID over LE (`L:bt:592-628`). The phone's discovery path shown in §1 doesn't need it. Leaving it out of M5 is open question 10.2.

### 2.2 Adapter settings

- **Alias:** "OneAuto". The SSID uses the same base (§3.3).
- **Class of device.** LIVI writes `Class = 0x200418` into `main.conf` (`L:btd:5`): major service class Audio, major class Audio/Video, minor 6 (headphones). OneAuto uses **0x200420** (minor 8, car audio), so the phone shows a car icon. BlueZ ORs in the service bits of the profiles it registers. *Hardware item M5-5* checks the icon.
- **Discoverable** only inside the 2-minute pairing window (R125). **Connectable always** while wireless is on, so bonded phones reconnect.
- **Pairable** only inside the window. LIVI keeps it on all the time (`L:bt:352`); OneAuto doesn't (R125).
- **Agent** (`AgentManager1.RegisterAgent`, then `RequestDefaultAgent`). LIVI registers `KeyboardDisplay` and accepts everything with PIN "0000" (`L:bt:108-136, 309-323`). OneAuto registers **`DisplayYesNo`**:
  - a phone is DisplayYesNo, so Secure Simple Pairing picks **numeric comparison**;
  - `RequestConfirmation(device, passkey)` shows the 6-digit code on screen, and the user taps Confirm only if the phone shows the same code;
  - outside the window every method returns `org.bluez.Error.Rejected`;
  - `AuthorizeService` is always rejected: the profiles need no authorization, so BlueZ asks only about untrusted devices, and a bonded, trusted phone never reaches it;
  - one confirmation is pending at a time, and the user's answer counts only for the device and code on screen.
- **After pairing,** set `Device1.Trusted = true` (as LIVI does, `L:bt:482-495`), so BlueZ accepts the profile connections without asking.

### 2.3 Pairing and storage

- **Keys** live in `/var/lib/bluetooth/<adapter>/<device>/info` (BlueZ's layout). The root is a read-only squashfs, so `/var/lib/bluetooth` is a symlink to `/var/lib/oneauto/bluetooth`, root `0700` on the data partition (R129).
- **Power cuts.** BlueZ saves through GLib's key file writer, which writes a temporary file and renames it. A power cut during pairing loses that one pairing, not the store **[unverified: GLib's fsync behaviour on ext4]**. Hardware item M5-14 tests it.

### 2.4 HFP: the service-level connection, and no audio in M5

LIVI's HF state machine (`L:hfp:9-160`):
1. The HF sends `AT+BRSF=<features>`. LIVI's features are bits 2, 3 and 4: CLI presentation, voice recognition activation and remote volume control (`L:hfp:9`).
2. The AG answers `+BRSF`, then `OK`.
3. If both sides support codec negotiation, the HF sends `AT+BAC=1,2` (CVSD and mSBC).
4. `AT+CIND=?`, then `AT+CIND?`, then `AT+CMER=3,0,0,1`. The SLC is up after this `OK`.
5. LIVI then sends `CLIP`, `CCWA`, `CMEE`, `CLCC`, `VGS` and `VGM`.

It also answers the AG's own `AT+BRSF`, `CIND`, `CHLD=?`, `BIND` and `BCS` (`L:hfp:127-160`). Call audio is a SCO link in CVSD at 8 kHz, 16-bit (`L:sco:54-180`).

**M5 (R116):**
- OneAuto runs the SLC only, steps 1, 2 and 4, with **HF features 0**: no codec negotiation, no voice recognition, no volume control.
- It answers what the AG asks.
- It accepts no SCO link, because no SCO socket is listening.

The hands-free link exists to start and keep Android Auto, and that is all it does in M5. Where call audio goes then is open question 10.3, and hardware item M5-12 records it. §9 gives the recommendation for calls.

### 2.5 Reconnect: the head unit pages

- **LIVI's rhythm.** It keeps a list of reconnect targets. It pages one per second, 15 times, then every 30 s (`L:reconnect:14-18, 57-80`). A page is `Device1.ConnectProfile(HFP AG UUID 0x111f)` (`L:reconnect:198-222`, `L:wireless:59`).
- **Why the head unit pages.** A phone doesn't page a car on its own when it's simply near one. It pages when the user turns Bluetooth on, or at the phone's own boot **[unverified]**. The car comes up after the phone, so the car has to page.
- **OneAuto (R115).** As soon as the adapter is powered, it pages each bonded, trusted device in most-recent-first order: every 2 s for 30 s, then every 30 s, while no session runs. It stops when a session starts, wired or wireless.
- **A page only when it can do something (0.7.0-pre3).** Hardware run 2 showed two ways a phone gets stuck after one failed attempt, both with the phone in range and nothing more ever happening:
  - The phone stays on Bluetooth with HFP up and no AA link. A page of it is then a no-op: BlueZ answers `ConnectProfile` of a connected profile at once (`device.c` `connect_profiles`, `-EALREADY`), so the log showed `paged` every 2 s. The phone opens the AA RFCOMM only after a new HFP connection.
  - BlueZ still holds an earlier connect: every later page comes back `org.bluez.Error.InProgress` (`br-connection-busy`), or no answer within the 25 s method timeout (seen live on the Pi).

  So the pager looks every 2 s and pages only phones that aren't connected. A trusted phone that is connected with no AA link, or whose page came back busy or timed out, while the AP is up and no session runs, gets `Device1.Disconnect`, which also cancels whatever connect BlueZ holds (`device_request_disconnect`), and the next look pages it. That happens 2 s after it is first seen stuck, then 4, 8, 16 and 32 s, then every 60 s; a session starts the count again. Nothing happens while there is no AP: WPP would have nothing to offer. A phone that went away and came back needs none of this: its pages simply get through again.
- **The pairing window** closes when the confirmed phone is paired, also when it was trusted already (paired again). In hardware run 2 a re-pairing left the window open, discoverable, for its whole 120 s through the session.

## 3. Wi-Fi: the access point

### 3.1 Radio

- The Pi 4's built-in CYW43455, driver `brcmfmac` (full-MAC, cfg80211 only; `docs/dev/buildroot.md` Wi-Fi section). It supports 5 GHz AP mode **[unverified on 6.18 with this firmware; `F:` says so, uncited]**.
- 5 GHz keeps the 2.4 GHz band clear for Bluetooth on the same combo chip. LIVI's AP config says the same (`L:apbase:1`).
- The spec planned a separate USB Wi-Fi adapter (spec 3, 8). R110 uses the built-in radio, and leaves the adapter as an option.

### 3.2 hostapd (2.12, nl80211)

The values, from LIVI's base (`L:apbase`) with OneAuto's choices:

| key | value | note |
|---|---|---|
| `interface`, `driver` | `wlan0`, `nl80211` | |
| `hw_mode`, `channel` | `a`, `36` | Channels 36–48 are not DFS, so the AP starts at once. DFS channels need a 60 s channel check first, and that rules them out (`F:` inference; ETSI/FCC rule **[unverified]**) |
| `country_code`, `ieee80211d` | from settings, default `IN` (the reference region), `1` | Without a country the world domain marks 5 GHz no-IR and the AP can't start **[unverified]**. `wireless-regdb` (already in dev) gives the kernel the table |
| `ieee80211n`, `ieee80211ac`, `wmm_enabled` | `1`, `1`, `1` | WMM is required for HT and VHT rates |
| `ht_capab` | `[HT40+][SHORT-GI-20][SHORT-GI-40]` | |
| `vht_oper_chwidth`, `vht_oper_centr_freq_seg0_idx`, `vht_capab` | `1`, `42`, `[SHORT-GI-80]` | 80 MHz on 36–48 (spec 8: "5 GHz 80 MHz") |
| `wpa`, `wpa_key_mgmt`, `rsn_pairwise` | `2`, `WPA-PSK`, `CCMP` | WPA2-only, like LIVI's base. WPA3/SAE is left out: hostapd's SAE in Buildroot needs OpenSSL (`BR:package/hostapd/Config.in:71`), and LIVI steps down to WPA2 when SAE fails (`L:ap:420-425`) |
| `auth_algs`, `ignore_broadcast_ssid` | `1`, `0` | The SSID is visible. Hiding it adds no security and slows the phone's join **[unverified]** |
| `max_num_sta`, `ap_isolate` | `1` car, `2` dev; `1` | One phone in the car. Dev leaves room for the Mac (R127) |
| `wps_state`, `ctrl_interface` | absent | No WPS and no control socket: nothing else listens |

**`noscan=1`, from OpenWrt's patch (0.7.0-pre3).** Upstream hostapd 2.12 refuses `noscan` ("unknown configuration item"), which is why 0.7.0-pre1's AP never started; 0.7.0-pre2 dropped the key, and then took about 7 s from hostapd's start to `AP-ENABLED` on the Pi. Before a 40 or 80 MHz AP, hostapd scans for overlapping BSSes (`HT_SCAN`, `hw_features.c ieee80211n_check_40mhz`), then asks the driver for the scan results' noise survey, which brcmfmac answers by tuning to every channel for 90 ms (`brcmf_cfg80211_dump_survey`; the `set chanspec … fail` lines over 3 s of hardware run 2's dmesg). 2.12 has no option that skips the scan: `no_pri_sec_switch` would, but has no config key; OpenWrt main still carries its patch on hostapd git of August 2026. So the image carries OpenWrt's `300-noscan.patch` unchanged (`board/oneauto/patches/hostapd/`, Felix Fietkau's, BSD-3-Clause like hostapd; it applies to 2.12 with line offsets only).

The trade-off: with `noscan` the AP doesn't look for neighbours before it takes channels 36–48 at 80 MHz, and on 2.4 GHz would ignore 20/40 coexistence reports (we never run 2.4 GHz). A neighbour on 40 or 44 shares the airtime instead of making hostapd move or narrow. That is acceptable here: the AP is a private in-car hotspot for one phone, the car moves through neighbours in seconds, and the alternative is a hotspot so late that the phone gives up. hostapd's `-t` makes each of its lines carry its own time, so the next hardware run shows each step's real cost.

**The country before hostapd.** hostapd's `COUNTRY_UPDATE` step waits up to 5 s for a channel-list update unless cfg80211's country already is the one in its file (`hostapd.c setup_interface`; brcmfmac's wiphy is not self-managed, so that is the global country). The launcher sets it as soon as `wlan0` exists, makes `ap.conf` meanwhile, and starts hostapd once `iw reg get` shows it: up to 1 s, none once it is there, none if `iw` refused it.

**Start and fallback ladder** (LIVI's, `L:ap:380-450`; R145).
1. Once `wlan0` exists (`wireless: wlan0`), the launcher runs `iw reg reload` and `iw reg set <country>`, so cfg80211 hands the country to brcmfmac's wiphy, and the firmware, which holds the channel list, gets it.
2. It waits up to 1 s, polling every 100 ms, for `iw reg get` to show the country, and logs `country <cc>, channel 36: <state>`. Channel 36's state is logged, not waited for: it follows the country, and hostapd says why it can't use it. (0.7.0-pre2 waited up to 5 s for `iw phy` to list `* 5180 MHz`; iw 6.9 prints `* 5180.0 MHz`, so it waited the whole 5 s every boot.)
3. hostapd tries 80, 40, then 20 MHz, a second apart. Each try waits up to 10 s for the beacon, or until hostapd exits. The width is kept for that boot only.
4. It sets the country again and tries 20 MHz once more, at debug level, so nl80211's errors show.
5. Each failed try logs `hostapd at N MHz failed (<reason>)`, then every line of hostapd's output as `wireless: | …`, with the passphrase and the SSID's four hex digits replaced and no hexdumps. After the last try it logs `iw reg get`, the 5 GHz channel flags and `iw dev wlan0 info`.
6. If every try fails, Home says `no 5 GHz AP: channel 36 <state>` or `no 5 GHz AP: <hostapd's reason>`.
7. Once the AP is up, hostapd's own lines (its start, then each phone's join, handshake and leaving) go to the kernel log as `wireless: | hostapd: …`, cleaned the same way, 200 lines at most. hostapd logs `disassociated` for every station brcmfmac drops, also one it never had (`drv_callbacks.c hostapd_notif_disassoc` logs before it looks the station up). Such a station's first line is relayed with `(never associated here; its repeats not logged)`, and its repeats are not: in hardware run 2 one came every 20 s for the whole run and would have used up the 200 lines in about an hour.
8. Every 30 s while a station is associated: `wireless: station ..XX:YY: signal <dBm>, rx <rate>, tx <rate>, retries <n>, failed <n>; width <w> MHz, power save <on|off>`, from `iw dev wlan0 station dump`, `iw dev wlan0 info` and `iw dev wlan0 get power_save`. brcmfmac keeps no retry count in AP mode, so `retries` is `-`. Never a survey dump: brcmfmac answers one by tuning to every channel in turn.

`ap-ready` gives the AP's frequency as `iw dev wlan0 info` reports it, since hostapd may move the primary channel for its 40 MHz neighbours.

LIVI's last steps, 802.11n and then 2.4 GHz channel 6, are not taken (R118, R145). OneAuto logs `no 5 GHz AP` and stays wired-only instead. The reasons:
- A 2.4 GHz AP shares the band and the antenna with Bluetooth's HFP link on the same combo chip, and wireless Android Auto is specified for 5 GHz.
- A 2.4 GHz AP would only come up after the whole 5 GHz ladder had failed, more than 10 s after ui-up. By then a paired phone has usually had its VersionRequest, and `wpp.rs` announces 5180 MHz when the AP is not up yet. Telling the phone the truth (2437 MHz) would mean holding back VersionRequest until the launcher has settled. That changes the timing of the Bluetooth half, which works on hardware.
- Home's `wireless-off` line can't describe an AP that is up but degraded.

If the maintainer wants a 2.4 GHz test anyway, it needs `hw_mode=g`, `channel=6`, no `ht_capab` or `vht_*` keys and `ieee80211ac=0`; `ap-ready` saying 2437; and VersionRequest sent only once `ap-ready` exists.

Is 20 MHz enough? Android Auto video at 1080p60 is a few Mbit/s to roughly 10–20 Mbit/s **[unverified]**. A 1×1 802.11ac link gives about 50–70 Mbit/s of real TCP at 20 MHz and several times that at 80 MHz **[unverified]**, so every rung of the ladder carries the stream. 80 MHz buys headroom and shorter airtime per frame.

### 3.3 Addresses, DHCP and credentials

- **AP address:** `10.77.0.1/24` on `wlan0`. LIVI uses `10.10.0.1` (`L:wifiap:674`); any private /24 that isn't the dev LAN works.
- **DHCP: BusyBox `udhcpd`** (R119; one applet, against dnsmasq's separate package and listeners):
  - `start 10.77.0.10`, `end 10.77.0.20`, `interface wlan0`, `max_leases 4`;
  - `option subnet 255.255.255.0`, and **no router and no DNS option**, so the phone keeps mobile data for Maps and music;
  - the lease file goes to `/run`.

  LIVI's dnsmasq uses a range of .10–.50 with a 12 h lease (`L:wifiap:125-139`). Android's AA asks for this network by name and doesn't make it the default route **[unverified]**. Hardware item M5-6 checks that Maps still loads.
- **SSID:** `OneAuto-` plus the last 4 hex digits of the `wlan0` MAC.
- **BSSID:** the `wlan0` MAC, sent lower-case with colons (LIVI lowercases it, `L:aa:211`).
- **Passphrase:** 20 characters of base32 from `/dev/urandom`, about 100 bits, made once per unit (R120), and again after a phone is forgotten (oneauto-power's `k` removes root's copy; the next start makes a new one) or at every start with the setting "new at every start" (ui-up's `hotspot=new`): security audit M1. It's stored as `/var/lib/oneauto/wireless/ap.conf` (`ssid=`, `psk=`), root:oneauto `0640`, and written to a temporary file, synced, then renamed. OneAuto reads it to fill InfoResponse. hostapd gets it in `/run/oneauto-wireless/hostapd.conf` (root `0600`). Root's runtime files (`hostapd.conf`, `ap-ready`, `wireless-off`, udhcpd's leases) are in `/run/oneauto-wireless`, root's `0755`, never in `/run/oneauto`, which oneauto can write. On the data partition, `wireless/` and `bluetooth/` are root's and bound onto themselves (a mount point can't be renamed), because the data partition's root is oneauto's; OneAuto's paging order is `/var/lib/oneauto/wireless-phones`.

## 4. WPP: the messages on the AA RFCOMM link

**Framing** (`L:wpp:29-35, 97-120`):
- `[len u16 BE][id u16 BE][protobuf body]`, where **len counts the body only**.
- One RFCOMM read may hold several frames, or part of one.
- OneAuto caps len at 4096 and drops the link on a larger value. The phone is untrusted (spec 7.4).

**Message ids** (`L:wproto:10-22`):

| id | name | direction | M5 handling |
|---|---|---|---|
| 1 | WifiStartRequest | HU → phone | sent after the VersionResponse |
| 2 | WifiInfoRequest | phone → HU | answered with 3 |
| 3 | WifiInfoResponse | HU → phone | the credentials |
| 4 | WifiVersionRequest | HU → phone | sent first |
| 5 | WifiVersionResponse | phone → HU | logged: serial, device id |
| 6 | WifiConnectStatus | phone → HU | logged; 0 = joined |
| 7 | WifiStartResponse | phone → HU | logged |
| 8 / 9 | WifiPingRequest / Response | phone → HU / HU → phone | echoed (LIVI echoes the body, `L:wpp:67-69`) |
| 10 | WifiConnectionRejection | phone → HU | logged; ends the WPP link |
| 11 | WifiSetupInfo | — | not used by LIVI; ignored |

**Fields** (proto2, all optional; `L:wproto:79-164`):
- **VersionRequest (4):** 1 major int32, 2 minor int32, 3 supported_channel_type enum, 4 rep supported_channel_frequencies_mhz int32 (not packed), 5 car_info, 6 endpoint {1 ip string, 2 port int32}.

  LIVI sends major 6, minor 0, and the AP's centre frequency of channel 36 (5180) in field 4. Its test vector for channel 36 is `00 07 00 04 | 08 06 10 00 20 bc 28` (`L:wpp:37-45, 126-131`). OneAuto sends the same three fields, with field 4 from the AP's actual channel.
- **VersionResponse (5):** 1 major, 2 minor, 3 device_serial string, 4 status, 5 selected_channel_type, 6 mobile_device_identity {1 mobile_device_id, 2 connectivity_lifetime_id, 3 bluetooth_name, 4 bluetooth_address}, 7 setup_token bytes.
- **StartRequest (1):** 1 ip_address string, 2 port int32, 3 reason enum (0 user, 1 auto launch, 2 automatic restart). LIVI leaves the reason out (`L:wpp:47-54`). OneAuto sends `10.77.0.1`, `5277` and no reason.
- **StartResponse (7):** 1 ip, 2 port, 3 status.
- **InfoRequest (2):** empty.
- **InfoResponse (3):**
  - 1 ssid;
  - 2 password;
  - 3 bssid;
  - 4 security_mode: 8 is WPA2 personal, 40 is WPA2/WPA3;
  - 5 access_point_type: 0 static, 1 dynamic.

  LIVI sends 8 or 40, and type 0 (`L:wpp:56-65`). OneAuto sends 8 and 0.
- **ConnectStatus (6):** 1 status, 2 error_message_hint.
- **Status values** (`L:wproto:63-77`): 0 success; 1 unsolicited message; −1 no compatible version; −2 inaccessible channel; −3 incorrect credentials; −4 projection already started; −5 Wi-Fi disabled; −6 Wi-Fi not yet started; −7 invalid host; −8 no supported Wi-Fi channels; −9 instruct the user to check the phone; −10 phone Wi-Fi disabled; −11 network unavailable. Each is logged with its name.

**Order and timeouts** (`L:aa:22-23, 217-277`):
1. Send VersionRequest, then wait up to 10 s for VersionResponse. A different message is kept and handled next.
2. Send StartRequest, then serve the loop, with a 30 s silence ending it: InfoRequest gets InfoResponse, Ping gets Pong, and the rest are logged.

OneAuto keeps LIVI's two timeouts, and adds two rules:
- **No AP yet:** the link stays quiet, and VersionRequest waits up to 10 s for `/run/oneauto-wireless/ap-ready`, as LIVI waits for its AP before its handshake (`L:aa:114-121`). Then the exchange runs straight through: VersionRequest on the AP's own frequency, StartRequest as soon as the VersionResponse is in. Otherwise WPP ends with a log line, sending nothing, and the wireless thread tries again once the AP is up (§2.5). Until 0.7.0-pre2, VersionRequest went out at once and StartRequest waited for the AP; on hardware the phone gave up about 5 s after its VersionResponse (it reset the link, or sent an empty message 1), and the attempt was lost.
- **Wired session running:** StartRequest isn't sent (R123, as LIVI's "already projecting over USB", `L:aa:229-233`).

**Two different "WifiInfo" messages.** Don't confuse WPP with aasdk's names:
- aasdk's old `WifiInfoRequest` {1 ip req, 2 port} is field-compatible with WPP's StartRequest (`A:aasdk_proto/WifiInfoRequestMessage.proto`).
- aasdk's `WifiSecurityResponse` and `WifiCredentialsResponse` {1 password, 2 mode, 3 ssid, 4 channels, 5 ap type} (`A:aasdk_proto/WifiSecurityResponseMessage.proto`, `A:protobuf/aap_protobuf/service/wifiprojection/message/WifiCredentialsResponse.proto`) belong to the **in-session Wi-Fi projection channel**. That channel is channel 18 in LIVI (`L:consts:127`), descriptor field 14 {1 car_wifi_bssid}, with ids 0x8001/0x8002. LIVI offers it when it knows a BSSID, and answers the credentials request inside the AA session (`L:disc:428-435`, `L:proto:600-604, 1079-1100`).
- The field numbers differ, so the two must never share a type. **M5 doesn't offer channel 18** (R124). The RFCOMM path covers the first connection, and whether channel 18 speeds up later ones is open question 10.4.

## 5. TCP 5277, and the session on top

- **Listener.** OneAuto listens on `10.77.0.1:5277` only, and only once the AP is ready. LIVI binds `0.0.0.0:5277` (`L:server:27`); binding the AP address keeps the port off every other interface (R121).
- **One session at a time.** OneAuto has one display. A second connection is accepted and closed straight away, with a log line.
- **Socket options:**
  - `TCP_NODELAY` (`L:server:66`);
  - keepalive: LIVI uses 5 s idle and a 5 s interval (`L:server:19, 64-72`). OneAuto uses 5 s idle, a 1 s interval and 3 probes, so a phone that drives off is seen in about 8 s. The USB link sees an unplug at once; TCP needs this, because OneAuto's session has no ping timeout (`crates/oneauto/src/m1.rs:31-60`) and LIVI's has one (`L:proto:149-151`).
  - read timeout `READ_TIMEOUT` (10 ms) and write timeout 2 s, the UsbLink values (`crates/aa-transport/src/usb.rs:22-28`).
- **Same bytes as USB from here on** (LIVI's "Both" row, report §4):
  - the 4-byte frame header and flags (M1 §1);
  - VersionRequest and Response;
  - TLS 1.2 carried in channel-0 frames, with OneAuto as client and the same head-unit certificate;
  - AuthComplete, discovery and the channels.

  A TCP read can return any number of bytes, as a USB bulk read can, and `FrameReader` already reassembles across reads. **No session code changes** (R122).
- **Discovery change: Bluetooth channel 10** (M3 §5.2). M3 left it out because no Bluetooth existed. With an adapter present, OneAuto offers it on every session (R124):
  - `car_address` is the adapter's real address, and the pairing methods are [2] (numeric comparison);
  - a pairing request (0x8001) is answered 0x8002 {status 0, already_paired = whether that phone address is bonded in BlueZ}.

  LIVI always offers channel 10, with methods [4, 2], and always answers "already paired" (`L:disc:389-402`, `L:proto:563-589`).

## 6. Timing: ignition to projection

**What the phone needs:**
- Bluetooth on, and bonded to OneAuto (one-time pairing, §2.3);
- Wi-Fi on, and 5 GHz allowed in its country;
- Android Auto with wireless projection enabled. Wireless AA needs Android 11 or later, which the realme GT 6 has **[unverified]**;
- the phone unlocked once since its own boot **[unverified]**.

No internet is needed.

**Estimates.** Each stage is logged with its uptime (R128), so the hardware run replaces these numbers.

| stage | from | est. | note |
|---|---|---|---|
| power on → first frame | G1 | 6 s target (M4c); 13 s by eye today | not M5's to change, and M5 must not add to it (§8) |
| modules load (bt, rfcomm, hci_uart, cfg80211, brcmfmac, nf_tables) | first frame | 0.1–0.3 s | from squashfs, after the frame |
| BT firmware patch over UART, hci0 up | modules | 0.5–1.0 s | BCM4345C0.hcd, about 60 KB **[unverified]** |
| dbus-daemon + bluetoothd ready | in parallel | 0.2–0.4 s | |
| brcmfmac firmware, wlan0, hostapd AP-ENABLED | in parallel | 1.0–2.0 s | no DFS wait (channel 36). Hardware run 2 (pre2): `wlan0` at about 2.1 s, `ap-ready` at 14.7 s; pre3 removes the 5 s channel wait and the scan, so about 0.5–1 s after `wlan0` is expected |
| page the phone + HFP SLC | hci0 up | 0.5–3 s | page scan at 1.28 s intervals **[unverified]** |
| phone opens the AA RFCOMM | SLC | 1–3 s | phone-side |
| WPP exchange | RFCOMM | 0.2–0.5 s | waits for the AP if it's not up yet |
| phone joins the AP + DHCP | InfoResponse | 2–4 s | scan on the given frequency, 4-way handshake, DHCP |
| TCP + version + TLS + discovery + first video frame | join | 1–1.5 s | as wired |
| **first frame → projection** | | **≈ 6–13 s** | |
| **ignition → projection** | | **≈ 12–19 s** at a 6 s boot (≈ 19–26 s at today's 13 s) | WirelessAndroidAutoDongle: "connection under 30 seconds", including its own Linux boot (`F:`) |

The gate (R128) is ignition → projection of **20 s or less, as the median of 5 cold starts**, with the phone bonded and nearby, once M4c meets 6 s. Until then the post-frame part is gated: **first frame → projection, 14 s or less**.

## 7. Wi-Fi client use (the dev image's `wifi.txt`)

- **One radio.** The CYW43455 is the only Wi-Fi radio. brcmfmac can run a station and an AP together only on one channel **[unverified: `iw list` "valid interface combinations" on this firmware]**. The maintainer's home network is on 2.4 GHz (the extender), so a concurrent AP would have to sit on that 2.4 GHz channel, beside Bluetooth.
- **So the two are mutually exclusive (R127):**
  - **Car image:** no client and no `wpa_supplicant` at all. `check-config.sh` keeps refusing `WPA_SUPPLICANT` there. The AP is the only Wi-Fi use.
  - **Dev image with `wifi.txt` on p1:** the client wins. No AP starts, and "Wireless AA: off (dev Wi-Fi client)" shows on Home. That's today's behaviour, and the maintainer's only SSH path (no Ethernet).
  - **Dev image with `oneauto-ap` on p1:** the AP wins and `wifi.txt` is ignored. The Mac can join `OneAuto-XXXX` (`max_num_sta=2` on dev), and SSH on 22 is allowed on the AP for dev only (§8.3). Logs also reach p1 through `oneauto-debug`, as today.
- **A USB Wi-Fi adapter** for the AP, with the built-in radio left as the client, is the spec's original plan. It stays possible: the launcher's interface name is one variable. It isn't built in M5.

## 8. The car image: boot cost, footprint, exposure

### 8.1 Zero before the first frame (R111, R112)

- **Kernel.** Every radio driver, plus netfilter, is a module (`CONFIG_MODULES=y`, a change to R70). The `Image` the firmware loads grows only by module support, not by about 1.5 MB of drivers.

  This matters because the firmware reads the 19 MB `Image` in an estimated 0.2–0.6 s (m4c research F2). Building the radios in would add tens of milliseconds before the kernel even starts, plus their initcalls.

  Modules load from squashfs after the frame, when their firmware is readable. That also removes the dev image's "brcmfmac asked for firmware before / was mounted" reprobe (`docs/dev/buildroot.md` Wi-Fi section).
- **config.txt drops `disable-bt` and `disable-wifi`.** The chips are powered, but no driver binds until the modules load.
  - The DT nodes (the `uart0` serdev child for Bluetooth, and `mmcnr` for SDIO) are probed at boot by their parent drivers. The SDIO bus enumerates the chip once, with no function driver.
  - *Hardware item M5-2* measures this: the 5-boot median of Pi time must move by 30 ms or less (R94's noise), or the fallback applies. The fallback keeps `mmcnr` off until the launcher turns it on (`dtoverlay=sdio`-style rebind) **[unverified]**.
- **Init.** Since M6 (R142) init starts no launcher of its own: `::once:/usr/sbin/oneauto-modules`, the one late-module loader, waits for `/run/oneauto/ui-up` (a file OneAuto writes after its first display commit, or after 3 s without a display, the audio thread's SPLASH_WAIT rule) with fork-free 100 ms polls (a `read -t` on a root FIFO: this BusyBox has no NOFORK applets, so a `sleep` poll would be a fork and exec beside OneAuto's start). It then loads every late module, locks module loading, and only then starts `oneauto-wireless`, telling it whom the radio was loaded for (R127: `ap`; in the dev image `client` when `wifi.txt` keeps it for the Wi-Fi client, or `p1` when the boot partition can't be read). The launcher loads and locks nothing itself.
- **`kernel.modules_disabled=1`** after the last module loads, so nothing can load kernel code after that (R111): `oneauto-modules` writes it on every boot of both images, whatever `ui-up` says (R139), with the shell's own `echo` (no fork, R144), and reads it back. In the car image a backstop locks it 90 s after the wait for `ui-up` ends, whatever the loader is doing (R143). The dev image's Wi-Fi client no longer loads modules, so its boots are locked too. brcmfmac is loaded for the radio's owner: as M5 verified it for the access point, and with `feature_disable=0x2000` (no firmware supplicant) for the dev Wi-Fi client.

### 8.2 BlueZ and friends: footprint, and the alternatives

- **What's added** (Buildroot 2025.02.20):
  - `bluez5_utils` 5.79 with its client, tools, OBEX and every plugin option off (`BR:package/bluez5_utils/Config.in`; the network plugin defaults to on and is turned off);
  - `dbus` 1.14.10;
  - `hostapd` 2.12 with nl80211 and internal crypto;
  - `libnl`, `nftables` with `libmnl` and `libnftnl`;
  - `brcmfmac_sdio-firmware-rpi` with its `_BT` and `_WIFI` options;
  - `wireless-regdb`;
  - BusyBox `udhcpd`.

  `libglib2` and `expat`, which BlueZ and dbus need, are already in the image for GStreamer and fontconfig.
- **Size.** About 4–6 MB uncompressed on the root, and 2–3 MB on squashfs-lz4 **[estimate; Task 8 records the real numbers]**, plus about 2 MB of modules in `/lib/modules`. squashfs reads on demand, so none of it is read before the frame.
- **Cost after the frame:** about 0.2–0.4 s of CPU for dbus-daemon and bluetoothd, on cores the session isn't using yet.
- **Alternatives considered:**

| option | for | against | decision |
|---|---|---|---|
| **BlueZ + dbus, OneAuto talks D-Bus (zbus)** | The standard stack. Pairing, SSP, key storage, SDP and reconnect are all done. LIVI uses the same split (`L:bt`) | 2 daemons, about 3 MB | **chosen** (R113) |
| Kernel sockets only (RFCOMM socket + mgmt API, no bluetoothd) | No dbus or bluetoothd | We would write an SDP server, the mgmt pairing agent and link-key storage. Weeks of work, and the saving lands after the frame, where G1 doesn't count | rejected |
| Our own userspace stack over the HCI user channel (LIVI's `livi-bt-host`) | No daemons at all | Months of work, and a security-sensitive surface | rejected |
| BTstack | small | not GPL-compatible for us | rejected |
| BlueALSA or PipeWire for calls | HFP audio | No call audio in M5 (§9) | later (M5b) |

- **Rust bindings: `zbus` 5 (MIT), blocking API.** It's pure Rust (no libdbus C library to cross-build), needs no tokio, and is already resolved in `Cargo.lock` at 5.19 (through Slint's optional winit backend). About 200 lines of `Profile1` and `Agent1` interfaces.
  - **`bluer`** (BSD-2, BlueZ's own crate) has these ready, but pulls in tokio and libdbus (`dbus` crate) for a codebase that is thread-based and has neither. It was rejected (R114).

### 8.3 Exposure

- **Listeners in the car image:**
  - `udhcpd` on UDP 67, on `wlan0` only;
  - OneAuto on `10.77.0.1:5277` while the AP is up;
  - bluetoothd's RFCOMM and L2CAP services, only to bonded devices for AA and HFP. SDP is open, as on every Bluetooth device.

  There's nothing else: no SSH, no telnet, and no hostapd control socket. Task 10's QEMU test reads `/proc/net/{tcp,udp}` in the car image.
- **nftables** (R121), `table inet oneauto`:
  - input policy drop, accepting `lo`, `ct state established,related`, `iifname wlan0 udp dport 67` and `iifname wlan0 tcp dport 5277`;
  - forward policy drop;
  - `net.ipv4.ip_forward=0`, and IPv6 off on `wlan0`.

  The dev image also accepts TCP 22 and the rest of the dev interfaces as they are today.
- **Trust chain:** only a bonded phone gets the passphrase, over an encrypted link (§2.1). Only one station is allowed (`max_num_sta=1`), and the AA parsers already treat the phone as untrusted. The TLS layer authenticates nothing about the phone (LIVI's accept-any verifier, report §9); over Wi-Fi, the WPA2 key is what keeps strangers out.
- **OneAuto stays unprivileged.** It reaches BlueZ through a D-Bus policy file that allows user `oneauto` to send to `org.bluez` and nothing else. Every root step (modules, hostapd, udhcpd, nft, dbus-daemon, bluetoothd) is in the shell launcher. This replaces spec 7.1's root `oneauto-netd` daemon (R114).

## 9. Calls: the recommendation

- **Not in M5. A follow-up, M5b "Bluetooth calls" (R116).**
- **What calls need:**
  - SCO links on the Pi 4. Pi OS routes the CYW43455's SCO over PCM to its pins by default; HCI routing needs a vendor command **[unverified]**. One Pi guide had phone-to-Pi audio work and the Pi-to-phone mic fail over PCM routing (`F:` sefod.eu).
  - CVSD at 8 kHz, or mSBC at 16 kHz with codec negotiation.
  - Echo cancellation for a car cabin.
  - The call UI: answer and hang up, through AA's phone status channel 14 (M3 §5.1).

  Each is a hardware risk on its own. Putting them on M5's critical path would hold wireless projection back for a feature that wired AA doesn't have either (M2 10.4).
- **M5 (R116):** the SLC only, and the hardware run records where call audio goes (item M5-12).
  - If the phone keeps the audio on its handset, that's fine until M5b.
  - If the call goes silent, M5 adds one rule: OneAuto drops the HFP link once the TCP session is up. The phone keeps the AA session over Wi-Fi without it **[unverified]**.

## 10. Open questions for the hardware run

1. Does the phone open the AA RFCOMM to a profile with `RequireAuthentication=true` right away, or only after retries (§2.1)? The log shows the time between the HFP SLC and the RFCOMM `NewConnection`.
2. Does the realme need the LE advertisement of the AA UUID (§2.1)? If wireless never starts without it, add LIVI's `LEAdvertisement1` (about 30 lines).
3. Where does call audio go with an HF that has no SCO (§2.4, §9)?
4. Does offering channel 18 (in-session Wi-Fi projection) change anything (§4)?
5. Does 80 MHz come up on brcmfmac in AP mode (`AP-ENABLED` in hostapd's log, and the width in `iw`)? If not, the ladder's step is recorded. (Hardware run 2: yes.)
8. Who is the station hostapd logged as `disassociated` every 20 s in hardware run 2 (`e2:e7:…`, locally administered, never associated, first seen within 2 s of the phone's join)? The station line every 30 s and hostapd's own times settle whether it is the phone's second address.
9. Why were 25–38% of wireless frames late (G2 `repeats`) against 3% over USB in the same boot? The 30 s station and session lines give the link's rates and failures and where frames wait.
6. Is the adapter address real, or the chip's default `43:45:C0:00:1F:AC`? The Pi's firmware fills the DT's `local-bd-address` **[unverified]**.
7. The dev console on `ttyS0` (the mini UART), once Bluetooth has the PL011: does `enable_uart=1` pin the core clock, and does the overclock still hold (R127)?
