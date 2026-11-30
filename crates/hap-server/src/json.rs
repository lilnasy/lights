//! JSON bodies the server sends, shaped like pyhap's.
//!
//! Key order follows pyhap 5.0.0, so `/accessories` is byte-identical to a
//! pyhap-served body (`crates/core/testdata/accessories-reference.json`):
//! characteristic keys `iid, type, perms, format, minStep, maxValue,
//! minValue, unit, value`. Integral numbers are written without a fraction
//! (`100`, not `100.0`), as pyhap's are.

use serde::{Serialize, Serializer};

use crate::Backend;
use crate::database::{self, Database};
use crate::model::{Aid, CharId, Characteristic, Format, Iid, Perms, Status, Value};
use crate::query::ReadOptions;

/// One `GET /characteristics` result, before serialisation.
pub(crate) struct Read<'a> {
    /// Which characteristic was asked for.
    pub id: CharId,
    /// Its value, or why there is none.
    pub value: Result<Value, Status>,
    /// Its definition, when it exists (for the optional fields).
    pub characteristic: Option<&'a Characteristic>,
    /// Whether this connection is subscribed to it.
    pub subscribed: bool,
}

/// `/accessories`. With `backend`, live values are read (a failed read
/// serves the format's default, as HAP-NodeJS does, and Home then reads the
/// characteristic and sees its status); without, only fixed values appear
/// (the configuration hash input).
pub(crate) fn accessories(db: &Database, backend: Option<&dyn Backend>) -> Vec<u8> {
    let accessories = db
        .accessories()
        .iter()
        .map(|accessory| AccessoryJson {
            aid: accessory.aid,
            services: accessory
                .services
                .iter()
                .map(|service| ServiceJson {
                    iid: service.iid,
                    kind: service.kind,
                    characteristics: service
                        .characteristics
                        .iter()
                        .map(|c| characteristic(accessory.aid, c, backend))
                        .collect(),
                })
                .collect(),
        })
        .collect();
    to_vec(&AccessoriesJson { accessories })
}

fn characteristic<'a>(
    aid: Aid,
    c: &'a Characteristic,
    backend: Option<&dyn Backend>,
) -> CharacteristicJson<'a> {
    let id = CharId { aid, iid: c.iid };
    let value = match (backend, &c.value) {
        (None, crate::model::Source::Fixed(value)) => Some(value.clone()),
        (None, _) => None,
        (Some(backend), _) if c.perms.read => {
            Some(database::read(id, c, backend).unwrap_or_else(|_| placeholder(c)))
        }
        (Some(_), _) => None,
    };
    CharacteristicJson {
        iid: c.iid,
        kind: c.kind,
        perms: PermsJson(c.perms),
        meta: meta(c),
        value: value.map(ValueJson),
    }
}

/// The value served for an unreadable live characteristic: the format's
/// default clamped to the minimum (HAP-NodeJS `getDefaultValue`).
fn placeholder(c: &Characteristic) -> Value {
    let floor = c.constraints.min.unwrap_or(0.0);
    match c.format {
        Format::Bool => Value::Bool(false),
        Format::String => Value::String(String::new()),
        Format::Float => Value::Float(floor),
        Format::Uint8 | Format::Uint32 | Format::Int => Value::Int(floor as i64),
    }
}

/// A `GET /characteristics` body. Statuses are included on every entry
/// exactly when one read failed (the response is then 207).
pub(crate) fn read_results(reads: &[Read<'_>], options: ReadOptions) -> Vec<u8> {
    let with_status = reads.iter().any(|read| read.value.is_err());
    let characteristics = reads
        .iter()
        .map(|read| read_entry(read, options, with_status))
        .collect();
    to_vec(&CharacteristicsJson { characteristics })
}

fn read_entry<'a>(read: &'a Read<'_>, options: ReadOptions, with_status: bool) -> ReadJson<'a> {
    let asked = |flag: bool| read.characteristic.filter(|_| flag);
    ReadJson {
        aid: read.id.aid,
        iid: read.id.iid,
        status: with_status.then(|| status_code(read.value.as_ref().err().copied())),
        value: read.value.as_ref().ok().cloned().map(ValueJson),
        kind: asked(options.kind).map(|c| c.kind),
        perms: asked(options.perms).map(|c| PermsJson(c.perms)),
        meta: asked(options.meta).map(meta),
        ev: asked(options.events).map(|_| read.subscribed),
    }
}

/// One `PUT /characteristics` entry's outcome.
pub(crate) type WriteResult = (CharId, Result<(), Status>);

/// A 207 `PUT /characteristics` body: one status per requested entry.
pub(crate) fn write_results(results: &[WriteResult]) -> Vec<u8> {
    let characteristics = results
        .iter()
        .map(|(id, result)| WriteJson {
            aid: id.aid,
            iid: id.iid,
            status: status_code(result.err()),
        })
        .collect();
    to_vec(&CharacteristicsJson { characteristics })
}

/// `{"status": code}`; `None` is success (0).
pub(crate) fn status(status: Option<Status>) -> Vec<u8> {
    to_vec(&StatusJson {
        status: status_code(status),
    })
}

/// An `EVENT/1.0` body.
pub(crate) fn event(changes: &[(CharId, Value)]) -> Vec<u8> {
    let characteristics = changes
        .iter()
        .map(|(id, value)| EventJson {
            aid: id.aid,
            iid: id.iid,
            value: ValueJson(value.clone()),
        })
        .collect();
    to_vec(&CharacteristicsJson { characteristics })
}

fn status_code(status: Option<Status>) -> i32 {
    status.map_or(0, Status::code)
}

fn meta(c: &Characteristic) -> MetaJson<'_> {
    let constraints = &c.constraints;
    MetaJson {
        format: format_name(c.format),
        min_step: constraints.step.map(Number),
        max_value: constraints.max.map(Number),
        min_value: constraints.min.map(Number),
        unit: constraints.unit,
    }
}

fn format_name(format: Format) -> &'static str {
    match format {
        Format::Bool => "bool",
        Format::Uint8 => "uint8",
        Format::Uint32 => "uint32",
        Format::Int => "int",
        Format::Float => "float",
        Format::String => "string",
    }
}

/// Our shapes always serialise; an empty body is the unreachable fallback.
fn to_vec(value: &impl Serialize) -> Vec<u8> {
    serde_json::to_vec(value).unwrap_or_default()
}

#[derive(Serialize)]
struct AccessoriesJson<'a> {
    accessories: Vec<AccessoryJson<'a>>,
}

#[derive(Serialize)]
struct AccessoryJson<'a> {
    aid: Aid,
    services: Vec<ServiceJson<'a>>,
}

#[derive(Serialize)]
struct ServiceJson<'a> {
    iid: Iid,
    #[serde(rename = "type")]
    kind: &'a str,
    characteristics: Vec<CharacteristicJson<'a>>,
}

#[derive(Serialize)]
struct CharacteristicJson<'a> {
    iid: Iid,
    #[serde(rename = "type")]
    kind: &'a str,
    perms: PermsJson,
    #[serde(flatten)]
    meta: MetaJson<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    value: Option<ValueJson>,
}

#[derive(Serialize)]
struct MetaJson<'a> {
    format: &'static str,
    #[serde(rename = "minStep", skip_serializing_if = "Option::is_none")]
    min_step: Option<Number>,
    #[serde(rename = "maxValue", skip_serializing_if = "Option::is_none")]
    max_value: Option<Number>,
    #[serde(rename = "minValue", skip_serializing_if = "Option::is_none")]
    min_value: Option<Number>,
    #[serde(skip_serializing_if = "Option::is_none")]
    unit: Option<&'a str>,
}

#[derive(Serialize)]
struct CharacteristicsJson<T> {
    characteristics: Vec<T>,
}

/// Key order as pyhap's `get_characteristics` builds it: aid, iid, status, value.
#[derive(Serialize)]
struct ReadJson<'a> {
    aid: Aid,
    iid: Iid,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    value: Option<ValueJson>,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    kind: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    perms: Option<PermsJson>,
    #[serde(flatten)]
    meta: Option<MetaJson<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ev: Option<bool>,
}

#[derive(Serialize)]
struct WriteJson {
    aid: Aid,
    iid: Iid,
    status: i32,
}

#[derive(Serialize)]
struct StatusJson {
    status: i32,
}

#[derive(Serialize)]
struct EventJson {
    aid: Aid,
    iid: Iid,
    value: ValueJson,
}

/// Permissions as HAP's ordered list, e.g. `["pr","pw","ev"]`.
struct PermsJson(Perms);

impl Serialize for PermsJson {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let Perms {
            read,
            write,
            events,
        } = self.0;
        let all = [(read, "pr"), (write, "pw"), (events, "ev")];
        serializer.collect_seq(all.iter().filter(|(on, _)| *on).map(|(_, name)| name))
    }
}

/// A number written as an integer when it has no fraction.
struct Number(f64);

/// Below 2^53 every integral f64 converts to i64 exactly.
const EXACT_INTEGER_LIMIT: f64 = 9_007_199_254_740_992.0;

impl Serialize for Number {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let number = self.0;
        if number.trunc() == number && number.abs() < EXACT_INTEGER_LIMIT {
            serializer.serialize_i64(number as i64)
        } else {
            serializer.serialize_f64(number)
        }
    }
}

/// A characteristic value as JSON.
struct ValueJson(Value);

impl Serialize for ValueJson {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match &self.0 {
            Value::Bool(value) => serializer.serialize_bool(*value),
            Value::Int(value) => serializer.serialize_i64(*value),
            Value::Float(value) => Number(*value).serialize(serializer),
            Value::String(value) => serializer.serialize_str(value),
        }
    }
}

#[cfg(test)]
#[path = "json_tests.rs"]
mod tests;
