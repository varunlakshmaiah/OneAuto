// SPDX-License-Identifier: GPL-3.0-or-later
//! OneAuto's own protobuf definitions, written from `docs/protocol/transport-and-session.md`, `docs/protocol/input-audio-and-focus.md` and `docs/protocol/sensors-navigation-and-media.md`.

pub mod pb {
    include!(concat!(env!("OUT_DIR"), "/oneauto.aa.rs"));
}

/// Message ids (section 3 of the protocol notes). The 0x8000 range overlaps
/// between channels, so those names carry an area prefix.
pub mod ids {
    // Control channel (and ChannelOpen on any channel).
    pub const MSG_VERSION_REQUEST: u16 = 1;
    pub const MSG_VERSION_RESPONSE: u16 = 2;
    pub const MSG_SSL_HANDSHAKE: u16 = 3;
    pub const MSG_AUTH_COMPLETE: u16 = 4;
    pub const MSG_SERVICE_DISCOVERY_REQUEST: u16 = 5;
    pub const MSG_SERVICE_DISCOVERY_RESPONSE: u16 = 6;
    pub const MSG_CHANNEL_OPEN_REQUEST: u16 = 7;
    pub const MSG_CHANNEL_OPEN_RESPONSE: u16 = 8;
    pub const MSG_CHANNEL_CLOSE_NOTIFICATION: u16 = 9;
    pub const MSG_PING_REQUEST: u16 = 11;
    pub const MSG_PING_RESPONSE: u16 = 12;
    pub const MSG_NAV_FOCUS_REQUEST: u16 = 13;
    pub const MSG_NAV_FOCUS_RESPONSE: u16 = 14;
    pub const MSG_SHUTDOWN_REQUEST: u16 = 15;
    pub const MSG_SHUTDOWN_RESPONSE: u16 = 16;
    pub const MSG_VOICE_SESSION_NOTIFICATION: u16 = 17;
    pub const MSG_AUDIO_FOCUS_REQUEST: u16 = 18;
    pub const MSG_AUDIO_FOCUS_RESPONSE: u16 = 19;
    /// Round 2: the phone's battery (control channel, phone to head unit).
    pub const MSG_BATTERY_STATUS: u16 = 23;

    // Video / audio channel.
    pub const MSG_AV_MEDIA_WITH_TIMESTAMP: u16 = 0x0000;
    pub const MSG_AV_MEDIA: u16 = 0x0001;
    pub const MSG_AV_SETUP_REQUEST: u16 = 0x8000;
    pub const MSG_AV_START_INDICATION: u16 = 0x8001;
    pub const MSG_AV_STOP_INDICATION: u16 = 0x8002;
    pub const MSG_AV_SETUP_RESPONSE: u16 = 0x8003;
    pub const MSG_AV_MEDIA_ACK: u16 = 0x8004;
    // Microphone channel only (M2 notes 1.2).
    pub const MSG_AV_INPUT_OPEN_REQUEST: u16 = 0x8005;
    pub const MSG_AV_INPUT_OPEN_RESPONSE: u16 = 0x8006;
    pub const MSG_VIDEO_FOCUS_REQUEST: u16 = 0x8007;
    pub const MSG_VIDEO_FOCUS_INDICATION: u16 = 0x8008;

    // Sensor channel.
    pub const MSG_SENSOR_START_REQUEST: u16 = 0x8001;
    pub const MSG_SENSOR_START_RESPONSE: u16 = 0x8002;
    pub const MSG_SENSOR_EVENT: u16 = 0x8003;
    pub const MSG_SENSOR_ERROR: u16 = 0x8004;

    // Input channel (M2 notes 1.3).
    pub const MSG_INPUT_REPORT: u16 = 0x8001;
    pub const MSG_INPUT_BINDING_REQUEST: u16 = 0x8002;
    pub const MSG_INPUT_BINDING_RESPONSE: u16 = 0x8003;
    pub const MSG_INPUT_FEEDBACK: u16 = 0x8004;

    // Navigation status channel (m3-protocol 1.2); 0x8008 and 0x8009 are logged and dropped.
    pub const MSG_NAV_START: u16 = 0x8001;
    pub const MSG_NAV_STOP: u16 = 0x8002;
    pub const MSG_NAV_STATUS: u16 = 0x8003;
    pub const MSG_NAV_NEXT_TURN: u16 = 0x8004;
    pub const MSG_NAV_NEXT_TURN_DISTANCE: u16 = 0x8005;
    pub const MSG_NAV_STATE: u16 = 0x8006;
    pub const MSG_NAV_CURRENT_POSITION: u16 = 0x8007;

    // Media playback status channel (m3-protocol 1.2).
    pub const MSG_MEDIA_STATUS: u16 = 0x8001;
    pub const MSG_MEDIA_INPUT: u16 = 0x8002;
    pub const MSG_MEDIA_METADATA: u16 = 0x8003;

    // Bluetooth channel (m3-protocol 5.2).
    pub const MSG_BT_PAIRING_REQUEST: u16 = 0x8001;
    pub const MSG_BT_PAIRING_RESPONSE: u16 = 0x8002;

    // WPP on the RFCOMM link (m5-protocol 4); a separate id space from the channels above.
    pub const WPP_START_REQUEST: u16 = 1;
    pub const WPP_INFO_REQUEST: u16 = 2;
    pub const WPP_INFO_RESPONSE: u16 = 3;
    pub const WPP_VERSION_REQUEST: u16 = 4;
    pub const WPP_VERSION_RESPONSE: u16 = 5;
    pub const WPP_CONNECT_STATUS: u16 = 6;
    pub const WPP_START_RESPONSE: u16 = 7;
    pub const WPP_PING_REQUEST: u16 = 8;
    pub const WPP_PING_RESPONSE: u16 = 9;
    pub const WPP_CONNECTION_REJECTION: u16 = 10;
    pub const WPP_SETUP_INFO: u16 = 11;
}
