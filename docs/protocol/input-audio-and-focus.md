# M2 protocol notes

M3 additions (sensor updates, navigation and media status, channels left out) are in `docs/protocol/sensors-navigation-and-media.md`.

Single source of truth for M2's wire values: touch and mouse input, media, speech (guidance) and system audio, the microphone, and audio focus. Written 27 Nov 2026. It extends `docs/protocol/transport-and-session.md`: the frame layer, flags, version and handshake, discovery top level, ping and the M1 message tables are not repeated. As in M1, these notes describe the wire format in our own words, and nothing is pasted from the references (spec section 4). Our `.proto` files (proto2, package `oneauto.aa`) are extended from these tables, using the same field numbers and enum values.

## Sources

The same two read-only clones as M1. Neither was built or run.

- **LIVI** (primary). Same prefixes as M1: `L:proto/` is `livi-aa-proto/proto/`, `L:consts` is `livi-aa-proto/src/consts.rs`, `L:stack/` is `livi-aa-stack/src/`, and `L:aa/src/` is `livi-aa/src/` (written the way M1 writes it). Two more prefixes are used here: `L:core/` is `livi-core/src/`, and `L:audio/` is `livi-audio/src/`. All of these are under `native/crates/`.
- **aasdk** (cross-check). `A:` plus the path from the repo root. `A:pb/` is short for `A:protobuf/aap_protobuf/`. aasdk is a library: it defines messages and senders but sets no head-unit values (rates, keycodes, focus answers), so most M2 values come from LIVI only.

Conventions are those of M1: big-endian header and id integers, and req, opt and rep for proto2 required, optional and repeated. "Flags 0x0b" means encrypted, FIRST|LAST, no CONTROL. Every M2 message is sent with flags 0x0b, except `ChannelOpenResponse`, which uses 0x0f as in M1.

## 0. M1 errata found while reading for M2

| Item | M1 says or does | Sources say | Action |
|---|---|---|---|
| `CarInfo` field numbers (M1 5.3; `crates/aa-proto/proto/control.proto` `CarInfo`) | A copy of discovery fields 2 to 10, with the same numbers, including `driver_position` at 6 | LIVI numbers `CarInfo` from 1: 1 manufacturer, 2 model, 3 model_year, 4 vehicle_id, 5 head_unit_make, 6 head_unit_model, 7 head_unit_software_build, 8 head_unit_software_version (strings), 9 vehicle_type int32. It has no driver position (`L:proto/control.proto:118-128`). | Renumber our `CarInfo` to 1 to 8 and drop `driver_position`. As it stands, the phone reads each of our values one field off, and our field 6 varint collides with its string field 6. |
| Channel ids (M1 section 2) | The doc gives video 3 and input 8, LIVI's ids | Our code uses `CH_SENSOR` 1, `CH_VIDEO` 2, `CH_INPUT` 3 (`crates/aa-channels/src/lib.rs:13-15`) | Both are legal, because the head unit assigns the ids in discovery and the phone opens whatever we list. LIVI's map (`L:consts:113-130`; the same order as aasdk's `ChannelId` enum, `A:include/aasdk/Messenger/ChannelId.hpp:30-51`) is the only one proven on current phones. **Recommendation: move video to 3 and input to 8 in M2.** That is two constants, and it removes one untested variable from the hardware test. The ids M2 adds (4, 5, 6, 9) are free under either scheme. |

## 1. Channels and message ids

### 1.1 Channels (`L:consts:113-130`) and their `ChannelDescriptor` field (`L:proto/service_discovery.proto:27-46`)

| Channel | Id | Descriptor field (# : our name) | M2 |
|---|---|---|---|
| Media audio | 4 | 3 : `av` (`AvChannelDescriptor`) | **offer** |
| Speech (guidance) audio | 5 | 3 : `av` | **offer** |
| System audio | 6 | 3 : `av` | **offer** |
| Telephony audio | 7 | 3 : `av` | no (2.8) |
| Input | 8 (ours: 3) | 4 : `input` | yes, now with touch |
| Microphone | 9 | **5 : `av_input`** (`AvInputChannelDescriptor`; LIVI: `media_source`) | **offer** |
| Navigation status | 12 | 8 : `navigation_status` | M3 (section 6) |
| Media playback status | 13 | 9 : `media_playback` | M3 |
| Phone status | 14 | 10 : `phone_status` | M3 or later |

aasdk numbers the same fields 5, 8, 9 and 10 the same way (`A:pb/service/Service.proto:24-36`).

### 1.2 New ids on audio and microphone channels (`L:proto/media.proto:12-37`)

The M1 table (M1 section 3) still applies: 0x0000 media with timestamp, 0x0001 media without timestamp, 0x8000 setup request, 0x8001 start, 0x8002 stop, 0x8003 setup response, 0x8004 ack. M2 adds:

| Id | Our name (LIVI) | Direction |
|---|---|---|
| 0x8005 | `AvInputOpenRequest` (MicrophoneRequest) | phone to HU, channel 9 |
| 0x8006 | `AvInputOpenResponse` (MicrophoneResponse) | HU to phone, channel 9 |
| 0x800b | `AudioUnderflowNotification` | not used by LIVI; ignore |

Ids 0x8009 to 0x8015 (UI config, overlays, media stats, media options, critical UI) exist in the enum but are unused by LIVI. Log them and drop them.

### 1.3 Input channel ids (`L:proto/input.proto:8-13`; `A:pb/service/inputsource/InputMessageId.proto`, same values)

| Id | Our name (LIVI) | Direction |
|---|---|---|
| 0x8001 | `InputReport` (InputReportNotification) | HU to phone |
| 0x8002 | `BindingRequest` (KeyBindingRequest) | phone to HU |
| 0x8003 | `BindingResponse` (KeyBindingResponse) | HU to phone |
| 0x8004 | `InputFeedback` | phone to HU; not handled by LIVI; log it |

### 1.4 New control id

| Id | Our name | Direction | Body |
|---|---|---|---|
| 17 | `VoiceSessionNotification` | phone to HU | 1 `status` enum opt: 1 start, 2 end (`L:proto/control.proto:26, 83-86, 182-184`) |

## 2. Audio sink channels (4, 5, 6)

### 2.1 `AvChannelDescriptor` audio fields (`L:proto/media.proto:369-378`; `A:pb/service/media/sink/MediaSinkService.proto:14-18`)

| # | Name | Type | Req | Audio meaning |
|---|---|---|---|---|
| 1 | `codec` | enum `MediaCodec` | opt | 1 (PCM). aasdk's default is PCM too. |
| 2 | `audio_stream_type` | enum `AudioStreamType` | opt | Which stream this channel carries (2.2). |
| 3 | `audio_configs` | rep `AudioConfiguration` | rep | One entry. The phone's setup response index refers to this list. |
| 5 | `available_while_in_call` | bool | opt | aasdk only; LIVI doesn't have it. Leave it unset. |

Fields 4, 6 and 7 are video-only (M1 5.6). Leave them unset on audio entries.

### 2.2 `AudioStreamType` (`L:proto/audio.proto:8-13`; `A:pb/service/media/sink/message/AudioStreamType.proto:7-10`, identical)

1 guidance, 2 system audio, 3 media, 4 telephony. Note that the speech channel (5) carries type **1 (guidance)**, and system (6) carries type 2.

### 2.3 `AudioConfiguration` (`L:proto/audio.proto:15-19`; `A:pb/service/media/shared/message/AudioConfiguration.proto:6-8`)

| # | Name | Type | Req | Meaning |
|---|---|---|---|---|
| 1 | `sample_rate` | uint32 | req | In Hz. |
| 2 | `bits_per_sample` | uint32 | req | Always 16 in LIVI. |
| 3 | `channel_count` | uint32 | req | 1 mono, 2 stereo. |

### 2.4 What LIVI offers (`L:stack/discovery.rs:195-214, 317-343`). The defaults are confirmed.

| Channel | Codec | Stream type | Rate / bits / channels |
|---|---|---|---|
| 4 media | 1 | 3 media | 48000 / 16 / 2 |
| 5 speech | 1 | 1 guidance | 16000 / 16 / 1 |
| 6 system | 1 | 2 system | 16000 / 16 / 1 |
| 7 telephony (only with an environment switch) | 1 | 4 telephony | 16000 / 16 / 1 |

LIVI's setup handler uses these same values when the phone's setup request arrives: 48000/2 on channel 4, 16000/1 on the others (`L:stack/protocol.rs:910-934`). The setup request carries only the codec, so there is no rate negotiation. The phone uses the one config offered.

### 2.5 Payload: raw PCM

The phone sends audio as `AvMediaWithTimestamp` (id 0): a u64 big-endian timestamp, then raw PCM bytes. There is no codec header and no codec-config message for PCM. LIVI splits off 8 bytes for id 0 and passes the rest on unchanged (`L:aa/src/av.rs:12-18`). aasdk does the same (`A:src/Channel/MediaSink/Audio/AudioMediaSinkService.cpp:114-115, 168-179`; `A:src/Messenger/Timestamp.cpp:30-35`). LIVI plays the bytes as **S16LE interleaved** at the setup rate and channel count (`L:core/projection/android_auto.rs:419-437`). Accept id 1 too (no timestamp), as LIVI does. The timestamp is not needed for playback, so play the PCM as it arrives.

### 2.6 Sequence on each audio channel

All frames below use flags 0x0b, except the `ChannelOpenResponse`.

1. Phone sends `ChannelOpenRequest` (ch N). HU sends `ChannelOpenResponse` OK (flags 0x0f). Our session answers `STATUS_INVALID_CHANNEL` for a channel with no handler (`crates/aa-session/src/session.rs:86-97`). So every channel listed in discovery must have a handler.
2. Phone sends `AvSetupRequest` {1 codec = 1}. HU sends `AvSetupResponse` {1 status = 2 ready, 2 max_unacked = 1, 3 config_indices = [0]}, the same message as video (`L:stack/protocol.rs:977-982`). An undecodable setup request is dropped without a reply (`:900-906`). Unlike video, nothing else follows: there is no focus indication.
3. Phone sends `AudioFocusRequest` on channel 0 before it plays (section 3).
4. Phone sends `AvStartIndication` {1 session_id, 2 config_index = 0}. LIVI stores the session id for acks and marks the stream active (`L:stack/channels/audio.rs:97-109`; `L:aa/src/session.rs:566-577`).
5. Phone sends `AvMediaWithTimestamp` messages (2.5) repeatedly.
6. Phone sends `AvStopIndication` (empty). LIVI marks the stream inactive (`L:stack/channels/audio.rs:110-113`; `L:stack/protocol.rs:505-528`). Steps 4 to 6 repeat for each playback.

### 2.7 Acks on audio

The rule is confirmed. LIVI acks audio only when the phone's version (from its version response) is **below 5.0**, and video below 6.0 (`L:aa/src/av.rs:35-37`, tests `:71-79`). There is one ack per received media message (id 0 or 1), sent on the same channel, id 0x8004, flags 0x0b. Its contents are 1 `session_id` = the session from that channel's last start (0 if none), and 2 `value` = 1 (one frame). Field 3 stays empty. Session 1 encodes as `08 01 10 01` (`L:aa/src/av.rs:26-33, 66-69`; `L:aa/src/session.rs:579-594`).

Do phones need acks to keep sending? With a phone at 5.0 or above, LIVI sends none, while advertising `max_unacked` = 1, and the phone keeps streaming. So for current phones the answer is no. Below 5.0, the phone probably stalls without acks. We infer that only from LIVI acking; it is not tested here. OneAuto keys the check on the phone's (major, minor) < (5, 0). `HeadUnitConfig.phone_major` < 5 is equivalent.

### 2.8 Telephony (channel 7): not needed

LIVI leaves 7 out by default and adds it only when `LIVI_AA_TELEPHONY=1` is set (`L:stack/config.rs:292`; test of the default offer `L:stack/discovery.rs:503-515`, with 7 only on request `:517-535`). LIVI's default is what works with current phones, so leaving 7 out is fine. Whether the realme sends call audio anywhere without 7 and without Bluetooth (10) is open question 10.4. Calls are M5.

### 2.9 Open question 411 from M1 (a missing audio channel)

The sources cannot settle this. LIVI never offers zero audio channels: even with `disable_audio_output` set, it still offers system audio (6) and the microphone (9) (`L:stack/discovery.rs:317-351`, test `:538-555` with ids `[3, 19, 20, 6, 9, 1, 8, 10, 12, 13, 14, 18]`). That hints that 6 is treated as mandatory. M2 offers 4, 5, 6 and 9, so the question goes away for M2. It stays open only for a build that drops audio.

## 3. Audio focus (control channel)

### 3.1 Messages

`AudioFocusRequest` (id 18, phone to HU) and `AudioFocusResponse` (id 19, HU to phone), as in M1 5.11 (`L:proto/control.proto:88-95`). The names differ in aasdk, but the numbers are the same: the request field is `audio_focus_type` 1 (`A:pb/service/control/message/AudioFocusRequest.proto`), and the notification has 1 `focus_state` and 2 `unsolicited`.

| Enum | Values |
|---|---|
| Request type (`L:proto/control.proto:42-47`) | 1 gain, 2 gain transient, 3 gain transient may duck, 4 release |
| Focus state (`:49-58`; `A:pb/service/control/message/AudioFocusStateType.proto:7-14`, identical) | 0 invalid, 1 gain, 2 gain transient, 3 loss, 4 loss transient can duck, 5 loss transient, 6 gain media only, 7 gain transient guidance only |

### 3.2 Reply rule (`L:stack/control.rs:41-47, 200-233`)

Reply to every request, at once, with exactly one response on channel 0 with flags 0x0b:

- request 1 gives state 1;
- request 2 or 3 gives state 2;
- request 4, or anything else including an undecodable body, gives state 3.

`unsolicited` is left unset. Our session already does this (`crates/aa-session/src/session.rs:114-121`). States 4 to 7 are never sent by LIVI.

### 3.3 Unsolicited focus: not needed

LIVI never sends a focus response on its own, at start or at any other time. The only sender is the request handler above (`L:stack/control.rs:222-231`, the only use of the message). OneAuto does the same. A head-unit-initiated loss (for example a native radio) is not in scope.

### 3.4 Ducking and mixing

**LIVI's rule** (`L:stack/bridge.rs:345-353`; `L:core/projection/audio.rs:8-15, 36-41`) is driven by focus, not by the streams:

- a focus request of type 3 sets the media gain to 0.2, ramped over 500 ms;
- any other request type (1, 2, 4) restores it to 1.0 over 1500 ms.

Only the media stream is scaled. LIVI groups speech and system into one "alert" kind, which is never ducked (`L:stack/media.rs:21-29`). The streams are played as separate outputs and mixed by the platform.

**OneAuto rule (spec 7.7), chosen here:** the media gain is 0.3 while channel 5 or 6 is active, and 1.0 otherwise. A channel counts as active between its `AvStartIndication` and `AvStopIndication`, which are the same events LIVI uses for its active flag (2.6). Spec 7.7 sets the level at 0.3, rather than LIVI's 0.2. The trigger is stream activity rather than focus requests, because the spec says "while they play", and stream activity does not depend on which focus type the phone chooses. LIVI's focus rule is the documented fallback if the phone leaves channel 5 started between prompts (open question 10.2). The ramps are the builder's call; LIVI's 500 ms down and 1500 ms up are the reference. For the dmix mix, 16 kHz mono must be resampled to the dmix format, for example 48 kHz stereo (×3, with the channel duplicated).

### 3.5 Voice session (id 17)

LIVI starts its mic capture on status 1 and stops it on status 2, as well as on the microphone open and close requests (`L:stack/control.rs:161-173`; `L:stack/bridge.rs:354-359`). OneAuto uses it for logs and the UI only, and gates mic data on the microphone request (4.3). Reason: the open request is the explicit permission to send, and LIVI's dual trigger can send data before an open.

## 4. Microphone (channel 9)

### 4.1 `AvInputChannelDescriptor` (`ChannelDescriptor` field 5; `L:proto/media.proto:380-383`; `A:pb/service/media/source/MediaSourceService.proto:10-12`)

| # | Name | Type | Req | Meaning |
|---|---|---|---|---|
| 1 | `codec` | enum `MediaCodec` | opt | 1 (PCM). aasdk's default is PCM. |
| 2 | `audio_config` | `AudioConfiguration` | opt | **Singular, not repeated.** LIVI sends 16000 / 16 / 1 (`L:stack/discovery.rs:344-351`). |
| 3 | `available_while_in_call` | bool | opt | aasdk only. Leave it unset. |

There is no stream-type field. Being a source marks the channel as the microphone. There are no other fields.

### 4.2 Sequence (`L:stack/protocol.rs:590-598`; `L:stack/channels/mic.rs:40-114`)

All frames use channel 9 and flags 0x0b.

1. Phone sends `ChannelOpenRequest`. HU sends `ChannelOpenResponse` OK.
2. Phone sends `AvSetupRequest` {codec 1}. HU sends `AvSetupResponse` {ready, max_unacked 1, [0]} with id **0x8003**, the same as the sinks (`L:stack/protocol.rs:932-933, 977-982`).
3. When the assistant starts, the phone sends `AvInputOpenRequest` {open = true}. The HU sends `AvInputOpenResponse` {status 0, session_id 1}, then **the HU sends `AvStartIndication`** {session_id 1, config_index 0} (id 0x8001, head unit to phone), then starts capture. Encoded, these are `08 00 10 01` and `08 01 10 00` (`L:stack/channels/mic.rs:122-143`). A repeated open while the mic is already open gets only the response.
4. HU sends `AvMediaWithTimestamp` messages (4.4) until the close.
5. Phone sends `AvInputOpenRequest` {open = false}. HU sends `AvInputOpenResponse` {0, 1} and stops capture. LIVI also treats a phone-sent `AvStopIndication` (0x8002) on channel 9 as a close (`L:stack/channels/mic.rs:44-52`).

LIVI uses session id 1 for every open (`L:stack/channels/mic.rs:29-38`). OneAuto does the same.

### 4.3 `AvInputOpenRequest` and `AvInputOpenResponse`

Sources: `L:proto/audio.proto:21-31`, where LIVI leaves fields 2 to 4 unnamed. The names come from `A:pb/service/media/source/message/MicrophoneRequest.proto:6-9` and `MicrophoneResponse.proto:6-7`.

| Message | # | Name | Type | Req | Meaning |
|---|---|---|---|---|---|
| Request | 1 | `open` | bool | req | True to open, false to close. |
| Request | 2 | `anc_enabled` | bool | opt | Noise cancelling wish. Ignored by LIVI. Log it. |
| Request | 3 | `ec_enabled` | bool | opt | Echo cancelling wish. Ignored. Log it. |
| Request | 4 | `max_unacked` | int32 | opt | Phone's ack window for mic data. Ignored by LIVI (4.5). Log it. |
| Response | 1 | `status` | int32 | req | 0 (`MessageStatus` success). |
| Response | 2 | `session_id` | int32 | opt | 1. |

### 4.4 Mic data (`L:aa/src/session.rs:614-632`)

Each message is id **0x0000** on channel 9 with flags 0x0b. The payload is a u64 big-endian timestamp in **microseconds** (LIVI divides its nanosecond capture time by 1000 at `:618`), then raw PCM, S16LE mono at 16 kHz. LIVI's capture is GStreamer `alsasrc`, forced to S16LE interleaved at the setup rate (`L:audio/player/uplink.rs:56-62, 204-211`). Each buffer is sent as it is captured, stamped with the wall-clock time (UNIX epoch) at arrival (`:313-327`). **LIVI sets no chunk size.** The size is GStreamer's default period. That is about 10 ms (320 bytes), from GStreamer's own default `latency-time`, not from LIVI's source. aasdk's sender has the same layout (`A:src/Channel/MediaSource/MediaSourceService.cpp:112-126`). LIVI sends only while the session is running (`L:aa/src/session.rs:615`).

**OneAuto, chosen here:**

- an ALSA period of **10 ms, so 320 bytes per message**, matching what LIVI ends up sending;
- one message per period;
- the timestamp is **CLOCK_MONOTONIC in µs**, not wall clock. The Pi has no RTC, and a clock step mid-utterance is worse than an unusual epoch. This differs from LIVI and is open question 10.3.

### 4.5 Acks from the phone

The phone may send `AvMediaAck` (0x8004) on channel 9: 1 `session_id` int32 req, 2 `value` uint32 opt (the count; aasdk names it `ack`), 3 rep uint64 (`A:pb/service/media/source/message/Ack.proto:6-8`). LIVI ignores it and never throttles (`L:stack/channels/mic.rs:42`). aasdk parses it and passes it up (`A:src/Channel/MediaSource/MediaSourceService.cpp:150-159`). OneAuto also ignores it, and only counts acks against messages sent, for the log.

### 4.6 On close

LIVI sends only the `AvInputOpenResponse` and stops capture. It sends no `AvStopIndication` and no final data. OneAuto does the same, and drops any captured PCM still queued.

## 5. Input channel

### 5.1 `InputChannelDescriptor` (`L:proto/input.proto:59-65, 101-122`; `A:pb/service/inputsource/InputSourceService.proto:12-16`)

| # | Name | Type | Req | Meaning |
|---|---|---|---|---|
| 1 | `keycodes` | rep int32, packed | rep | Keys we may send (5.6). |
| 2 | `touchscreens` | rep `Touchscreen` | rep | One entry. |
| 3 | `touchpads` | rep `Touchpad` | rep | Unused. Fields 1 width, 2 height, 3 ui_navigation, 4 and 5 physical mm, 6 ui_absolute, 7 tap_as_select, 8 sensitivity. |
| 4 | `feedback_events` | rep enum | rep | 1 select, 2 focus change, 3 drag select, 4 drag start, 5 drag end (`:15-21`). Leave it empty. |
| 5 | `display_id` | uint32 | opt | Omit for the main display. |

`Touchscreen` has these fields: 1 `width` int32 req, 2 `height` int32 req, 3 `type` enum opt, and 4 `is_secondary` bool opt (aasdk only). aasdk names the `type` values 1 capacitive, 2 resistive, 3 infrared (`A:pb/service/inputsource/message/TouchScreenType.proto:6-8`). Leave 3 and 4 unset, as LIVI does.

### 5.2 `InputReport` (`L:proto/input.proto:50-57`; `A:pb/service/inputsource/message/InputReport.proto:12-13`)

| # | Name | Type | Req | Meaning |
|---|---|---|---|---|
| 1 | `timestamp` | uint64 | req | **Microseconds.** LIVI names it `timestamp_us` and sends wall-clock ms × 1000 (`L:stack/protocol.rs:188-195, 1113-1115`). aasdk gives no unit. |
| 2 | `disp_channel_id` | int32 | opt | Deprecated in aasdk, absent in LIVI. Never set it. |
| 3 | `touch_event` | `TouchEvent` | opt | Touchscreen. |
| 4 | `key_event` | `KeyEvent` | opt | Keys (5.5). |
| 5 | `absolute_event` | batch | opt | Rep {1 keycode uint32 req, 2 value int32 req} (`:37-44`). Unused. |
| 6 | `relative_event` | batch | opt | Rep {1 keycode uint32 req, 2 delta int32 req} (`:86-93`). Rotary. |
| 7 | `touchpad_event` | `TouchEvent` | opt | Unused. |

There is one event kind per report. The report is sent on the input channel with flags 0x0b, id 0x8001 (`L:stack/channels/input.rs:21-28`). LIVI sends input only once the session is running (video set up) and drops it before then (`L:stack/protocol.rs:1124`). OneAuto uses CLOCK_MONOTONIC µs for the timestamp, for the reason in 4.4. Only differences between timestamps should matter to the phone (open question 10.3).

### 5.3 `TouchEvent` and pointers (`L:proto/input.proto:23-29, 95-99, 112-116`; `A:pb/service/inputsource/message/TouchEvent.proto:8-16`, `PointerAction.proto:7-11`)

| # | Name | Type | Req | Meaning |
|---|---|---|---|---|
| 1 | `pointers` | rep {1 `x` uint32 req, 2 `y` uint32 req, 3 `pointer_id` uint32 req} | rep | **Every** pointer currently down, including one that is lifting. |
| 2 | `action_index` | uint32 | opt | Index in `pointers` of the pointer the action is about. Set it always (0 for a single touch). |
| 3 | `action` | enum | opt | 0 down, 1 up, 2 moved, 5 pointer down, 6 pointer up. Set it always, including 0. |

LIVI's action choice (`L:stack/commands.rs:213-245`):

- the first finger down gives 0;
- a further finger gives 5;
- a finger lifting while others stay gives 6;
- the last finger up gives 1;
- otherwise 2.

The index is the position of the finger that changed. Test vector, a single down at (10, 20) with id 0 and ts 1000: `08 e8 07 1a 0c 0a 06 08 0a 10 14 18 00 10 00 18 00` (`L:stack/channels/input.rs:98-119`).

**Mouse (spec 7.6):** pointer id 0 and index 0. Button press gives 0, motion while the button is held gives 2, and release gives 1. Motion with no button held sends nothing.

**evdev multi-touch (protocol B):**

- one pointer id per slot, held while the tracking id lives;
- at each `SYN_REPORT`, send one report for each finger that went down or up (Android allows one action per event), then one report with action 2 if anything moved.

### 5.4 Coordinate space

LIVI's rule (`L:stack/config.rs:296-359`; `L:stack/commands.rs:197-211`):

- the `Touchscreen` size is the **content area in tier pixels**: tier width minus `margin_width`, and tier height minus `margin_height` (M1 5.7). LIVI also subtracts its configured view-area insets, which OneAuto does not have.
- A touch is taken as a fraction of the whole decoded tier frame, multiplied by the tier size, then moved by the left and top insets (`margin_width / 2` and `margin_height / 2`, using the floor).
- It is rounded to nearest. A point outside the content is dropped.

Worked example (`:252-270`): tier 1280x720 on a screen 1280x600 has a top inset of 60.

**OneAuto, chosen:** the same space. The touchscreen is (tier − margins), and coordinates are relative to the top-left of the content. Reason: this is the only space proven on current phones, and it is 1:1 with the phone's UI pixels whether or not the phone rescales. The current M1 descriptor offers the display size (`crates/aa-channels/src/input.rs:13, 26`). That is correct only when the display equals the tier, which is the default 1920x1080. **Change it to the content size.**

Mapping from a display pixel (px, py), given the video plane's destination rect `dst` from `fit(tier_w, tier_h, screen)` (`crates/oneauto/src/display/geometry.rs:12-17`):

1. tx = (px − dst.x) × tier_w / dst.w, and ty = (py − dst.y) × tier_h / dst.h. Use the tier size here, not a padded decoder buffer.
2. x = tx − margin_width / 2, and y = ty − margin_height / 2. Drop the point if it falls outside [0, content_w) × [0, content_h).

Example: on a 1024x600 display, the tier is 1280x720 with margins (52, 0), so the content and touch size is 1228x720. `fit` gives dst = (0, 12, 1024, 576). A click at (512, 300) gives tier (640, 360), then content (614, 360), which is the centre.

Note for the display code (the builder's call): `fit` letterboxes the whole tier frame, margins included. Here that leaves 21 px bands at the sides inside the picture, where touches are dropped. Cropping the plane's source rect to the content area would make the content fill the screen. The mapping above still holds if `dst`, tier and margins are replaced by the crop.

### 5.5 Keys (`L:proto/input.proto:75-84`; `A:pb/service/inputsource/message/KeyEvent.proto`)

`key_event` holds one field: 1 rep `Key` {1 `keycode` uint32 req, 2 `down` bool req, 3 `metastate` uint32 req, 4 `longpress` bool opt}. LIVI sends metastate 0 and longpress false. A click is a down report followed by an up report (`L:stack/channels/input.rs:72-90`; `L:stack/driver.rs:375-379`). HOME down encodes as `08 00 22 0a 0a 08 08 03 10 01 18 00 20 00` (`L:stack/channels/input.rs:122-128`).

The rotary is a `relative_event` {keycode 65536, delta −1 or +1} (`:58-70`). LIVI's key choices (`L:stack/commands.rs:107-185`):

| Action | Keycode |
|---|---|
| Knob press | 23 DPAD_CENTER, down then up |
| Back | 4 |
| Home | 3 |
| Voice assistant | **84 SEARCH**, not 231 |
| Play/pause | 85 |
| Next | 87 |
| Previous | 88 |
| Volume mute | 164 |

The full keycode enum is at `L:proto/media.proto:39-318`.

### 5.6 Key binding

The phone may send `BindingRequest` {1 `keycodes` rep int32 packed} with id 0x8002. LIVI always replies `BindingResponse` {1 `status` int32 req = 0} with id 0x8003, flags 0x0b, on the same channel (`L:stack/protocol.rs:632-648`; `L:proto/input.proto:67-73`). **For touch only, nothing about binding is required.** Still implement this reply (it is one message), because the phone may send the request even when the keycode list is empty.

## 6. Navigation, media playback and phone status (M3; brief)

All three channels receive only. LIVI sends nothing back on them (`L:stack/channels/navigation.rs:175-223`; `L:stack/channels/media_info.rs:68-95`).

| Channel | Descriptor (field) | LIVI value | Ids, phone to HU |
|---|---|---|---|
| 12 navigation status | 8: {1 `minimum_interval_ms` int32 req, 2 `type` enum req (1 image, 2 no image; aasdk calls 2 "enum"), 3 `image_options` opt {1 height, 2 width, 3 colour_depth_bits, all int32 req}} (`L:proto/navigation.proto:20-23, 189-193, 232-236`; `A:pb/service/navigationstatus/NavigationStatusService.proto:6-18`) | 500 ms, image, 256 × 256 × 32 (`L:stack/discovery.rs:404-416`) | 0x8001 start, 0x8002 stop, 0x8003 status, 0x8004 next turn, 0x8005 turn distance, 0x8006 state, 0x8007 current position, 0x8008 and 0x8009 unused (`:8-18`) |
| 13 media playback status | 9: empty message (`L:proto/media_playback.proto:54-55`) | empty | 0x8001 status, 0x8002 input, 0x8003 metadata (`:8-12`) |
| 14 phone status | 10: empty message | empty (`L:stack/discovery.rs:422-426`) | 0x8001 status, 0x8002 input (`L:proto/phone_status.proto:10-13`) |

**Offering them is not required for M2.** None of them needs a reply, so offering them early would only add log noise. LIVI always offers all three, though, so leaving them out until M3 is a small untested difference (open question 10.6).

## 7. Discovery changes for M2

Add these `ChannelDescriptor` entries. The order does not matter: LIVI puts video first, then 4, 5, 6, 9, then sensor and input (`L:stack/discovery.rs:509`).

- `{1 id: 4, 3 av: {1 codec: 1, 2 audio_stream_type: 3, 3 audio_configs: [{48000, 16, 2}]}}`
- `{1 id: 5, 3 av: {1 codec: 1, 2 audio_stream_type: 1, 3 audio_configs: [{16000, 16, 1}]}}`
- `{1 id: 6, 3 av: {1 codec: 1, 2 audio_stream_type: 2, 3 audio_configs: [{16000, 16, 1}]}}`
- `{1 id: 9, 5 av_input: {1 codec: 1, 2 audio_config: {16000, 16, 1}}}`

Change the input entry to `{1 id: 8 (or 3), 4 input: {1 keycodes: [], 2 touchscreens: [{1 width: content_w, 2 height: content_h}]}}` (5.4).

Proto changes:

- in `AvChannelDescriptor`, add `repeated AudioConfiguration audio_configs = 3`;
- add messages `AudioConfiguration`, `AvInputChannelDescriptor`, `AvInputOpenRequest`/`AvInputOpenResponse`, `InputReport`, `TouchEvent`, `KeyEvent`, `RelativeEvent`, `BindingRequest`/`BindingResponse` and `VoiceSessionNotification`;
- in `ChannelDescriptor`, add `optional AvInputChannelDescriptor av_input = 5`;
- add the ids from 1.2 to 1.4.

Each new channel needs a `ChannelHandler`, so that its open returns OK (2.6).

## 8. M2 offer (binding)

The sources agree with every default given for M2. LIVI offers exactly these values. aasdk sets none.

| Setting | M2 value | Notes |
|---|---|---|
| Media (4) | PCM (1), type 3, 48000 Hz / 16 bit / 2 ch | `L:stack/discovery.rs:318-323` |
| Speech (5) | PCM, type 1 (guidance), 16000 / 16 / 1 | `:324-329` |
| System (6) | PCM, type 2, 16000 / 16 / 1 | `:338-343` |
| Mic (9) | PCM, 16000 / 16 / 1, in `av_input` (field 5) | `:344-351`. Captured in 10 ms periods of 320 bytes, timestamps in monotonic µs (4.4). |
| Telephony (7) | not offered | 2.8 |
| Touch | one `Touchscreen` sized to the content area, (tier − margins). 1920x1080 by default. Type unset. | 5.4 |
| Keycodes | **none** in M2 | M2 is touch and mouse only (spec 7.6; M2 row of the milestone table). For the later rotary, the minimal LIVI-based list is 3, 4, 19 to 22, 23, 84, 85, 87, 88, plus 65536 sent as a relative event (5.5). Fallback if the phone wants keys: LIVI's 52 (`L:stack/discovery.rs:74-127`). |
| Setup response | ready, max_unacked 1, [0] on 4, 5, 6 and 9 | 2.6, 4.2 |
| Focus | reply rule 3.2; never unsolicited | |
| Ducking | media × 0.3 while 5 or 6 is between start and stop | 3.4. LIVI uses 0.2 on focus type 3. |
| Acks | audio only if the phone's version is below 5.0 | 2.7 |
| Nav, media and phone status | not offered until M3 | section 6 |

## 9. Contradictions between LIVI and aasdk

| Topic | LIVI | aasdk | Pick |
|---|---|---|---|
| Id of the mic open response | 0x8006 (`L:stack/channels/mic.rs:87-92`) | Sends its `MicrophoneResponse` under 0x8005, the request id (`A:src/Channel/MediaSource/MediaSourceService.cpp:99-110`), although its own enum names 0x8006 as the response (`A:pb/service/media/sink/MediaMessageId.proto:14-15`) | **0x8006.** LIVI is current, and aasdk contradicts its own enum. |
| Id of the mic setup response | 0x8003, the same as the sinks (`L:stack/protocol.rs:977-982`) | 0x8000, the setup request id (`A:.../MediaSourceService.cpp:59-71`). aasdk's sinks use 0x8003. | **0x8003.** |
| STOP on the mic channel | Handled as a close (`L:stack/channels/mic.rs:44-52`) | Not handled (`:73-96`) | Handle it. |
| Extra fields | none | `available_while_in_call` (sink 5, source 3), `Touchscreen.is_secondary` 4, `InputReport.disp_channel_id` 2 | Leave them all unset. |
| `AvStartIndication` 3 and 4 | present | absent | Ignore them (M1 5.14). |
| Input timestamp unit | µs, by name and value | no unit | µs. |

Everything else checked matches field for field:

- the stream type, `AudioConfiguration`, the focus enums, `MicrophoneRequest`/`Response` numbering, the touch and key messages, the input ids, the media ids, and channel ids 0 to 18;
- the u64 BE timestamp prefix on media data in both directions.

## 10. Open questions for the hardware test

1. **The phone's version.** Log the version the phone reports. If it is below 5.0, audio must be acked per message (2.7). Check that audio keeps flowing with `max_unacked` = 1 and no acks.
2. **The ducking trigger.** Does the phone send start and stop on channel 5 around each guidance prompt, or leave it started? Log start, stop and every focus request with timestamps. If channel 5 stays started, switch to LIVI's focus-type-3 rule (3.4). Also check whether assistant speech comes on 5, and how often system clicks (6) duck media.
3. **Mic.** Does the phone accept our head-unit-sent start on channel 9, our 320-byte chunks, and monotonic (non-epoch) µs timestamps for mic and input? Does it send acks on 9, and does it stall if we exceed its `max_unacked` (field 4)? Does it ever want a stop from us on close? If anything fails, first try LIVI's wall-clock timestamps.
4. **Calls without 7 or Bluetooth.** Where does call audio go: the phone speaker, or nowhere?
5. **Touch.** A tap at each screen corner and at the centre lands at the matching UI spot, both with zero margins (1920x1080) and with a margin-producing display mode. Does touch work with an empty keycode list (fallback: LIVI's 52)? Is a binding request ever sent?
6. **Channels.** Does the realme project with 12, 13 and 14 not offered, given that LIVI always offers them?
7. **The M1 errata (section 0).** After renumbering `CarInfo`, check the car name and model the phone shows. If video and input move to 3 and 8, retest projection.
8. **Audio data.** Log the first few audio timestamps and message sizes per channel. This is the only way to learn their unit and cadence, which the sources don't state.
