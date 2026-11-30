//! Written JSON values → characteristic [`Value`]s, the way pyhap accepts
//! them (`Characteristic.to_valid_value`): numbers snap to `minStep` with
//! round-half-even, clamp to `minValue..=maxValue`, and integer formats
//! truncate; booleans accept `0`/`1` (iOS sometimes sends numbers).

use serde_json::Value as Json;

use crate::model::{Characteristic, Format, Status, Value};

/// pyhap's default string `maxLen`.
const MAX_STRING_CHARS: usize = 64;

/// The value to hand the backend, or [`Status::InvalidValue`].
pub(crate) fn coerce(characteristic: &Characteristic, json: &Json) -> Result<Value, Status> {
    match characteristic.format {
        Format::Bool => truthy(json).map(Value::Bool),
        Format::String => json
            .as_str()
            .map(|text| Value::String(text.chars().take(MAX_STRING_CHARS).collect())),
        Format::Float => number(json).map(|n| Value::Float(snap(characteristic, n))),
        Format::Uint8 | Format::Uint32 | Format::Int => {
            number(json).map(|n| Value::Int(integer(characteristic, n)))
        }
    }
    .ok_or(Status::InvalidValue)
}

fn truthy(json: &Json) -> Option<bool> {
    json.as_bool().or_else(|| json.as_f64().map(|n| n != 0.0))
}

/// Python's `isinstance(v, (int, float))`, which includes `bool`.
fn number(json: &Json) -> Option<f64> {
    json.as_f64()
        .or_else(|| json.as_bool().map(f64::from))
        .filter(|n| n.is_finite())
}

/// Step-snapped and clamped, as pyhap does for every numeric format.
fn snap(characteristic: &Characteristic, value: f64) -> f64 {
    let constraints = &characteristic.constraints;
    let stepped = match constraints.step {
        Some(step) if step > 0.0 && value != 0.0 => step * (value / step).round_ties_even(),
        _ => value,
    };
    let capped = constraints.max.map_or(stepped, |max| stepped.min(max));
    constraints.min.map_or(capped, |min| capped.max(min))
}

/// pyhap's `int(value)` after snapping, kept inside the format's range.
fn integer(characteristic: &Characteristic, value: f64) -> i64 {
    let (low, high) = match characteristic.format {
        Format::Uint8 => (0.0, f64::from(u8::MAX)),
        Format::Uint32 => (0.0, f64::from(u32::MAX)),
        _ => (i64::MIN as f64, i64::MAX as f64),
    };
    snap(characteristic, value).trunc().clamp(low, high) as i64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Constraints, Perms, Source};
    use serde_json::json;

    fn characteristic(format: Format, min: f64, max: f64, step: Option<f64>) -> Characteristic {
        Characteristic {
            iid: 1,
            kind: "8",
            format,
            perms: Perms {
                read: true,
                write: true,
                events: true,
            },
            constraints: Constraints {
                min: Some(min),
                max: Some(max),
                step,
                unit: None,
            },
            value: Source::Live,
        }
    }

    // Vectors in these tests: (input, output) of pyhap 5.0.0's
    // `Characteristic.to_valid_value`.

    #[test]
    fn integers_match_pyhap() {
        let brightness = characteristic(Format::Int, 0.0, 100.0, Some(1.0));
        let cases = [
            (json!(50), 50),
            (json!(50.4), 50),
            (json!(50.5), 50),
            (json!(51.5), 52),
            (json!(150), 100),
            (json!(-5), 0),
            (json!(true), 1),
            (json!(false), 0),
            (json!(0), 0),
            (json!(99.9), 100),
        ];
        for (input, output) in cases {
            assert_eq!(
                coerce(&brightness, &input),
                Ok(Value::Int(output)),
                "{input}"
            );
        }
    }

    #[test]
    fn floats_match_pyhap() {
        let hue = characteristic(Format::Float, 0.0, 360.0, Some(1.0));
        let cases = [
            (44.6, 45.0),
            (359.7, 360.0),
            (360.4, 360.0),
            (0.5, 0.0),
            (1.5, 2.0),
            (12.0, 12.0),
            (-3.2, 0.0),
        ];
        for (input, output) in cases {
            assert_eq!(
                coerce(&hue, &json!(input)),
                Ok(Value::Float(output)),
                "{input}"
            );
        }
    }

    #[test]
    fn unsigned_and_unstepped_match_pyhap() {
        let mireds = characteristic(Format::Uint32, 153.0, 454.0, Some(1.0));
        for (input, output) in [
            (500.0, 454),
            (100.0, 153),
            (200.5, 200),
            (201.5, 202),
            (370.0, 370),
        ] {
            assert_eq!(
                coerce(&mireds, &json!(input)),
                Ok(Value::Int(output)),
                "{input}"
            );
        }

        let unstepped = characteristic(Format::Int, 0.0, 100.0, None);
        assert_eq!(coerce(&unstepped, &json!(50.7)), Ok(Value::Int(50)));
        assert_eq!(coerce(&unstepped, &json!(-0.5)), Ok(Value::Int(0)));
    }

    #[test]
    fn booleans_match_pyhap() {
        let on = characteristic(Format::Bool, 0.0, 1.0, None);
        let cases = [
            (json!(true), true),
            (json!(false), false),
            (json!(1), true),
            (json!(0), false),
            (json!(2), true),
        ];
        for (input, output) in cases {
            assert_eq!(coerce(&on, &input), Ok(Value::Bool(output)), "{input}");
        }
    }

    #[test]
    fn refuses_values_of_the_wrong_kind() {
        let brightness = characteristic(Format::Int, 0.0, 100.0, Some(1.0));
        let on = characteristic(Format::Bool, 0.0, 1.0, None);
        let name = characteristic(Format::String, 0.0, 0.0, None);
        for (c, input) in [
            (&brightness, json!("50")),
            (&brightness, json!(null)),
            (&on, json!("true")),
            (&name, json!(5)),
        ] {
            assert_eq!(coerce(c, &input), Err(Status::InvalidValue), "{input}");
        }
        let long = "x".repeat(80);
        assert_eq!(
            coerce(&name, &json!(long)),
            Ok(Value::String("x".repeat(64)))
        );
    }
}
