//! The accessory database as plain data: what `/accessories` serves.
//!
//! Built once by the application (`lights-core::homekit`). Fixed values
//! (names, firmware) live here; live values come from the [`crate::Backend`].

/// Accessory instance id.
pub type Aid = u64;
/// Service or characteristic instance id, unique within an accessory.
pub type Iid = u64;

/// One characteristic on one accessory.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CharId {
    /// Accessory.
    pub aid: Aid,
    /// Characteristic.
    pub iid: Iid,
}

/// A HomeKit accessory.
#[derive(Clone, Debug, PartialEq)]
pub struct Accessory {
    /// Its id. The bridge is 1.
    pub aid: Aid,
    /// Its services, in serving order.
    pub services: Vec<Service>,
}

/// A HomeKit service.
#[derive(Clone, Debug, PartialEq)]
pub struct Service {
    /// Its id.
    pub iid: Iid,
    /// Apple short type, uppercase hex without leading zeros: `3E`, `43`, `A2`.
    pub kind: &'static str,
    /// Its characteristics, in serving order.
    pub characteristics: Vec<Characteristic>,
}

/// A HomeKit characteristic.
#[derive(Clone, Debug, PartialEq)]
pub struct Characteristic {
    /// Its id.
    pub iid: Iid,
    /// Apple short type: `25` On, `8` Brightness, `13` Hue, `2F` Saturation, `CE` ColorTemperature...
    pub kind: &'static str,
    /// Value format.
    pub format: Format,
    /// Permissions.
    pub perms: Perms,
    /// Numeric constraints and unit (serialised only when set).
    pub constraints: Constraints,
    /// Where its value comes from.
    pub value: Source,
}

/// HAP value formats used by this bridge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// `bool`
    Bool,
    /// `uint8`
    Uint8,
    /// `uint32`
    Uint32,
    /// `int`
    Int,
    /// `float`
    Float,
    /// `string`
    String,
}

/// Characteristic permissions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Perms {
    /// `pr`: readable.
    pub read: bool,
    /// `pw`: writable.
    pub write: bool,
    /// `ev`: supports event notifications.
    pub events: bool,
}

/// Numeric constraints, as served (`minValue`, `maxValue`, `minStep`, `unit`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Constraints {
    /// `minValue`.
    pub min: Option<f64>,
    /// `maxValue`.
    pub max: Option<f64>,
    /// `minStep`.
    pub step: Option<f64>,
    /// `unit`: `percentage`, `arcdegrees`...
    pub unit: Option<&'static str>,
}

/// Where a characteristic's value comes from.
#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    /// A constant (accessory information).
    Fixed(Value),
    /// Ask the [`crate::Backend`] on every read.
    Live,
    /// Write-only, never read (Identify).
    None,
}

/// A characteristic value.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    /// Boolean.
    Bool(bool),
    /// Any integer format.
    Int(i64),
    /// Float.
    Float(f64),
    /// String.
    String(String),
}

/// HAP status codes returned per characteristic. The discriminant is the wire code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum Status {
    /// -70401
    InsufficientPrivileges = -70401,
    /// -70402: the bulb is unreachable. Home shows "No Response".
    Unreachable = -70402,
    /// -70403
    Busy = -70403,
    /// -70404
    ReadOnly = -70404,
    /// -70405
    WriteOnly = -70405,
    /// -70406
    NotificationUnsupported = -70406,
    /// -70407
    OutOfResources = -70407,
    /// -70408
    Timeout = -70408,
    /// -70409
    NoSuchResource = -70409,
    /// -70410
    InvalidValue = -70410,
    /// -70411
    InsufficientAuthorization = -70411,
}

impl Status {
    /// The wire code.
    pub const fn code(self) -> i32 {
        self as i32
    }
}
