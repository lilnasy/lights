//! The HomeKit side of the daemon: the HAP server and its Bonjour
//! advertisement, each as one restartable run.
//!
//! The hub's notification channel outlives every server run, so each run
//! gets a fresh channel and this module relays into it. The TXT and stats
//! senders are clones of long-lived ones, so readers (Bonjour, doctor) keep
//! following them across restarts.

use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;

use lights_bonjour::{HostPin, Service};
use lights_core::home::{self, CATEGORY};
use lights_core::homekit::{self, HomeKit};
use lights_core::hub::Hub;
use lights_hap_pairing::Store;
use lights_hap_server::{Bridge, Channels, Notification, Stats, Txt};
use tokio::net::TcpListener;
use tokio::sync::{Mutex, mpsc, watch};

use crate::doctor::{Health, Probe};
use crate::log;
use crate::ownership::{self, Owner};

/// Notifications buffered between the hub and the HAP server.
pub const NOTIFICATION_BUFFER: usize = 64;
/// How often `hap.json`'s owner is checked.
const OWNERSHIP_PERIOD: std::time::Duration = std::time::Duration::from_secs(5);

/// Everything the HomeKit runs share.
pub struct HomeKitSide {
    /// `hap.json`, re-read at the start of every server run.
    pub store_path: PathBuf,
    /// The hub, behind the HAP [`lights_hap_server::Backend`].
    pub hub: Arc<Hub>,
    /// The hub's notifications, relayed to whichever server run is live.
    pub notifications: Mutex<mpsc::Receiver<Notification>>,
    /// The TXT record the server publishes and Bonjour advertises.
    pub txt: watch::Sender<Txt>,
    /// Server counters, for doctor.
    pub stats: watch::Sender<Stats>,
    /// Subsystem states, for doctor.
    pub health: watch::Sender<Health>,
}

impl HomeKitSide {
    /// Load the store, listen, and serve controllers until the server ends.
    pub async fn serve_once(&self) -> io::Result<()> {
        let store = self.load_store()?;
        let listener = self.listen().await?;
        let mut from_hub = self.notifications.lock().await;
        let (to_server, notifications) = mpsc::channel(NOTIFICATION_BUFFER);
        let home = self.hub.home();
        let bridge = Bridge {
            accessories: homekit::accessories(home),
            store,
            store_path: self.store_path.clone(),
            model: home.bridge().name().to_owned(),
            category: CATEGORY,
            backend: Arc::new(HomeKit::new(Arc::clone(&self.hub))),
            lan: home.bridge().lan(),
        };
        let channels = Channels {
            notifications,
            txt: self.txt.clone(),
            stats: self.stats.clone(),
        };
        let result = tokio::select! {
            result = lights_hap_server::serve(listener, bridge, channels) => result,
            () = relay(&mut from_hub, to_server) => Ok(()),
        };
        let why = match &result {
            Ok(()) => "server stopped".to_owned(),
            Err(e) => format!("server failed: {e}"),
        };
        self.health
            .send_modify(|health| health.listener = Probe::down(why));
        result
    }

    fn load_store(&self) -> io::Result<Store> {
        let path = self.store_path.display();
        match Store::load(&self.store_path) {
            Ok(store) => {
                let detail = format!(
                    "{path}: bridge {}, {} pairing(s), c# {}",
                    store.identity.device_id,
                    store.pairings.len(),
                    store.config_number
                );
                self.health
                    .send_modify(|health| health.store = Probe::up(detail));
                Ok(store)
            }
            Err(e) => {
                let why =
                    format!("cannot load {path}: {e} (lights init or lights import-ha creates it)");
                self.health
                    .send_modify(|health| health.store = Probe::down(why.clone()));
                Err(io::Error::new(e.kind(), why))
            }
        }
    }

    async fn listen(&self) -> io::Result<TcpListener> {
        let port = self.hub.home().bridge().port();
        let address = SocketAddr::from((Ipv4Addr::UNSPECIFIED, port));
        let bound = TcpListener::bind(address).await;
        let probe = match &bound {
            Ok(_) => Probe::up(format!("listening on {address}")),
            Err(e) => Probe::down(format!("cannot listen on {address}: {e}")),
        };
        self.health.send_modify(|health| health.listener = probe);
        bound
    }

    /// Advertise the bridge once the server has published a TXT record,
    /// until the advertisement fails.
    pub async fn advertise_once(&self) -> io::Result<()> {
        let mut txt = self.txt.subscribe();
        txt.wait_for(|txt| !txt.is_empty())
            .await
            .map(|_| ())
            .map_err(io::Error::other)?;
        let service = service(self.hub.home().bridge());
        let up = format!("advertising {} on port {}", service.instance, service.port);
        self.health
            .send_modify(|health| health.bonjour = Probe::up(up));
        let result = lights_bonjour::advertise(service, txt).await;
        let why = match &result {
            Ok(()) => "advertisement stopped".to_owned(),
            Err(e) => format!("advertisement failed: {e}"),
        };
        self.health
            .send_modify(|health| health.bonjour = Probe::down(why));
        result
    }
}

impl HomeKitSide {
    /// The HAP server saves `hap.json` as whoever the daemon runs as (root);
    /// give it back to the state directory's owner after every save.
    /// Looking every few seconds is simpler than tracking saves and costs
    /// one `lstat`; the first look is at once.
    pub async fn keep_store_owned(&self, owner: Owner) {
        let mut tick = tokio::time::interval(OWNERSHIP_PERIOD);
        let mut last_error = None;
        loop {
            tick.tick().await;
            let error = ownership::hand_over(&self.store_path, owner)
                .err()
                .map(|e| e.to_string());
            // Log a failure once, not every few seconds.
            if error != last_error
                && let Some(e) = &error
            {
                let path = self.store_path.display();
                log::event("homekit", format!("cannot give {path} to its owner: {e}"));
            }
            last_error = error;
        }
    }
}

/// The bridge's Bonjour service: its name, port, and host name published
/// for the Mac's current address on the home LAN.
fn service(bridge: &home::Bridge) -> Service {
    Service {
        instance: bridge.name().to_owned(),
        service_type: "_hap._tcp".into(),
        port: bridge.port(),
        host: Some(HostPin {
            hostname: bridge.hostname().to_owned(),
            lan: bridge.lan(),
        }),
    }
}

/// Forward hub notifications to the live server; never completes on its
/// own, so the server's own end decides when a run is over.
async fn relay(from_hub: &mut mpsc::Receiver<Notification>, to_server: mpsc::Sender<Notification>) {
    while let Some(notification) = from_hub.recv().await {
        if to_server.send(notification).await.is_err() {
            break;
        }
    }
    std::future::pending::<()>().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_names_the_host_on_the_home_lan() {
        let home = crate::example::home();
        let service = service(home.bridge());
        assert_eq!(service.instance, "Example Bridge");
        assert_eq!(service.service_type, "_hap._tcp");
        assert_eq!(service.port, 51826);
        let host = service.host.unwrap();
        assert_eq!(host.hostname, "example-bridge.local.");
        assert_eq!(host.lan, home.bridge().lan());
    }
}
