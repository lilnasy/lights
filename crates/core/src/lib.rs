//! The application core: which lights exist, what state they are in, and
//! how that maps to HomeKit.
//!
//! - [`home`]: the bridge and its lights, loaded and validated from `home.json`.
//! - [`hub`]: owns each light's wanted and observed state; routes changes to
//!   drivers; turns observations into HomeKit notifications.
//! - [`homekit`]: the accessory database and the [`lights_hap_server::Backend`]
//!   that maps characteristics to [`lights_domain::Change`]s and back.
//! - [`control`]: the CLI ⇄ daemon protocol types.
//!
//! Private: `database` builds the accessory database, `mapping` converts
//! characteristic values as Home Assistant did, and `record` is the hub's
//! per-light state as plain, testable data.

pub mod control;
mod database;
pub mod home;
pub mod homekit;
pub mod hub;
mod mapping;
mod record;
