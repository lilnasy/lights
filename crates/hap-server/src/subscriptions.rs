//! Per-connection controller state that outlives one request: event
//! subscriptions (`"ev": true`), timed-write reservations (`PUT /prepare`)
//! and the pairing-request budget.

use std::collections::HashSet;
use std::time::Duration;

use tokio::time::Instant;

use crate::model::CharId;

/// Characteristics this connection wants `EVENT`s for. Dropped with the
/// connection; Home re-subscribes after every pair-verify.
#[derive(Debug, Default)]
pub(crate) struct Subscriptions(HashSet<CharId>);

impl Subscriptions {
    /// Subscribe (`true`) or unsubscribe (`false`).
    pub(crate) fn set(&mut self, id: CharId, subscribed: bool) {
        if subscribed {
            self.0.insert(id);
        } else {
            self.0.remove(&id);
        }
    }

    /// Whether events for `id` go to this connection.
    pub(crate) fn contains(&self, id: CharId) -> bool {
        self.0.contains(&id)
    }
}

/// Most outstanding `/prepare` reservations per connection; Home keeps one.
const MAX_PREPARED: usize = 16;
/// Longest honoured `ttl`; Home asks for seconds.
const MAX_TTL: Duration = Duration::from_secs(60);

/// A timed write's id (`pid`) and when it lapses.
#[derive(Debug, Default)]
pub(crate) struct PreparedWrites(Vec<(u64, Instant)>);

impl PreparedWrites {
    /// Reserve `pid` for `ttl` from `now`. Expired reservations are dropped,
    /// and the oldest goes when the table is full.
    pub(crate) fn prepare(&mut self, pid: u64, ttl: Duration, now: Instant) {
        self.0
            .retain(|(id, deadline)| *id != pid && *deadline >= now);
        if self.0.len() >= MAX_PREPARED {
            self.0.remove(0);
        }
        let deadline = now.checked_add(ttl.min(MAX_TTL)).unwrap_or(now);
        self.0.push((pid, deadline));
    }

    /// Consume `pid`; true when it was prepared and has not lapsed.
    pub(crate) fn take(&mut self, pid: u64, now: Instant) -> bool {
        match self.0.iter().position(|(id, _)| *id == pid) {
            Some(index) => self.0.remove(index).1 >= now,
            None => false,
        }
    }
}

/// Pair-setup and pair-verify requests one connection may make per
/// [`HANDSHAKE_WINDOW`]. A full pair-setup plus pair-verify is five; the
/// limit stops one peer from spending the runtime on key exchanges.
const HANDSHAKE_LIMIT: usize = 8;
const HANDSHAKE_WINDOW: Duration = Duration::from_secs(60);

/// When this connection's recent pairing requests arrived.
#[derive(Debug, Default)]
pub(crate) struct HandshakeBudget(Vec<Instant>);

impl HandshakeBudget {
    /// Spend one pairing request at `now`; false when the budget is used
    /// up and the connection should be closed.
    pub(crate) fn spend(&mut self, now: Instant) -> bool {
        self.0
            .retain(|at| now.saturating_duration_since(*at) < HANDSHAKE_WINDOW);
        if self.0.len() >= HANDSHAKE_LIMIT {
            return false;
        }
        self.0.push(now);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subscriptions_toggle() {
        let id = CharId { aid: 2, iid: 10 };
        let mut subscriptions = Subscriptions::default();
        assert!(!subscriptions.contains(id));
        subscriptions.set(id, true);
        subscriptions.set(id, true);
        assert!(subscriptions.contains(id));
        subscriptions.set(id, false);
        assert!(!subscriptions.contains(id));
    }

    #[test]
    fn prepared_writes_are_single_use_and_lapse() {
        let start = Instant::now();
        let ttl = Duration::from_millis(2500);
        let mut prepared = PreparedWrites::default();
        prepared.prepare(7, ttl, start);
        prepared.prepare(8, ttl, start);
        assert!(prepared.take(7, start + ttl), "valid at the deadline");
        assert!(!prepared.take(7, start), "single use");
        assert!(!prepared.take(8, start + ttl + Duration::from_millis(1)));
        assert!(!prepared.take(9, start), "never prepared");
    }

    #[test]
    fn handshake_budget_refills_after_the_window() {
        let start = Instant::now();
        let mut budget = HandshakeBudget::default();
        assert!((0..HANDSHAKE_LIMIT).all(|_| budget.spend(start)));
        assert!(!budget.spend(start + Duration::from_secs(59)));
        assert!(budget.spend(start + HANDSHAKE_WINDOW));
    }

    #[test]
    fn prepared_writes_are_bounded() {
        let now = Instant::now();
        let mut prepared = PreparedWrites::default();
        for pid in 0..40 {
            prepared.prepare(pid, Duration::from_secs(10), now);
        }
        assert_eq!(prepared.0.len(), MAX_PREPARED);
        assert!(!prepared.take(0, now));
        assert!(prepared.take(39, now));
    }
}
