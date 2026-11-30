//! Lightbulb characteristic values ⇄ domain values, as Home Assistant's
//! HomeKit `Light` accessory (`components/homekit/type_lights.py`) and pyhap's
//! value validation (`pyhap/characteristic.py`) did it, so Apple Home sees
//! the same numbers after the move.

use lights_domain::color::kelvin_to_hs;
use lights_domain::{Brightness, Change, Color, Hue, Kelvin, KelvinRange, LightState, Saturation};
use lights_hap_server::model::{Iid, Status, Value};

use crate::home::Lightbulb;

/// One characteristic of a Lightbulb service.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum LightChar {
    /// 25 On.
    On,
    /// 08 Brightness, percent; 0 means off.
    Brightness,
    /// 13 Hue, degrees.
    Hue,
    /// 2F Saturation, percent.
    Saturation,
    /// CE ColorTemperature, mireds.
    ColorTemperature,
}

impl LightChar {
    /// Every characteristic, in serving and notification order: colour before
    /// temperature, or iOS draws it wrong (type_lights.py:281-282).
    pub const ALL: [Self; 5] = [
        Self::On,
        Self::Brightness,
        Self::Hue,
        Self::Saturation,
        Self::ColorTemperature,
    ];

    /// This characteristic's instance id in `bulb`.
    pub fn iid(self, bulb: Lightbulb) -> Iid {
        match self {
            Self::On => bulb.on(),
            Self::Brightness => bulb.brightness(),
            Self::Hue => bulb.hue(),
            Self::Saturation => bulb.saturation(),
            Self::ColorTemperature => bulb.color_temperature(),
        }
    }

    /// Which characteristic of `bulb` has instance id `iid`.
    pub fn of(bulb: Lightbulb, iid: Iid) -> Option<Self> {
        Self::ALL.into_iter().find(|char| char.iid(bulb) == iid)
    }

    /// The served `minValue`/`maxValue`, for a bulb whose white range is
    /// `range`; `None` for On, which is not numeric.
    pub fn bounds(self, range: KelvinRange) -> Option<(f64, f64)> {
        match self {
            Self::On => None,
            Self::Brightness | Self::Saturation => Some((0.0, 100.0)),
            Self::Hue => Some((0.0, 360.0)),
            Self::ColorTemperature => {
                let (coolest, warmest) = (mireds(range.coolest), mireds(range.warmest));
                Some((f64::from(coolest), f64::from(warmest)))
            }
        }
    }
}

/// A colour temperature in mireds, rounded down as HA's
/// `color_temperature_kelvin_to_mired` does.
pub fn mireds(kelvin: Kelvin) -> u32 {
    1_000_000 / u32::from(kelvin.get())
}

/// What HomeKit reads for `char` while the light is in `state`, or `None`
/// where HA left the previous value standing: ColorTemperature in colour
/// mode (type_lights.py:306-315).
///
/// Brightness is the light's brightness even when it is off, never 0: HA
/// only ever updated it from a lit light (type_lights.py:259-277). In white
/// mode Hue/Saturation are the white's hue (type_lights.py:284-285).
pub fn value(char: LightChar, state: &LightState) -> Option<Value> {
    let (hue, saturation) = shown_hs(state.color);
    match char {
        LightChar::On => Some(Value::Bool(state.on)),
        LightChar::Brightness => Some(Value::Int(i64::from(state.brightness.percent()))),
        LightChar::Hue => Some(Value::Float(f64::from(hue.degrees()))),
        LightChar::Saturation => Some(Value::Float(f64::from(saturation.percent()))),
        LightChar::ColorTemperature => match state.color {
            Color::White(kelvin) => Some(Value::Int(i64::from(mireds(kelvin)))),
            Color::Hs { .. } => None,
        },
    }
}

/// The hue and saturation HomeKit shows for a colour.
fn shown_hs(color: Color) -> (Hue, Saturation) {
    match color {
        Color::White(kelvin) => kelvin_to_hs(kelvin),
        Color::Hs { hue, saturation } => (hue, saturation),
    }
}

/// One validated characteristic write, in domain terms.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Write {
    /// On, or Brightness 0 (off).
    Power(bool),
    /// A non-zero Brightness.
    Brightness(Brightness),
    /// Hue.
    Hue(Hue),
    /// Saturation.
    Saturation(Saturation),
    /// ColorTemperature, converted to a white inside the bulb's range.
    Kelvin(Kelvin),
}

/// Validate `value` written to `char` of a bulb whose white range is `range`.
///
/// Like pyhap's `to_valid_value` (characteristic.py:271-287): numbers are
/// rounded half-to-even to the step of 1, then clamped to the served bounds;
/// anything else is [`Status::InvalidValue`]. Brightness 0 is off
/// (type_lights.py:186-191); mireds become `floor(1e6 / mireds)` kelvin
/// (HA `color_temperature_mired_to_kelvin`).
pub fn parse(char: LightChar, value: &Value, range: KelvinRange) -> Result<Write, Status> {
    match char.bounds(range) {
        None => boolean(value).map(Write::Power),
        Some(bounds) => number(value, bounds).map(|number| numeric(char, number, range)),
    }
}

/// The write for a valid, rounded and clamped number.
fn numeric(char: LightChar, number: f64, range: KelvinRange) -> Write {
    match char {
        LightChar::On => Write::Power(number != 0.0),
        LightChar::Brightness => {
            Brightness::new(number as u8).map_or(Write::Power(false), Write::Brightness)
        }
        LightChar::Hue => Write::Hue(Hue::from_degrees(number)),
        LightChar::Saturation => Write::Saturation(Saturation::from_percent(number)),
        LightChar::ColorTemperature => Write::Kelvin(kelvin_from_mireds(number as u32, range)),
    }
}

/// HAP sends booleans as `true`/`false` or `1`/`0`.
fn boolean(value: &Value) -> Result<bool, Status> {
    match value {
        Value::Bool(on) => Ok(*on),
        Value::Int(number) => Ok(*number != 0),
        Value::Float(_) | Value::String(_) => Err(Status::InvalidValue),
    }
}

/// A finite number, rounded to the step of 1 and clamped to `bounds`.
fn number(value: &Value, (min, max): (f64, f64)) -> Result<f64, Status> {
    let number = match value {
        Value::Int(number) => *number as f64,
        Value::Float(number) if number.is_finite() => *number,
        Value::Float(_) | Value::Bool(_) | Value::String(_) => return Err(Status::InvalidValue),
    };
    Ok(number.round_ties_even().clamp(min, max))
}

fn kelvin_from_mireds(mireds: u32, range: KelvinRange) -> Kelvin {
    let kelvin = (1_000_000 / mireds.max(1)).clamp(
        u32::from(range.warmest.get()),
        u32::from(range.coolest.get()),
    );
    u16::try_from(kelvin)
        .ok()
        .and_then(Kelvin::new)
        .unwrap_or(range.warmest)
}

/// One request's writes to one light, as the single change HA's coalesced
/// `_async_send_events` made of them (type_lights.py:169-245): off (On false
/// or Brightness 0) wins and drops everything else; any other write turns
/// the light on, since HA answered it with `light.turn_on`.
pub fn change(writes: &[Write]) -> Change {
    if writes.contains(&Write::Power(false)) {
        return Change {
            on: Some(false),
            ..Change::default()
        };
    }
    let change = writes.iter().fold(Change::default(), with);
    if change.is_empty() {
        return change;
    }
    Change {
        on: Some(true),
        ..change
    }
}

fn with(change: Change, write: &Write) -> Change {
    match *write {
        Write::Power(on) => Change {
            on: Some(on),
            ..change
        },
        Write::Brightness(brightness) => Change {
            brightness: Some(brightness),
            ..change
        },
        Write::Hue(hue) => Change {
            hue: Some(hue),
            ..change
        },
        Write::Saturation(saturation) => Change {
            saturation: Some(saturation),
            ..change
        },
        Write::Kelvin(kelvin) => Change {
            kelvin: Some(kelvin),
            ..change
        },
    }
}

/// A hue written without saturation (or the reverse) keeps the other at
/// what HomeKit currently shows for `current`, as HA filled it from its own
/// characteristic (type_lights.py:227-230). In white mode that is the
/// white's hue/saturation, not the domain's default of 0.
pub fn complete_hs(change: Change, current: Option<&LightState>) -> Change {
    let Some(state) = current else {
        return change;
    };
    if change.kelvin.is_some() || change.hue.is_some() == change.saturation.is_some() {
        return change;
    }
    let (hue, saturation) = shown_hs(state.color);
    Change {
        hue: change.hue.or(Some(hue)),
        saturation: change.saturation.or(Some(saturation)),
        ..change
    }
}

#[cfg(test)]
mod tests;
