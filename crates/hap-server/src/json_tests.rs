//! Vectors: `crates/core/testdata/accessories-reference.json` and pyhap's
//! handler code for the `/characteristics` and event shapes.
//!
//! Provenance of the reference: the fictional example home of
//! `deploy/home.example.json` (bridge aid 1 "Example Bridge"; aids 2 and 3
//! "Reading Lamp" and "Desk Lamp", aid 4 "Hall Light"), in the exact JSON
//! shape and key order pyhap 5.0.0 serves `/accessories` (as Home
//! Assistant's HomeKit bridge did), with pyhap's initial live values.

use std::collections::HashMap;

use serde_json::json;

use super::*;
use crate::model::{Accessory, Constraints, Service, Source};

const REFERENCE: &str = include_str!("../../core/testdata/accessories-reference.json");

/// Whitespace outside strings removed: orjson's compact form of the file.
fn minify(json: &str) -> String {
    let mut out = String::new();
    let (mut in_string, mut escaped) = (false, false);
    for c in json.chars() {
        if in_string {
            in_string = escaped || c != '"';
            escaped = !escaped && c == '\\';
        } else if c.is_whitespace() {
            continue;
        } else {
            in_string = c == '"';
        }
        out.push(c);
    }
    out
}

fn leak(text: &str) -> &'static str {
    Box::leak(text.to_owned().into_boxed_str())
}

fn format_of(name: &str) -> Format {
    match name {
        "bool" => Format::Bool,
        "uint8" => Format::Uint8,
        "uint32" => Format::Uint32,
        "int" => Format::Int,
        "float" => Format::Float,
        _ => Format::String,
    }
}

fn value_of(format: Format, json: &serde_json::Value) -> Value {
    match format {
        Format::Bool => Value::Bool(json.as_bool().unwrap()),
        Format::Float => Value::Float(json.as_f64().unwrap()),
        Format::String => Value::String(json.as_str().unwrap().into()),
        _ => Value::Int(json.as_i64().unwrap()),
    }
}

/// Model one reference characteristic: values of `ev` characteristics become live
/// (served by [`Values`]), the rest fixed.
fn characteristic_of(aid: u64, json: &serde_json::Value, live: &mut Values) -> Characteristic {
    let perm = |name: &str| json["perms"].as_array().unwrap().iter().any(|p| p == name);
    let number = |key: &str| json.get(key).and_then(serde_json::Value::as_f64);
    let format = format_of(json["format"].as_str().unwrap());
    let iid = json["iid"].as_u64().unwrap();
    let value = match json.get("value") {
        None => Source::None,
        Some(value) if perm("ev") => {
            live.0.insert(CharId { aid, iid }, value_of(format, value));
            Source::Live
        }
        Some(value) => Source::Fixed(value_of(format, value)),
    };
    Characteristic {
        iid,
        kind: leak(json["type"].as_str().unwrap()),
        format,
        perms: Perms {
            read: perm("pr"),
            write: perm("pw"),
            events: perm("ev"),
        },
        constraints: Constraints {
            min: number("minValue"),
            max: number("maxValue"),
            step: number("minStep"),
            unit: json.get("unit").map(|u| leak(u.as_str().unwrap())),
        },
        value,
    }
}

fn reference_database() -> (Database, Values) {
    let doc: serde_json::Value = serde_json::from_str(REFERENCE).unwrap();
    let mut live = Values(HashMap::new());
    let accessories = doc["accessories"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| {
            let aid = a["aid"].as_u64().unwrap();
            let services = a["services"].as_array().unwrap().iter().map(|s| Service {
                iid: s["iid"].as_u64().unwrap(),
                kind: leak(s["type"].as_str().unwrap()),
                characteristics: s["characteristics"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|c| characteristic_of(aid, c, &mut live))
                    .collect(),
            });
            Accessory {
                aid,
                services: services.collect(),
            }
        })
        .collect();
    (Database::new(accessories), live)
}

/// A backend serving fixed live values; ids it lacks are unreachable.
struct Values(HashMap<CharId, Value>);

impl Backend for Values {
    fn read(&self, id: CharId) -> Result<Value, Status> {
        self.0.get(&id).cloned().ok_or(Status::Unreachable)
    }
    fn write(&self, writes: &[(CharId, Value)], _: u64) -> Vec<Result<(), Status>> {
        vec![Ok(()); writes.len()]
    }
}

#[test]
fn accessories_match_the_pyhap_reference_byte_for_byte() {
    let (db, live) = reference_database();
    // Protocol version plus five controls on each of the three lamps.
    assert_eq!(live.0.len(), 16, "live characteristics");
    let served = String::from_utf8(accessories(&db, Some(&live))).unwrap();
    assert_eq!(served, minify(REFERENCE));
}

#[test]
fn unreadable_live_values_serve_defaults() {
    let (db, _) = reference_database();
    let served: serde_json::Value =
        serde_json::from_slice(&accessories(&db, Some(&Values(HashMap::new())))).unwrap();
    let light = &served["accessories"][1]["services"][1]["characteristics"];
    let values: Vec<_> = light
        .as_array()
        .unwrap()
        .iter()
        .map(|c| &c["value"])
        .collect();
    // On, Brightness, Hue, Saturation, ColorTemperature (min 153).
    assert_eq!(
        values,
        [json!(false), json!(0), json!(0), json!(0), json!(153)]
            .iter()
            .collect::<Vec<_>>()
    );
}

#[test]
fn hash_input_has_fixed_values_only() {
    let (db, _) = reference_database();
    let canonical = String::from_utf8(accessories(&db, None)).unwrap();
    assert!(canonical.contains(r#""value":"Reading Lamp""#));
    assert!(!canonical.contains(r#""unit":"percentage","value""#));
}

#[test]
fn read_results_follow_pyhap_shapes() {
    let (db, live) = reference_database();
    let version = CharId { aid: 1, iid: 9 };
    let ok = Read {
        id: version,
        value: database::read(version, db.get(version).unwrap(), &live),
        characteristic: db.get(version),
        subscribed: false,
    };
    assert_eq!(
        read_results(std::slice::from_ref(&ok), ReadOptions::default()),
        br#"{"characteristics":[{"aid":1,"iid":9,"value":"01.01.00"}]}"#
    );
    let missing = Read {
        id: CharId { aid: 2, iid: 10 },
        value: Err(Status::Unreachable),
        characteristic: None,
        subscribed: false,
    };
    assert_eq!(
        read_results(&[ok, missing], ReadOptions::default()),
        br#"{"characteristics":[{"aid":1,"iid":9,"status":0,"value":"01.01.00"},{"aid":2,"iid":10,"status":-70402}]}"#.to_vec()
    );
}

#[test]
fn read_options_add_metadata() {
    let (db, live) = reference_database();
    // The Reading Lamp's Saturation: a float holding an integral value.
    let saturation = CharId { aid: 2, iid: 13 };
    let read = Read {
        id: saturation,
        value: live.read(saturation),
        characteristic: db.get(saturation),
        subscribed: true,
    };
    let options = ReadOptions {
        meta: true,
        perms: true,
        kind: true,
        events: true,
    };
    assert_eq!(
        String::from_utf8(read_results(&[read], options)).unwrap(),
        r#"{"characteristics":[{"aid":2,"iid":13,"value":75,"type":"2F","perms":["pr","pw","ev"],"format":"float","minStep":1,"maxValue":100,"minValue":0,"unit":"percentage","ev":true}]}"#
    );
}

#[test]
fn write_status_and_event_bodies() {
    let id = |iid| CharId {
        aid: 1_234_567_890,
        iid,
    };
    assert_eq!(
        write_results(&[(id(10), Ok(())), (id(11), Err(Status::Unreachable))]),
        br#"{"characteristics":[{"aid":1234567890,"iid":10,"status":0},{"aid":1234567890,"iid":11,"status":-70402}]}"#.to_vec()
    );
    assert_eq!(
        status(Some(Status::InsufficientPrivileges)),
        br#"{"status":-70401}"#
    );
    assert_eq!(status(None), br#"{"status":0}"#);
    // Vector: pyhap.hap_event.create_hap_event body.
    assert_eq!(
        event(&[(id(10), Value::Bool(false)), (id(11), Value::Int(42))]),
        br#"{"characteristics":[{"aid":1234567890,"iid":10,"value":false},{"aid":1234567890,"iid":11,"value":42}]}"#.to_vec()
    );
    assert_eq!(
        event(&[(id(12), Value::Float(44.5))]),
        br#"{"characteristics":[{"aid":1234567890,"iid":12,"value":44.5}]}"#.to_vec()
    );
}
