//! `home.json` as written, and its validation into [`Home`]. Unknown
//! fields are refused, so a misspelt key fails loudly instead of being
//! ignored.

use std::collections::HashSet;
use std::fmt;
use std::net::Ipv4Addr;
use std::path::PathBuf;

use lights_domain::{Kelvin, KelvinRange, Mac};
use serde::Deserialize;

use super::{
    Accessory, BRIDGE_AID, Bridge, Fixture, Hardware, Home, Info, Lan, LightId, Lightbulb,
};

/// Why `home.json` was refused.
#[derive(Debug)]
pub enum HomeError {
    /// The file could not be read.
    Read {
        /// Where it was looked for.
        path: PathBuf,
        /// Why reading failed.
        error: std::io::Error,
    },
    /// Not JSON of the expected shape; says where.
    Syntax(serde_json::Error),
    /// A value is invalid or inconsistent; names the light or field.
    Invalid(String),
}

impl fmt::Display for HomeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read { path, error } => write!(f, "cannot read {}: {error}", path.display()),
            Self::Syntax(error) => write!(f, "home.json: {error}"),
            Self::Invalid(problem) => write!(f, "home.json: {problem}"),
        }
    }
}

impl std::error::Error for HomeError {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    bridge: RawBridge,
    lights: Vec<RawLight>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawBridge {
    name: String,
    hostname: String,
    port: u16,
    lan: RawLan,
    info: RawBridgeInfo,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLan {
    network: Ipv4Addr,
    prefix: u8,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawBridgeInfo {
    manufacturer: String,
    model: String,
    serial: String,
    firmware: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLight {
    slug: String,
    name: String,
    device: RawDevice,
    kelvin: RawKelvin,
    homekit: RawHomekit,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
enum RawDevice {
    Wiz { mac: String },
    Tuya { device_id: String, mac: String },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawKelvin {
    warmest: u16,
    coolest: u16,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawHomekit {
    aid: u64,
    info: RawInfo,
    lightbulb: RawLightbulb,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawInfo {
    manufacturer: String,
    model: String,
    name: String,
    serial: String,
    firmware: String,
    #[serde(default)]
    hardware: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLightbulb {
    service: u64,
    on: u64,
    brightness: u64,
    hue: u64,
    saturation: u64,
    color_temperature: u64,
}

/// Parse and validate the text of a `home.json`.
pub(super) fn parse(text: &str) -> Result<Home, HomeError> {
    let file: File = serde_json::from_str(text).map_err(HomeError::Syntax)?;
    let bridge = bridge(file.bridge).map_err(|problem| invalid(format!("bridge: {problem}")))?;
    if file.lights.is_empty() {
        return Err(invalid("no lights".to_owned()));
    }
    let lights = file
        .lights
        .into_iter()
        .map(light)
        .collect::<Result<Vec<_>, _>>()?;
    unique(&lights)?;
    Ok(Home { bridge, lights })
}

fn invalid(problem: String) -> HomeError {
    HomeError::Invalid(problem)
}

/// A DNS label is at most 63 bytes (RFC 1035 §2.3.4). The bridge's name and
/// its host name are each published as one, so a longer one would load but
/// never be advertised.
const DNS_LABEL: usize = 63;

fn bridge(raw: RawBridge) -> Result<Bridge, String> {
    published_names(&raw)?;
    if raw.port == 0 {
        return Err("port must not be 0".to_owned());
    }
    let info = Info {
        manufacturer: text("manufacturer", raw.info.manufacturer)?,
        model: text("model", raw.info.model)?,
        name: text("name", raw.name)?,
        serial: text("serial", raw.info.serial)?,
        firmware: text("firmware", raw.info.firmware)?,
        hardware: None,
    };
    Ok(Bridge {
        hostname: raw.hostname,
        port: raw.port,
        lan: lan(&raw.lan)?,
        info,
    })
}

/// The bridge's name and host name, as Bonjour will publish them.
fn published_names(raw: &RawBridge) -> Result<(), String> {
    let host = raw.hostname.strip_suffix(".local.").unwrap_or_default();
    if host.is_empty() || host.contains('.') || host.len() > DNS_LABEL {
        return Err(format!(
            "hostname {:?} must be one label of at most 63 bytes, then \".local.\"",
            raw.hostname
        ));
    }
    if raw.name.len() > DNS_LABEL {
        return Err("name must be at most 63 bytes: it is also the Bonjour name".to_owned());
    }
    Ok(())
}

/// The home network. Never loopback: nothing on this machine is a bulb or a
/// controller, so a loopback LAN could only ever let local proxies in.
fn lan(raw: &RawLan) -> Result<Lan, String> {
    let lan = Lan::new(raw.network, raw.prefix).filter(|_| !raw.network.is_loopback());
    lan.ok_or_else(|| {
        format!(
            "lan {}/{} must have a prefix of 8–30, no host bits set, and not be loopback",
            raw.network, raw.prefix
        )
    })
}

/// A HomeKit string: non-empty and within HAP's default 64 characters.
fn text(what: &str, value: String) -> Result<String, String> {
    let length = value.chars().count();
    if length == 0 || length > 64 {
        return Err(format!("{what} must be 1–64 characters"));
    }
    Ok(value)
}

fn light(raw: RawLight) -> Result<Fixture, HomeError> {
    let Some(id) = LightId::new(&raw.slug) else {
        let problem = "slug must be lowercase letters, digits and dashes";
        return Err(invalid(format!("light {:?}: {problem}", raw.slug)));
    };
    let in_light = |problem: String| invalid(format!("light {id}: {problem}"));
    Ok(Fixture {
        name: text("name", raw.name).map_err(in_light)?,
        hardware: hardware(raw.device).map_err(in_light)?,
        kelvin: kelvin(&raw.kelvin).map_err(in_light)?,
        accessory: accessory(raw.homekit).map_err(in_light)?,
        id,
    })
}

fn hardware(raw: RawDevice) -> Result<Hardware, String> {
    let mac = |text: &str| {
        text.parse::<Mac>()
            .map_err(|_| format!("mac {text:?} is not 6 hex bytes"))
    };
    match raw {
        RawDevice::Wiz { mac: text } => Ok(Hardware::Wiz { mac: mac(&text)? }),
        RawDevice::Tuya {
            device_id,
            mac: text,
        } => {
            if device_id.is_empty() || !device_id.bytes().all(|b| b.is_ascii_alphanumeric()) {
                return Err(format!(
                    "device_id {device_id:?} must be ASCII letters and digits"
                ));
            }
            Ok(Hardware::Tuya {
                device_id,
                mac: mac(&text)?,
            })
        }
    }
}

fn kelvin(raw: &RawKelvin) -> Result<KelvinRange, String> {
    let bound = |k: u16| Kelvin::new(k).ok_or_else(|| format!("{k} K is outside 1000–10000 K"));
    let (warmest, coolest) = (bound(raw.warmest)?, bound(raw.coolest)?);
    if warmest > coolest {
        return Err(format!(
            "warmest {} K is above coolest {} K",
            raw.warmest, raw.coolest
        ));
    }
    Ok(KelvinRange { warmest, coolest })
}

fn accessory(raw: RawHomekit) -> Result<Accessory, String> {
    if raw.aid == 0 || raw.aid == BRIDGE_AID {
        return Err(format!(
            "aid {} is reserved (0 is invalid, 1 is the bridge)",
            raw.aid
        ));
    }
    let info = info(raw.info)?;
    let lightbulb = lightbulb(&raw.lightbulb, info.hardware.is_some())?;
    Ok(Accessory {
        aid: raw.aid,
        info,
        lightbulb,
    })
}

fn info(raw: RawInfo) -> Result<Info, String> {
    Ok(Info {
        manufacturer: text("manufacturer", raw.manufacturer)?,
        model: text("model", raw.model)?,
        name: text("homekit name", raw.name)?,
        serial: text("serial", raw.serial)?,
        firmware: text("firmware", raw.firmware)?,
        hardware: raw.hardware.map(|h| text("hardware", h)).transpose()?,
    })
}

/// The Lightbulb service follows the information service (iids 1–7, or 1–8
/// with a hardware revision) and its characteristics follow it, as Home
/// Assistant's iid manager assigned them.
fn lightbulb(raw: &RawLightbulb, has_hardware: bool) -> Result<Lightbulb, String> {
    let service = if has_hardware { 9 } else { 8 };
    let expected = [0, 1, 2, 3, 4, 5].map(|offset| service + offset);
    let given = [
        raw.service,
        raw.on,
        raw.brightness,
        raw.hue,
        raw.saturation,
        raw.color_temperature,
    ];
    if given != expected {
        return Err(format!(
            "lightbulb iids must be service {service} then on..color_temperature {}..{}, \
             right after the information service",
            service + 1,
            service + 5
        ));
    }
    Ok(Lightbulb { service })
}

fn unique(lights: &[Fixture]) -> Result<(), HomeError> {
    let mut slugs = HashSet::new();
    let mut aids = HashSet::new();
    for light in lights {
        if !slugs.insert(light.id()) {
            return Err(invalid(format!("light {}: slug used twice", light.id())));
        }
        let aid = light.accessory().aid();
        if !aids.insert(aid) {
            return Err(invalid(format!(
                "light {}: aid {aid} used twice",
                light.id()
            )));
        }
    }
    Ok(())
}
