# M1 protocol notes

M2 additions (audio, microphone, touch, focus) and M1 errata are in `docs/protocol/input-audio-and-focus.md`.

Single source of truth for Tasks 3 to 6b. Written 27 Nov 2026. These notes describe the wire format in our own words. Nothing is pasted from the references (spec section 4). Our `.proto` files (proto2, package `oneauto.aa`) are written from these tables, using the same field numbers and enum values, because the phone decodes by number.

## Sources

The maintainer's Kotlin app was not available. Values come from two read-only clones that were never built or run.

- **LIVI** (GPL-3.0, Rust head unit that works with current phones). Cited as `L:` with the path under `native/crates/`.
  - `L:proto/` is `livi-aa-proto/proto/`
  - `L:consts` is `livi-aa-proto/src/consts.rs`
  - `L:stack/` is `livi-aa-stack/src/`
  - `L:aa/` is `livi-aa/src/`
- **aasdk** (opencardev fork, GPL, older C++ stack), cited as `A:` with the path from the repo root. Used as a cross-check.

LIVI is the primary source because it is current. Where they differ, both values are recorded.

Conventions: all multi-byte header and message-id integers are big-endian. "req" means a proto2 `required` field, "opt" means `optional`, "rep" means `repeated`. Field numbers are protobuf field numbers.

## 1. Frame layer and flag rules

M0's `frame.rs` already has the four flags: FIRST 0x01, LAST 0x02, CONTROL 0x04, ENCRYPTED 0x08. A frame is: channel byte, flags byte, u16 length, then the payload. A first-fragment frame that is not also last has an extra u32 total-length after the length (`L:aa/src/frame.rs:100-127`). Every message payload starts with a u16 message id, then the protobuf bytes (`L:aa/src/frame.rs:26-31`).

LIVI's flag constants (`L:consts:5-14`): plaintext single frame = 0x03; encrypted single frame = 0x0b; encrypted and control = 0x0f. aasdk names the same bits: type FIRST/LAST, ENCRYPTED = 1<<3, CONTROL = 1<<2, other = SPECIFIC = 0 (`A:include/aasdk/Messenger/FrameType.hpp`, `EncryptionType.hpp:24-26`, `MessageType.hpp:26-29`).

| Outgoing message | Channel | Flags | Evidence |
|---|---|---|---|
| `VersionRequest` | 0 | 0x03 (FIRST\|LAST, plaintext, no CONTROL) | `L:aa/src/session.rs:382-392`; `A:src/Channel/Control/ControlServiceChannel.cpp:37-50` (plain, SPECIFIC) |
| `SslHandshake` (id 3, raw TLS bytes) | 0 | 0x03 | `L:aa/src/session.rs:479-485, 494-499`; `A:ControlServiceChannel.cpp:52-63` |
| `AuthComplete` | 0 | 0x03, plaintext, no CONTROL | `L:stack/protocol.rs:447-459`; `A:ControlServiceChannel.cpp:65-75` |
| `ServiceDiscoveryResponse` | 0 | 0x0b (encrypted, no CONTROL) | `L:stack/protocol.rs:743-748`; `A:ControlServiceChannel.cpp:76-87` |
| `PingRequest`, `PingResponse` | 0 | 0x0b once encrypted (LIVI downgrades a ping response to 0x03 only before AuthComplete) | `L:stack/control.rs:100-105`; `L:stack/protocol.rs:690-698, 820-826` |
| `AudioFocusResponse`, `NavFocusResponse`, `ShutdownResponse` | 0 | 0x0b | `L:stack/control.rs:136-157, 226-231`; `A:ControlServiceChannel.cpp:89-100` |
| `ChannelOpenResponse` | the channel that was opened (any service channel) | **0x0f** (encrypted and CONTROL) | `L:stack/protocol.rs:485-495`; `L:stack/control.rs:191-198`; `A:src/Channel/MediaSink/Video/VideoMediaSinkService.cpp:50-60` |
| `AvSetupResponse`, `VideoFocusIndication`, `AvMediaAck` | video / audio channel | 0x0b | `L:stack/protocol.rs:977-982, 988-994`; `L:aa/src/session.rs:582-592`; `A:VideoMediaSinkService.cpp:62-72` |
| `SensorStartResponse`, `SensorEvent` | sensor | 0x0b | `L:stack/protocol.rs:1007-1024` |

Rules for the code:

- Version request, TLS handshake records and AuthComplete are the only plaintext frames, all with flags 0x03.
- Every other outgoing frame is encrypted. Set FLAG_ENCRYPTED, and set FLAG_CONTROL only on `ChannelOpenResponse`. It needs the CONTROL bit (0x0f) because it uses the control message-id space on a non-zero channel.
- Messages on channel 0 do not set CONTROL, either encrypted or plaintext. The channel number already says they are control messages.
- On receive, branch on FLAG_ENCRYPTED only (`L:aa/src/session.rs:451, 545`). The CONTROL bit on incoming frames is not needed to dispatch.
- A single message that does not fit in one frame is split by the existing M0 fragmenter. Flags for the pieces are derived from the base flags by moving FIRST and LAST (`L:aa/src/frame.rs:49-72`).

Message-id spaces: control messages (channel 0, plus `ChannelOpenRequest/Response` on any channel) use the small ids in section 3. Each service channel has its own id space starting at 0x8000 (media, sensor, input all overlap numerically, so the id must be read together with the channel).

## 2. Channel ids

From `L:consts:113-130` (the ids our service discovery will assign).

| Channel | Id | Used in M1 |
|---|---|---|
| Control | 0 | yes |
| Sensor | 1 | yes |
| Video (main display) | 3 | yes |
| Media audio | 4 | M1 offers none (see Task 3 scope) |
| Speech audio | 5 | no |
| System audio | 6 | no |
| Telephony audio | 7 | no |
| Input | 8 | yes (touch width and height only) |
| Mic input | 9 | no |
| Bluetooth | 10 | no |
| Navigation status | 12 | no |
| Media info | 13 | no |
| Phone status | 14 | no |

Note (M2 errata): the code now uses video 3 and input 8, as the table says (it used 2 and 3 before).

## 3. Message ids

### Control channel (and ChannelOpen on any channel), `L:proto/control.proto:10-40`

| Id | Our name | Direction |
|---|---|---|
| 1 | `VersionRequest` | HU to phone |
| 2 | `VersionResponse` | phone to HU |
| 3 | `SslHandshake` | both |
| 4 | `AuthComplete` | HU to phone |
| 5 | `ServiceDiscoveryRequest` | phone to HU |
| 6 | `ServiceDiscoveryResponse` | HU to phone |
| 7 | `ChannelOpenRequest` | phone to HU |
| 8 | `ChannelOpenResponse` | HU to phone |
| 9 | `ChannelCloseNotification` (empty) | either; not needed in M1 |
| 11 | `PingRequest` | both |
| 12 | `PingResponse` | both |
| 13 | `NavFocusRequest` | phone to HU |
| 14 | `NavFocusResponse` (LIVI: NavigationFocusNotification) | HU to phone |
| 15 | `ShutdownRequest` (LIVI: ByeByeRequest) | phone to HU (also HU to phone to end the session) |
| 16 | `ShutdownResponse` (LIVI: ByeByeResponse) | the other side |
| 18 | `AudioFocusRequest` | phone to HU |
| 19 | `AudioFocusResponse` (LIVI: AudioFocusNotification) | HU to phone |

Id 10 is unused. Other ids in the enum (voice session 17, battery 23 and so on) can be ignored in M1; log and drop unknown ids.

### Video / audio channel, `L:proto/media.proto:12-37`

| Id | Our name | Direction |
|---|---|---|
| 0x0000 | `AvMediaWithTimestamp` (raw) | phone to HU |
| 0x0001 | `AvMedia` (raw codec config, e.g. SPS/PPS) | phone to HU |
| 0x8000 | `AvSetupRequest` | phone to HU |
| 0x8001 | `AvStartIndication` | phone to HU |
| 0x8002 | `AvStopIndication` | phone to HU |
| 0x8003 | `AvSetupResponse` (LIVI: MediaConfigResponse, "CONFIG") | HU to phone |
| 0x8004 | `AvMediaAck` | HU to phone |
| 0x8007 | `VideoFocusRequest` | phone to HU |
| 0x8008 | `VideoFocusIndication` | HU to phone (also unsolicited) |

(0x8000 = 32768 and so on in the source.) Cross-check: `A:VideoMediaSinkService.cpp:68` also names the response id "CONFIG" in the same position.

### Sensor channel, `L:proto/sensor.proto:11-16`

| Id | Our name | Direction |
|---|---|---|
| 0x8001 | `SensorStartRequest` | phone to HU |
| 0x8002 | `SensorStartResponse` | HU to phone |
| 0x8003 | `SensorEvent` (LIVI: SensorBatchNotification) | HU to phone |
| 0x8004 | `SensorError` | HU to phone; not needed |

## 4. Version request and handshake order

1. HU sends `VersionRequest` (ch 0, flags 0x03): after the u16 id, two u16 numbers, major then minor (`L:aa/src/session.rs:382-392`).
2. Phone sends `VersionResponse`: id 2, then u16 major, u16 minor, u16 status. Status 0xffff means mismatch (`L:aa/src/consts.rs:11`, `L:aa/src/session.rs:461-473`). Any bytes after those 6 are an optional protobuf (section 5.12) that carries the phone's ping interval and timeout (`L:aa/src/session.rs:63-70, 474`). M0's `parse_version_response` already reads these three words.
3. HU acts as the TLS client: it sends the first record (the client hello) right after the version response, wraps each outgoing TLS chunk in `SslHandshake` frames (flags 0x03), and unwraps the phone's replies (`L:aa/src/session.rs:475-485`).
4. When TLS is done the HU sends `AuthComplete` with status 0 (plaintext, 0x03). All later frames are encrypted (`L:stack/protocol.rs:445-466`).
5. Phone sends `ServiceDiscoveryRequest`; HU answers with `ServiceDiscoveryResponse`, then starts pinging (`L:stack/protocol.rs:722-770`).
6. Phone sends `ChannelOpenRequest` for each channel; HU answers each (`L:stack/protocol.rs:485-495`).
7. On the video channel the phone sends `AvSetupRequest`; HU answers `AvSetupResponse`, then immediately sends `VideoFocusIndication` (projected) (`L:stack/protocol.rs:964-996`).

## 5. Protobuf messages

All messages below are proto2. Field numbers are from the LIVI files listed; numbers match aasdk where it has the message.

### 5.1 `AuthComplete`: `L:proto/control.proto:97-99`

| # | Name | Type | Req | Meaning |
|---|---|---|---|---|
| 1 | `status` | int32 | req | 0 means OK. Uses the `MessageStatus` values in 6.1. LIVI sends 0 (`L:stack/protocol.rs:447`). |

### 5.2 `ServiceDiscoveryRequest`: `L:proto/service_discovery.proto:48-55`

M1 only logs it. Fields (phone to HU): 1 icon_32px bytes, 2 icon_64px bytes, 3 icon_128px bytes, 4 head_unit_label string (name the phone shows for the car), 5 phone_make_and_model string, 6 mobile_device_identity (nested message, not needed). All opt. LIVI's handler reads 4, 5 and the nested device id (`L:stack/control.rs:56-75`). Our proto can declare just fields 4 and 5 and let the decoder skip the rest.

### 5.3 `ServiceDiscoveryResponse`: `L:proto/service_discovery.proto:57-73`

| # | Name | Type | Req | Meaning |
|---|---|---|---|---|
| 1 | `channels` | rep `ChannelDescriptor` | rep | One entry per channel we offer (5.4). |
| 2 | `manufacturer` | string | opt | Car manufacturer. LIVI sets it. |
| 3 | `model` | string | opt | Car model. |
| 4 | `model_year` | string | opt | Car year. |
| 5 | `vehicle_id` | string | opt | Any stable string. |
| 6 | `driver_position` | enum | opt | 0 left, 1 right, 2 center, 3 unknown (`L:proto/control.proto:71-76`). |
| 7 | `head_unit_make` | string | opt | Head unit make. |
| 8 | `head_unit_model` | string | opt | Head unit model. |
| 9 | `head_unit_software_build` | string | opt | Build string. |
| 10 | `head_unit_software_version` | string | opt | Version string. |
| 11 | `can_play_native_media_during_vr` | bool | opt | LIVI sets true. |
| 13 | `session_flags` | int32 | opt | LIVI leaves it unset. |
| 14 | `display_name` | string | opt | Name shown on the phone, LIVI's `hu_name`. |
| 15 | `probe_only` | bool | opt | LIVI sends false. |
| 17 | `car_info` | nested | opt | A copy of fields 2 to 10 as a sub-message (`L:proto/control.proto:118-128`). LIVI sends it too. |

Number 12 and 16 are not in LIVI's file. For M1, send fields 1 to 5, 7 to 10, 14, 15, as LIVI's builder does (`L:stack/discovery.rs:437-471`). Field 6 and 11 are harmless to add. Field 17 duplicates 2 to 10; send it to match LIVI, since a modern phone may read it.

LIVI's concrete values (our own can differ): make "LIVI", model "Universal", year "2026", vehicle id "livi-001", HU model "LIVI Head Unit", build "1", version "1.0", display name "LIVI" (`L:stack/discovery.rs:437-458`).

### 5.4 `ChannelDescriptor`: `L:proto/service_discovery.proto:27-46` (LIVI name: Service)

| # | Name | Type | Req | Meaning |
|---|---|---|---|---|
| 1 | `id` | int32 | req | Channel id from section 2. |
| 2 | `sensor` | `SensorChannelDescriptor` | opt | Set on the sensor channel. |
| 3 | `av` | `AvChannelDescriptor` | opt | Set on a video or audio sink channel. |
| 4 | `input` | `InputChannelDescriptor` | opt | Set on the input channel. |

Exactly one of 2 to 4 is set per entry. LIVI's Service has more optional fields 5 to 18 (media source, bluetooth, radio, navigation, phone status and so on). M1 does not use them.

### 5.5 `SensorChannelDescriptor`: `L:proto/sensor.proto:274-283` (LIVI name: SensorSourceService)

| # | Name | Type | Req | Meaning |
|---|---|---|---|---|
| 1 | `sensors` | rep `SupportedSensor` | rep | Which sensors we can report. `SupportedSensor` has one field: 1 `sensor_type` (enum, req). |
| 2 | `location_characterization` | uint32 | opt | Bit set describing the location source. LIVI sends 256\|4\|2\|8\|64 (`L:stack/discovery.rs:72, 367`). Not needed in M1. |
| 3 | `fuel_types` | rep enum | rep | Not needed. |
| 4 | `ev_connector_types` | rep enum | rep | Not needed. |

M1 advertises two sensors: driving status (type 13) and night mode (type 10). LIVI advertises 21 types (`L:stack/discovery.rs:129-151`).

### 5.6 `AvChannelDescriptor`: `L:proto/media.proto:369-378` (LIVI name: MediaSinkService)

| # | Name | Type | Req | Meaning |
|---|---|---|---|---|
| 1 | `codec` | enum `MediaCodec` | opt | Codec the sink wants. For video, H.264 (3). |
| 2 | `audio_stream_type` | enum | opt | Audio only; unused in M1. |
| 3 | `audio_configs` | rep `AudioConfiguration` | rep | Audio only; unused in M1. |
| 4 | `video_configs` | rep `VideoConfig` | rep | One entry per accepted video configuration (5.7). |
| 6 | `display_id` | uint32 | opt | 1 for the cluster display; omit for the main one. |
| 7 | `display_type` | enum | opt | 0 main, 1 cluster, 2 auxiliary. Omit for main. |

Fields 8 (content keycode) and 9 (theming version) exist but are unused. LIVI's main video entry sets 1 and 4 only (`L:stack/discovery.rs:256-264`).

### 5.7 `VideoConfig`: `L:proto/video.proto:207-218` (LIVI name: VideoConfiguration)

| # | Name | Type | Req | Meaning |
|---|---|---|---|---|
| 1 | `resolution` | enum | opt | Resolution tier (6.3). |
| 2 | `frame_rate` | enum | opt | Frame rate (6.4). Note 60 fps is value 1 and 30 fps is value 2. |
| 3 | `margin_width` | uint32 | opt | Horizontal pixels the phone leaves unused in the stream, in total, so the active area fits the real screen. 0 when the screen is exactly the tier size. |
| 4 | `margin_height` | uint32 | opt | Same for vertical. |
| 5 | `density_dpi` | uint32 | opt | Screen density the phone lays UI out for. LIVI's default 140 (`L:stack/discovery.rs:228`). |
| 6 | `decoder_additional_depth` | uint32 | opt | Unused. |
| 8 | `pixel_aspect_ratio_e4` | uint32 | opt | Pixel aspect ratio times 10000; 10000 means square pixels (`L:stack/discovery.rs:242`). |
| 9 | `real_density_dpi` | uint32 | opt | Unused. |
| 10 | `codec` | enum `MediaCodec` | opt | Codec for this configuration. LIVI repeats the sink-level codec here (`L:stack/discovery.rs:216-224`). |
| 11 | `ui_config` | nested | opt | Insets and theme; LIVI fills margins and content insets (`L:proto/video.proto:168-177`). Not required in M1. Add it only if the hardware test shows the phone insists. |

Margin semantics (`L:stack/config.rs:296-313`, `Geometry::new` at `:324-339`, discovery builder `L:stack/discovery.rs:236-250`): both margins are **total pixel counts in the tier's own pixel space**, not per side. The stream is always a full tier-size frame (for example 1920x1080). When the real projection area has a different aspect ratio, the phone draws its UI only in the centred sub-rectangle that has the screen's aspect ratio, and the margin is the size of the unused band along one axis. Rule: compare the screen aspect with the tier aspect. If the screen is wider, `margin_width` = 0 and `margin_height` = tier height minus content height, where content height = tier width / screen aspect, rounded to nearest and forced even. If the screen is narrower, `margin_height` = 0 and `margin_width` = tier width minus (tier height x screen aspect, rounded and forced even). Equal aspect gives 0 and 0. Only one of the two is ever non-zero. LIVI then splits each margin into halves (top gets the floor, bottom the rest) for the `ui_config` insets, and reports touch size as tier size minus those insets (`:332-359`). Worked examples from LIVI's tests (`:395-419`): screen 1920x720 on tier 1920x1080 gives (0, 360); screen 1024x768 on tier 1280x720 gives (320, 0). Whether the phone treats the margin exactly this way on a real device is untested: open question for the Task 7 hardware checkpoint.

### 5.7b M1 offer (binding, from spec 7.3 and 7.8)

| Setting | M1 value | Notes |
|---|---|---|
| Codec | H.264 only: `MediaCodec` value 3, in both the `AvChannelDescriptor` codec field and each `VideoConfig` codec field | Spec 7.3. |
| Frame rate | 60 fps: `VideoFrameRate` value 1 | Reminder: 1 is 60, 2 is 30. |
| Tier | The smallest tier (6.3) that covers the projection area without upscaling, capped at 1920x1080 (tier 3) | See rule below. |
| DPI | 160 fixed (`density_dpi` = 160), adjustable 120 to 240 as a setting | Spec 7.8. Not LIVI's 140 default; never derived from monitor size. |
| Margins | Derived from the projection area and the chosen tier with the rule in 5.7. Default case: 1920x1080 projection on tier 3 gives 0 and 0 | |
| `pixel_aspect_ratio_e4` | 10000 | Square pixels. |

Tier rule. Walk the tiers in ascending order (800x480, 1280x720, 1920x1080) and take the first whose frame covers the projection area (frame width >= projection width and frame height >= projection height, so nothing is scaled up). If none does, use 1920x1080. For comparison, LIVI's own `fitting_tier` (`L:stack/config.rs:105-125`) walks the same list, stops at the first tier whose upscale factor (projection over the aspect-fitted content area) is at most 1.2, and caps H.264 at width 1920 (`:87-88`); OneAuto's rule is stricter (no upscaling at all) per spec. Examples: 800x480 gives tier 1; 1024x600 gives tier 2; 1920x1080 and anything larger give tier 3 (when larger, the phone content is scaled down to fit by the margin rule above, not upscaled).


Number 7 is unassigned in LIVI's file. See 5.7b for the values M1 actually offers.

### 5.8 `InputChannelDescriptor`: `L:proto/input.proto:59-65`, `118-122` (LIVI name: InputSourceService)

| # | Name | Type | Req | Meaning |
|---|---|---|---|---|
| 1 | `keycodes` | rep int32, packed | rep | Keys we can send. Empty is fine for touch only. LIVI lists 52 (`L:stack/discovery.rs:74-127`). |
| 2 | `touchscreens` | rep `Touchscreen` | rep | One entry per touch panel. |
| 3 | `touchpads` | rep | rep | Unused. |
| 5 | `display_id` | uint32 | opt | Which display the input belongs to; omit for main. |

`Touchscreen`: 1 `width` int32 req, 2 `height` int32 req (touch coordinate range, in the same pixel space as touch events), 3 `type` enum opt (values 1 to 3, meanings unknown; leave unset). LIVI sets width and height from the active display size (`L:stack/discovery.rs:374-387`).

### 5.9 `ChannelOpenRequest` / `ChannelOpenResponse`: `L:proto/control.proto:133-140`

| Message | # | Name | Type | Req | Meaning |
|---|---|---|---|---|---|
| Request | 1 | `priority` | sint32 | req | Phone's priority hint. Zigzag encoded. Ignore. |
| Request | 2 | `channel_id` | int32 | req | Channel being opened. (LIVI calls it service_id.) The frame's channel byte is the same channel. |
| Response | 1 | `status` | enum `MessageStatus` | req | 0 OK. |

LIVI answers OK to any open without checking the id (`L:stack/protocol.rs:485-495`). The response goes out on the channel being opened (flags 0x0f). The request arrives on that channel too (`L:stack/control.rs:87-93` handles a copy on channel 0 as well).

### 5.10 `PingRequest` / `PingResponse`: `L:proto/control.proto:164-173`

| Message | # | Name | Type | Req | Meaning |
|---|---|---|---|---|---|
| Request | 1 | `timestamp` | int64 | req | Sender's clock in nanoseconds (LIVI sends wall-clock ns, `L:stack/protocol.rs:815-816`). Opaque to the receiver. |
| Request | 2 | `requests_bug_report` | bool | opt | Ignore. |
| Request | 3 | `payload` | bytes | opt | Ignore. |
| Response | 1 | `timestamp` | int64 | req | Echo the request's value. |
| Response | 2 | `payload` | bytes | opt | Leave unset. |

Ping interval and timeout: the phone proposes them in the version response options (5.12). Defaults LIVI uses when none are given are in `L:stack/config.rs` (not read).

### 5.11 Focus and shutdown (control channel)

| Message | Source | # | Name | Type | Req | Meaning |
|---|---|---|---|---|---|---|
| `AudioFocusRequest` | `L:proto/control.proto:93-95` | 1 | `request_type` | enum | req | 1 gain, 2 gain transient, 3 gain transient may duck, 4 release. |
| `AudioFocusResponse` | `:88-91` | 1 | `focus_state` | enum | req | See 6.5. |
| `AudioFocusResponse` | | 2 | `unsolicited` | bool | opt | Leave unset when answering a request. |
| `NavFocusRequest` | `:153-155` | 1 | `focus_type` | enum | opt | 1 native, 2 projected. |
| `NavFocusResponse` | `:149-151` | 1 | `focus_type` | enum | req | LIVI echoes the request bytes verbatim (`L:stack/control.rs:129-142`). |
| `ShutdownRequest` | `:107-109` | 1 | `reason` | enum | req | Reason codes in 6.7. |
| `ShutdownResponse` | `:111-112` | none | | | | Empty message. |

LIVI's focus answer rule (`L:stack/control.rs:41-47, 204-231`): request 1 gives state GAIN; 2 and 3 give GAIN_TRANSIENT; anything else (including 4, release) gives LOSS.

### 5.12 Version response options: `L:proto/control.proto:142-180`

Optional protobuf after the 6 fixed bytes of `VersionResponse`. Shape: field 1 `connection_configuration`, containing field 1 `ping_configuration`, containing 1 `timeout_ms` uint32, 2 `interval_ms` uint32, plus two unknown uint32 at 3 and 4. LIVI's own test (`L:aa/src/session.rs:721-736`) shows a phone asking for interval 1000 ms and timeout 8000 ms. Parsing this is optional in M1: any fixed ping interval at or below the phone's value is safe.

### 5.13 `AvSetupRequest` / `AvSetupResponse`: `L:proto/media.proto:343-347, 365-367`

| Message | # | Name | Type | Req | Meaning |
|---|---|---|---|---|---|
| Request | 1 | `codec` | enum `MediaCodec` | req | The codec the phone picked from our list. |
| Response | 1 | `status` | enum | req | 1 not ready (wait), 2 ready. Send 2. (aasdk calls these WAIT=1 and READY=2, `A:protobuf/aap_protobuf/service/media/shared/message/Config.proto:5-10`.) |
| Response | 2 | `max_unacked` | uint32 | opt | **Send 1.** See below. |
| Response | 3 | `config_indices` | rep uint32 | rep | Indices into the `video_configs` list we offered. Send `[index of the matching config]`, which is `[0]` when one config is offered (`L:stack/protocol.rs:945-975`). |

**`max_unacked` = 1.** LIVI sends 1 (`L:stack/protocol.rs:977-980`). aasdk defines the field but sets no value in its library code (`A:Config.proto:12`, no setter in `src/`).

### 5.14 `AvStartIndication` / `AvStopIndication` / `AvMediaAck`: `L:proto/media.proto:337-341, 385-390, 417-418`

| Message | # | Name | Type | Req | Meaning |
|---|---|---|---|---|---|
| Start | 1 | `session_id` | int32 | req | Stream session number. Keep it for acks. |
| Start | 2 | `config_index` | uint32 | req | Which offered config the phone will use. |
| Start | 3 | `ack_mode` | enum | opt | 0 and 1 unknown, 2 "ackless". Ignore. |
| Start | 4 | `media_options` | nested | opt | Sync and stats tuning. Ignore. |
| Stop | | | | | Empty message. |
| `AvMediaAck` | 1 | `session_id` | int32 | req | Session from the last start. |
| `AvMediaAck` | 2 | `value` | uint32 | opt | LIVI's `acked_frame_count`: how many frames this ack covers. LIVI sends 1 per frame. |
| `AvMediaAck` | 3 | `receive_times_ns` | rep uint64 | rep | Leave empty. |

**When to ack:** LIVI acks each media frame only when the negotiated version (from the phone's version response) is older than 6.0 for video (5.0 for audio) (`L:aa/src/av.rs:35-37`). With a 6.x phone no acks are sent. Task 5 should key this on the received version numbers, not on what we sent.

### 5.15 `AvMedia`, `AvMediaWithTimestamp`: raw, not protobuf

`L:aa/src/av.rs:12-18`, ids in section 3.

- `AvMediaWithTimestamp` (id 0): payload = u64 big-endian timestamp in microseconds, then the H.264 access-unit bytes (Annex B NAL units). LIVI's microphone path writes microseconds the same way (`L:aa/src/session.rs:618`).
- `AvMedia` (id 1): payload = codec config bytes only (SPS and PPS), no timestamp. LIVI passes them through unchanged.

### 5.16 `VideoFocusRequest` / `VideoFocusIndication`: `L:proto/video.proto:220-228`

| Message | # | Name | Type | Req | Meaning |
|---|---|---|---|---|---|
| `VideoFocusRequest` (phone to HU) | 2 | `mode` | enum | opt | See 6.6. Note numbering starts at 2, not 1. |
| `VideoFocusRequest` | 3 | `reason` | enum | opt | 0 unknown, 1 phone screen off, 2 launch native, 3 last mode, 4 user selection. |
| `VideoFocusIndication` (HU to phone) | 1 | `mode` | enum | opt | Send 1 (projected). |
| `VideoFocusIndication` | 2 | `unrequested` | bool | opt | LIVI's name `unsolicited`. True only when we send it without a request. LIVI leaves it unset in all cases (`L:stack/channels/video.rs:80-83`). |

LIVI replies to every `VideoFocusRequest` with projected, and also sends one unprompted right after the setup response (`L:stack/channels/video.rs:73-97`, `L:stack/protocol.rs:988-994`).

### 5.17 `SensorStartRequest` / `SensorStartResponse` / `SensorEvent`: `L:proto/sensor.proto`

| Message | # | Name | Type | Req | Meaning |
|---|---|---|---|---|---|
| Request (`:265-268`) | 1 | `sensor_type` | enum | req | Which sensor the phone subscribes to. |
| Request | 2 | `update_rate` | int64 | req | Requested update interval. Ignore. |
| Response (`:270-272`) | 1 | `status` | enum `MessageStatus` | req | 0 OK. |
| `SensorEvent` (`:231-258`) | 10 | `night_mode` | rep `NightModeData` | rep | One entry; `NightModeData` has 1 `night_mode` bool opt (`:196-198`). |
| `SensorEvent` | 13 | `driving_status` | rep `DrivingStatus` | rep | One entry; `DrivingStatus` has 1 `restrictions` int32 req (`:151-153`). |

`SensorEvent` is a batch: one repeated field per sensor type, and the field number equals the sensor type number. LIVI answers a start request with the response, then immediately sends the sensor's current value as a batch (`L:stack/protocol.rs:1004-1026`). LIVI's fallback when nothing is known is driving status 0, night mode false (`:1030-1040`). **OneAuto differs on purpose (spec 7.8b): the default driving status is "driving" = 31, and 0 (parked) is sent only when bench mode is on.** For driving status, send one batch containing one `DrivingStatus` entry.

## 6. Enum values

### 6.1 `MessageStatus` (channel-open status, sensor status, auth status): `L:proto/common.proto:8-43`

Used: 0 success. Others seen: 1 unsolicited message, -1 no compatible version, -2 certificate error, -3 authentication failure, -4 invalid service, -5 invalid channel, -6 invalid priority, -7 internal error, -8 media config mismatch, -9 invalid sensor, -25 ping timeout, -253 unexpected message, -254 busy. Negative values are encoded as 10-byte varints in proto2 `int32` and enum fields. The codec must handle that.

### 6.2 `MediaCodec`: `L:proto/video.proto:20-28`

1 audio PCM, 2 audio AAC-LC, 3 video H.264 baseline, 4 audio AAC-LC ADTS, 5 video VP9, 6 video AV1, 7 video H.265. M1 offers 3 only.

### 6.3 Video resolution tier: `L:proto/video.proto:64-74`

1 = 800x480, 2 = 1280x720, 3 = 1920x1080, 4 = 2560x1440, 5 = 3840x2160, 6 to 9 are the portrait versions of tiers 2 to 5 (720x1280, 1080x1920, 1440x2560, 2160x3840). LIVI maps a requested width of 800 or less to tier 1, over 1920 to higher tiers, and everything else to tier 2 (`L:stack/discovery.rs:153-166`). LIVI's default is 1280 wide, tier 2.

### 6.4 Frame rate: `L:proto/video.proto:91-94`

1 = 60 fps, 2 = 30 fps (reversed from what one would guess). LIVI's default is 30 (`L:stack/discovery.rs:178-184`).

### 6.5 Audio focus state: `L:proto/control.proto:49-58`

0 invalid, 1 gain, 2 gain transient, 3 loss, 4 loss transient can duck, 5 loss transient, 6 gain media only, 7 gain transient guidance only. Use 1, 2 and 3.

### 6.6 Video focus mode: `L:proto/video.proto:76-81`

1 projected, 2 native, 3 native transient, 4 projected without input focus. Send 1.

### 6.7 Shutdown reason: `L:proto/control.proto:60-69`

1 user selection, 2 device switch, 3 not supported, 4 not currently supported, 5 probe supported, 6 wireless projection disabled, 7 power down, 8 user profile switch. Task 6 sends 7 when the Pi powers off.

### 6.8 Sensor types: `L:proto/sensor.proto:80-107`

Needed: 10 night mode, 13 driving status. Others in the enum, in case of logging: 1 location, 2 compass, 3 speed, 4 rpm, 5 odometer, 6 fuel, 7 parking brake, 8 gear, 9 OBD codes, 11 environment, 12 HVAC, 14 dead reckoning, 15 passenger, 16 door, 17 light, 18 tire pressure, 19 accelerometer, 20 gyroscope, 21 GPS satellites, 22 toll card, 23 energy model, 24 trailer, 25 raw energy model, 26 raw EV trip settings. The phone only subscribes to what we advertise.

### 6.9 Driving status values

LIVI treats the restrictions field as a bitmask: 0 means unrestricted, and its test uses 31 as fully restricted (`L:stack/protocol.rs:1579-1584`). The bit meanings are in aasdk: 1 no video, 2 no keyboard input, 4 no voice input, 8 no configuration, 16 limit message length (`A:protobuf/aap_protobuf/service/sensorsource/message/DrivingStatus.proto:5-13`). **Pinned for M1 (spec 7.8b):** "driving" = `restrictions` 31 (all five bits: no video 1 + no keyboard 2 + no voice 4 + no config 8 + limit message length 16; LIVI's own test also uses 31 as the restricted value). "Parked" = 0. Default is 31. Bench mode (a setting that resets to off at every boot) sends 0. Send the value in the first batch after each `SensorStartRequest` and again whenever bench mode changes. Note this overrides LIVI's default of 0. Caveat: the phone may restrict the UI hard at 31, so confirm on hardware that projection still shows (no-video bit 1 could blank video). If it does, the fallback is 30 (everything except no-video); that is an open question for Task 7.

### 6.10 AV setup status

1 wait, 2 ready (see 5.13; `L:proto/media.proto:326-329`). Send 2.

### 6.11 Channel-open status

Uses `MessageStatus` (6.1); send 0.

## 7. AOAP and version numbers

See `docs/protocol/checked-values.md` for the row-by-row result. Summary:

| Value | M0 default | LIVI | aasdk | Decision |
|---|---|---|---|---|
| Version request major.minor | 1.1 | **6.1** (`L:aa/src/consts.rs:9-10`) | 1.6 (`A:include/aasdk/Version.hpp:22-23`, used in `ControlServiceChannel.cpp:47-48`) | **Contradiction. Changed to 6.1.** |
| Version request flags | 0x03 | 0x03 | plain + SPECIFIC = 0x03 | confirmed |
| Version request layout | id, u16, u16 | same | same | confirmed |
| Version response layout | id 2, u16 major, u16 minor, u16 status | same plus optional protobuf tail (0xffff status = mismatch) | same | confirmed |
| AOAP manufacturer | `Android` | `Android` (`L:aa/src/usb.rs:37`) | `Android` (`A:src/USB/AccessoryModeQueryFactory.cpp:47`) | confirmed |
| AOAP model | `Android Auto` | `Android Auto` (`usb.rs:38`) | `Android Auto` (`:51`) | confirmed |
| AOAP description | `Android Auto` | project text (`usb.rs:39`) | `Android Auto` (`:43`) | confirmed (aasdk) |
| AOAP version | `2.0.1` | `2.0.1` (`usb.rs:40`) | `2.0.1` (`:68`) | confirmed |
| AOAP URI | `https://github.com/` | project URL | project URL | free text; keep |
| AOAP serial | `ONEAUTO0001` | project text | project text | free text; keep |

AOAP control requests: get protocol = 51, send string = 52 (index 0 to 5 in the order manufacturer, model, description, version, URI, serial, strings NUL-terminated), start = 53; accessory PIDs 0x2d00 to 0x2d05 under Google VID 0x18d1 (`L:aa/src/usb.rs:24, 33-43, 263-270`). Index order matches `ONEAUTO_STRINGS`.

## 8. Open questions for the hardware test (Task 8)

- If the phone answers the 6.1 request with a mismatch status, fall back to aasdk's 1.6 (change `PROTOCOL_VERSION` only).
- Whether the phone treats margins as described in 5.7, and whether driving status 31 still shows video (6.9). Whether the phone insists on `ui_config` inside `VideoConfig` (5.7). LIVI always sends it.
- Whether a missing audio channel in discovery makes the phone refuse to start. LIVI always offers audio and the sensor channel; M1 offers neither audio nor most sensors.
- Whether the phone needs the `car_info` copy (5.3).
- Ping defaults in LIVI's `config.rs` were not read; the phone's own interval from the version response (5.12) is what matters.
