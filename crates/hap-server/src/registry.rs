//! Live controller connections: ids, who verified on each, close signals,
//! and the notification fan-out every connection listens to.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::{Notify, broadcast};

use crate::{ConnectionId, Notification};

/// HAP requires at least 8 simultaneous controllers. At this many, a new
/// connection replaces the oldest unverified one, or is refused if all are
/// verified, so a flood cannot exhaust the daemon.
pub(crate) const MAX_CONNECTIONS: usize = 64;
/// Unverified connections allowed at once; a newcomer beyond this replaces
/// the oldest, so idle strangers can never lock out a real controller.
pub(crate) const MAX_UNVERIFIED: usize = 16;
/// Notifications a slow connection may fall behind by before it skips
/// ahead (it then misses those events, like a dropped subscription).
const EVENT_BACKLOG: usize = 1024;

/// What a connection task gets when it is registered.
pub(crate) struct Slot {
    /// Its id, for `origin` and the backend.
    pub id: ConnectionId,
    /// Fires when the connection must close (its pairing was removed, or
    /// it was evicted to make room).
    pub close: Arc<Notify>,
    /// Every notification, for the connection to filter.
    pub events: broadcast::Receiver<Notification>,
}

struct Entry {
    controller: Option<String>,
    close: Arc<Notify>,
}

/// Connection counts for [`crate::Stats`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    /// Open connections.
    pub open: usize,
    /// Of those, pair-verified.
    pub verified: usize,
}

/// The table of live connections.
pub(crate) struct Registry {
    next_id: AtomicU64,
    table: Mutex<HashMap<ConnectionId, Entry>>,
    events: broadcast::Sender<Notification>,
}

impl Registry {
    /// An empty table.
    pub(crate) fn new() -> Self {
        Self {
            next_id: AtomicU64::new(1),
            table: Mutex::new(HashMap::new()),
            events: broadcast::Sender::new(EVENT_BACKLOG),
        }
    }

    fn table(&self) -> std::sync::MutexGuard<'_, HashMap<ConnectionId, Entry>> {
        // Entries stay consistent even if a holder panicked mid-update.
        self.table.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Register a new connection, evicting the oldest unverified one when a
    /// cap is reached; `None` when all [`MAX_CONNECTIONS`] are verified.
    pub(crate) fn open(&self) -> Option<Slot> {
        let mut table = self.table();
        let unverified = table.values().filter(|e| e.controller.is_none()).count();
        if table.len() >= MAX_CONNECTIONS || unverified >= MAX_UNVERIFIED {
            evict_oldest_unverified(&mut table)?;
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let close = Arc::new(Notify::new());
        table.insert(
            id,
            Entry {
                controller: None,
                close: Arc::clone(&close),
            },
        );
        Some(Slot {
            id,
            close,
            events: self.events.subscribe(),
        })
    }

    /// Record that `controller` pair-verified on connection `id`.
    pub(crate) fn verified(&self, id: ConnectionId, controller: &str) {
        if let Some(entry) = self.table().get_mut(&id) {
            entry.controller = Some(controller.to_owned());
        }
    }

    /// Forget connection `id` (it closed).
    pub(crate) fn release(&self, id: ConnectionId) {
        self.table().remove(&id);
    }

    /// Signal every connection verified as one of `controllers` to close.
    /// Pairing ids are UUIDs, so case is not significant.
    pub(crate) fn close_controllers(&self, controllers: &[String]) {
        let removed = |id: &str| controllers.iter().any(|c| c.eq_ignore_ascii_case(id));
        for entry in self.table().values() {
            if entry.controller.as_deref().is_some_and(removed) {
                entry.close.notify_one();
            }
        }
    }

    /// Current connection counts.
    pub(crate) fn counts(&self) -> Counts {
        let table = self.table();
        Counts {
            open: table.len(),
            verified: table.values().filter(|e| e.controller.is_some()).count(),
        }
    }

    /// Fan a notification out to every connection.
    pub(crate) fn publish(&self, notification: Notification) {
        // Err only means no connection is listening right now.
        let _ = self.events.send(notification);
    }
}

/// Close the longest-waiting unverified connection (ids grow with time) and
/// drop it from the table at once; `None` when every connection is verified.
fn evict_oldest_unverified(table: &mut HashMap<ConnectionId, Entry>) -> Option<()> {
    let oldest = table
        .iter()
        .filter(|(_, entry)| entry.controller.is_none())
        .map(|(id, _)| *id)
        .min()?;
    if let Some(entry) = table.remove(&oldest) {
        entry.close.notify_one();
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{CharId, Value};

    #[test]
    fn tracks_connections_and_closes_removed_controllers() {
        let registry = Registry::new();
        let a = registry.open().unwrap();
        let b = registry.open().unwrap();
        assert_ne!(a.id, b.id);
        registry.verified(a.id, "AAAAAAAA-0000-0000-0000-000000000001");
        registry.verified(b.id, "BBBBBBBB-0000-0000-0000-000000000002");
        assert_eq!(
            registry.counts(),
            Counts {
                open: 2,
                verified: 2
            }
        );

        registry.close_controllers(&["aaaaaaaa-0000-0000-0000-000000000001".to_owned()]);
        assert!(fired(&a));
        assert!(!fired(&b));

        registry.release(a.id);
        assert_eq!(
            registry.counts(),
            Counts {
                open: 1,
                verified: 1
            }
        );
    }

    fn fired(slot: &Slot) -> bool {
        let notified = slot.close.notified();
        tokio::pin!(notified);
        notified.as_mut().enable()
    }

    #[test]
    fn newcomers_evict_the_oldest_unverified_connection() {
        let registry = Registry::new();
        let slots: Vec<_> = (0..MAX_UNVERIFIED)
            .map(|_| registry.open().unwrap())
            .collect();
        let newcomer = registry.open().unwrap();
        assert!(
            fired(&slots[0]),
            "the oldest unverified one is told to close"
        );
        assert!(slots[1..].iter().all(|slot| !fired(slot)));
        assert_eq!(registry.counts().open, MAX_UNVERIFIED);
        registry.release(slots[0].id);
        assert_eq!(registry.counts().open, MAX_UNVERIFIED, "already gone");
        assert!(!fired(&newcomer));
    }

    #[test]
    fn verified_connections_are_never_evicted() {
        let registry = Registry::new();
        let verified: Vec<_> = (1..MAX_CONNECTIONS)
            .map(|_| {
                let slot = registry.open().unwrap();
                registry.verified(slot.id, "AAAAAAAA-0000-0000-0000-000000000001");
                slot
            })
            .collect();
        let stranger = registry.open().unwrap();
        let newcomer = registry.open().unwrap();
        assert!(fired(&stranger), "full: the unverified one makes room");
        registry.verified(newcomer.id, "BBBBBBBB-0000-0000-0000-000000000002");
        assert!(
            registry.open().is_none(),
            "all verified: refuse the newcomer"
        );
        assert!(verified.iter().all(|slot| !fired(slot)));
        let full = Counts {
            open: MAX_CONNECTIONS,
            verified: MAX_CONNECTIONS,
        };
        assert_eq!(registry.counts(), full);
    }

    #[test]
    fn publishes_to_every_slot() {
        let registry = Registry::new();
        registry.publish(Notification {
            id: CharId { aid: 1, iid: 1 },
            value: Value::Bool(true),
            origin: None,
        });
        let mut a = registry.open().unwrap();
        let mut b = registry.open().unwrap();
        let notification = Notification {
            id: CharId { aid: 2, iid: 10 },
            value: Value::Bool(false),
            origin: Some(a.id),
        };
        registry.publish(notification.clone());
        assert_eq!(a.events.try_recv().unwrap(), notification);
        assert_eq!(b.events.try_recv().unwrap(), notification);
    }
}
