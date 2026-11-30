//! What a user may ask to change: which light (by slug, from the home), and
//! a [`ChangeSpec`] in plain units, validated into a domain [`Change`].
//! Used by the CLI (to fail early, exit 2) and by the daemon (the authority).

use lights_core::control::ChangeSpec;
use lights_core::home::{Fixture, Home};
use lights_domain::{Brightness, Change, Hue, Kelvin, Saturation};

/// The light named by `slug`, or a message listing the home's slugs.
pub fn light<'a>(home: &'a Home, slug: &str) -> Result<&'a Fixture, String> {
    home.light(slug)
        .ok_or_else(|| unknown(slug, home.lights().iter().map(|light| light.id().as_str())))
}

/// `unknown light <slug>; valid: a, b, c`.
pub fn unknown<'a>(slug: &str, valid: impl Iterator<Item = &'a str>) -> String {
    let valid: Vec<&str> = valid.collect();
    format!("unknown light {slug}; valid: {}", valid.join(", "))
}

/// `spec` as a domain change, or one line on the first out-of-range value.
pub fn validate(spec: &ChangeSpec) -> Result<Change, String> {
    let change = Change {
        on: spec.on,
        brightness: within(
            spec.brightness,
            Brightness::new,
            "brightness must be 1-100%",
        )?,
        hue: within(spec.hue, Hue::new, "hue must be 0-359 degrees")?,
        saturation: within(
            spec.saturation,
            Saturation::new,
            "saturation must be 0-100%",
        )?,
        kelvin: within(spec.kelvin, Kelvin::new, "white must be 1000-10000K")?,
    };
    if change.is_empty() {
        return Err("nothing to change: give on, off, <n>%, <k>K, hue=<deg> or sat=<pct>".into());
    }
    Ok(change)
}

fn within<T: Copy + std::fmt::Display, U>(
    raw: Option<T>,
    make: impl Fn(T) -> Option<U>,
    rule: &str,
) -> Result<Option<U>, String> {
    raw.map(|value| make(value).ok_or_else(|| format!("{rule} (got {value})")))
        .transpose()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs_come_from_the_home() {
        let home = crate::example::home();
        assert_eq!(light(&home, "desk-lamp").unwrap().name(), "Desk Lamp");
        assert_eq!(
            light(&home, "attic").unwrap_err(),
            "unknown light attic; valid: reading-lamp, desk-lamp, hall-light"
        );
    }

    #[test]
    fn accepts_values_in_range() {
        let spec = ChangeSpec {
            on: Some(true),
            brightness: Some(40),
            kelvin: Some(2700),
            hue: Some(359),
            saturation: Some(0),
        };
        let change = validate(&spec).unwrap();
        assert_eq!(change.brightness.map(Brightness::percent), Some(40));
        assert_eq!(change.kelvin.map(Kelvin::get), Some(2700));
        assert_eq!(change.hue.map(Hue::degrees), Some(359));
    }

    #[test]
    fn rejects_out_of_range_and_empty() {
        let dark = ChangeSpec {
            brightness: Some(0),
            ..ChangeSpec::default()
        };
        assert_eq!(
            validate(&dark).unwrap_err(),
            "brightness must be 1-100% (got 0)"
        );
        let hue = ChangeSpec {
            hue: Some(360),
            ..ChangeSpec::default()
        };
        assert!(validate(&hue).unwrap_err().starts_with("hue"));
        assert!(validate(&ChangeSpec::default()).is_err());
    }
}
