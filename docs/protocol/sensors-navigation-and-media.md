# M3 protocol notes

Single source of truth for M3's wire values: the sensor channel (night mode, driving status), navigation status, media playback status, and the channels M3 deliberately leaves out (phone status, Bluetooth, generic notification). Written 28 Nov 2026. It extends `docs/protocol/transport-and-session.md` and `docs/protocol/input-audio-and-focus.md`; the frame layer, flags, handshake, discovery top level and the M1/M2 message tables are not repeated. As before, these notes describe the wire format in our own words, and nothing is pasted from the references (spec section 4). Our `.proto` files (proto2, package `oneauto.aa`) are extended from these tables, using the same field numbers and enum values.

## Sources

The same two read-only clones as M1 and M2. Neither was built or run.

- **LIVI** (primary), under `native/crates/`. Prefixes as in M2: `L:proto/` is `livi-aa-proto/proto/`, `L:consts` is `livi-aa-proto/src/consts.rs`, `L:stack/` is `livi-aa-stack/src/`, `L:core/` is `livi-core/src/`.
- **aasdk** (cross-check). `A:` plus the path from the repo root; `A:pb/` is `A:protobuf/aap_protobuf/`. aasdk is a library: it parses the M3 messages but sets no head-unit values, so offers and behaviour come from LIVI.

Conventions are those of M1: big-endian header and id integers; req, opt and rep for proto2 required, optional and repeated. "Flags 0x0b" means encrypted, FIRST|LAST, no CONTROL. Every M3 message OneAuto sends uses 0x0b, except `ChannelOpenResponse` (0x0f, as in M1).

## 0. M1/M2 errata found while reading for M3

| Item | M1/M2 says or does | Sources say | Action |
|---|---|---|---|
| Mid-session sensor updates (M1 6.9; `crates/aa-channels/src/sensor.rs:17-21`) | M1 6.9 says to send driving status "again whenever bench mode changes". The code fixes `night` and `restrictions` when the handler is built and answers only `SensorStartRequest`; nothing can push a later value. | LIVI pushes a batch whenever the value changes (`L:stack/protocol.rs:1154-1175`; `L:stack/manager.rs:437-446`). | Add the push path (2.5). Not a wire error; a missing feature M3 needs. |
| Settings never reach the sensor handler (`crates/oneauto/src/main.rs:40`) | `HeadUnitConfig` is built with defaults, so night is always off and bench mode always off. | | The M3 settings page feeds both values (section 7). |
| Undecodable `SensorStartRequest` (`sensor.rs:48-51`) | No reply. | LIVI decodes with a fallback type 0 and still sends the OK response (`L:stack/protocol.rs:1003-1014`). | Reply OK with no batch, as LIVI does. Low risk either way. |

Everything else M1 and M2 state about channels 1, 12, 13 and 14 checks out: the sensor ids and batch numbering (M1 3, 5.17), the 13 and 10 encodings, and the M2 section 6 summary table.

## 1. Channels and message ids

### 1.1 Channels (`L:consts:113-130`) and their `ChannelDescriptor` field (`L:proto/service_discovery.proto:27-46`; `A:pb/service/Service.proto:24-36`, same numbers)

| Channel | Id | Descriptor field (# : our name) | M3 |
|---|---|---|---|
| Sensor | 1 | 2 : `sensor` | yes, unchanged offer (2.3) |
| Bluetooth | 10 | 6 : `bluetooth` | **no** (5.2) |
| Navigation status | 12 | 8 : `navigation_status` | **offer** |
| Media playback status | 13 | 9 : `media_playback` | **offer** |
| Phone status | 14 | 10 : `phone_status` | **no** (5.1) |
| Generic notification | none in LIVI; 17 in aasdk's list | 13 : `notification` | **no** (5.3) |

### 1.2 Ids

All service ids start at 0x8001 on these channels; the same number means different things on different channels.

| Channel | Id | Our name (LIVI / aasdk) | Direction |
|---|---|---|---|
| 1 | 0x8001 | `SensorStartRequest` (SensorRequest) | phone to HU |
| 1 | 0x8002 | `SensorStartResponse` | HU to phone |
| 1 | 0x8003 | `SensorEvent` (SensorBatch) | HU to phone |
| 1 | 0x8004 | `SensorError` | HU to phone; never sent (2.1) |
| 12 | 0x8001 | `NavStart` (START / INSTRUMENT_CLUSTER_START), empty | phone to HU |
| 12 | 0x8002 | `NavStop`, empty | phone to HU |
| 12 | 0x8003 | `NavStatus` | phone to HU |
| 12 | 0x8004 | `NavNextTurn` (deprecated in aasdk) | phone to HU |
| 12 | 0x8005 | `NavNextTurnDistance` (deprecated in aasdk) | phone to HU |
| 12 | 0x8006 | `NavState` | phone to HU |
| 12 | 0x8007 | `NavCurrentPosition` | phone to HU |
| 12 | 0x8008, 0x8009 | vehicle energy forecast, driver assistance route (one opaque `bytes` field 1 each) | phone to HU; LIVI only; log and drop |
| 13 | 0x8001 | `MediaStatus` | phone to HU |
| 13 | 0x8002 | `MediaInput` (instrument-cluster input) | ignored by LIVI; log and drop |
| 13 | 0x8003 | `MediaMetadata` | phone to HU |

Sources: `L:proto/sensor.proto:11-16`, `L:proto/navigation.proto:8-18`, `L:proto/media_playback.proto:8-12`; `A:pb/service/sensorsource/SensorMessageId.proto:7-10`, `A:pb/service/navigationstatus/NavigationStatusMessageId.proto:8-14`, `A:pb/service/mediaplayback/MediaPlaybackStatusMessageId.proto`. Directions come from the handlers: LIVI only receives on 12 and 13 (`L:stack/protocol.rs:539-562`).

## 2. Sensor channel (1)

### 2.1 Messages (`L:proto/sensor.proto`; `A:pb/service/sensorsource/message/`)

| Message | # | Name | Type | Req | Meaning |
|---|---|---|---|---|---|
| `SensorStartRequest` (`:265-268`) | 1 | `sensor_type` | enum (6.8 of M1) | req | Type the phone subscribes to. |
| | 2 | `update_rate` | int64 | req | aasdk: `min_update_period` (`A:.../SensorRequest.proto:10`). No unit given. LIVI never reads it. Ignore. |
| `SensorStartResponse` (`:270-272`) | 1 | `status` | `MessageStatus` | req | 0. Encoded `08 00`. |
| `SensorEvent` (`:231-258`) | n | one rep field per sensor type | rep | rep | Field number = sensor type number. |
| `NightModeData` (`:196-198`) | 1 | `night_mode` | bool | opt | true = night. Always set it, false included. |
| `DrivingStatus` (`:151-153`) | 1 | `restrictions` | int32 | req | Bit mask (M1 6.9). aasdk: `DrivingStatusData.status` (`A:.../DrivingStatusData.proto:7`). |
| `SensorError` (`:260-263`) | 1, 2 | `sensor_type`, `error_code` | enum, enum | req, req | Codes 1 ok, 2 transient, 3 permanent (`:74-78`). LIVI never sends it; neither does OneAuto. |

Encodings (LIVI's test vectors, `L:stack/sensors.rs:241-250`, plus the same rule applied to our values): night on `52 02 08 01`; night off `52 02 08 00`; driving status 0 `6a 02 08 00`; driving status 31 `6a 02 08 1f`.

### 2.2 Descriptor

`SensorChannelDescriptor` as in M1 5.5: 1 rep `{1 sensor_type}`, 2 `location_characterization` uint32, 3 rep fuel types, 4 rep EV connector types. LIVI sends all four: 21 types, characterization 334 (256|64|8|4|2), fuel types `[1]` when none are configured, EV connectors from its config (`L:stack/discovery.rs:72, 129-151, 353-372`).

### 2.3 Which types to offer

LIVI's 21, in its order: 13, 1, 10, 3, 8, 7, 6, 5, 11, 16, 17, 18, 12, 19, 20, 2, 21, 4, 23, 25, 26. It sends data only when its vehicle feed supplies a value (`L:core/vehicle/aa_telemetry.rs:109-278`). Without a feed, only 13 and 10 get a batch, from the fallback (`L:stack/protocol.rs:1031-1040`). The other 19 get the OK response and nothing else.

| Type | Batch payload | LIVI offers | LIVI sends without a feed | M3 |
|---|---|---|---|---|
| 13 driving status | `DrivingStatus` (2.1) | yes | yes, 0 | **offer** |
| 10 night mode | `NightModeData` (2.1) | yes | yes, its configured initial value | **offer** |
| 1 location | `CarLocation` {2 lat_deg_e7 int32 req, 3 lng_deg_e7 int32 req, 4 accuracy_m_e3 uint32, 5 altitude_m_e2 int32, 6 speed_m_per_s_e3 int32, 7 bearing_deg_e6 int32; field 1 unused} (`:121-128`) | yes | no | no |
| 3 speed | `VehicleSpeed` {1 speed_m_per_s_e3 int32 req; 2, 4 unknown} (`:296-300`) | yes | no | no |
| 7 parking brake | `ParkingBrake` {1 engaged bool req} (`:209-211`) | yes | no | no (fallback, 9.3) |
| 8 gear | `CurrentGear` {1 gear enum req: 0 neutral, 1 to 10, 100 drive, 101 park, 102 reverse} (`:51-66, 136-138`) | yes | no | no (fallback, 9.3) |

Reasons. OneAuto has no vehicle data in v1 (spec 7.8b). LIVI's no-feed default shows that a session with 13 and 10 answered and 19 silent types works, so offering types we never fill doesn't break anything. It doesn't help either. A location type offered but never filled can at best be ignored, and Maps should use the phone's own GPS. In LIVI's no-feed setup, driving status is the only restriction-related value ever sent: no parking brake or gear goes out. So 13 and 10 stay the whole offer, and `location_characterization` and the fuel and EV lists stay unset.

### 2.4 `SensorStartRequest` handling (`L:stack/protocol.rs:1002-1029`)

1. Answer every request with `SensorStartResponse` {status 0} on channel 1, id 0x8002, flags 0x0b: any type, offered or not, and an undecodable body too (section 0).
2. If the type is 13 or 10, follow at once with one `SensorEvent` carrying the **current** value, id 0x8003, flags 0x0b. For other types, send nothing more.
3. Current value: driving status is 31, or 0 while bench mode is on; night mode is the setting. LIVI uses the last value it pushed if it has one, otherwise the fallback (`:1016-1017`). Ours is the same thing, because the settings are the only source.

Our `sensor.rs:44-61` already does 1 to 3 for decodable requests.

### 2.5 Updates when a setting changes mid-session

| Trigger | Send | Channel / id / flags |
|---|---|---|
| Night mode toggled | `SensorEvent` {10: [{1: new value}]} | 1 / 0x8003 / 0x0b |
| Bench mode toggled | `SensorEvent` {13: [{1: 0 if on, 31 if off}]} | 1 / 0x8003 / 0x0b |

Rules:

- Send only on a real change. LIVI drops a repeat of the same night value (`L:stack/manager.rs:437-446`).
- One sensor per batch, one entry per field, as at subscription.
- LIVI sends to every session whose video setup is done, and otherwise just stores the value for the next subscription (`L:stack/protocol.rs:995, 1159-1163`). It never checks whether the phone subscribed to that type. OneAuto sends whenever channel 1 is open: that is the existing outbox gate (`crates/oneauto/src/m1.rs:273-281`). A change before the subscription is covered by step 2 of 2.4.
- The start reply and the push must read the **same** current value. Otherwise a re-subscription after a toggle would send the old value again. Today the handler keeps its own copy (section 0).
- Bench mode lives in memory only and is off at every boot (spec 7.8b). A new session after a reconnect starts from the current in-memory values, not from the boot defaults.

## 3. Navigation status channel (12)

### 3.1 Descriptor: `ChannelDescriptor` field 8 (`L:proto/navigation.proto:20-23, 189-193, 232-236`; `A:pb/service/navigationstatus/NavigationStatusService.proto:5-17`)

| # | Name | Type | Req | Meaning |
|---|---|---|---|---|
| 1 | `minimum_interval_ms` | int32 | req | Shortest gap the phone should leave between updates. LIVI 500. |
| 2 | `type` | enum | req | 1 image (turn icons are sent as bitmaps), 2 no image (aasdk names it "ENUM": maneuver codes only). LIVI 1. |
| 3 | `image_options` | nested | opt | {1 `height` int32 req, 2 `width` int32 req, 3 `colour_depth_bits` int32 req}. Note that height comes first. LIVI 256, 256, 32. Only meaningful with type 1. |

LIVI's values are at `L:stack/discovery.rs:404-416`.

### 3.2 Message bodies (LIVI line numbers in `L:proto/navigation.proto`; aasdk in `A:pb/service/navigationstatus/message/`)

| Message (id) | # | Name | Type | Req | Meaning |
|---|---|---|---|---|---|
| Start (0x8001), Stop (0x8002) | | | | | Empty. LIVI treats start as "guidance began" and stop as "clear everything" (`L:stack/bridge.rs:399-421`). |
| Status (0x8003) `:228-230` | 1 | `status` | enum | req | 0 unavailable, 1 active, 2 inactive, 3 rerouting (`:122-127`). LIVI reads an unknown value as unavailable, and counts 1 and 3 as active. |
| NextTurn (0x8004) `:210-217` | 1 | `road_name` | string | req | Road after the turn. |
| | 2 | `turn_side` | enum | opt | 1 left, 2 right, 3 unspecified (`:129-133`). |
| | 3 | `turn_type` | enum | opt | Next-turn type, 3.3. |
| | 4 | `turn_image` | bytes | opt | Icon at `image_options` size. The format is not stated in either source. Log its size and first bytes. |
| | 5 | `roundabout_exit_number` | int32 | opt | aasdk: `turn_number`. |
| | 6 | `roundabout_exit_angle_degrees` | int32 | opt | aasdk: `turn_angle`. |
| NextTurnDistance (0x8005) `:250-255` | 1 | `distance_m` | int32 | req | Metres to the turn. |
| | 2 | `time_to_turn_seconds` | int32 | req | |
| | 3 | `display_distance_e3` | int32 | opt | Value shown to the driver, × 1000 judging by the name. LIVI's synthetic test pairs 250 m with 250 and unit 1 (`L:stack/channels/navigation.rs:466-481`), so the scale is unconfirmed (9.4). |
| | 4 | `display_distance_unit` | enum | opt | Unit, 3.3. |
| State (0x8006) `:223-226` | 1 | `steps` | rep `Step` | rep | Upcoming steps, next first. |
| | 2 | `destinations` | rep `Destination` | rep | {1 `address` string opt; 2 charging station, LIVI only (`:156-160, 172-175`)}. |
| `Step` `:238-243` | 1 | `maneuver` | nested | opt | {1 `type` enum (3.3), 2 `roundabout_exit_number` int32, 3 `roundabout_exit_angle_degrees` int32}, all opt (`:204-208`). |
| | 2 | `road` | nested | opt | {1 `name` string opt} (`:219-221`). |
| | 3 | `lanes` | rep nested | rep | {1 rep {1 `shape` enum, 2 `highlighted` bool}} (`:195-202`). Not shown in M3. |
| | 4 | `cue` | nested | opt | {1 rep `alternate_texts` string}: spoken or shown instruction variants (`:162-164`). |
| CurrentPosition (0x8007) `:166-170` | 1 | `step_distance` | nested | opt | {1 `distance` `Distance`, 2 `time_to_step_seconds` int64} (`:245-248`). |
| | 2 | `destination_distances` | rep nested | rep | {1 `distance` `Distance`, 2 `estimated_time_of_arrival` string (preformatted, e.g. "21:58"), 3 `time_to_arrival_seconds` int64} (`:177-181`). |
| | 3 | `current_road` | nested | opt | {1 `name` string}. |
| `Distance` `:183-187` | 1 | `distance_m` | int32 | opt | Metres. |
| | 2 | `display_value` | string | opt | Preformatted, e.g. "300 m". |
| | 3 | `display_unit` | enum | opt | Unit, 3.3. |

aasdk agrees field for field on every message above (`NavigationStatus.proto`, `NavigationNextTurnEvent.proto`, `NavigationNextTurnDistanceEvent.proto`, `NavigationState.proto`, `NavigationStep.proto`, `NavigationManeuver.proto`, `NavigationCurrentPosition.proto`, `NavigationDistance.proto`), apart from the names noted and the enum gaps in section 8.

LIVI reads only the first step and the first destination of State, and the first destination of CurrentPosition (`L:stack/channels/navigation.rs:296-368`). OneAuto does the same for the diagnostics page.

### 3.3 Enums

- **Next-turn type** (NextTurn field 3; `:101-120`, identical in aasdk): 0 unknown, 1 depart, 2 name change, 3 slight turn, 4 turn, 5 sharp turn, 6 U-turn, 7 on-ramp, 8 off-ramp, 9 fork, 10 merge, 11 roundabout enter, 12 roundabout exit, 13 roundabout enter and exit, 14 straight, 16 ferry boat, 17 ferry train, 19 destination. 15 and 18 are unassigned.
- **Maneuver type** (Step.maneuver field 1; `:49-99`): 0 unknown, 1 depart, 2 name change, 3 keep left, 4 keep right, 5 and 6 slight left and right, 7 and 8 turn left and right, 9 and 10 sharp left and right, 11 and 12 U-turn left and right, 13 to 20 on-ramp (slight, normal, sharp, U-turn; each left then right), 21 to 24 off-ramp (slight, normal; left then right), 25 and 26 fork left and right, 27 and 28 merge left and right, 29 merge with no side, 32 to 35 roundabout enter and exit (clockwise, clockwise with angle, counter-clockwise, counter-clockwise with angle), 36 straight, 37 ferry boat, 38 ferry train, 39 destination, 40 to 42 destination straight, left, right. 30 and 31, and 43 to 50, differ between the sources (section 8).
- **Distance unit** (`:25-34`, identical in aasdk): 0 unknown, 1 metres, 2 kilometres, 3 kilometres with one decimal, 4 miles, 5 miles with one decimal, 6 feet, 7 yards.
- **Lane shape**: values 0 to 9. LIVI leaves them unnamed (`:36-47`); aasdk names them 0 unknown, 1 straight, 2 and 3 slight left and right, 4 and 5 normal left and right, 6 and 7 sharp left and right, 8 and 9 U-turn left and right (`A:.../NavigationLane.proto:9-19`).

Decode every enum as a plain integer, and show an unknown value as its number.

### 3.4 Replies: none

LIVI sends nothing on channel 12 except the `ChannelOpenResponse` (`L:stack/protocol.rs:557-562`; `L:stack/channels/navigation.rs:173-242`). aasdk's handler has no sender other than the open response (`A:src/Channel/NavigationStatus/NavigationStatusService.cpp:48-80`). Navigation focus is answered on channel 0, which our session already does: projected, to every request (`crates/aa-session/src/session.rs:148-150`).

## 4. Media playback status channel (13)

### 4.1 Descriptor: `ChannelDescriptor` field 9

An empty message (`L:proto/media_playback.proto:54-55`; `A:pb/service/mediaplayback/MediaPlaybackStatusService.proto:7`). It must still be present: the field's presence is what tells the phone the service type. Encoded entry: `08 0d 4a 00`.

### 4.2 Message bodies (`L:proto/media_playback.proto`; `A:pb/service/mediaplayback/message/`)

| Message (id) | # | Name | Type | Req | Meaning |
|---|---|---|---|---|---|
| Status (0x8001) `:45-52` | 1 | `state` | enum | opt | 1 stopped, 2 playing, 3 paused (`:25-29`). LIVI reads anything else as unknown. |
| | 2 | `media_source` | string | opt | The playing app's name (LIVI: `media_app_name`). |
| | 3 | `playback_seconds` | uint32 | opt | Position in whole seconds. |
| | 4 | `shuffle` | bool | opt | |
| | 5 | `repeat` | bool | opt | |
| | 6 | `repeat_one` | bool | opt | |
| Metadata (0x8003) `:35-43` | 1 | `song` | string | opt | Title. |
| | 2 | `artist` | string | opt | LIVI's proto calls it `subtitle`; its decoder and aasdk call it artist (section 8). |
| | 3 | `album` | string | opt | LIVI's proto: `description`. |
| | 4 | `album_art` | bytes | opt | LIVI's name `album_art_png` says PNG. It is often many KB and arrives fragmented, which is well within our 8 MB message cap (`crates/aa-session/src/frame.rs:12`). |
| | 5 | `playlist` | string | opt | |
| | 6 | `duration_seconds` | uint32 | opt | |
| | 7 | `rating` | int32 | opt | |
| Input (0x8002) `:31-33` | 1 | `action` | enum (0 to 7, unnamed) | req | Instrument-cluster input. LIVI ignores it (`L:stack/channels/media_info.rs:95`); aasdk has no case for it. Log and drop. |

LIVI's decoder: `L:stack/channels/media_info.rs:109-147`. Its test vectors (`:153-182`): metadata `0a 01 53 22 02 01 02 30 b4 01 38 05` gives song "S", art `01 02`, duration 180, rating 5; status `08 02 12 01 4d 18 0a 20 01 28 00 30 01` gives playing, source "M", 10 s, shuffle on, repeat off, repeat-one on. These are good unit-test inputs.

Status and metadata are independent messages. LIVI merges them into one now-playing view and turns seconds into ms (`L:stack/bridge.rs:371-395`). OneAuto keeps the latest of each for the diagnostics page.

### 4.3 Replies: none

LIVI sends nothing on 13 except the open response (`L:stack/protocol.rs:539-550`). aasdk only parses status and metadata (`A:src/Channel/MediaPlaybackStatus/MediaPlaybackStatusService.cpp:69-77`).

### 4.4 Strings from the phone

LIVI decodes text fields by hand with lossy UTF-8 (`L:stack/channels/mod.rs:38-40`). prost `string` fields reject a whole message if one byte is invalid UTF-8. OneAuto keeps `string` and logs the decode error, so one bad message is dropped and none of it is shown. If logs ever show such drops, change these fields to `bytes` and convert lossily. The phone is untrusted input (spec 7.4): truncated or malformed bodies must give a log line, never a panic.

## 5. Phone status (14), Bluetooth (10), generic notification

### 5.1 Phone status (14): not offered

- **Descriptor:** field 10, empty (`L:proto/phone_status.proto:45-46`).
- **Status message** (0x8001, phone to HU; `:25-43`; `A:pb/service/phonestatus/message/PhoneStatus.proto:5-26`):
  - 1 rep call {1 state enum req, 2 duration_seconds uint32 req, 3 number string, 4 display name string, 5 number label string, 6 photo bytes (PNG per LIVI's name)};
  - 2 signal_strength uint32 opt.
- **Call state values** (`:15-23`, identical in aasdk): 0 unknown, 1 in call, 2 on hold, 3 inactive, 4 incoming, 5 conferenced, 6 muted.
- **Input** (0x8002): an instrument-cluster input plus two unknown strings (`:34-38`). Not used.

LIVI offers 14 always (`L:stack/discovery.rs:422-426`), and turns status into signal and call events (`L:stack/protocol.rs:1042-1077`). It never replies. It is not in G5, and calls are M5. If the M2 hardware test (M2 10.6) or 9.6 below shows the phone wants 14, add it as an empty descriptor with a handler that only logs. That costs one handler and no replies.

### 5.2 Bluetooth (10): not offered

- **Descriptor:** field 6 {1 `car_address` string req, 2 rep pairing methods, packed enum: -1 unavailable, 1 OOB, 2 numeric comparison, 3 passkey, 4 PIN} (`L:proto/bluetooth.proto:17-23, 43-46`; `A:pb/service/bluetooth/BluetoothService.proto`, also packed).
- **LIVI's offer:** always offered, with address "00:00:00:00:00:00" when no adapter MAC is known, and methods [4, 2] (`L:stack/discovery.rs:389-402`).
- **LIVI's reply:** a pairing request (0x8001 {1 phone_address string req, 2 method req}) gets 0x8002 {1 status 0, 2 already_paired true} (`L:stack/protocol.rs:563-589`).
- **Other ids:** 0x8003 and 0x8004 carry authentication (LIVI: request {1 pairing_key} and response {1 status}; aasdk: data and result).

Bluetooth is M5 (spec 7.4). Offering a fake address and answering "already paired" when no Bluetooth exists only invites the phone to look for the car over Bluetooth. Without 10, the phone should keep calls on its own handset. Neither source shows this; it is 9.6.

### 5.3 Generic notification: not offered

aasdk only:

- **Channel:** 17 in aasdk's channel list (`A:include/aasdk/Messenger/ChannelId.hpp:31-48`); descriptor field 13, empty.
- **Ids:** 0x8001 subscribe and 0x8002 unsubscribe (both empty), 0x8003 message {1 id string, 2 text string, 3 icon bytes}, 0x8004 ack {1 id string, 2 handled bool} (`A:pb/service/genericnotification/`).
- **Handler:** aasdk handles only the channel open (`A:src/Channel/GenericNotification/GenericNotification.cpp:60-75`).

LIVI defines the empty `NotificationService` type but never offers it and gives it no id (`L:proto/notification.proto:8-9`; `L:consts:113-130`). It is not needed.

### 5.4 If they are absent

The sources cannot settle it: LIVI's every configuration offers 10, 12, 13 and 14 (`L:stack/discovery.rs:503-555`). M3 closes part of M2's open question 10.6 by offering 12 and 13. Leaving out 10 and 14 stays a small untested difference (9.6).

## 6. Discovery changes for M3

Add these two `ChannelDescriptor` entries. The order doesn't matter; LIVI lists them after input and Bluetooth (`L:stack/discovery.rs:509`).

- `{1 id: 12, 8 navigation_status: {1 minimum_interval_ms: 500, 2 type: 1, 3 image_options: {1 height: 256, 2 width: 256, 3 colour_depth_bits: 32}}}`. Encoded: `08 0c 42 0f 08 f4 03 10 01 1a 08 08 80 02 10 80 02 18 20`.
- `{1 id: 13, 9 media_playback: {}}`. Encoded: `08 0d 4a 00`.

The sensor entry stays `{1 id: 1, 2 sensor: {1 sensors: [{1: 13}, {1: 10}]}}`.

Proto changes:

- in `ChannelDescriptor`, add `optional NavStatusChannelDescriptor navigation_status = 8` and `optional MediaPlaybackChannelDescriptor media_playback = 9` (an empty message);
- add the bodies from 3.2 and 4.2 (State, Step and CurrentPosition can be declared only as deep as the diagnostics page reads; prost skips the rest);
- add the ids from 1.2 under `nav` and `media status` prefixes.

Each new channel needs a `ChannelHandler`, so that its open is answered OK (`crates/aa-session/src/session.rs:102-116`). The two new handlers turn messages into `Event`s for the diagnostics page and never return replies.

## 7. M3 offer (binding)

| Setting | M3 value | Reason |
|---|---|---|
| Sensors offered | 13 driving status, 10 night mode; nothing else; fields 2 to 4 of the descriptor unset | 2.3: no vehicle data in v1, and LIVI's no-feed default sends only these two |
| Start reply | OK for every request, then one batch with the current value for 13 or 10 | 2.4, as LIVI |
| Driving status | 31 by default; 0 while bench mode is on | spec 7.8b; M1 6.9 |
| Bench mode | settings page toggle, in memory only, off at every boot; a toggle pushes a 13 batch | 2.5 |
| Night mode | manual day/night setting, kept with the other settings; a toggle pushes a 10 batch | spec 7.8b; 2.5 |
| Push gate | any time channel 1 is open, only on a real change, same value source as the start reply | 2.5 |
| Navigation (12) | offered: 500 ms, type 1 (image), 256 × 256 × 32 | LIVI's values are the only ones proven; images are logged by size only. Fallback: type 2 without `image_options` (9.4). |
| Nav parsing | all of 0x8001 to 0x8007; first step and destination; log 0x8008/0x8009 and unknown ids | 3.2; current phones may send either the deprecated pair or State/CurrentPosition |
| Media (13) | offered, empty descriptor; parse 0x8001 and 0x8003, log 0x8002 | 4 |
| Replies on 12 and 13 | none | 3.4, 4.3 |
| Phone status (14), Bluetooth (10), notification | not offered | 5 |
| Diagnostics page | nav: status, road, maneuver and side, distance and time to turn, destination, ETA; media: state, app, title, artist, album, position / duration, art size | spec 7.8b |

## 8. Contradictions between LIVI and aasdk

| Topic | LIVI | aasdk | Pick |
|---|---|---|---|
| Ids 0x8004, 0x8005 on 12 | Plain ids, fully decoded (`L:proto/navigation.proto:12-13`) | Marked deprecated, and so are their messages (`A:.../NavigationStatusMessageId.proto:11-12`) | Parse both, plus 0x8006 and 0x8007. |
| Nav ids handled | 0x8001 to 0x8007 | 0x8003 to 0x8005 only (`A:src/Channel/NavigationStatus/NavigationStatusService.cpp:71-80`) | LIVI's set. |
| Maneuver type 30, 31 | Absent | Roundabout enter 30, roundabout exit 31 (`A:.../NavigationManeuver.proto:38-39`) | Accept both; label 30 and 31 from aasdk. |
| Maneuver type 43 to 50 | Roundabout enter and exit, clockwise and counter-clockwise (43 to 46); ferry boat or train, left or right (47 to 50) (`:91-98`) | Absent; ends at 42 | Accept; label them from LIVI. |
| Metadata fields 2, 3 | Proto names `subtitle`, `description`; the decoder treats them as artist, album (`L:stack/channels/media_info.rs:114-115`) | `artist`, `album` | Artist and album. The numbers agree. |
| Destination field 2 | Charging station {1 min departure energy Wh, 2 max power W, 3 charge time s} | Absent | Ignore. |
| Bluetooth ids 0x8003, 0x8004 | Authentication request / response | Authentication data / result | Unused in M3. |
| Sensor batch fields | 1 to 26 | 1 to 22 | Only 10 and 13 are used. |

Everything else checked matches by number: the sensor ids and request, response, night-mode and driving-status bodies; the nav descriptor, status, next-turn, distance, state, step, road, cue, lane, position and distance bodies; the next-turn, side, status and unit enums; media status and metadata; phone status; descriptor fields 6, 8, 9 and 10.

## 9. Open questions for the hardware test

1. **Subscriptions.** Log every `SensorStartRequest` (type and `update_rate`). Does the realme subscribe to 10 and 13 only? Does it ask for a type we didn't offer?
2. **Night mode.** Does a mid-session toggle switch the phone UI within about a second? If not, check the Android Auto app's own day/night setting on the phone, and whether the phone wants a fresh subscription. Does the start-reply value at session start take effect at once?
3. **Driving status.**
   - Carried over from M1 6.9: does 31 still show projection, given the no-video bit 1? Fallback: 30.
   - Is the keyboard blocked at 31 and unlocked at 0 (bench)?
   - If 0 alone does not unlock it, offer 7 and 8 too, and send parking brake engaged and gear 101 (park) in bench mode; send not engaged and 100 (drive) otherwise.
4. **Navigation.**
   - Which ids arrive during a route: 0x8004 and 0x8005, or 0x8006 and 0x8007, or both?
   - How often do they arrive, compared with the 500 ms minimum?
   - Are start and stop sent around each route?
   - Turn image: log its size and first 8 bytes, to see whether it is PNG. If images cause trouble, offer type 2 without `image_options`.
   - Log `distance_m` beside `display_distance_e3` and its unit, to settle the scale (3.2).
5. **Media.** How often does status arrive (each second, or only on change)? What are the album art's size and format, and is metadata re-sent after an app switch?
6. **Channels left out.** Does the realme project and behave normally without 10 and 14? Where does call audio go (this overlaps M2 10.4)? Is there any on-phone prompt about Bluetooth?
7. **Unknown traffic.** Log any id on 12 or 13 outside 1.2, and any string field that fails UTF-8 decoding (4.4).
