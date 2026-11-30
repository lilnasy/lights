//! Timing rules: when a bulb counts as online, how long to wait before
//! reconnecting (`docs/research/tuya.md` § Reliability). How long a want
//! stays worth sending is the domain's rule (`Wanted::is_fresh`).

use std::time::Duration;

use tokio::time::Instant;

/// Heartbeat period; tuya_local and tinytuya use the same.
pub(crate) const HEARTBEAT: Duration = Duration::from_secs(10);
/// Full data-point query period, as tuya_local does, to catch missed pushes.
pub(crate) const QUERY: Duration = Duration::from_secs(30);
/// A session silent this long is dead: two heartbeat replies missed, plus slack.
pub(crate) const SILENCE_LIMIT: Duration = Duration::from_secs(25);

/// A frame this recent proves the bulb is controllable.
const FRAME_FRESH: Duration = Duration::from_secs(20);
/// A broadcast this recent proves the bulb is powered and on the LAN.
const BROADCAST_FRESH: Duration = Duration::from_secs(15);
/// While it still broadcasts, a bulb that answered this recently stays
/// online through a reconnect, so a dropped socket does not flash
/// "No Response" in Apple Home.
const RECONNECT_GRACE: Duration = Duration::from_secs(60);

const FIRST_RETRY: Duration = Duration::from_secs(1);
const LAST_RETRY: Duration = Duration::from_secs(30);
/// A session up this long counts as healthy and resets the backoff.
pub(crate) const STABLE_SESSION: Duration = Duration::from_secs(60);

/// When the bulb was last heard, by either channel.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Health {
    last_frame: Option<Instant>,
    last_broadcast: Option<Instant>,
}

impl Health {
    /// A frame arrived over the session.
    pub(crate) fn heard_frame(&mut self, now: Instant) {
        self.last_frame = Some(now);
    }

    /// A discovery broadcast arrived.
    pub(crate) fn heard_broadcast(&mut self, now: Instant) {
        self.last_broadcast = Some(now);
    }

    /// Whether the bulb can be controlled now: it answered within two
    /// heartbeats, or it still broadcasts and answered within the
    /// reconnect grace. A bulb that only broadcasts (wrong key, or another
    /// client holds its one connection) is offline.
    pub(crate) fn online(&self, now: Instant) -> bool {
        let within = |at: Option<Instant>, limit: Duration| {
            at.is_some_and(|at| now.saturating_duration_since(at) <= limit)
        };
        within(self.last_frame, FRAME_FRESH)
            || (within(self.last_broadcast, BROADCAST_FRESH)
                && within(self.last_frame, RECONNECT_GRACE))
    }
}

/// Capped exponential backoff between connection attempts.
/// Only a session that lasted this long resets it: a bulb whose single
/// connection another client holds may accept the handshake and then drop
/// us, and that must not turn into a reconnect every second.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Backoff {
    next: Duration,
    up_since: Option<Instant>,
}

impl Default for Backoff {
    fn default() -> Self {
        Self {
            next: FIRST_RETRY,
            up_since: None,
        }
    }
}

impl Backoff {
    /// A session came up at `now`.
    pub(crate) fn connected(&mut self, now: Instant) {
        self.up_since = Some(now);
    }

    /// The connection failed at `now`: how long to wait before the next
    /// attempt. Restarts from the first step if the session that just ended
    /// had been up for [`STABLE_SESSION`].
    pub(crate) fn next_delay(&mut self, now: Instant) -> Duration {
        let stable = self
            .up_since
            .take()
            .is_some_and(|since| now.saturating_duration_since(since) >= STABLE_SESSION);
        if stable {
            self.next = FIRST_RETRY;
        }
        let delay = self.next;
        self.next = (delay * 2).min(LAST_RETRY);
        delay
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn online_needs_a_recent_frame() {
        let start = Instant::now();
        let mut health = Health::default();
        assert!(!health.online(start));
        health.heard_broadcast(start);
        assert!(!health.online(start), "broadcasts alone are not control");
        health.heard_frame(start);
        assert!(health.online(start + secs(20)));
        assert!(!health.online(start + secs(21)));
    }

    #[test]
    fn broadcasts_carry_a_reconnect() {
        let start = Instant::now();
        let mut health = Health::default();
        health.heard_frame(start);
        health.heard_broadcast(start + secs(50));
        assert!(health.online(start + secs(60)));
        assert!(!health.online(start + secs(61)), "grace is over");
        health.heard_broadcast(start + secs(30));
        assert!(!health.online(start + secs(50)), "broadcast is stale");
    }

    #[test]
    fn backoff_doubles_to_a_cap() {
        let now = Instant::now();
        let mut backoff = Backoff::default();
        let delays: Vec<u64> = (0..7).map(|_| backoff.next_delay(now).as_secs()).collect();
        assert_eq!(delays, [1, 2, 4, 8, 16, 30, 30]);
    }

    #[test]
    fn short_sessions_do_not_reset_the_backoff() {
        // A competing client holds the bulb: every handshake succeeds and
        // the bulb drops us seconds later.
        let mut now = Instant::now();
        let mut backoff = Backoff::default();
        let mut delays = Vec::new();
        for _ in 0..7 {
            backoff.connected(now);
            now += secs(5);
            let delay = backoff.next_delay(now);
            delays.push(delay.as_secs());
            now += delay;
        }
        assert_eq!(delays, [1, 2, 4, 8, 16, 30, 30]);
    }

    #[test]
    fn a_stable_session_resets_the_backoff() {
        let start = Instant::now();
        let mut backoff = Backoff::default();
        for _ in 0..5 {
            backoff.next_delay(start);
        }
        backoff.connected(start);
        assert_eq!(
            backoff.next_delay(start + secs(59)),
            secs(30),
            "not yet stable"
        );
        backoff.connected(start);
        assert_eq!(backoff.next_delay(start + STABLE_SESSION), secs(1));
        assert_eq!(
            backoff.next_delay(start + STABLE_SESSION),
            secs(2),
            "counted once"
        );
    }
}
