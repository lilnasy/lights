//! The data points of a Tuya RGB+CCT bulb ⇄ [`LightState`]
//! (`docs/research/tuya.md` § Data points; tuya_local `rgbcw_lightbulb.yaml`).
//!
//! - 20 switch: bool.
//! - 21 work_mode: `white` | `colour` | `scene` | `music`.
//! - 22 bright_value: 10–1000, white mode; brightness percent × 10.
//! - 23 temp_value: 0–1000, linear over the bulb's white range.
//! - 24 colour_data: `hhhhssssvvvv`, H 0–360, S 0–1000, V 0–1000 (= brightness
//!   in colour mode).

use lights_domain::{Brightness, Color, Hue, Kelvin, KelvinRange, LightState, Saturation};
use serde_json::{Map, Value};

const SWITCH: &str = "20";
const MODE: &str = "21";
const BRIGHT: &str = "22";
const TEMP: &str = "23";
const COLOUR: &str = "24";
/// Top of the 0–1000 scales of DPs 22–24.
const SCALE: f64 = 1000.0;
/// Percent per scale unit; tuya_local multiplies by this (not divides) and
/// so do we, to round exactly like it.
const PERCENT_PER_UNIT: f64 = 100.0 / SCALE;

/// DP 21.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    White,
    Colour,
    /// `scene` or `music`: an effect running on the bulb.
    Effect,
}

/// DP 24, raw: H 0–360, S and V 0–1000.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Hsv {
    hue: u16,
    saturation: u16,
    value: u16,
}

/// The bulb's data points as last reported. Pushes carry only what changed,
/// so reports are merged into this before being read as a [`LightState`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Dps {
    switch: Option<bool>,
    mode: Option<Mode>,
    bright: Option<u16>,
    temp: Option<u16>,
    colour: Option<Hsv>,
}

impl Dps {
    /// Folds in a report (`dps` object of a push or query reply).
    pub(crate) fn merge(&mut self, report: &Map<String, Value>) {
        let field = |id: &str| report.get(id);
        let number = |id: &str| {
            field(id)
                .and_then(Value::as_u64)
                .and_then(|n| u16::try_from(n).ok())
        };
        self.switch = field(SWITCH).and_then(Value::as_bool).or(self.switch);
        self.mode = field(MODE)
            .and_then(Value::as_str)
            .map(Mode::parse)
            .or(self.mode);
        self.bright = number(BRIGHT).or(self.bright);
        self.temp = number(TEMP).or(self.temp);
        self.colour = field(COLOUR)
            .and_then(Value::as_str)
            .and_then(Hsv::parse)
            .or(self.colour);
    }

    /// The light's state, once the bulb has reported enough to tell. Colour
    /// mode reads DP 24; white mode and effects read DPs 22 and 23.
    pub(crate) fn state(&self, range: KelvinRange) -> Option<LightState> {
        let (brightness, color) = match self.mode {
            Some(Mode::Colour) => self.colour?.light(),
            _ => (
                brightness(self.bright?),
                Color::White(kelvin(self.temp?, range)),
            ),
        };
        Some(LightState {
            on: self.switch?,
            brightness,
            color,
        })
    }

    /// Whether the reported data points are exactly what [`command`] sends
    /// for `state`: the bulb's confirmation that it applied it. Compared raw,
    /// so mapping rounding cannot make a confirmation look like a mismatch.
    pub(crate) fn matches(&self, state: &LightState, range: KelvinRange) -> bool {
        if self.switch != Some(state.on) {
            return false;
        }
        let value = bright_value(state.brightness);
        match (state.on, state.color) {
            (false, _) => true,
            (true, Color::White(k)) => {
                self.mode == Some(Mode::White)
                    && self.bright == Some(value)
                    && self.temp == Some(temp_value(k, range))
            }
            (true, Color::Hs { hue, saturation }) => {
                self.mode == Some(Mode::Colour)
                    && self.colour == Some(Hsv::new(hue, saturation, value))
            }
        }
    }
}

/// The data points that put the bulb into `state`. Off sends only the
/// switch, so the bulb keeps its colour for the next time it is turned on.
pub(crate) fn command(state: &LightState, range: KelvinRange) -> Map<String, Value> {
    let mut dps = Map::new();
    dps.insert(SWITCH.into(), state.on.into());
    if !state.on {
        return dps;
    }
    let value = bright_value(state.brightness);
    match state.color {
        Color::White(k) => {
            dps.insert(MODE.into(), "white".into());
            dps.insert(BRIGHT.into(), value.into());
            dps.insert(TEMP.into(), temp_value(k, range).into());
        }
        Color::Hs { hue, saturation } => {
            dps.insert(MODE.into(), "colour".into());
            dps.insert(COLOUR.into(), Hsv::new(hue, saturation, value).hex().into());
        }
    }
    dps
}

impl Mode {
    fn parse(text: &str) -> Self {
        match text {
            "white" => Self::White,
            "colour" => Self::Colour,
            _ => Self::Effect,
        }
    }
}

impl Hsv {
    fn new(hue: Hue, saturation: Saturation, value: u16) -> Self {
        Self {
            hue: hue.degrees(),
            saturation: u16::from(saturation.percent()) * 10,
            value,
        }
    }

    fn parse(text: &str) -> Option<Self> {
        if text.len() != 12 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let field = |at: usize| u16::from_str_radix(text.get(at..at + 4)?, 16).ok();
        Some(Self {
            hue: field(0)?,
            saturation: field(4)?,
            value: field(8)?,
        })
    }

    fn hex(self) -> String {
        format!("{:04x}{:04x}{:04x}", self.hue, self.saturation, self.value)
    }

    fn light(self) -> (Brightness, Color) {
        let color = Color::Hs {
            hue: Hue::from_degrees(f64::from(self.hue)),
            saturation: Saturation::from_percent(PERCENT_PER_UNIT * f64::from(self.saturation)),
        };
        (brightness(self.value), color)
    }
}

/// Percent 1–100 onto 10–1000 linearly (the research note's choice).
fn bright_value(brightness: Brightness) -> u16 {
    u16::from(brightness.percent()) * 10
}

fn brightness(raw: u16) -> Brightness {
    Brightness::saturating((PERCENT_PER_UNIT * f64::from(raw)).round_ties_even() as i64)
}

/// tuya_local's `target_range` mapping, rounded like Python's `round`.
fn temp_value(kelvin: Kelvin, range: KelvinRange) -> u16 {
    let (warmest, span) = span(range);
    if span <= 0.0 {
        // A one-point (or backwards) range: nothing to divide by.
        return 0;
    }
    let scaled = (f64::from(range.clamp(kelvin).get()) - warmest) * SCALE / span;
    scaled.round_ties_even().clamp(0.0, SCALE) as u16
}

fn kelvin(raw: u16, range: KelvinRange) -> Kelvin {
    let (warmest, span) = span(range);
    let kelvin = warmest + f64::from(raw) * span / SCALE;
    Kelvin::new(kelvin.round_ties_even() as u16).map_or(range.warmest, |k| range.clamp(k))
}

fn span(range: KelvinRange) -> (f64, f64) {
    let warmest = f64::from(range.warmest.get());
    (warmest, f64::from(range.coolest.get()) - warmest)
}

#[cfg(test)]
mod tests {
    //! Mapping vectors from tuya_local (`tuya_local` in `tinytuya_vectors.json`).
    use super::*;
    use crate::vectors;
    use serde_json::json;

    const RANGE: KelvinRange = KelvinRange {
        warmest: Kelvin::new(2700).unwrap(),
        coolest: Kelvin::new(6500).unwrap(),
    };

    fn table(name: &str) -> Vec<Value> {
        vectors::get()["tuya_local"][name]
            .as_array()
            .unwrap()
            .clone()
    }

    fn u16_of(value: &Value) -> u16 {
        u16::try_from(value.as_u64().unwrap()).unwrap()
    }

    fn report(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    #[test]
    fn kelvin_maps_like_tuya_local() {
        for case in table("kelvin_to_temp_value") {
            let k = Kelvin::new(u16_of(&case[0])).unwrap();
            assert_eq!(temp_value(k, RANGE), u16_of(&case[1]), "{case}");
        }
        for case in table("temp_value_to_kelvin") {
            let expected = case[1].as_f64().unwrap().round_ties_even() as u16;
            assert_eq!(kelvin(u16_of(&case[0]), RANGE).get(), expected, "{case}");
        }
    }

    #[test]
    fn colour_data_encodes_like_tuya_local() {
        // tuya_local was driven at full brightness (255 → V 1000 = 100 %).
        for case in table("hs_to_colour_data") {
            let state = LightState {
                on: true,
                brightness: Brightness::MAX,
                color: Color::Hs {
                    hue: Hue::new(u16_of(&case[0])).unwrap(),
                    saturation: Saturation::new(u8::try_from(case[1].as_u64().unwrap()).unwrap())
                        .unwrap(),
                },
            };
            let dps = command(&state, RANGE);
            assert_eq!(dps[MODE], case[2], "{case}");
            assert_eq!(dps[COLOUR], case[3], "{case}");
        }
    }

    #[test]
    fn colour_data_decodes_like_tuya_local() {
        for case in table("colour_data_to_hs") {
            let (_, color) = Hsv::parse(case[0].as_str().unwrap()).unwrap().light();
            let expected = Color::Hs {
                hue: Hue::from_degrees(case[1].as_f64().unwrap()),
                saturation: Saturation::from_percent(case[2].as_f64().unwrap()),
            };
            assert_eq!(color, expected, "{case}");
        }
    }

    #[test]
    fn reads_white_and_colour_reports() {
        let mut dps = Dps::default();
        dps.merge(&report(json!({"20": true, "21": "white", "22": 500})));
        assert_eq!(dps.state(RANGE), None, "temperature not reported yet");
        dps.merge(&report(json!({"23": 250})));
        let white = LightState {
            on: true,
            brightness: Brightness::new(50).unwrap(),
            color: Color::White(Kelvin::new(3650).unwrap()),
        };
        assert_eq!(dps.state(RANGE), Some(white));
        dps.merge(&report(json!({"21": "colour", "24": "00f003e80064"})));
        let blue = LightState {
            on: true,
            brightness: Brightness::new(10).unwrap(),
            color: Color::Hs {
                hue: Hue::new(240).unwrap(),
                saturation: Saturation::new(100).unwrap(),
            },
        };
        assert_eq!(dps.state(RANGE), Some(blue));
        dps.merge(&report(json!({"20": false, "24": "not hex"})));
        assert_eq!(dps.state(RANGE), Some(LightState { on: false, ..blue }));
        dps.merge(&report(json!({"21": "scene"})));
        assert_eq!(dps.state(RANGE), Some(LightState { on: false, ..white }));
    }

    #[test]
    fn a_report_of_the_commanded_dps_matches() {
        let blue = LightState {
            on: true,
            brightness: Brightness::new(40).unwrap(),
            color: Color::Hs {
                hue: Hue::new(240).unwrap(),
                saturation: Saturation::new(100).unwrap(),
            },
        };
        let warm = LightState {
            color: Color::White(Kelvin::new(3000).unwrap()),
            ..blue
        };
        let mut dps = Dps::default();
        dps.merge(&command(&blue, RANGE));
        assert!(dps.matches(&blue, RANGE));
        assert!(!dps.matches(&warm, RANGE), "mode and colour differ");
        dps.merge(&report(json!({"22": 400, "23": 79})));
        assert!(!dps.matches(&warm, RANGE), "still in colour mode");
        dps.merge(&report(json!({"21": "white"})));
        assert!(dps.matches(&warm, RANGE));
        let off = LightState { on: false, ..blue };
        assert!(!dps.matches(&off, RANGE));
        dps.merge(&report(json!({"20": false})));
        assert!(dps.matches(&off, RANGE), "off ignores colour");
        assert!(!dps.matches(&blue, RANGE));
    }

    #[test]
    fn writes_whole_states() {
        let warm = LightState {
            on: true,
            brightness: Brightness::new(1).unwrap(),
            color: Color::White(Kelvin::new(2000).unwrap()),
        };
        assert_eq!(
            Value::Object(command(&warm, RANGE)),
            json!({"20": true, "21": "white", "22": 10, "23": 0})
        );
        let off = LightState { on: false, ..warm };
        assert_eq!(Value::Object(command(&off, RANGE)), json!({"20": false}));
    }

    #[test]
    fn brightness_round_trips_and_clamps() {
        for percent in 1..=100 {
            let b = Brightness::new(percent).unwrap();
            assert_eq!(brightness(bright_value(b)), b);
        }
        assert_eq!(brightness(0), Brightness::MIN);
        assert_eq!(brightness(25), Brightness::new(2).unwrap());
        assert_eq!(brightness(5000), Brightness::MAX);
    }
}
