//! The HomeKit accessory database built from a [`Home`]: the same
//! services, characteristics, instance ids, permissions and constraints
//! Home Assistant's pyhap served (`crates/core/testdata/accessories-reference.json`).

use lights_domain::KelvinRange;
use lights_hap_server::model::{
    Accessory, Characteristic, Constraints, Format, Iid, Perms, Service, Source, Value,
};

use crate::home::{self, Bridge, Fixture, Home, Info, Lightbulb};
use crate::mapping::LightChar;

/// AccessoryInformation's instance id on every accessory.
const INFORMATION_SERVICE: Iid = 1;
/// Identify's instance id; the fixed information strings follow it.
const IDENTIFY: Iid = 2;

const READ: Perms = Perms {
    read: true,
    write: false,
    events: false,
};
const READ_EVENTS: Perms = Perms {
    events: true,
    ..READ
};
const WRITE: Perms = Perms {
    read: false,
    write: true,
    events: false,
};
const READ_WRITE_EVENTS: Perms = Perms {
    read: true,
    write: true,
    events: true,
};

/// The bridge, then one Lightbulb accessory per light in display order.
pub fn accessories(home: &Home) -> Vec<Accessory> {
    let lights = home.lights().iter().map(light_accessory);
    std::iter::once(bridge(home.bridge()))
        .chain(lights)
        .collect()
}

fn bridge(bridge: &Bridge) -> Accessory {
    let version = Characteristic {
        iid: home::BRIDGE_PROTOCOL_VERSION,
        kind: "37",
        format: Format::String,
        perms: READ_EVENTS,
        constraints: Constraints::default(),
        value: Source::Fixed(Value::String(home::HAP_VERSION.to_owned())),
    };
    let protocol = Service {
        iid: home::BRIDGE_PROTOCOL_SERVICE,
        kind: "A2",
        characteristics: vec![version],
    };
    Accessory {
        aid: home::BRIDGE_AID,
        services: vec![information(bridge.info()), protocol],
    }
}

fn light_accessory(fixture: &Fixture) -> Accessory {
    let accessory = fixture.accessory();
    Accessory {
        aid: accessory.aid(),
        services: vec![
            information(accessory.info()),
            lightbulb(accessory.lightbulb(), fixture.kelvin()),
        ],
    }
}

/// AccessoryInformation: Identify, then the fixed strings at consecutive iids.
fn information(info: &Info) -> Service {
    let identify = Characteristic {
        iid: IDENTIFY,
        kind: "14",
        format: Format::Bool,
        perms: WRITE,
        constraints: Constraints::default(),
        value: Source::None,
    };
    let strings = [
        ("20", info.manufacturer()),
        ("21", info.model()),
        ("23", info.name()),
        ("30", info.serial()),
        ("52", info.firmware()),
    ]
    .into_iter()
    .chain(info.hardware().map(|hardware| ("53", hardware)));
    let fixed = (IDENTIFY + 1..)
        .zip(strings)
        .map(|(iid, (kind, text))| Characteristic {
            iid,
            kind,
            format: Format::String,
            perms: READ,
            constraints: Constraints::default(),
            value: Source::Fixed(Value::String(text.to_owned())),
        });
    Service {
        iid: INFORMATION_SERVICE,
        kind: "3E",
        characteristics: std::iter::once(identify).chain(fixed).collect(),
    }
}

fn lightbulb(bulb: Lightbulb, range: KelvinRange) -> Service {
    Service {
        iid: bulb.service(),
        kind: "43",
        characteristics: LightChar::ALL
            .into_iter()
            .map(|char| live(char, bulb, range))
            .collect(),
    }
}

fn live(char: LightChar, bulb: Lightbulb, range: KelvinRange) -> Characteristic {
    let (kind, format, unit) = match char {
        LightChar::On => ("25", Format::Bool, None),
        LightChar::Brightness => ("8", Format::Int, Some("percentage")),
        LightChar::Hue => ("13", Format::Float, Some("arcdegrees")),
        LightChar::Saturation => ("2F", Format::Float, Some("percentage")),
        LightChar::ColorTemperature => ("CE", Format::Uint32, None),
    };
    let bounds = char.bounds(range);
    Characteristic {
        iid: char.iid(bulb),
        kind,
        format,
        perms: READ_WRITE_EVENTS,
        constraints: Constraints {
            min: bounds.map(|(min, _)| min),
            max: bounds.map(|(_, max)| max),
            step: bounds.map(|_| 1.0),
            unit,
        },
        value: Source::Live,
    }
}

#[cfg(test)]
mod tests {
    //! Structural parity with pyhap. `testdata/accessories-reference.json` is
    //! the `/accessories` body Home Assistant 2026.5.4 (pyhap 5.0.0) served for
    //! a real home, rewritten with jq to the fictional example home
    //! (`deploy/home.example.json`): every name, serial, AID and live value was
    //! replaced; types, iids, perms, formats, constraints and key order are
    //! pyhap's. CT bounds follow each light's kelvin range.
    use super::*;
    use crate::home::tests::example;
    use serde_json::{Map, Value as Json, json};

    const REFERENCE: &str = include_str!("../testdata/accessories-reference.json");

    fn number(value: f64) -> Json {
        if value.fract() == 0.0 {
            json!(value as i64)
        } else {
            json!(value)
        }
    }

    fn perms_json(perms: Perms) -> Json {
        let names: Vec<&str> = [
            (perms.read, "pr"),
            (perms.write, "pw"),
            (perms.events, "ev"),
        ]
        .into_iter()
        .filter_map(|(set, name)| set.then_some(name))
        .collect();
        json!(names)
    }

    fn format_json(format: Format) -> Json {
        json!(match format {
            Format::Bool => "bool",
            Format::Uint8 => "uint8",
            Format::Uint32 => "uint32",
            Format::Int => "int",
            Format::Float => "float",
            Format::String => "string",
        })
    }

    fn characteristic_json(char: &Characteristic) -> Json {
        let c = char.constraints;
        let optional = [
            ("minValue", c.min.map(number)),
            ("maxValue", c.max.map(number)),
            ("minStep", c.step.map(number)),
            ("unit", c.unit.map(|unit| json!(unit))),
            ("value", fixed_text(&char.value)),
        ];
        let mut out = Map::new();
        out.insert("iid".into(), json!(char.iid));
        out.insert("type".into(), json!(char.kind));
        out.insert("perms".into(), perms_json(char.perms));
        out.insert("format".into(), format_json(char.format));
        for (key, value) in optional {
            if let Some(value) = value {
                out.insert(key.into(), value);
            }
        }
        Json::Object(out)
    }

    fn fixed_text(source: &Source) -> Option<Json> {
        match source {
            Source::Fixed(Value::String(text)) => Some(json!(text)),
            _ => None,
        }
    }

    fn accessory_json(accessory: &Accessory) -> Json {
        let services: Vec<Json> = accessory
            .services
            .iter()
            .map(|service| {
                let chars: Vec<Json> = service
                    .characteristics
                    .iter()
                    .map(characteristic_json)
                    .collect();
                json!({"iid": service.iid, "type": service.kind, "characteristics": chars})
            })
            .collect();
        json!({"aid": accessory.aid, "services": services})
    }

    /// The reference with live values removed: those come from the backend.
    fn expected() -> Vec<Json> {
        let reference: Json = serde_json::from_str(REFERENCE).unwrap();
        let mut accessories = reference["accessories"].as_array().unwrap().clone();
        let services = accessories
            .iter_mut()
            .flat_map(|accessory| accessory["services"].as_array_mut().unwrap());
        for lightbulb in services.filter(|service| service["type"] == json!("43")) {
            for char in lightbulb["characteristics"].as_array_mut().unwrap() {
                char.as_object_mut().unwrap().remove("value");
            }
        }
        accessories
    }

    #[test]
    fn matches_what_pyhap_serves() {
        let ours: Vec<Json> = accessories(&example()).iter().map(accessory_json).collect();
        let expected = expected();
        assert_eq!(ours.len(), expected.len());
        for (ours, reference) in ours.iter().zip(&expected) {
            assert_eq!(ours, reference, "aid {}", reference["aid"]);
        }
    }
}
