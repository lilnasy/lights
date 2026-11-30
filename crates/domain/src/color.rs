//! Colour conversions, numerically matching Home Assistant's
//! `homeassistant.util.color`, so colours match what Home Assistant produced.
//! Python's `round` rounds halves to even; so does every rounding here.

use crate::light::{Hue, Kelvin, Saturation};

/// An sRGB colour, 0–255 per channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb {
    /// Red.
    pub r: u8,
    /// Green.
    pub g: u8,
    /// Blue.
    pub b: u8,
}

/// Colour channels plus a white channel, as RGBW bulbs take them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgbw {
    /// Red.
    pub r: u8,
    /// Green.
    pub g: u8,
    /// Blue.
    pub b: u8,
    /// White.
    pub w: u8,
}

impl Rgb {
    /// The full-brightness colour for a hue and saturation (HA `color_hs_to_RGB`).
    pub fn from_hs(hue: Hue, saturation: Saturation) -> Self {
        let h = f64::from(hue.degrees()) / 360.0;
        let s = f64::from(saturation.percent()) / 100.0;
        let [r, g, b] = hsv_to_rgb(h, s, 1.0).map(|c| channel(c * 255.0));
        Self { r, g, b }
    }

    /// Hue and saturation of this colour (HA `color_RGB_to_hs`), in whole units.
    pub fn to_hs(self) -> (Hue, Saturation) {
        hs_of([self.r, self.g, self.b].map(f64::from))
    }

    /// Split into colour and white channels (HA `color_rgb_to_rgbw`).
    pub fn to_rgbw(self) -> Rgbw {
        let w = self.r.min(self.g).min(self.b);
        let parts = [self.r - w, self.g - w, self.b - w, w].map(f64::from);
        let [r, g, b, w] = match_max_scale([self.r, self.g, self.b], parts);
        Rgbw { r, g, b, w }
    }
}

impl Rgbw {
    /// Fold the white channel back into RGB (HA `color_rgbw_to_rgb`).
    pub fn to_rgb(self) -> Rgb {
        let w = f64::from(self.w);
        let sums = [self.r, self.g, self.b].map(|c| f64::from(c) + w);
        let [r, g, b] = match_max_scale([self.r, self.g, self.b, self.w], sums);
        Rgb { r, g, b }
    }
}

/// The hue and saturation HomeKit shows for a white temperature
/// (HA `color_temperature_to_hs`, Tanner Helland's approximation).
pub fn kelvin_to_hs(kelvin: Kelvin) -> (Hue, Saturation) {
    let t = f64::from(kelvin.get()) / 100.0;
    hs_of([helland_red(t), helland_green(t), helland_blue(t)])
}

fn hs_of(rgb: [f64; 3]) -> (Hue, Saturation) {
    let (h, s) = rgb_to_hs(rgb.map(|c| c / 255.0));
    (
        Hue::from_degrees(round3(h * 360.0)),
        Saturation::from_percent(round3(s * 100.0)),
    )
}

fn round3(value: f64) -> f64 {
    (value * 1000.0).round_ties_even() / 1000.0
}

fn channel(value: f64) -> u8 {
    value.round_ties_even().clamp(0.0, 255.0) as u8
}

/// Scale `output` so its largest channel equals the largest of `input`.
fn match_max_scale<const N: usize, const M: usize>(input: [u8; N], output: [f64; M]) -> [u8; M] {
    let max_in = input.into_iter().max().map_or(0.0, f64::from);
    let max_out = output.into_iter().fold(0.0, f64::max);
    let factor = if max_out > 0.0 { max_in / max_out } else { 0.0 };
    output.map(|c| channel(c * factor))
}

/// Python's `colorsys.hsv_to_rgb`, all values 0–1.
fn hsv_to_rgb(h: f64, s: f64, v: f64) -> [f64; 3] {
    if s <= 0.0 {
        return [v, v, v];
    }
    let sector = (h * 6.0).floor();
    let f = h * 6.0 - sector;
    let (p, q, t) = (v * (1.0 - s), v * (1.0 - s * f), v * (1.0 - s * (1.0 - f)));
    match (sector as i64).rem_euclid(6) {
        0 => [v, t, p],
        1 => [q, v, p],
        2 => [p, v, t],
        3 => [p, q, v],
        4 => [t, p, v],
        _ => [v, p, q],
    }
}

/// Python's `colorsys.rgb_to_hsv` without the value, all values 0–1.
fn rgb_to_hs([r, g, b]: [f64; 3]) -> (f64, f64) {
    let max = r.max(g).max(b);
    let range = max - r.min(g).min(b);
    if range <= 0.0 {
        return (0.0, 0.0);
    }
    let [rc, gc, bc] = [r, g, b].map(|c| (max - c) / range);
    let h = if r >= max {
        bc - gc
    } else if g >= max {
        2.0 + rc - bc
    } else {
        4.0 + gc - rc
    };
    ((h / 6.0).rem_euclid(1.0), range / max)
}

fn helland_red(t: f64) -> f64 {
    if t <= 66.0 {
        255.0
    } else {
        (329.698727446 * (t - 60.0).powf(-0.1332047592)).clamp(0.0, 255.0)
    }
}

fn helland_green(t: f64) -> f64 {
    let green = if t <= 66.0 {
        99.4708025861 * t.ln() - 161.1195681661
    } else {
        288.1221695283 * (t - 60.0).powf(-0.0755148492)
    };
    green.clamp(0.0, 255.0)
}

fn helland_blue(t: f64) -> f64 {
    if t >= 66.0 {
        255.0
    } else if t <= 19.0 {
        0.0
    } else {
        (138.5177312231 * (t - 10.0).ln() - 305.0447927307).clamp(0.0, 255.0)
    }
}

#[cfg(test)]
mod tests {
    //! Parity with Home Assistant 2026.5.4: `ha_color_vectors.json` was produced
    //! by calling HA's own `homeassistant.util.color` functions.
    use super::*;
    use serde_json::Value;

    fn vectors(name: &str) -> Vec<Value> {
        let all: Value = serde_json::from_str(include_str!("ha_color_vectors.json")).unwrap();
        all[name].as_array().unwrap().clone()
    }

    fn u8s(value: &Value) -> Vec<u8> {
        value
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_u64().unwrap() as u8)
            .collect()
    }

    fn hs(value: &Value) -> (Hue, Saturation) {
        let pair = value.as_array().unwrap();
        let h = pair[0].as_f64().unwrap();
        let s = pair[1].as_f64().unwrap();
        (Hue::from_degrees(h), Saturation::from_percent(s))
    }

    #[test]
    fn hs_to_rgb_matches_ha() {
        for case in vectors("hs_to_rgb") {
            let hue = Hue::new(case[0].as_u64().unwrap() as u16).unwrap();
            let sat = Saturation::new(case[1].as_u64().unwrap() as u8).unwrap();
            let rgb = Rgb::from_hs(hue, sat);
            assert_eq!(vec![rgb.r, rgb.g, rgb.b], u8s(&case[2]), "{case}");
        }
    }

    #[test]
    fn rgb_to_hs_matches_ha() {
        for case in vectors("rgb_to_hs") {
            let [r, g, b] = u8s(&case[0])[..] else {
                panic!("{case}")
            };
            assert_eq!(Rgb { r, g, b }.to_hs(), hs(&case[1]), "{case}");
        }
    }

    #[test]
    fn kelvin_to_hs_matches_ha() {
        for case in vectors("kelvin_to_hs") {
            let kelvin = Kelvin::new(case[0].as_u64().unwrap() as u16).unwrap();
            assert_eq!(kelvin_to_hs(kelvin), hs(&case[1]), "{case}");
        }
    }

    #[test]
    fn rgbw_round_trips_match_ha() {
        for case in vectors("rgb_to_rgbw") {
            let [r, g, b] = u8s(&case[0])[..] else {
                panic!("{case}")
            };
            let rgbw = Rgb { r, g, b }.to_rgbw();
            assert_eq!(
                vec![rgbw.r, rgbw.g, rgbw.b, rgbw.w],
                u8s(&case[1]),
                "{case}"
            );
        }
        for case in vectors("rgbw_to_rgb") {
            let [r, g, b, w] = u8s(&case[0])[..] else {
                panic!("{case}")
            };
            let rgb = Rgbw { r, g, b, w }.to_rgb();
            assert_eq!(vec![rgb.r, rgb.g, rgb.b], u8s(&case[1]), "{case}");
        }
    }
}
