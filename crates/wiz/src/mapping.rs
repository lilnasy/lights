//! Domain ⇄ pilot, following Home Assistant's WiZ integration exactly
//! (`docs/research/wiz.md`, "Mapping to the domain"). Colour maths is the
//! domain's HA-parity code; this module only decides which pieces apply.

use lights_domain::color::{Rgb, Rgbw};
use lights_domain::{Brightness, Color, Hue, Kelvin, KelvinRange, LightState, Saturation};

use crate::inbound::PilotFields;
use crate::outbound::{Dimming, Setting};

/// The `setPilot` that takes a bulb from `reported` (its last known state) to
/// `wanted`, keeping white inside `range`.
///
/// Like Home Assistant, colour is sent only when it changes: a brightness
/// change is `{"dimming":n,"state":true}` and On is `{"state":true}`, so a
/// running WiZ scene or rhythm survives both.
pub(crate) fn setting(
    wanted: LightState,
    reported: Option<LightState>,
    range: KelvinRange,
) -> Setting {
    if !wanted.on {
        return Setting::Off;
    }
    let dimming = Dimming::from(wanted.brightness);
    let color = within(wanted.color, range);
    match reported {
        Some(before) if before.color == color => {
            if !before.on && Dimming::from(before.brightness) == dimming {
                Setting::On
            } else {
                Setting::Dim { dimming }
            }
        }
        _ => match color {
            Color::White(temp) => Setting::White { dimming, temp },
            Color::Hs { hue, saturation } => Setting::Colour {
                dimming,
                rgbw: Rgb::from_hs(hue, saturation).to_rgbw(),
            },
        },
    }
}

/// `color` with white moved into `range`. `max`/`min` rather than `clamp`: a
/// misconfigured range must not panic.
fn within(color: Color, range: KelvinRange) -> Color {
    match color {
        Color::White(kelvin) => Color::White(kelvin.max(range.warmest).min(range.coolest)),
        hs @ Color::Hs { .. } => hs,
    }
}

/// What one pilot says about the light, before gaps are filled in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Report {
    on: Option<bool>,
    brightness: Option<Brightness>,
    color: Option<Color>,
    /// A scene or rhythm is running; its colours are not the light's colour.
    scene: bool,
}

impl Report {
    /// Read a pilot the way HA's WiZ light entity does.
    pub fn from_pilot(pilot: &PilotFields) -> Self {
        Self {
            on: pilot.state,
            brightness: pilot.dimming.map(brightness),
            color: color(pilot),
            scene: pilot.schedule.is_some() || pilot.scene_id.is_some_and(|id| id != 0.0),
        }
    }

    /// The full state: what the pilot said, gaps filled from `previous`. While
    /// a scene runs the last known colour is kept, as HomeKit did under HA.
    pub fn state(self, previous: Option<LightState>) -> LightState {
        let before = previous.map(|state| state.color);
        let color = if self.scene {
            before.or(self.color)
        } else {
            self.color.or(before)
        };
        LightState {
            on: self.on.or(previous.map(|state| state.on)).unwrap_or(false),
            brightness: self
                .brightness
                .or(previous.map(|state| state.brightness))
                .unwrap_or(Brightness::MAX),
            color: color.unwrap_or_else(neutral),
        }
    }
}

/// HA reads `dimming` as `round(d/100*255)` and HomeKit shows `round(b/255*100)`,
/// which is the identity on 0–100; 0 shows as 1 % (HomeKit's rule when on).
fn brightness(dimming: f64) -> Brightness {
    Brightness::saturating(dimming.round() as i64)
}

/// HA prefers a non-zero `temp` over the colour channels.
fn color(pilot: &PilotFields) -> Option<Color> {
    if let Some(temp) = pilot.temp.filter(|temp| temp.trunc() != 0.0) {
        let kelvin = Kelvin::new(temp.clamp(1000.0, 10_000.0) as u16)?;
        return Some(Color::White(kelvin));
    }
    let [r, g, b, w] = [pilot.r?, pilot.g?, pilot.b?, pilot.w?].map(channel);
    let (hue, saturation) = Rgbw { r, g, b, w }.to_rgb().to_hs();
    Some(Color::Hs { hue, saturation })
}

/// pywizlight reads channels with `int()`, which truncates.
fn channel(value: f64) -> u8 {
    value.clamp(0.0, 255.0) as u8
}

/// The colour reported when a bulb never said one: white, as hue/saturation.
fn neutral() -> Color {
    Color::Hs {
        hue: Hue::from_degrees(0.0),
        saturation: Saturation::from_percent(0.0),
    }
}

#[cfg(test)]
mod tests {
    //! Parity with HA 2026.5.4 + pywizlight 0.6.3: `pywizlight_vectors.json`
    //! was produced by running HA's and pywizlight's own code (see its
    //! `_provenance`); no bulbs were involved.
    use super::*;
    use serde_json::Value;

    const RANGE: KelvinRange = KelvinRange {
        warmest: kelvin(2200),
        coolest: kelvin(6500),
    };

    const fn kelvin(value: u16) -> Kelvin {
        match Kelvin::new(value) {
            Some(kelvin) => kelvin,
            None => panic!(),
        }
    }

    fn vectors(name: &str) -> Vec<Value> {
        let all: Value = serde_json::from_str(include_str!("pywizlight_vectors.json")).unwrap();
        all[name].as_array().unwrap().clone()
    }

    fn vectors_value(name: &str) -> String {
        let all: Value = serde_json::from_str(include_str!("pywizlight_vectors.json")).unwrap();
        all[name].as_str().unwrap().to_owned()
    }

    fn hs(value: &Value) -> Color {
        Color::Hs {
            hue: Hue::new(value[0].as_u64().unwrap() as u16).unwrap(),
            saturation: Saturation::new(value[1].as_u64().unwrap() as u8).unwrap(),
        }
    }

    fn wanted(case: &Value) -> LightState {
        let color = match case[2].as_u64() {
            Some(k) => Color::White(kelvin(k as u16)),
            None => hs(&case[3]),
        };
        LightState {
            on: case[0].as_bool().unwrap(),
            brightness: Brightness::new(case[1].as_u64().unwrap() as u8).unwrap(),
            color,
        }
    }

    fn text(setting: Setting) -> String {
        String::from_utf8(setting.request()).unwrap()
    }

    fn warm(on: bool, percent: u8) -> LightState {
        LightState {
            on,
            brightness: Brightness::new(percent).unwrap(),
            color: Color::White(kelvin(2700)),
        }
    }

    #[test]
    fn set_pilot_matches_pywizlight_bytes() {
        let elsewhere = LightState {
            color: hs(&serde_json::json!([77, 33])),
            ..warm(true, 50)
        };
        for case in vectors("set_pilot") {
            let unknown = text(setting(wanted(&case), None, RANGE));
            let recoloured = text(setting(wanted(&case), Some(elsewhere), RANGE));
            assert_eq!(unknown, recoloured, "{case}");
            let sent = setting(wanted(&case), None, RANGE).request();
            assert_eq!(
                String::from_utf8(sent).unwrap(),
                case[4].as_str().unwrap(),
                "{case}"
            );
        }
    }

    #[test]
    fn white_is_clamped_to_the_bulb() {
        let state = LightState {
            on: true,
            brightness: Brightness::MAX,
            color: Color::White(kelvin(9000)),
        };
        let Setting::White { temp, .. } = setting(state, None, RANGE) else {
            panic!()
        };
        assert_eq!(temp, kelvin(6500));
    }

    #[test]
    fn brightness_alone_keeps_the_colour_untouched() {
        for case in vectors("dim") {
            let percent = case[0].as_u64().unwrap() as u8;
            let expected = case[1].as_str().unwrap();
            let from_lit = setting(warm(true, percent), Some(warm(true, 100)), RANGE);
            assert_eq!(text(from_lit), expected, "{case}");
            let from_dark = setting(warm(true, percent), Some(warm(false, 100)), RANGE);
            assert!(percent >= 100 || text(from_dark) == expected, "{case}");
        }
    }

    #[test]
    fn power_alone_is_a_bare_on() {
        let on = vectors_value("on");
        assert_eq!(
            text(setting(warm(true, 40), Some(warm(false, 40)), RANGE)),
            on
        );
        // 5 % and 10 % are the same dimming on the bulb.
        assert_eq!(
            text(setting(warm(true, 5), Some(warm(false, 10)), RANGE)),
            on
        );
        assert_eq!(
            setting(warm(false, 40), Some(warm(true, 40)), RANGE),
            Setting::Off
        );
    }

    #[test]
    fn an_out_of_range_white_is_not_a_colour_change() {
        let cold = LightState {
            color: Color::White(kelvin(9000)),
            ..warm(true, 60)
        };
        let at_limit = LightState {
            color: Color::White(kelvin(6500)),
            ..warm(true, 30)
        };
        let dimming = Dimming::from(Brightness::new(60).unwrap());
        assert_eq!(
            setting(cold, Some(at_limit), RANGE),
            Setting::Dim { dimming }
        );
    }

    #[test]
    fn get_pilot_matches_ha_and_homekit() {
        for case in vectors("get_pilot") {
            let pilot: PilotFields = serde_json::from_value(case[0].clone()).unwrap();
            let report = Report::from_pilot(&pilot);
            let state = report.state(None);
            assert_eq!(state.on, case[1].as_bool().unwrap(), "{case}");
            let percent = case[2].as_u64().unwrap() as u8;
            assert_eq!(
                state.brightness,
                Brightness::new(percent).unwrap(),
                "{case}"
            );
            assert_eq!(report.scene, case[5].as_bool().unwrap(), "{case}");
            let expected = match (case[3].as_u64(), case[4].is_null()) {
                (Some(k), _) => Some(Color::White(kelvin(k as u16))),
                (None, false) => Some(hs(&case[4])),
                (None, true) => None,
            };
            assert_eq!(report.color, expected, "{case}");
        }
    }

    #[test]
    fn scenes_keep_the_last_colour() {
        let red = LightState {
            on: true,
            brightness: Brightness::new(50).unwrap(),
            color: hs(&serde_json::json!([0, 100])),
        };
        let scene = PilotFields {
            state: Some(true),
            dimming: Some(60.0),
            scene_id: Some(4.0),
            r: Some(0.0),
            g: Some(0.0),
            b: Some(255.0),
            w: Some(0.0),
            ..PilotFields::default()
        };
        let state = Report::from_pilot(&scene).state(Some(red));
        assert_eq!(state.color, red.color);
        assert_eq!(state.brightness, Brightness::new(60).unwrap());
        // With nothing known before, the scene's own colour is better than nothing.
        assert_eq!(
            Report::from_pilot(&scene).state(None).color,
            hs(&serde_json::json!([240, 100]))
        );
    }

    #[test]
    fn gaps_are_filled_from_before() {
        let before = LightState {
            on: true,
            brightness: Brightness::new(30).unwrap(),
            color: Color::White(kelvin(4000)),
        };
        let empty = Report::from_pilot(&PilotFields::default());
        assert_eq!(empty.state(Some(before)), before);
        let unknown = empty.state(None);
        assert!(!unknown.on);
        assert_eq!(unknown.brightness, Brightness::MAX);
        assert_eq!(unknown.color, neutral());
    }
}
