//! Tuya bulbs over the local protocol 3.5 (TCP 6668, discovery on UDP 6667).
//!
//! Spec: `docs/research/tuya.md`. The bulb accepts a single local TCP
//! connection; this driver holds it, keeps it alive with heartbeats, and
//! finds the bulb's current IP from its UDP broadcasts (keyed by device id).
//!
//! PUBLIC CONTRACT (other crates depend on it; changes need the orchestrator):
//! [`TuyaBulb`], [`run`].
//!
//! Layers, pure ones first: `crypto` (AES-GCM, HMAC, randomness), `frame`
//! (the 6699 frame), `session` (key handshake), `message` (payload layouts),
//! `dps` (data points ⇄ `LightState`), `discovery` (broadcast decoding),
//! `health` (online rules, backoff), `delivery` (when a want is settled);
//! then the I/O: `connection` (one TCP session), `bulb` (one bulb's
//! lifecycle), `driver` (wiring).

use std::fmt;
use std::io;

use lights_domain::{DriverEnd, KelvinRange, Lan};

mod bulb;
#[cfg(test)]
mod bulb_tests;
mod connection;
mod crypto;
mod delivery;
mod discovery;
mod dps;
mod driver;
#[cfg(test)]
mod fake_bulb;
mod frame;
#[cfg(fuzzing)]
#[doc(hidden)]
pub mod fuzzing;
mod health;
mod message;
mod session;
#[cfg(test)]
mod vectors;

/// One Tuya bulb in the home.
#[derive(Clone)]
pub struct TuyaBulb {
    /// Tuya device id (`gwId`), e.g. `fictionaldevice0000001`.
    pub device_id: String,
    /// The 16-byte local key. Secret: never log it.
    pub local_key: [u8; 16],
    /// The white range it can produce.
    pub kelvin: KelvinRange,
}

/// Prints the device id only; the key stays out of logs.
impl fmt::Debug for TuyaBulb {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TuyaBulb")
            .field("device_id", &self.device_id)
            .finish_non_exhaustive()
    }
}

/// Drive every Tuya bulb on the home network `lan` (see [`Lan`]) until the
/// process ends. Returns only on an unrecoverable socket error (e.g. UDP
/// 6667 unavailable).
pub async fn run(lan: Lan, bulbs: Vec<(TuyaBulb, DriverEnd)>) -> io::Result<()> {
    driver::run(lan, bulbs).await
}
