# M5b design: Bluetooth calls and music

Written on 29 Nov 2026 for branch `w2-bt-calls`, on top of M5 Tasks 1–8 (`m5-plan`). It extends `docs/protocol/wireless.md`
(§ numbers without a prefix are this file's; `P§` is m5-protocol's). Rulings are **RB1–RB16** so they don't collide with
the R-numbers other wave-2 branches take; the controller renumbers them when merging.

**In one paragraph.** Call audio stays inside OneAuto. The CYW43455's SCO is routed over HCI by one device-tree property
that the kernel's own Broadcom driver applies when `hci_uart` loads (no root code, no vendor command from user space).
OneAuto, unprivileged, listens on a kernel SCO socket once a bonded phone's HFP link is up, and bridges the call to the
mixer it already has (a new `Call` stream that silences media) and to the mic thread it already has (a call tap). CVSD
is the default codec: the controller transcodes it, so the host sees 16-bit PCM at 8 kHz and needs no codec library.
mSBC is built and tested, but stays off until the hardware run proves wideband over the Pi's UART (RB5). No BlueALSA,
no PipeWire, no new daemon. Music (A2DP sink with SBC and AAC, AVRCP through BlueZ's `MediaPlayer1`) is designed here
and not built in this branch.

## Sources

- **The pinned kernel**, raspberrypi/linux `cff533ae` (6.18.50), read in the server's Buildroot output (`K:` below):
  - `K:drivers/bluetooth/hci_bcm.c:630-637`: at setup, if the DT gave PCM parameters, the driver sends them with
    `btbcm_write_pcm_int_params`; `:1234` reads `brcm,bt-pcm-int-params` (5 bytes) in `bcm_of_probe`, and
    `:1533` calls that from `bcm_serdev_probe`, the Pi's path;
  - `K:drivers/bluetooth/btbcm.c:199-215`: that is vendor command `0xfc1c`; `K:drivers/bluetooth/btbcm.h:36-42`: the
    five bytes are routing, rate, frame sync, sync mode, clock mode;
  - `K:arch/arm/boot/dts/broadcom/bcm271x-rpi-bt.dtsi`: the Pi 4's `bt` node under `uart0` has no such property, so
    the controller keeps its firmware default;
  - `K:net/bluetooth/sco.c:637-657`: `sco_sock_create` checks only the socket type, **no capability**; `:957-958`: with
    `BT_DEFER_SETUP`, the first `recvmsg` accepts the link with the voice setting chosen; `:339-349`: a transparent
    (mSBC) link needs eSCO and the controller's transparent-data feature;
  - `K:include/net/bluetooth/bluetooth.h:79,120-127`: `BT_DEFER_SETUP` 7, `BT_VOICE` 11, `BT_VOICE_CVSD_16BIT` 0x0060,
    `BT_VOICE_TRANSPARENT` 0x0003; `K:include/net/bluetooth/sco.h:32-41`: `sockaddr_sco`, `SCO_OPTIONS`.
- **Buildroot 2025.02.20** (`BR:`): `package/sbc` 2.0, "LGPL-2.1+ (library)"; `package/bluez5_utils/Config.in:70`:
  `BLUEZ5_UTILS_PLUGINS_AUDIO` is the "a2dp and avrcp" plugin set.
- **libsbc's header** (`sbc.h`, Debian trixie's 2.1, the CI image's runtime library): `sbc_t`'s layout,
  `sbc_init_msbc`, `sbc_encode`, `sbc_decode`, `sbc_finish`.
- **LIVI** (`L:sco` = `livi-hfp/src/sco.rs`, read for behaviour only): a CVSD-only SCO socket, `BT_VOICE` 0x0060, the
  accept-by-read, `SCO_OPTIONS` for the MTU. It routes nothing: it never sends `0xfc1c`.
- **Research note** `pi4_feasibility.md` (`F:`), "Bluetooth HFP calls and A2DP streaming".
- **OneAuto's own:** `docs/protocol/input-audio-and-focus.md` 2.8 (AA telephony channel 7 not offered), R97 (bit-perfect ALSA), R113 (no
  PipeWire, no BlueALSA), R115 (paging), R116 (SLC only in M5), R126 (the `wireless` switch), R133 (channel 10 on
  wireless sessions only), `buildroot/board/oneauto/check-config.sh` (the car image denies `BLUEZ_ALSA` and every
  `BLUEZ5_UTILS_PLUGINS_*`).
- **[unverified]** marks background knowledge with no source read in this pass. Each one is in §11 or an open question.

## 1. Where call audio goes on a Pi 4

```
 phone (AG) ──eSCO/SCO over the air──► CYW43455 ──┬─► PCM/I²S pins (GPIO 18–21)   ← firmware default [unverified]
                                                   └─► HCI over the PL011 UART at 3 Mbaud ─► kernel SCO socket
                                                        (routing = 1 "transport", RB1)
```

- **Air codecs.**
  - **CVSD**, narrowband, 8 kHz, mandatory. The controller does the CVSD transcoding: with voice setting
    `BT_VOICE_CVSD_16BIT`, the host reads and writes **16-bit linear PCM at 8 kHz**, 2 bytes a sample. Nothing to
    decode on the CPU.
  - **mSBC**, wideband, 16 kHz, HFP 1.6+, after codec negotiation (`AT+BAC`, `+BCS`). The link is "transparent": the
    host gets the air bytes and does the codec itself. Each 7.5 ms is one **60-byte H2 frame**: a 2-byte header
    (`0x01`, then `0x08`/`0x38`/`0xc8`/`0xf8` for sequence 0–3), a 57-byte SBC frame (16 kHz mono, 8 subbands,
    15 blocks, loudness, bitpool 26; first byte `0xad`) and one pad byte. 120 samples a frame.
- **Packet size.** Over HCI the controller hands over SCO packets of its own size (often 48 or 60 bytes, the `sco_mtu`
  from Read Buffer Size) **[unverified for this firmware]**. OneAuto writes one packet of the same size for each packet
  it reads (§4.3), the scheme PulseAudio and PipeWire use for HCI SCO, so it needs no clock of its own.
- **The Pi trouble spot** (`F:`: phone-to-Pi audio worked and the mic didn't, on a Pi whose SCO went to PCM). Pi OS
  fixes it from user space with a root `hcitool` vendor command after each `hciattach` **[unverified: pi-bluetooth's
  bthelper]**, bytes `01 02 00 01 01`: routing 1 (transport), 512 kHz, short frame sync, master, master. The pinned
  kernel's own driver sends exactly that command from the DT (Sources), during `hci_uart`'s setup, which runs after
  `ui-up` because `hci_uart` is a module (R111). So:

**RB1. SCO goes over HCI through the device tree.** The bluetooth node gets `brcm,bt-pcm-int-params = [01 02 00 01 01]`
as a second fragment of `oneauto-mmcnr.dtso`, the board overlay the firmware already loads (R136). A second overlay
file would cost the firmware one more FAT read before the kernel (tier 0); a property in an overlay it reads anyway
costs nothing measurable. No root helper, no `hcitool`, no vendor command from OneAuto. Hardware item B-1 reads the
property back from `/proc/device-tree`, and B-2 proves both directions.

## 2. Three ways to carry the call: the choice

| | **A. In-process SCO (chosen)** | B. BlueALSA | C. PipeWire + WirePlumber |
|---|---|---|---|
| What runs | OneAuto opens a kernel SCO socket and bridges it to its own mixer and mic thread | `bluealsa` daemon (its own HFP-HF over `RegisterProfile`, SCO, codecs) and an alsa-lib PCM plugin that OneAuto opens as `bluealsa:…` devices | `pipewire`, `wireplumber` (Lua), SPA's bluez5 plugin with its native HFP backend, and a session D-Bus |
| HFP ownership | OneAuto already runs the HF SLC for wireless AA (R115). It extends that one state machine | **Conflicts.** BlueALSA registers its own HFP-HF profile. Two HF owners for one UUID: either OneAuto drops its SLC (and its wireless-AA wake-up, P§2.5) and drives calls through BlueALSA's RFCOMM pass-through, or BlueALSA runs without HFP, which is no use | **Conflicts** the same way: the native backend registers HFP-HF |
| ALSA design (R97) | Unchanged: OneAuto keeps `hw:` exclusively, bit-perfect; the call is one more mixer stream | The call arrives as two extra ALSA PCMs OneAuto must open beside the DAC; still fine for R97, but a second audio graph to debug | PipeWire takes the ALSA devices itself. OneAuto would become a PipeWire client, or fight it for `hw:`; R97's bit-perfect path would need PipeWire's pro-audio profile |
| Privileges | None new: SCO sockets need no capability (`K:sco.c:637`) | A daemon on the system bus, as root or its own user, plus a D-Bus policy for it | User daemons, plus a session bus |
| Boot cost (all tier 2+) | Zero processes. One socket at the first SLC, one thread at the first call | One more daemon after `ui-up`, est. 50–100 ms CPU **[estimate]** | Three processes and their config parsing, est. 0.3–1 s CPU **[estimate]**; WirePlumber's Lua start is the slow part |
| Image size | CVSD: nothing. mSBC: libsbc, about 60–90 KB **[estimate]** | bluez-alsa plus libsbc, about 0.5–1 MB **[estimate]** | 8–15 MB with Lua and the SPA plugins **[estimate]** |
| Car image rules | Already allowed | `check-config.sh` denies `BLUEZ_ALSA` (R113) | R113: no PipeWire |
| Work | About 900 lines of Rust with tests (this branch) | Glue, and moving the SLC | Glue, a session manager config, and an R97 rework |

**RB2. Call audio is handled in-process (option A).** It is the only option that keeps the one HF state machine M5
needs for wireless AA, keeps R97's direct ALSA path and R113's image, and adds no process and no privilege. The cost
is code we own: the SCO socket (about 150 lines), the codec framing (about 200), the bridge (about 100); the SBC maths
stays in libsbc (§4.2).

## 3. HFP beyond the service-level connection

### 3.1 Features (RB3)

| | Bits OneAuto sets | Why |
|---|---|---|
| `AT+BRSF` (HF) | 2 CLI presentation, 4 remote volume, 5 enhanced call status; 7 codec negotiation **only when mSBC is offered** (RB5) | Caller number, `+VGS`/`+VGM`, `AT+CLCC`. No 0 (EC/NR: the phone keeps its own, §5), no 1 (three-way calling), no 3 (voice recognition: AA's assistant has the AA mic), no 8 (HF indicators) |
| SDP `SupportedFeatures` (BlueZ `Features` option) | 2 CLI, 4 remote volume; 5 wideband speech only with mSBC | The same set in SDP's numbering |
| Version | 0x0108 (HFP 1.8), as M5 | |

M5's R116 "features 0" is replaced by this. Codec negotiation stays off for CVSD-only: without bit 7 the AG never
sends `+BCS` and opens a CVSD link, one round trip fewer.

### 3.2 The HF state machine

One pure state machine (`aa-wireless/src/hfp.rs`, no I/O), fed lines by M5's `LineReader` (512-byte cap) and the clock:

1. **SLC** (P§2.4 plus codecs): `AT+BRSF=<f>` → `+BRSF` (the AG's bits are kept) → `AT+BAC=1,2` only if both sides
   negotiate codecs → `AT+CIND=?` (the indicator names, in the AG's order) → `AT+CIND?` (their values) →
   `AT+CMER=3,0,0,1` → up.
2. **After the SLC:** `AT+CLIP=1`, `AT+VGS=15`, `AT+VGM=15` (OneAuto's own gains are full: the car's volume setting
   is the master, §6), and `AT+CLCC` when the AG has enhanced call status.
3. **One command at a time.** Commands wait in a queue (at most 16); the next goes out on `OK`, `ERROR` or
   `+CME ERROR`. A command with no answer in 10 s counts as `ERROR`, so a silent phone can't stall the queue.
4. **Unsolicited results:**
   - `+CIEV: <i>,<v>` against the names from `AT+CIND=?`: `call` (0/1), `callsetup` (0 none, 1 incoming, 2 dialling,
     3 alerting), `callheld`, `service`, `signal`, `battchg`, `roam`. A change of `call` or `callsetup` sends `AT+CLCC`
     (with enhanced call status) to learn the number of a call the phone or AA dialled;
   - `RING`: an incoming call, even before `callsetup` says so;
   - `+CLIP: "<number>",<type>[,…,"<name>"]`: the caller;
   - `+CLCC: <idx>,<dir>,<status>,<mode>,<mpty>[,"<number>",<type>]` lines, then `OK`: the calls now;
   - `+BCS: <id>`: the AG picks a codec; the HF confirms with `AT+BCS=<id>` if it offered that codec, or sends
     `AT+BAC=<list>` again if it didn't (HFP 1.7 §4.11.3) **[spec read from memory: unverified]**;
   - `+VGS: <n>` / `+VGM: <n>` (0–15; some AGs write `=`): the phone's buttons, applied to the call's speaker and mic
     level (§6).
5. **User commands** (the Phone screen, §8): `ATA` (answer an incoming call), `AT+CHUP` (decline or end), `ATD<n>;`
   (dial; `<n>` only `0-9 * # +`, 1–32 characters, checked before it reaches the AG), `AT+VTS=<c>` (DTMF during a
   call), and the recents fetch (§3.3). A command that makes no sense in the state (answer with no incoming call) is
   dropped with a log line, not sent.
6. **The AG's own commands** to the HF (M5 answers `AT+BRSF=`, `AT+CHLD=?`): kept as M5.

Every field the phone sends is parsed with bounds: numbers to 32 characters, names to 64, at most 7 calls in a
`+CLCC` list, 20 indicators, 20 entries a recents list. Anything malformed is ignored, never a panic; the random-lines
test runs 10 000 inputs (M5's harness, biased to these keywords).

### 3.3 Recents and contacts (RB4)

- **Recents come from the phone over the HFP link itself**, with the phonebook AT commands: `AT+CPBS="MC"` (missed),
  `"RC"` (received), `"DC"` (dialled); for each, `AT+CPBR=?` (the index range) and `AT+CPBR=1,<n>` with n at most 20.
  Lines are `+CPBR: <i>,"<number>",<type>,"<name>"`. Android's HFP gateway answers these from its call log after the
  user allows "contacts and call history" for the car **[unverified on the realme]**.
- **Fetched on demand only** (tier 3): when the Phone screen opens, not at the SLC. Held in memory, never written to
  The data partition: a car's SD card shouldn't keep the maintainer's call log.
- **No PBAP.** PBAP needs `obexd` (BlueZ's OBEX daemon, off in the car image, P§8.2) on a session bus, an OBEX client
  over D-Bus, and a vCard parser. That is a second daemon and a second bus for a list the HFP link already gives. So
  no vCard parser in this branch, and **no contact list**: dialling a contact by name is Android Auto's (it has the
  phone's contacts), and the native screen has the keypad and recents. A name is shown when the phone gave one: from
  `+CLIP`, or from a recents entry with the same number.

### 3.4 Codec choice (RB5)

- **CVSD by default.** It needs no host codec, and it is the path the controller is surest to support over HCI.
- **mSBC is opt-in** until hardware item B-4 passes: OneAuto offers it only if the file `/var/lib/oneauto/hfp-msbc`
  exists **and** libsbc opens. Two unknowns make it a hardware question: whether the CYW43455's firmware carries
  transparent eSCO over HCI on the UART at all, and whether it needs Broadcom's "enable wideband speech" vendor
  command, which Android's Broadcom vendor library sends and Linux does not **[unverified]**. When B-4 passes, the
  default flips (one constant), and the car image gets `BR2_PACKAGE_SBC` (§10). **w1-calls:** no image has libsbc
  yet, the dev image included: the system partition (32 MiB) had 4 KiB free. B-4 needs room made first (the cost is
  in the w1-calls report); until then a call is CVSD, and `hfp-msbc` logs "no libsbc: CVSD only".
- **libsbc** (LGPL-2.1+, BlueZ's codec library; Buildroot's `sbc` 2.0) is opened with `dlopen` only when the opt-in
  file exists, once, when the HFP profile is registered (the SDP record must already say "wideband"), so it is never
  mapped at OneAuto's start (tier 0). Without the file, the whole check is one `stat`. Dynamic loading of an LGPL library from a GPLv3
  program is fine. A pure-Rust SBC was rejected for now: the codec itself is about 800 lines of filter-bank and
  bit-allocation code with an 80-coefficient prototype filter, for a path the hardware may not even carry.
- **Packet loss.** A frame with no H2 sync, the wrong SBC sync byte or a decode error plays as 7.5 ms of silence.
  Better concealment waits for B-4.

## 4. SCO in OneAuto (RB6–RB8)

### 4.1 Listening and accepting (RB6)

- `socket(AF_BLUETOOTH, SOCK_SEQPACKET, BTPROTO_SCO)`, bound to any adapter, `BT_DEFER_SETUP` on, `listen`. Opened
  **at the first established SLC**, not at start: tier 2, and nothing before `ui-up` (the wireless thread itself
  starts only after `ui-up`, R112). One listener for the process.
- **Bonded phones only.** With deferred setup, `accept` returns the phone's address before the link is accepted.
  OneAuto accepts only the address whose SLC is up **and** which BlueZ lists as paired and trusted (the same gate as
  M5's AA link). Anything else is closed unaccepted, so the kernel rejects the link. The HFP fd itself arrives only
  over an authenticated, encrypted link (`RequireAuthentication`, R115), and pairing happens only in the user's
  window (R125): no change to pairing security.
- Then `BT_VOICE` is set for the codec the SLC negotiated (`0x0060` CVSD, `0x0003` mSBC), and a 1-byte `read` accepts.
- One call link at a time: a second SCO connection while one runs is refused.

### 4.2 The codec seam

```rust
pub trait Codec: Send {          // 16 kHz mono PCM on OneAuto's side, SCO packets on the phone's
    fn decode(&mut self, packet: &[u8], pcm: &mut Vec<i16>);
    fn encode(&mut self, mic: &mut VecDeque<i16>, len: usize) -> Vec<u8>;
}
pub trait Sbc: Send {            // one 57-byte mSBC frame <-> 120 samples; libsbc behind it
    fn decode(&mut self, frame: &[u8], pcm: &mut [i16; 120]) -> bool;
    fn encode(&mut self, pcm: &[i16; 120], frame: &mut [u8; 57]) -> bool;
}
```

- `Cvsd`: PCM pass-through, with 8 → 16 kHz (linear) on the way in and 16 → 8 kHz (pair average) on the way out, so
  the mixer and mic see one rate whatever the codec.
- `Msbc<S: Sbc>`: H2 framing both ways (sync search, sequence numbers, padding), bounded buffers (at most 4 frames
  held), silence for a bad frame. Its tests use a fake `Sbc`; the libsbc round trip runs where the library is (CI's
  Linux image).

### 4.3 The bridge (RB7)

One thread, `bt-call`, per SCO link, started at the accept (tier 3):

1. Read one packet (100 ms timeout). `0` or an error: the link is gone.
2. Decode to 16 kHz, apply the phone's `+VGS` level, and send to the mixer's `Call` stream.
3. Take the mic samples that arrived since (the mic thread's call tap, a bounded channel); keep at most 80 ms of them,
   dropping the oldest, so the mic can't drift into latency.
4. Encode exactly one packet of the size just read, from those samples (silence if short, or while muted), and write
   it.

Writing what was read paces the uplink by the controller's own clock: no timer, no drift against the phone. At the end
the bridge stops the `Call` stream and gives the mic back.

### 4.4 Into OneAuto's audio (RB8)

```
 SCO ─► Codec::decode ─► 16 kHz mono ─► AudioSink(Stream::Call) ─► Mixer ─► ALSA hw: (R97)
 SCO ◄─ Codec::encode ◄─ 16 kHz mono ◄─ Mic call tap ◄─ mic thread ◄─ ALSA capture (the `mic` setting, R38)
```

- **Mixer:** a fourth stream, `Call`, 16 kHz mono like Speech. While it plays, **media goes to 0** (down in 100 ms),
  whatever the duck rule, and comes back after the call at that rule's own pace (about 1.4 s from silence under the
  stream rule); Speech and System still mix on top. AA itself pauses its media for
  a call; this also covers M6's local music if the player doesn't pause (R149's arbiter is the right place, seam
  `m6-audio`).
- **Mic:** the mic thread gets a second consumer. While a call holds the tap, every period goes to the call and none to
  the AA outbox; the device is open while either wants it. The AA session's end closes only AA's side.

## 5. Echo (RB9)

- The car is a speakerphone: the far end's voice leaves the speakers and comes back in the mic.
- **The phone's own echo canceller and noise reduction stay on.** An AG runs EC/NR by default and turns it off only on
  `AT+NREC=0`; OneAuto doesn't set the HF's EC/NR bit and never sends `AT+NREC=0`. The phone has both signals (what it
  sends down, what comes back) and cancels with the Bluetooth delay in the loop. Most cars do the same **[unverified]**.
- If hardware item B-3 hears echo anyway, the follow-up is an acoustic echo canceller between the mic tap and the
  encoder, with the downlink as its reference, at tier 3: speexdsp's MDF (BSD-3, Buildroot `speexdsp`, C, small) first;
  WebRTC AudioProcessing (BSD-3) is better but C++, and the car image has no libstdc++ (spec 7.10). The reference
  delay is the mixer's start buffer plus ALSA's delay, about 40–80 ms. Then OneAuto would set the EC/NR bit and send
  `AT+NREC=0`, so the two cancellers don't fight.

## 6. Android Auto and calls (RB10–RB12)

- **Where AA's calls go.** OneAuto doesn't offer AA's telephony channel 7 (M2 2.8: LIVI's default, what current phones
  work with). A phone projecting AA to a car it is HFP-connected to sends call audio over HFP SCO and shows its call
  UI in the projection **[unverified on the realme: B-6]**. `F:`'s inference that AA carries call audio on its own
  channels holds only with channel 7, which OneAuto doesn't offer. Without an HFP link (a phone never paired, or
  Bluetooth off), the call stays on the handset, as M5 found possible (M5-12).
- **RB10: who owns the audio in a call.**
  - The speakers: the `Call` stream while SCO is up; media at 0; AA's guidance and system sounds mix on top (the phone
    decides whether to send them).
  - The mic: the call. If the phone opens AA's mic during a call (it shouldn't: the assistant isn't running), that
    stream gets no data until the call ends.
  - The controls: AA's own in-call UI while projecting (it acts on the phone, and OneAuto sees the result as `+CIEV`).
    OneAuto's native incoming-call panel shows only on native screens, never over projection (§8).
  - The volume: OneAuto's `volume` setting is the master for calls too; the phone's `+VGS` scales the call within it
    (the square of n/15, as R54 maps the master).
  - R116's fallback (drop HFP once the TCP session is up) is withdrawn: HFP is now where call audio goes.
- **RB11: wired AA needs HFP too, so paging continues during a session until an HFP link is up.** R115 stopped paging
  whenever a session ran, which was right while HFP only woke wireless AA. A phone plugged in before OneAuto paged it
  would never get its HFP link, and its calls would stay on the handset. So pages go on (2 s, then 30 s, as R115) while
  no session runs **or no SLC is up**; with a session and an SLC, no pages. With several bonded phones, the newest
  pages first (R115's order); a wired session doesn't say which phone it is (R133 keeps channel 10 off USB), so a
  passenger's bonded phone could take the HFP link. One phone is the maintainer's case; noted as a gap.
- **RB12: one switch.** The `wireless` setting (R126) turns all of Bluetooth on or off, calls included. A separate
  "Bluetooth" switch waits until music needs one (§9).
- **Voice assistant.** No HFP voice recognition (BRSF bit 3 off): while projecting, the assistant uses AA's mic
  channel, as now.

## 7. Load tiers and footprint

| Part | Tier | When it starts |
|---|---|---|
| HFP SLC and call state | 2 | the HFP fd from BlueZ (M5's thread, after `ui-up`) |
| SCO listener | 2 | the first established SLC: one socket, no thread until a call |
| `bt-call` bridge, decode, encode, mic call tap | 3 | the phone opens SCO (a call) |
| libsbc (`dlopen`) | 2–3 | only with `hfp-msbc` on the data partition: once, when the HFP profile is registered |
| Recents fetch | 3 | the Phone screen opens |
| DT property (RB1) | – | read by `hci_uart` when the launcher loads it (tier 2); the firmware reads no new file |

Tests show the lazy parts: no SCO listener before an SLC, and no libsbc without the flag file (§11's list).
Image: CVSD adds no package and no library. The DT property is 5 bytes in an existing overlay.

## 8. The Phone screen (RB13)

The model is in `crates/oneauto/src/phone.rs`, pure, from `aa_wireless::PhoneState`. The Slint page and its wiring are
`seam(ui-shell)`: another branch is restyling the shell, so this branch adds no `.slint` and no `ui/mod.rs` change.

- **States shown:** no phone (no SLC: "Connect a phone over Bluetooth"); idle (keypad and recents); incoming (number
  or name, Answer, Decline); dialling and ringing; in call (number or name, a running time, Mute, Keypad for DTMF,
  End); "On the phone" when a call runs but its audio stays on the handset (no SCO).
- **Keypad:** digits, `*`, `#`, a leading `+` (long press on 0, as phones do), backspace, at most 32 characters; Call
  sends `ATD` only for a valid number.
- **Recents:** three lists (missed, received, dialled) as the phone orders them, newest first. Tapping one dials it.
- **Overlay rule:** the incoming-call panel shows over Home, Settings and Diagnostics, never over projection (AA has
  its own). An in-call bar shows on native screens while a call runs.

## 9. Music: A2DP sink and AVRCP (designed, not built) (RB14–RB16)

- **RB14: A2DP sink through BlueZ, decoded in OneAuto.**
  - Buildroot `BLUEZ5_UTILS_PLUGINS_AUDIO` (the a2dp and avrcp plugins, inside bluetoothd; `check-config.sh` denies it
    today, so that line changes with this feature).
  - OneAuto registers a `MediaEndpoint1` (A2DP sink, UUID 0x110b) with `Media1.RegisterEndpoint`, answers
    `SelectConfiguration`/`SetConfiguration`, then `MediaTransport1.Acquire` gives it an L2CAP fd of RTP packets. The
    same in-process pattern as SCO: no daemon, no new privilege (the D-Bus policy already allows `org.bluez`).
  - Decoded samples go to the mixer as M6's local stream at the stream's rate (R150's rate rule), so A2DP is "one more
    music source" under R149's arbiter.
  - Tier 3: the endpoint is registered when the user picks Bluetooth music, or when a phone with no AA session starts
    A2DP.
- **RB15: codecs.**

  | Codec | Decoder | Licence | Decision |
  |---|---|---|---|
  | SBC (mandatory) | libsbc, the same library as mSBC | LGPL-2.1+ | **yes**, SBC-XQ (bitpool up to 53+, dual channel) accepted when the phone offers it |
  | AAC | FFmpeg's native decoder, already in M6's image through gst-libav (built LGPL, R162) | LGPL-2.1+ | **yes**, phase 2; Android's AAC encoder is good, iPhones prefer it |
  | AAC via fdk-aac | Fraunhofer FDK | not GPL-compatible (FSF, Debian non-free) | **no** |
  | aptX / aptX HD | libfreeaptx | LGPL-2.1+; aptX patents' status **[unverified]**; Qualcomm phones only | **no** for now |
  | LDAC | no open decoder: AOSP's libldac is the encoder only (Apache-2.0); decoders are reverse-engineered | – | **no** |

  Bit-perfect (R97) doesn't apply: every A2DP codec is lossy. SBC at bitpool 53 is close enough to AAC for car audio.
- **A2DP and AA.** While an AA session runs, its media channel is the music source; a parallel A2DP link would make
  the phone pick one route or the other. So the endpoint is unregistered while AA projects, and an A2DP link is
  disconnected (`Device1.DisconnectProfile` on the phone's A2DP source, 0x110a) when a session starts.
- **RB16: AVRCP through BlueZ's objects, no AVRCP parsing in OneAuto.** The avrcp plugin publishes
  `org.bluez.MediaPlayer1`: `Track` (Title, Artist, Album, Duration, TrackNumber), `Status`, `Position`, and `Play`,
  `Pause`, `Next`, `Previous`. OneAuto reads them over zbus (property changes) for Now Playing (M6's UI) and the
  steering keys (R159). Absolute volume (AVRCP 1.4, `MediaTransport1.Volume`): the phone is left at full and OneAuto's
  volume is the master. Cover art (AVRCP 1.6 BIP) needs obexd: no.
- **Footprint:** the plugins add to bluetoothd only, plus libsbc; estimated 150–250 KB **[estimate]**. Tier 2 cost:
  none beyond bluetoothd's own start, which is already there.

## 10. What this branch builds, and what needs more

- **Built and tested here:** §3 (the HF state machine, recents over CPBR), §4 (codecs, SCO socket behind a trait with
  a fake, the bridge), RB1's DT property, RB3's profile features, RB6's gate, RB8 (the mixer's `Call` stream and the
  mic tap), RB11's paging, and §8's model. Wired into `main.rs`: the mixer and mic are the call's audio.
- **Seams:** `seam(ui-shell)` for the Phone page and its buttons (§8); `seam(m6-audio)` for pausing local music on a
  call (R149's arbiter) and for A2DP's stream (§9).
- **Needs an image build:** RB1's overlay (post-image.sh compiles it); for mSBC, `BR2_PACKAGE_SBC=y` in the dev image
  (and the car image after B-4); for music, §9's Buildroot lines.
- **Needs hardware:** §11.

## 11. Hardware-only items (maintainer steps)

Each item uses the dev image (`pi '…'` over SSH), the maintainer's phone bonded (M5-5), and ends with the throttle check
(`pi 'vcgencmd get_throttled'`, expect `throttled=0x0`) as the M5 items do. The log lines named are this branch's.

- **B-1. The SCO route is set.** `pi 'od -An -tx1 /proc/device-tree/soc/serial@7e201000/bluetooth/brcm,bt-pcm-int-params; dmesg | grep -i "hci0"'`.
  **Expected:** ` 01 02 00 01 01`, and no `BCM: Write PCM int params failed` line (btbcm.c's error) after the
  firmware load line. **Pass:** both.
- **B-2. A call both ways (CVSD).** Phone unplugged, Home on screen. From another phone, ring the maintainer's phone; answer
  on the handset's screen; talk 30 s each way; hang up. Then dial out from the handset.
  `pi 'grep -E "call:|call audio:" /var/lib/oneauto/oneauto.log | tail -20'`.
  **Expected:** `call audio: sco from <phone> accepted, codec cvsd`, the far end's voice in the car's speakers, and the
  far end hears the maintainer; `call audio: sco closed, <n> packets in, <n> out` at the end, with in and out within 1 %.
  **Pass:** both directions audible in both calls. **If the far end hears nothing:** the uplink route (the PCM-pins
  case of `F:`) — send the log and B-1's output.
- **B-3. Echo.** As B-2, the car volume at the usual driving level, windows up. Ask the far end whether they hear their
  own voice back. **Record:** none, faint, or loud. **Pass:** none or faint. Loud is RB9's follow-up.
- **B-4. Wideband (mSBC).** `pi 'touch /var/lib/oneauto/hfp-msbc'` (needs a dev image built with `BR2_PACKAGE_SBC=y`),
  power-cycle, repeat B-2. **Expected:** `call audio: … codec msbc`, `hfp: codec 2 selected`, and clearly fuller voice
  than B-2. **Record:** the frame-error count in the closing line. **Pass:** both directions, fewer than 1 % bad frames.
  **If silent:** `pi 'rm /var/lib/oneauto/hfp-msbc'`, power-cycle, and send the log: RB5 stays CVSD-only.
- **B-5. Volume sync.** During a call, press the phone's volume buttons down and up. **Expected:** `hfp: speaker gain
  <n>` lines, and the car's call level follows. **Pass:** audible change both ways.
- **B-6. Calls with Android Auto, wired.** Plug the phone in; projection up. Ring it from another phone; answer in AA's
  projected UI; talk; hang up in AA's UI. **Expected:** AA's call card; audio in the car as B-2; music (if playing) goes
  silent during the call and returns after. **Record:** whether the phone's HFP link was already up at plug-in, or came
  up within 30 s from RB11's paging (`wireless: paged`, then `wireless: SLC` in the log).
- **B-7. Calls with Android Auto, wireless.** As B-6 over wireless (M5-6 first). **Expected:** the same; the AA session
  survives the call (no `phone connected over` line during it).
- **B-8. Mic sharing.** While projecting, say "Hey Google" and ask something; then make a call (B-6); after the call,
  "Hey Google" again. **Pass:** the assistant hears you before and after, and the far end hears you during the call.
- **B-9. In-band ringing.** Ring the phone with Home on screen. **Record:** whether the ring tone plays in the car
  (in-band, over SCO) or only on the handset. No pass or fail: it decides whether OneAuto needs its own ring sound.
- **B-10. Recents** (once ui-shell wires the Phone page). Open Phone. **Expected:** the phone asks to share contacts
  and call history with OneAuto; after Allow, `hfp: recents <m> missed, <r> received, <d> dialled`, and the lists match
  the phone's call log. **Pass:** the first entry of each list is the phone's newest of that kind.
- **B-11. Bonded phones only.** With a second, never-paired phone, try to connect to OneAuto from its Bluetooth menu
  outside the pairing window. **Expected:** refused (M5's agent), and no `call audio:` line with its address.
- **B-12. Boot impact.** Part of M5-2: the five-boot median of Pi time with this branch's overlay is within 30 ms of
  M5's. **Pass:** ≤ 30 ms.
- **B-13. CPU in a call.** During B-2, `pi 'top -b -n 3 -d 2 | grep -E "oneauto|bt-call" | tail -3'`. **Record:** the
  CPU share (CVSD, then mSBC with B-4). **Pass:** under 5 % of one core for CVSD.

Open questions these answer: does the CYW43455 carry SCO over HCI with RB1's route (B-1, B-2); does it carry
transparent mSBC over the UART without a WBS vendor command (B-4); does the realme send AA calls over HFP (B-6); does
it allow the CPBR call log (B-10).
