//! The home: the bridge and its lights, read once at startup from
//! `home.json` in the state directory (shape: `deploy/home.example.json`).
//!
//! Everything is validated at load into types with private fields, so the
//! rest of the program never sees an inconsistent home. The HomeKit numbers
//! (AIDs, IIDs) come from the file and must never change once a home is
//! paired: Apple Home keys rooms, names and scenes on them. What is generic
//! HAP (the bridge's AID and services, the category) is fixed here.
//!
//! PUBLIC CONTRACT (the daemon depends on it; changes need the orchestrator):
//! [`Home`] ([`Home::load`], [`Home::from_json`], [`Home::bridge`],
//! [`Home::lights`], [`Home::light`], [`Home::fixture`], [`Home::by_aid`]),
//! [`Bridge`], [`Lan`], [`Fixture`], [`LightId`], [`Hardware`], [`Accessory`],
//! [`Info`], [`Lightbulb`], [`HomeError`], [`BRIDGE_AID`], [`CATEGORY`],
//! [`HAP_VERSION`], [`BRIDGE_PROTOCOL_SERVICE`], [`BRIDGE_PROTOCOL_VERSION`].

mod load;
#[cfg(test)]
pub(crate) mod tests;

use std::fmt;
use std::path::Path;
use std::sync::Arc;

use lights_domain::{KelvinRange, Mac};

/// The home network; see [`lights_domain::Lan`].
pub use lights_domain::Lan;

pub use load::HomeError;

/// The bridge's accessory id, as HAP requires.
pub const BRIDGE_AID: u64 = 1;
/// HomeKit category served in Bonjour: bridge.
pub const CATEGORY: u8 = 2;
/// HAP protocol version string served by the bridge.
pub const HAP_VERSION: &str = "01.01.00";
/// ProtocolInformation service iid on the bridge.
pub const BRIDGE_PROTOCOL_SERVICE: u64 = 8;
/// Version characteristic iid on the bridge.
pub const BRIDGE_PROTOCOL_VERSION: u64 = 9;

/// The configured home: one bridge and its lights.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Home {
    bridge: Bridge,
    lights: Vec<Fixture>,
}

impl Home {
    /// Read and validate `home.json`.
    pub fn load(path: &Path) -> Result<Self, HomeError> {
        let text = std::fs::read_to_string(path).map_err(|error| HomeError::Read {
            path: path.to_owned(),
            error,
        })?;
        Self::from_json(&text)
    }

    /// Validate a home from the text of a `home.json`.
    pub fn from_json(text: &str) -> Result<Self, HomeError> {
        load::parse(text)
    }

    /// The bridge.
    pub fn bridge(&self) -> &Bridge {
        &self.bridge
    }

    /// Every light, in the file's order (also the display order).
    pub fn lights(&self) -> &[Fixture] {
        &self.lights
    }

    /// The light with this command-line name.
    pub fn light(&self, slug: &str) -> Option<&Fixture> {
        self.lights.iter().find(|light| light.id.as_str() == slug)
    }

    /// The light `id` names.
    pub fn fixture(&self, id: &LightId) -> Option<&Fixture> {
        self.lights.iter().find(|light| light.id == *id)
    }

    /// The light whose HomeKit accessory is `aid`.
    pub fn by_aid(&self, aid: u64) -> Option<&Fixture> {
        self.lights.iter().find(|light| light.accessory.aid == aid)
    }
}

/// A light's command-line name: lowercase letters, digits and dashes.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LightId(Arc<str>);

impl LightId {
    /// `None` unless `slug` is non-empty lowercase letters, digits and dashes.
    pub fn new(slug: &str) -> Option<Self> {
        let allowed = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-';
        (!slug.is_empty() && slug.bytes().all(allowed)).then(|| Self(slug.into()))
    }

    /// The slug.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for LightId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The HomeKit bridge: how it is advertised and what it says about itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bridge {
    hostname: String,
    port: u16,
    lan: Lan,
    info: Info,
}

impl Bridge {
    /// The Bonjour instance name, TXT `md`, and the bridge accessory's Name.
    pub fn name(&self) -> &str {
        &self.info.name
    }

    /// The host name the service points at; ends in `.local.`.
    pub fn hostname(&self) -> &str {
        &self.hostname
    }

    /// The TCP port controllers connect to (they cache it).
    pub fn port(&self) -> u16 {
        self.port
    }

    /// The home network the bridge and bulbs share.
    pub fn lan(&self) -> Lan {
        self.lan
    }

    /// The bridge accessory's information service values (no hardware revision).
    pub fn info(&self) -> &Info {
        &self.info
    }
}

/// One light: how to reach it, its white range, and its HomeKit identity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fixture {
    id: LightId,
    name: String,
    hardware: Hardware,
    kelvin: KelvinRange,
    accessory: Accessory,
}

impl Fixture {
    /// Its command-line name.
    pub fn id(&self) -> &LightId {
        &self.id
    }

    /// The name people know it by.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// How the hub reaches it.
    pub fn hardware(&self) -> &Hardware {
        &self.hardware
    }

    /// The white range the bulb can produce.
    pub fn kelvin(&self) -> KelvinRange {
        self.kelvin
    }

    /// Its HomeKit accessory.
    pub fn accessory(&self) -> &Accessory {
        &self.accessory
    }
}

/// How the hub reaches a bulb.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Hardware {
    /// A WiZ bulb, found by MAC.
    Wiz {
        /// Hardware address.
        mac: Mac,
    },
    /// A Tuya bulb, found by device id. Its local key is in the secrets file.
    Tuya {
        /// Tuya `gwId`: non-empty ASCII letters and digits.
        device_id: String,
        /// Hardware address. Not used to find the bulb (the device id is), but
        /// the daemon uses it to restore the Mac's neighbour (ARP) entry for
        /// the bulb's address when the Mac has lost it, so it must be right.
        mac: Mac,
    },
}

/// A light's HomeKit accessory: its id, information and Lightbulb iids.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Accessory {
    aid: u64,
    info: Info,
    lightbulb: Lightbulb,
}

impl Accessory {
    /// Accessory id (AID), never the bridge's.
    pub fn aid(&self) -> u64 {
        self.aid
    }

    /// AccessoryInformation values; their iids are 2..=7 (8 for hardware).
    pub fn info(&self) -> &Info {
        &self.info
    }

    /// Lightbulb service iids, right after the information service.
    pub fn lightbulb(&self) -> Lightbulb {
        self.lightbulb
    }
}

/// AccessoryInformation (service 3E, iid 1) values: each 1–64 characters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Info {
    manufacturer: String,
    model: String,
    name: String,
    serial: String,
    firmware: String,
    hardware: Option<String>,
}

impl Info {
    /// 20 Manufacturer (iid 3).
    pub fn manufacturer(&self) -> &str {
        &self.manufacturer
    }

    /// 21 Model (iid 4).
    pub fn model(&self) -> &str {
        &self.model
    }

    /// 23 Name (iid 5).
    pub fn name(&self) -> &str {
        &self.name
    }

    /// 30 SerialNumber (iid 6).
    pub fn serial(&self) -> &str {
        &self.serial
    }

    /// 52 FirmwareRevision (iid 7).
    pub fn firmware(&self) -> &str {
        &self.firmware
    }

    /// 53 HardwareRevision (iid 8), only on accessories that have it.
    pub fn hardware(&self) -> Option<&str> {
        self.hardware.as_deref()
    }
}

/// Lightbulb service (43) instance ids: the service, then its five
/// characteristics at consecutive iids.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lightbulb {
    service: u64,
}

impl Lightbulb {
    /// The service itself.
    pub fn service(self) -> u64 {
        self.service
    }

    /// 25 On.
    pub fn on(self) -> u64 {
        self.service + 1
    }

    /// 08 Brightness.
    pub fn brightness(self) -> u64 {
        self.service + 2
    }

    /// 13 Hue.
    pub fn hue(self) -> u64 {
        self.service + 3
    }

    /// 2F Saturation.
    pub fn saturation(self) -> u64 {
        self.service + 4
    }

    /// CE ColorTemperature.
    pub fn color_temperature(self) -> u64 {
        self.service + 5
    }
}
