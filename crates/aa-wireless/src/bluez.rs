// SPDX-License-Identifier: GPL-3.0-or-later
//! BlueZ over D-Bus (docs/protocol/wireless.md section 2, R113–R115, R125): the two profiles and the
//! pairing agent OneAuto serves, and the adapter and device calls it makes.

use std::collections::HashMap;
use std::sync::Arc;

use zbus::blocking::Connection;
use zbus::zvariant::{OwnedFd, OwnedObjectPath, OwnedValue, Value};

use crate::run::{Kind, Shared};

pub const AA_UUID: &str = "4de17a00-52cb-11e6-bdf4-0800200c9a66";
pub const AA_CHANNEL: u16 = 8;
pub const AA_NAME: &str = "Android Auto Wireless";
pub const HFP_HF_UUID: &str = "0000111e-0000-1000-8000-00805f9b34fb";
pub const HFP_AG_UUID: &str = "0000111f-0000-1000-8000-00805f9b34fb";
/// HFP 1.8, as LIVI registers it.
pub const HFP_VERSION: u16 = 0x0108;

pub const AA_PATH: &str = "/org/oneauto/aa";
pub const HFP_PATH: &str = "/org/oneauto/hfp";
pub const AGENT_PATH: &str = "/org/oneauto/agent";
pub const ADAPTER: &str = "/org/bluez/hci0";
const BLUEZ: &str = "org.bluez";

#[derive(zbus::DBusError, Debug)]
#[zbus(prefix = "org.bluez.Error")]
pub enum BluezError {
    #[zbus(error)]
    ZBus(zbus::Error),
    Rejected(String),
}

fn rejected() -> Result<(), BluezError> {
    Err(BluezError::Rejected("rejected by OneAuto".into()))
}

/// The AA RFCOMM server (R115). Authentication is required: the passphrase goes over this link.
pub fn aa_options() -> HashMap<&'static str, Value<'static>> {
    HashMap::from([
        ("Role", Value::from("server")),
        ("Channel", Value::from(AA_CHANNEL)),
        ("Name", Value::from(AA_NAME)),
        ("RequireAuthentication", Value::from(true)),
        ("RequireAuthorization", Value::from(false)),
    ])
}

/// HFP hands-free, client role. The SDP record's features are the SLC's `AT+BRSF` set (RB3), wideband with mSBC.
pub fn hfp_options(msbc: bool) -> HashMap<&'static str, Value<'static>> {
    HashMap::from([
        ("Role", Value::from("client")),
        ("Version", Value::from(HFP_VERSION)),
        ("Features", Value::from(crate::hfp::sdp_features(msbc))),
        ("RequireAuthentication", Value::from(true)),
        ("RequireAuthorization", Value::from(false)),
    ])
}

/// Serves the profiles and the agent, then registers them with BlueZ.
pub(crate) fn register(conn: &Connection, sh: &Arc<Shared>) -> zbus::Result<()> {
    let server = conn.object_server();
    server.at(AA_PATH, Profile { kind: Kind::Aa, sh: sh.clone() })?;
    server.at(HFP_PATH, Profile { kind: Kind::Hfp, sh: sh.clone() })?;
    server.at(AGENT_PATH, Agent { sh: sh.clone() })?;
    let path = |p: &'static str| OwnedObjectPath::try_from(p).expect("a valid object path");
    let pm = Some("org.bluez.ProfileManager1");
    // A retry after a partial registration meets AlreadyExists for what went through: that's done.
    let done = |r: zbus::Result<zbus::message::Message>| match r {
        Err(zbus::Error::MethodError(name, _, _)) if name.as_str() == "org.bluez.Error.AlreadyExists" => Ok(()),
        r => r.map(drop),
    };
    done(conn.call_method(Some(BLUEZ), "/org/bluez", pm, "RegisterProfile", &(path(AA_PATH), AA_UUID, aa_options())))?;
    done(conn.call_method(Some(BLUEZ), "/org/bluez", pm, "RegisterProfile", &(path(HFP_PATH), HFP_HF_UUID, hfp_options(sh.msbc()))))?;
    let am = Some("org.bluez.AgentManager1");
    done(conn.call_method(Some(BLUEZ), "/org/bluez", am, "RegisterAgent", &(path(AGENT_PATH), "DisplayYesNo")))?;
    done(conn.call_method(Some(BLUEZ), "/org/bluez", am, "RequestDefaultAgent", &(path(AGENT_PATH),)))?;
    crate::a2dp::register(conn, sh)
}

fn set(conn: &Connection, path: &str, iface: &str, name: &str, value: bool) -> zbus::Result<()> {
    let props = Some("org.freedesktop.DBus.Properties");
    conn.call_method(Some(BLUEZ), path, props, "Set", &(iface, name, Value::from(value))).map(drop)
}

pub(crate) fn set_adapter(conn: &Connection, name: &str, value: bool) -> zbus::Result<()> {
    set(conn, ADAPTER, "org.bluez.Adapter1", name, value)
}

pub(crate) fn set_trusted(conn: &Connection, device: &str) -> zbus::Result<()> {
    set(conn, device, "org.bluez.Device1", "Trusted", true)
}

/// A page: BlueZ connects the phone's HFP audio gateway, and our HF profile gets the fd.
pub(crate) fn connect_profile(conn: &Connection, device: &str, uuid: &str) -> zbus::Result<()> {
    conn.call_method(Some(BLUEZ), device, Some("org.bluez.Device1"), "ConnectProfile", &(uuid,)).map(drop)
}

/// Drops the phone's profiles and its link, and any connect BlueZ still holds for it (device.c
/// device_request_disconnect cancels the pending one): the way back to a page that gets through.
pub(crate) fn disconnect(conn: &Connection, device: &str) -> zbus::Result<()> {
    conn.call_method(Some(BLUEZ), device, Some("org.bluez.Device1"), "Disconnect", &()).map(drop)
}

/// Unpairs a device: BlueZ drops its bond (its keys) and its object.
pub(crate) fn remove_device(conn: &Connection, device: &str) -> zbus::Result<()> {
    let path = OwnedObjectPath::try_from(device.to_string()).map_err(zbus::Error::from)?;
    conn.call_method(Some(BLUEZ), ADAPTER, Some("org.bluez.Adapter1"), "RemoveDevice", &(path,)).map(drop)
}

pub(crate) struct Device {
    pub path: String,
    pub address: String,
    /// The name to show: BlueZ's Alias (the phone's name unless renamed), else its address.
    pub name: String,
    pub paired: bool,
    pub trusted: bool,
    pub connected: bool,
}

pub(crate) struct Scan {
    pub address: String,
    pub powered: bool,
    pub devices: Vec<Device>,
}

/// hci0 and its devices, or `None` when there is no hci0 (or no BlueZ on the bus yet).
pub(crate) fn scan(conn: &Connection) -> Option<Scan> {
    let om = zbus::blocking::fdo::ObjectManagerProxy::new(conn, BLUEZ, "/").ok()?;
    let objects = om.get_managed_objects().ok()?;
    let props = |path: &OwnedObjectPath, iface: &str| {
        objects.get(path).and_then(|ifaces| ifaces.iter().find(|(n, _)| n.as_str() == iface).map(|(_, p)| p))
    };
    let string = |p: &HashMap<String, OwnedValue>, k: &str| p.get(k).and_then(|v| String::try_from(v.clone()).ok()).unwrap_or_default();
    let flag = |p: &HashMap<String, OwnedValue>, k: &str| p.get(k).and_then(|v| bool::try_from(v).ok()).unwrap_or(false);
    let adapter = objects.keys().find(|p| p.as_str() == ADAPTER).and_then(|p| props(p, "org.bluez.Adapter1"))?;
    let devices = objects
        .keys()
        .filter(|p| p.as_str().starts_with(&format!("{ADAPTER}/")))
        .filter_map(|p| props(p, "org.bluez.Device1").map(|d| (p, d)))
        .map(|(p, d)| Device {
            path: p.to_string(),
            address: string(d, "Address"),
            name: Some(string(d, "Alias")).filter(|n| !n.trim().is_empty()).unwrap_or_else(|| string(d, "Address")),
            paired: flag(d, "Paired"),
            trusted: flag(d, "Trusted"),
            connected: flag(d, "Connected"),
        })
        .collect();
    Some(Scan { address: string(adapter, "Address"), powered: flag(adapter, "Powered"), devices })
}

/// `org.bluez.Profile1` at AA_PATH or HFP_PATH: BlueZ hands over each connected RFCOMM fd.
struct Profile {
    kind: Kind,
    sh: Arc<Shared>,
}

#[zbus::interface(name = "org.bluez.Profile1")]
impl Profile {
    fn release(&self) {
        log::info!("wireless: BlueZ released the {:?} profile", self.kind);
    }

    fn new_connection(&self, #[zbus(header)] h: zbus::message::Header<'_>, device: OwnedObjectPath, fd: OwnedFd, _props: HashMap<String, OwnedValue>) {
        let sender = h.sender().map(|s| s.to_string());
        if !self.sh.sent_by_bluez(sender.as_deref()) {
            log::warn!("wireless: NewConnection from {sender:?}, not BlueZ; closed");
            return;
        }
        crate::run::serve(self.kind, device.to_string(), fd.into(), self.sh.clone());
    }

    fn request_disconnection(&self, device: OwnedObjectPath) {
        // The link thread sees the close on its fd.
        log::info!("wireless: BlueZ disconnects {device} from the {:?} profile", self.kind);
    }
}

/// `org.bluez.Agent1`, DisplayYesNo (R125): numeric comparison inside the pairing window only.
struct Agent {
    sh: Arc<Shared>,
}

#[zbus::interface(name = "org.bluez.Agent1")]
impl Agent {
    fn release(&self) {
        log::info!("wireless: BlueZ released the agent");
    }

    /// Shows the code until the user answers, the phone cancels or the window closes.
    async fn request_confirmation(&self, device: OwnedObjectPath, passkey: u32) -> Result<(), BluezError> {
        let Some(pending) = self.sh.confirmation(device.to_string(), passkey) else {
            log::info!("wireless: pairing request from {device} outside the window, rejected");
            return rejected();
        };
        let yes = pending.wait().await;
        self.sh.confirmation_over(&pending);
        log::info!("wireless: pairing with {device} {}", if yes { "confirmed" } else { "cancelled" });
        if yes { Ok(()) } else { rejected() }
    }

    /// Just Works, legacy PINs and passkey entry have no code to compare: always rejected, and said so (fb3: a pairing
    /// that vanished on the phone with no code on either side left nothing in the log).
    fn request_authorization(&self, device: OwnedObjectPath) -> Result<(), BluezError> {
        log::info!("wireless: {device} asked to pair with no code to compare (Just Works), rejected");
        rejected()
    }

    fn request_pin_code(&self, device: OwnedObjectPath) -> Result<String, BluezError> {
        log::info!("wireless: {device} asked to pair with a PIN (legacy pairing), rejected");
        rejected().map(|()| String::new())
    }

    fn display_pin_code(&self, _device: OwnedObjectPath, _pincode: String) -> Result<(), BluezError> {
        rejected()
    }

    fn request_passkey(&self, device: OwnedObjectPath) -> Result<u32, BluezError> {
        log::info!("wireless: {device} asked to pair by passkey entry, rejected");
        rejected().map(|()| 0)
    }

    fn display_passkey(&self, _device: OwnedObjectPath, _passkey: u32, _entered: u16) -> Result<(), BluezError> {
        rejected()
    }

    /// BlueZ asks only for untrusted devices (the profiles need no authorization), so: rejected.
    fn authorize_service(&self, _device: OwnedObjectPath, _uuid: String) -> Result<(), BluezError> {
        rejected()
    }

    fn cancel(&self) {
        self.sh.cancel_confirmation();
    }
}
