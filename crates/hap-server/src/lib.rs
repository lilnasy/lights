//! A minimal HomeKit Accessory Protocol (IP) bridge server.
//!
//! Spec: `docs/research/hap.md`. Accepts controller connections, speaks
//! HAP's HTTP/1.1 dialect, delegates pairing to `lights-hap-pairing`,
//! encrypts verified sessions, serves `/accessories` and `/characteristics`
//! (reads, writes, event subscriptions, timed writes via `/prepare`), and
//! pushes `EVENT/1.0` notifications. It knows nothing about lights: values
//! come from a [`Backend`]. It answers only peers on the home [`Lan`].
//!
//! PUBLIC CONTRACT (other crates depend on it; changes need the orchestrator):
//! [`model`], [`Backend`], [`ConnectionId`], [`Notification`], [`Bridge`]
//! (its `lan` is a `lights_domain::Lan`), [`Channels`], [`Stats`], [`Txt`],
//! [`serve`].

pub mod model;

mod characteristics;
mod coerce;
mod config;
mod connection;
mod database;
mod http;
mod json;
mod pairing;
mod query;
mod registry;
mod router;
mod server;
mod subscriptions;
mod transport;

#[cfg(test)]
mod server_tests;

#[cfg(fuzzing)]
#[doc(hidden)]
pub mod fuzzing;

use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::SystemTime;

use lights_domain::Lan;
use lights_hap_pairing::Store;
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};

use model::{Accessory, CharId, Status, Value};

/// Identifies one controller connection, so a write's own connection is not
/// sent an event about it.
pub type ConnectionId = u64;

/// Bonjour TXT record key/value pairs.
pub type Txt = Vec<(String, String)>;

/// Where live characteristic values come from and writes go to.
pub trait Backend: Send + Sync + 'static {
    /// Current value of a [`model::Source::Live`] characteristic.
    fn read(&self, id: CharId) -> Result<Value, Status>;

    /// Apply one request's writes together (Home sends hue and saturation in
    /// one request). Returns one result per write, in order.
    fn write(&self, writes: &[(CharId, Value)], origin: ConnectionId) -> Vec<Result<(), Status>>;

    /// The Identify characteristic was written.
    fn identify(&self, aid: model::Aid) {
        let _ = aid;
    }
}

/// A live value changed; subscribers get an `EVENT/1.0`.
#[derive(Clone, Debug, PartialEq)]
pub struct Notification {
    /// Which characteristic.
    pub id: CharId,
    /// Its new value.
    pub value: Value,
    /// The connection whose write caused it, which is not notified.
    pub origin: Option<ConnectionId>,
}

/// What the server serves.
pub struct Bridge {
    /// The accessory database. The server bumps `store.config_number` when
    /// its hash differs from `store.config_hash`.
    pub accessories: Vec<Accessory>,
    /// Identity and pairings.
    pub store: Store,
    /// Where `store` is saved after every change.
    pub store_path: PathBuf,
    /// Bonjour `md`.
    pub model: String,
    /// HomeKit category (2 = bridge).
    pub category: u8,
    /// Live values.
    pub backend: Arc<dyn Backend>,
    /// The home network. A connection from anywhere else is closed before a
    /// byte is read, so a stranger cannot take a slot from a controller.
    pub lan: Lan,
}

/// Server health, for `lights doctor`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// Open controller connections.
    pub connections: usize,
    /// Of those, pair-verified.
    pub verified: usize,
    /// Paired controllers in the store.
    pub pairings: usize,
    /// When the last request was served.
    pub last_request: Option<SystemTime>,
    /// Why the last store save failed; `None` once a save succeeds. A pairing
    /// change whose save failed is discarded and refused (kTLVError_Unknown),
    /// so memory never holds a pairing a restart would lose.
    pub store_error: Option<String>,
    /// Connections from outside [`Bridge::lan`] since start.
    pub rejected_peers: u64,
}

/// How the server talks to the rest of the daemon.
pub struct Channels {
    /// Live value changes to push to subscribers.
    pub notifications: mpsc::Receiver<Notification>,
    /// The Bonjour TXT record (`c#`, `id`, `sf`, `sh`, ...), republished on change.
    pub txt: watch::Sender<Txt>,
    /// Health counters.
    pub stats: watch::Sender<Stats>,
}

/// Serve controllers on `listener` until an unrecoverable error.
///
/// Returns only if startup fails (the store could not be saved after a
/// `c#` bump); after that it serves for as long as the process runs.
/// `Backend` calls happen on the connection tasks and must not block.
pub async fn serve(listener: TcpListener, bridge: Bridge, channels: Channels) -> io::Result<()> {
    let hooks = pairing::Hooks::production(bridge.store_path.clone());
    server::serve_with(listener, bridge, channels, hooks).await
}
