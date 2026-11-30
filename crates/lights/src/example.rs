//! The fictional example home (`deploy/home.example.json`), for tests: no
//! test names a real home's lights, devices or addresses.

use std::sync::Arc;

use lights_core::home::Home;

/// The example `home.json`.
pub const JSON: &str = include_str!("../../../deploy/home.example.json");

/// The example home: `reading-lamp` and `desk-lamp` (WiZ), `hall-light` (Tuya).
pub fn home() -> Arc<Home> {
    Arc::new(Home::from_json(JSON).unwrap())
}

/// The example Tuya light's device id.
pub const TUYA_DEVICE: &str = "example0tuya0device01";
