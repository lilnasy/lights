//! Light state, with every range enforced by construction.

/// Brightness in percent, 1–100. "Off" is [`LightState::on`], never 0 %.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Brightness(u8);

impl Brightness {
    /// Dimmest setting.
    pub const MIN: Self = Self(1);
    /// Brightest setting.
    pub const MAX: Self = Self(100);

    /// `None` outside 1–100.
    pub const fn new(percent: u8) -> Option<Self> {
        if percent >= 1 && percent <= 100 {
            Some(Self(percent))
        } else {
            None
        }
    }

    /// The nearest valid brightness to `percent`.
    pub fn saturating(percent: i64) -> Self {
        Self(u8::try_from(percent.clamp(1, 100)).unwrap_or(100))
    }

    /// Percent, 1–100.
    pub const fn percent(self) -> u8 {
        self.0
    }
}

/// Colour temperature in kelvin, 1000–10000.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Kelvin(u16);

impl Kelvin {
    /// `None` outside 1000–10000.
    pub const fn new(kelvin: u16) -> Option<Self> {
        if kelvin >= 1000 && kelvin <= 10_000 {
            Some(Self(kelvin))
        } else {
            None
        }
    }

    /// Kelvin.
    pub const fn get(self) -> u16 {
        self.0
    }
}

/// The white range a particular bulb can actually produce.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KelvinRange {
    /// Lowest (warmest) temperature.
    pub warmest: Kelvin,
    /// Highest (coolest) temperature.
    pub coolest: Kelvin,
}

impl KelvinRange {
    /// `kelvin`, moved into this range. Never panics, even for a range
    /// built backwards (then `coolest` wins).
    pub fn clamp(self, kelvin: Kelvin) -> Kelvin {
        kelvin.max(self.warmest).min(self.coolest)
    }
}

/// Hue in whole degrees, 0–359.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Hue(u16);

impl Hue {
    /// `None` at 360 or above.
    pub const fn new(degrees: u16) -> Option<Self> {
        if degrees < 360 {
            Some(Self(degrees))
        } else {
            None
        }
    }

    /// Degrees, rounded half-to-even like Python, with 360 wrapping to 0.
    pub fn from_degrees(degrees: f64) -> Self {
        let whole = degrees.round_ties_even().rem_euclid(360.0);
        Self(u16::try_from(whole as i64).unwrap_or(0))
    }

    /// Degrees, 0–359.
    pub const fn degrees(self) -> u16 {
        self.0
    }
}

/// Saturation in percent, 0–100.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Saturation(u8);

impl Saturation {
    /// `None` above 100.
    pub const fn new(percent: u8) -> Option<Self> {
        if percent <= 100 {
            Some(Self(percent))
        } else {
            None
        }
    }

    /// The nearest valid saturation to `percent`, rounded half-to-even like Python.
    pub fn from_percent(percent: f64) -> Self {
        Self(u8::try_from(percent.round_ties_even().clamp(0.0, 100.0) as i64).unwrap_or(0))
    }

    /// Percent, 0–100.
    pub const fn percent(self) -> u8 {
        self.0
    }
}

/// What colour the light is: a white temperature or a hue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Color {
    /// White at a colour temperature.
    White(Kelvin),
    /// A colour.
    Hs {
        /// Hue.
        hue: Hue,
        /// Saturation.
        saturation: Saturation,
    },
}

/// Everything a light can be told to be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LightState {
    /// Lit or not.
    pub on: bool,
    /// Brightness when lit.
    pub brightness: Brightness,
    /// Colour when lit.
    pub color: Color,
}

/// A partial update, as controllers send them: often one field at a time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Change {
    /// Turn on or off.
    pub on: Option<bool>,
    /// New brightness.
    pub brightness: Option<Brightness>,
    /// New hue; keeps the current saturation when that is not given.
    pub hue: Option<Hue>,
    /// New saturation; keeps the current hue when that is not given.
    pub saturation: Option<Saturation>,
    /// New white temperature. Wins over hue and saturation.
    pub kelvin: Option<Kelvin>,
}

impl Change {
    /// True when the change would alter nothing.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

impl LightState {
    /// `self` with `change` applied, keeping white temperatures inside `range`.
    pub fn apply(self, change: &Change, range: KelvinRange) -> Self {
        Self {
            on: change.on.unwrap_or(self.on),
            brightness: change.brightness.unwrap_or(self.brightness),
            color: self.next_color(change, range),
        }
    }

    fn next_color(self, change: &Change, range: KelvinRange) -> Color {
        if let Some(kelvin) = change.kelvin {
            return Color::White(range.clamp(kelvin));
        }
        if change.hue.is_none() && change.saturation.is_none() {
            return self.color;
        }
        let (hue, saturation) = match self.color {
            Color::Hs { hue, saturation } => (hue, saturation),
            Color::White(_) => (Hue(0), Saturation(0)),
        };
        Color::Hs {
            hue: change.hue.unwrap_or(hue),
            saturation: change.saturation.unwrap_or(saturation),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RANGE: KelvinRange = KelvinRange {
        warmest: Kelvin(2200),
        coolest: Kelvin(6500),
    };
    const WARM: LightState = LightState {
        on: true,
        brightness: Brightness(40),
        color: Color::White(Kelvin(2700)),
    };

    #[test]
    fn ranges_are_enforced() {
        assert!(Brightness::new(0).is_none());
        assert_eq!(Brightness::saturating(250), Brightness::MAX);
        assert!(Kelvin::new(999).is_none());
        assert!(Hue::new(360).is_none());
        assert_eq!(Hue::from_degrees(359.6).degrees(), 0);
        assert_eq!(Saturation::from_percent(-3.0).percent(), 0);
    }

    #[test]
    fn hue_alone_keeps_saturation() {
        let red = Color::Hs {
            hue: Hue(0),
            saturation: Saturation(80),
        };
        let lit = LightState { color: red, ..WARM };
        let next = lit.apply(
            &Change {
                hue: Some(Hue(120)),
                ..Change::default()
            },
            RANGE,
        );
        assert_eq!(
            next.color,
            Color::Hs {
                hue: Hue(120),
                saturation: Saturation(80)
            }
        );
    }

    #[test]
    fn kelvin_wins_and_is_clamped() {
        let change = Change {
            hue: Some(Hue(10)),
            kelvin: Some(Kelvin(9000)),
            ..Change::default()
        };
        assert_eq!(WARM.apply(&change, RANGE).color, Color::White(Kelvin(6500)));
    }

    #[test]
    fn empty_change_is_identity() {
        assert!(Change::default().is_empty());
        assert_eq!(WARM.apply(&Change::default(), RANGE), WARM);
    }
}
