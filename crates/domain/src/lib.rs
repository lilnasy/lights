//! The light domain, independent of any bulb protocol and of HomeKit.
//!
//! - [`light`]: what state a light can be in, and how a [`Change`] applies to it.
//! - [`color`]: hue/saturation ⇄ RGB and colour temperature → hue/saturation,
//!   matching Home Assistant's conversions numerically.
//! - [`link`]: the channel pair between the hub and a bulb driver.
//! - [`Lan`]: the home network, the only one traffic is accepted from.
//! - [`Mac`]: a bulb's hardware address, the only stable way to find it on the LAN.

pub mod color;
mod lan;
pub mod light;
pub mod link;
mod mac;

pub use lan::Lan;
pub use light::{Brightness, Change, Color, Hue, Kelvin, KelvinRange, LightState, Saturation};
pub use link::{DriverEnd, HubEnd, Observation, WANT_TTL, Wanted, link};
pub use mac::Mac;
