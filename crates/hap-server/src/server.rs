//! Startup, the accept loop, and the state every connection shares.
//!
//! At startup the accessory database is hashed and `c#` bumped (and the
//! store saved) when the hash changed; then the TXT record and stats are
//! published and connections are accepted until the process ends.

use std::io;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use lights_domain::Lan;
use lights_hap_pairing::Store;
use socket2::{SockRef, TcpKeepalive};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};

use crate::config::{self, Advert};
use crate::connection;
use crate::connection::Limits;
use crate::database::Database;
use crate::pairing::{Hooks, Pairer};
use crate::registry::Registry;
use crate::{Backend, Bridge, Channels, ConnectionId, Notification, Stats, Txt};

/// Pause after a failed accept (e.g. out of file descriptors) before retrying.
const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);
/// TCP keepalive: probe after 60 s idle, every 15 s, give up after 4 misses,
/// so a vanished controller frees its slot in about two minutes instead
/// of the OS default of over two hours.
const KEEPALIVE_IDLE: Duration = Duration::from_secs(60);
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);
const KEEPALIVE_PROBES: u32 = 4;

/// What became of a pairing step's store change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Commit {
    /// The step changed nothing.
    Unchanged,
    /// The change was saved and is now the store.
    Saved,
    /// Saving failed; the store is as it was.
    Failed,
}

/// State shared by every connection.
pub(crate) struct Shared {
    /// The accessory database.
    pub db: Database,
    /// Live values and writes.
    pub backend: Arc<dyn Backend>,
    /// Live connections and event fan-out.
    pub registry: Registry,
    /// Connection deadlines.
    pub limits: Limits,
    store: Mutex<Store>,
    /// The one connection allowed to run pair-setup right now.
    setup_owner: Mutex<Option<ConnectionId>>,
    hooks: Hooks,
    txt: watch::Sender<Txt>,
    stats: watch::Sender<Stats>,
    model: String,
    category: u8,
    lan: Lan,
}

impl Shared {
    /// Bring the store's `c#` up to date and publish the initial TXT and stats.
    pub(crate) fn start(
        bridge: Bridge,
        hooks: Hooks,
        txt: watch::Sender<Txt>,
        stats: watch::Sender<Stats>,
    ) -> io::Result<Self> {
        let Bridge {
            accessories,
            mut store,
            model,
            category,
            backend,
            lan,
            ..
        } = bridge;
        let db = Database::new(accessories);
        if config::refresh(&mut store, &db.config_hash()) {
            (hooks.persist)(&store)?;
        }
        let shared = Self {
            db,
            backend,
            registry: Registry::new(),
            limits: hooks.limits,
            store: Mutex::new(store),
            setup_owner: Mutex::new(None),
            hooks,
            txt,
            stats,
            model,
            category,
            lan,
        };
        shared.publish_txt();
        shared.refresh_stats();
        Ok(shared)
    }

    /// Run `f` with the store locked. Never hold it across an `.await`.
    pub(crate) fn with_store<R>(&self, f: impl FnOnce(&mut Store) -> R) -> R {
        let mut store = self.store.lock().unwrap_or_else(PoisonError::into_inner);
        f(&mut store)
    }

    /// Run a pairing step on a copy of the store. When `changed` says it
    /// changed the copy, save the copy and keep it only if that succeeded,
    /// so a change is never acknowledged that a restart would lose.
    pub(crate) fn update_store<R>(
        &self,
        step: impl FnOnce(&mut Store) -> R,
        changed: impl FnOnce(&R) -> bool,
    ) -> (R, Commit) {
        let mut store = self.store.lock().unwrap_or_else(PoisonError::into_inner);
        let mut draft = store.clone();
        let result = step(&mut draft);
        if !changed(&result) {
            return (result, Commit::Unchanged);
        }
        if self.record_save((self.hooks.persist)(&draft)) {
            *store = draft;
            (result, Commit::Saved)
        } else {
            (result, Commit::Failed)
        }
    }

    /// Report a save in [`Stats::store_error`]; true when it succeeded.
    fn record_save(&self, saved: io::Result<()>) -> bool {
        let error = saved.err().map(|e| e.to_string());
        let ok = error.is_none();
        self.stats.send_if_modified(|stats| {
            let changed = stats.store_error != error;
            stats.store_error = error;
            changed
        });
        ok
    }

    /// Let connection `id` run pair-setup: true unless another connection
    /// is mid-setup (one SRP exchange at a time). When already paired the
    /// pairer refuses cheaply, so there is nothing to guard.
    pub(crate) fn claim_setup(&self, id: ConnectionId) -> bool {
        if self.with_store(|store| store.is_paired()) {
            return true;
        }
        let mut owner = self
            .setup_owner
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match *owner {
            Some(other) if other != id => false,
            _ => {
                *owner = Some(id);
                true
            }
        }
    }

    /// Connection `id` finished pair-setup or closed.
    pub(crate) fn release_setup(&self, id: ConnectionId) {
        let mut owner = self
            .setup_owner
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if *owner == Some(id) {
            *owner = None;
        }
    }

    /// A pairing protocol for a new connection.
    pub(crate) fn new_pairer(&self) -> Box<dyn Pairer> {
        (self.hooks.new_pairer)()
    }

    /// After a pairing change was answered: republish Bonjour, update the
    /// stats and close connections of `removed` controllers.
    pub(crate) fn pairings_changed(&self, removed: &[String]) {
        self.publish_txt();
        self.refresh_stats();
        self.registry.close_controllers(removed);
    }

    fn publish_txt(&self) {
        let txt = self.with_store(|store| Advert::of(store, &self.model, self.category).txt());
        self.txt.send_if_modified(|current| {
            let changed = *current != txt;
            *current = txt;
            changed
        });
    }

    /// Recount connections and pairings.
    pub(crate) fn refresh_stats(&self) {
        let counts = self.registry.counts();
        let pairings = self.with_store(|store| store.pairings.len());
        self.stats.send_modify(|stats| {
            stats.connections = counts.open;
            stats.verified = counts.verified;
            stats.pairings = pairings;
        });
    }

    /// Note that a request was served.
    pub(crate) fn touch(&self) {
        let now = SystemTime::now();
        self.stats
            .send_modify(|stats| stats.last_request = Some(now));
    }
}

/// [`crate::serve`] with its pairing and persistence dependencies supplied.
pub(crate) async fn serve_with(
    listener: TcpListener,
    bridge: Bridge,
    channels: Channels,
    hooks: Hooks,
) -> io::Result<()> {
    let Channels {
        notifications,
        txt,
        stats,
    } = channels;
    let shared = Arc::new(Shared::start(bridge, hooks, txt, stats)?);
    tokio::spawn(forward(notifications, Arc::clone(&shared)));
    loop {
        match listener.accept().await {
            Ok((stream, peer)) => admit(stream, peer.ip(), &shared),
            Err(_) => tokio::time::sleep(ACCEPT_BACKOFF).await,
        }
    }
}

/// Relay the daemon's notifications to every connection.
async fn forward(mut notifications: mpsc::Receiver<Notification>, shared: Arc<Shared>) {
    while let Some(notification) = notifications.recv().await {
        shared.registry.publish(notification);
    }
}

/// Serve `stream`, which came from `peer`, unless `peer` is off the home
/// LAN: then the stream is closed unread and takes no slot.
fn admit(stream: TcpStream, peer: IpAddr, shared: &Arc<Shared>) {
    if !shared.lan.contains(peer) {
        shared
            .stats
            .send_modify(|stats| stats.rejected_peers = stats.rejected_peers.saturating_add(1));
        return;
    }
    // All slots verified: dropping the stream closes it.
    let Some(slot) = shared.registry.open() else {
        return;
    };
    // Best effort: a socket without keepalive still works, it just
    // lingers longer after a controller vanishes.
    let _ = tune(&stream);
    shared.refresh_stats();
    tokio::spawn(connection::run(stream, Arc::clone(shared), slot));
}

/// TCP keepalive (HAP has no keep-alive of its own; this is how a vanished
/// controller's connection closes) and no Nagle delay for events.
fn tune(stream: &TcpStream) -> io::Result<()> {
    stream.set_nodelay(true)?;
    let keepalive = TcpKeepalive::new()
        .with_time(KEEPALIVE_IDLE)
        .with_interval(KEEPALIVE_INTERVAL)
        .with_retries(KEEPALIVE_PROBES);
    SockRef::from(stream).set_tcp_keepalive(&keepalive)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn accepted_streams_get_fast_keepalive() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let _client = TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (stream, _) = listener.accept().await.unwrap();
        tune(&stream).unwrap();
        let socket = SockRef::from(&stream);
        assert!(socket.keepalive().unwrap());
        assert_eq!(socket.tcp_keepalive_time().unwrap(), KEEPALIVE_IDLE);
        assert_eq!(socket.tcp_keepalive_interval().unwrap(), KEEPALIVE_INTERVAL);
        assert_eq!(socket.tcp_keepalive_retries().unwrap(), KEEPALIVE_PROBES);
        assert!(stream.nodelay().unwrap());
    }
}
