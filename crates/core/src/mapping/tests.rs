//! Vectors produced by running Home Assistant 2026.5.4 / pyhap 5.0.0 code:
//! `color_temperature_to_hs` and
//! `color_temperature_kelvin_to_mired` rounded as `async_update_state`
//! does, and `Characteristic.to_valid_value` on HA's Lightbulb
//! characteristics (ColorTemperature overridden to 153–454 as served),
//! followed by `color_temperature_mired_to_kelvin`.
use super::*;

const WIZ: KelvinRange = KelvinRange {
    warmest: kelvin(2200),
    coolest: kelvin(6500),
};

const fn kelvin(k: u16) -> Kelvin {
    match Kelvin::new(k) {
        Some(kelvin) => kelvin,
        None => panic!("bad kelvin"),
    }
}

fn white(k: u16) -> LightState {
    LightState {
        on: true,
        brightness: Brightness::new(40).unwrap(),
        color: Color::White(kelvin(k)),
    }
}

#[test]
fn white_reads_match_ha() {
    // [kelvin, hue, saturation, mireds]
    let vectors: [(u16, f64, f64, i64); 9] = [
        (2200, 30.0, 85.0, 454),
        (2202, 30.0, 85.0, 454),
        (2700, 28.0, 66.0, 370),
        (2702, 28.0, 66.0, 370),
        (3000, 28.0, 57.0, 333),
        (4000, 27.0, 35.0, 250),
        (5000, 27.0, 19.0, 200),
        (6451, 44.0, 2.0, 155),
        (6500, 49.0, 2.0, 153),
    ];
    for (k, hue, saturation, ct) in vectors {
        let state = white(k);
        assert_eq!(
            value(LightChar::Hue, &state),
            Some(Value::Float(hue)),
            "{k}"
        );
        assert_eq!(
            value(LightChar::Saturation, &state),
            Some(Value::Float(saturation)),
            "{k}"
        );
        assert_eq!(
            value(LightChar::ColorTemperature, &state),
            Some(Value::Int(ct)),
            "{k}"
        );
    }
}

#[test]
fn colour_reads_leave_temperature_and_off_keeps_brightness() {
    let state = LightState {
        on: false,
        brightness: Brightness::new(37).unwrap(),
        color: Color::Hs {
            hue: Hue::new(240).unwrap(),
            saturation: Saturation::new(80).unwrap(),
        },
    };
    assert_eq!(value(LightChar::On, &state), Some(Value::Bool(false)));
    assert_eq!(value(LightChar::Brightness, &state), Some(Value::Int(37)));
    assert_eq!(value(LightChar::Hue, &state), Some(Value::Float(240.0)));
    assert_eq!(
        value(LightChar::Saturation, &state),
        Some(Value::Float(80.0))
    );
    assert_eq!(value(LightChar::ColorTemperature, &state), None);
}

fn parsed(char: LightChar, value: f64) -> Write {
    parse(char, &Value::Float(value), WIZ).unwrap()
}

#[test]
fn numeric_writes_round_and_clamp_like_pyhap() {
    let bright = |p| Write::Brightness(Brightness::new(p).unwrap());
    for (input, expected) in [
        (0.0, Write::Power(false)),
        (1.0, bright(1)),
        (49.5, bright(50)),
        (50.5, bright(50)),
        (100.4, bright(100)),
        (101.0, bright(100)),
        (-5.0, Write::Power(false)),
    ] {
        assert_eq!(parsed(LightChar::Brightness, input), expected, "{input}");
    }
    // pyhap keeps 360; a whole-degree Hue wraps it to 0.
    for (input, degrees) in [
        (0.0, 0),
        (120.4, 120),
        (120.5, 120),
        (359.4, 359),
        (359.6, 0),
        (360.0, 0),
        (361.0, 0),
        (-1.0, 0),
    ] {
        let expected = Write::Hue(Hue::new(degrees).unwrap());
        assert_eq!(parsed(LightChar::Hue, input), expected, "{input}");
    }
    for (input, percent) in [(0.0, 0), (49.5, 50), (50.5, 50), (100.6, 100), (-1.0, 0)] {
        let expected = Write::Saturation(Saturation::new(percent).unwrap());
        assert_eq!(parsed(LightChar::Saturation, input), expected, "{input}");
    }
}

#[test]
fn mireds_become_kelvin_like_ha_then_clamp_to_the_bulb() {
    // [written, HA kelvin]; 6535 K is then clamped to the WiZ range.
    for (input, kelvin_ha) in [
        (153.0, 6535),
        (152.0, 6535),
        (200.0, 5000),
        (370.0, 2702),
        (370.6, 2695),
        (454.0, 2202),
        (455.0, 2202),
        (500.0, 2202),
    ] {
        let expected = Write::Kelvin(kelvin(u16::min(kelvin_ha, 6500)));
        assert_eq!(
            parsed(LightChar::ColorTemperature, input),
            expected,
            "{input}"
        );
    }
}

#[test]
fn booleans_and_bad_types() {
    let on = |v: Value| parse(LightChar::On, &v, WIZ);
    assert_eq!(on(Value::Bool(true)), Ok(Write::Power(true)));
    assert_eq!(on(Value::Int(0)), Ok(Write::Power(false)));
    assert_eq!(on(Value::Int(1)), Ok(Write::Power(true)));
    assert_eq!(on(Value::String("1".into())), Err(Status::InvalidValue));
    for char in [
        LightChar::Brightness,
        LightChar::Hue,
        LightChar::ColorTemperature,
    ] {
        let text = Value::String("50".into());
        assert_eq!(parse(char, &text, WIZ), Err(Status::InvalidValue));
        assert_eq!(
            parse(char, &Value::Bool(true), WIZ),
            Err(Status::InvalidValue)
        );
        let nan = Value::Float(f64::NAN);
        assert_eq!(parse(char, &nan, WIZ), Err(Status::InvalidValue));
    }
    assert_eq!(
        parse(LightChar::Brightness, &Value::Int(60), WIZ),
        Ok(Write::Brightness(Brightness::new(60).unwrap()))
    );
}

#[test]
fn off_wins_and_drops_the_rest() {
    let hue = Write::Hue(Hue::new(10).unwrap());
    let off = Change {
        on: Some(false),
        ..Change::default()
    };
    assert_eq!(change(&[Write::Power(true), Write::Power(false), hue]), off);
    assert_eq!(change(&[hue, Write::Power(false)]), off);
}

#[test]
fn any_other_write_turns_the_light_on() {
    let bright = Brightness::new(30).unwrap();
    assert_eq!(
        change(&[Write::Brightness(bright)]),
        Change {
            on: Some(true),
            brightness: Some(bright),
            ..Change::default()
        }
    );
    assert_eq!(change(&[]), Change::default());
    let both = change(&[
        Write::Hue(Hue::new(120).unwrap()),
        Write::Saturation(Saturation::new(90).unwrap()),
    ]);
    assert_eq!(both.hue, Hue::new(120));
    assert_eq!(both.saturation, Saturation::new(90));
    assert_eq!(both.on, Some(true));
}

#[test]
fn lone_hue_keeps_the_shown_saturation() {
    let lone = Change {
        hue: Hue::new(200),
        ..Change::default()
    };
    let completed = complete_hs(lone, Some(&white(2700)));
    assert_eq!(completed.hue, Hue::new(200));
    assert_eq!(completed.saturation, Saturation::new(66));
    assert_eq!(complete_hs(lone, None), lone);
    let both = Change {
        saturation: Saturation::new(5),
        ..lone
    };
    assert_eq!(complete_hs(both, Some(&white(2700))), both);
}

#[test]
fn served_bounds() {
    assert_eq!(
        LightChar::ColorTemperature.bounds(WIZ),
        Some((153.0, 454.0))
    );
    let tuya = KelvinRange {
        warmest: kelvin(2700),
        ..WIZ
    };
    assert_eq!(
        LightChar::ColorTemperature.bounds(tuya),
        Some((153.0, 370.0))
    );
    assert_eq!(LightChar::On.bounds(WIZ), None);
}
