# M0 protocol inputs

**Source:** the maintainer's Android Auto app (Kotlin/Java) isn't on this Mac (27 Nov 2026). In M1 Task 2 each value was checked against LIVI and aasdk instead (see `docs/protocol/transport-and-session.md`, section 7). Once the maintainer's app is available, re-check.

| Value | Used in | Current value | Status |
|---|---|---|---|
| Version request: channel | `aa-session/src/version.rs` | `0` | confirmed (LIVI `livi-aa/src/session.rs:385`, aasdk `ControlServiceChannel.cpp:37-50`) |
| Version request: flags byte (`VERSION_REQUEST_FLAGS`) | `aa-session/src/version.rs` | `0x03` (FIRST\|LAST, plaintext) | confirmed (LIVI `livi-aa-proto/src/consts.rs:8`, `session.rs:387`; aasdk plain + SPECIFIC) |
| Version request: major, minor (`PROTOCOL_VERSION`) | `aa-session/src/version.rs` | `(6, 1)` | **corrected to 6.1** (LIVI `livi-aa/src/consts.rs:9-10`; aasdk uses 1.6, `include/aasdk/Version.hpp:22-23`; fall back to 1.6 if the phone reports a mismatch) |
| Version response layout | `aa-session/src/version.rs` | msg id `0x0002`, then `major u16`, `minor u16`, `status u16`, all big-endian | confirmed (LIVI `livi-aa/src/session.rs:461-473`; the phone may append an optional protobuf after the status) |
| AOAP string 0: manufacturer | `aa-transport/src/aoap.rs` | `Android` | confirmed (LIVI `usb.rs:37`, aasdk `AccessoryModeQueryFactory.cpp:47`) |
| AOAP string 1: model | `aa-transport/src/aoap.rs` | `Android Auto` | confirmed (LIVI `usb.rs:38`, aasdk `AccessoryModeQueryFactory.cpp:51`) |
| AOAP string 2: description | `aa-transport/src/aoap.rs` | `Android Auto` | confirmed (aasdk `AccessoryModeQueryFactory.cpp:43`; LIVI uses its own free text) |
| AOAP string 3: version | `aa-transport/src/aoap.rs` | `2.0.1` | confirmed (LIVI `usb.rs:40`, aasdk `:68`) |
| AOAP string 4: URI | `aa-transport/src/aoap.rs` | `https://github.com/` | confirmed as free text (both references use their own project URL) |
| AOAP string 5: serial | `aa-transport/src/aoap.rs` | `ONEAUTO0001` | confirmed as free text (both references use their own serial) |

The Task 8 hardware check is the first real test of these values. If the phone ignores the identification strings or reports a version mismatch, these are the constants to change.
