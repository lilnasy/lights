//! Follows the hub's newest want until it is *settled*: confirmed by the
//! bulb's own report, or abandoned (stale, superseded, or unconfirmed).
//!
//! Writing a frame proves nothing: the socket may already be dead, and Home
//! would then show a state the bulb never took. So a sent want waits
//! [`CONFIRM_WITHIN`] for a matching report, is re-queried once, and is
//! abandoned if the re-query does not confirm it either; the hub then
//! believes the bulb's real state again.

use std::time::{Duration, SystemTime};

use lights_domain::{LightState, WANT_TTL, Wanted};
use tokio::time::Instant;

/// How long the bulb has to report a sent state before it is asked again.
pub(crate) const CONFIRM_WITHIN: Duration = Duration::from_secs(10);
/// How long the re-query has to confirm it before the want is abandoned.
const REQUERY_WITHIN: Duration = Duration::from_secs(5);

/// Where the open want is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// Not written in the current session (or the session that wrote it died).
    Unsent,
    /// Written at this time; waiting for the bulb's report.
    Sent(Instant),
    /// Unconfirmed after [`CONFIRM_WITHIN`]; re-queried at this time.
    Requeried(Instant),
}

/// The hub's newest want and what has become of it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Delivery {
    settled: u64,
    open: Option<(Wanted, Phase)>,
}

/// What an overdue confirmation calls for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Overdue {
    /// Nothing is overdue.
    No,
    /// Ask the bulb for all its data points again.
    Requery,
    /// Given up: this generation is settled as abandoned.
    Abandoned(u64),
}

impl Delivery {
    /// Continues after `settled`, the generation a previous driver run last
    /// published. A want that was current then is not new to this run and
    /// must not be replayed, so it is settled too.
    pub(crate) fn resume(settled: u64, current: Option<Wanted>) -> Self {
        let current = current.map_or(0, |wanted| wanted.generation);
        Self {
            settled: settled.max(current),
            open: None,
        }
    }

    /// The newest generation finished with, for [`lights_domain::Observation::settled`].
    pub(crate) const fn settled(&self) -> u64 {
        self.settled
    }

    /// A new want from the hub. It supersedes (settles) any open one.
    pub(crate) fn want(&mut self, wanted: Wanted) {
        let open_generation = self.open.map_or(0, |(open, _)| open.generation);
        if wanted.generation <= self.settled.max(open_generation) {
            return;
        }
        self.settle_open();
        self.open = Some((wanted, Phase::Unsent));
    }

    /// Settles an unsent want that has gone stale at `wall` (wall-clock
    /// now), returning its generation. Never sent: replaying an old command
    /// would undo what the user did by hand since.
    pub(crate) fn expire(&mut self, wall: SystemTime) -> Option<u64> {
        let (wanted, phase) = self.open?;
        if phase != Phase::Unsent || wanted.is_fresh(wall) {
            return None;
        }
        self.settle_open();
        Some(wanted.generation)
    }

    /// When the unsent want goes stale, to wake up and settle it.
    pub(crate) fn expiry(&self) -> Option<SystemTime> {
        match self.open? {
            (wanted, Phase::Unsent) => wanted.at.checked_add(WANT_TTL),
            _ => None,
        }
    }

    /// The state to write now, if a fresh want is unsent. Call
    /// [`Delivery::expire`] first, so a stale one is never sent.
    pub(crate) fn unsent(&self) -> Option<LightState> {
        match self.open? {
            (wanted, Phase::Unsent) => Some(wanted.state),
            _ => None,
        }
    }

    /// The control frame for the open want was written at `now`.
    pub(crate) fn sent(&mut self, now: Instant) {
        if let Some((_, phase)) = &mut self.open {
            *phase = Phase::Sent(now);
        }
    }

    /// The session ended. A written but unconfirmed want may never have
    /// arrived, so it is unsent again: resent if still fresh, else expired.
    pub(crate) fn disconnected(&mut self) {
        if let Some((_, phase)) = &mut self.open {
            *phase = Phase::Unsent;
        }
    }

    /// The bulb reported its data points; `matches` says whether they show a
    /// state. Returns the generation this confirms, if any.
    pub(crate) fn reported(&mut self, matches: impl Fn(&LightState) -> bool) -> Option<u64> {
        let (wanted, _) = self.open?;
        if !matches(&wanted.state) {
            return None;
        }
        self.settle_open();
        Some(wanted.generation)
    }

    /// When the open want's confirmation is due.
    pub(crate) fn deadline(&self) -> Option<Instant> {
        match self.open?.1 {
            Phase::Unsent => None,
            Phase::Sent(at) => Some(at + CONFIRM_WITHIN),
            Phase::Requeried(at) => Some(at + REQUERY_WITHIN),
        }
    }

    /// Acts on a confirmation that is due at `now`.
    pub(crate) fn overdue(&mut self, now: Instant) -> Overdue {
        let Some((wanted, phase)) = &mut self.open else {
            return Overdue::No;
        };
        match *phase {
            Phase::Sent(at) if now >= at + CONFIRM_WITHIN => {
                *phase = Phase::Requeried(now);
                Overdue::Requery
            }
            Phase::Requeried(at) if now >= at + REQUERY_WITHIN => {
                let generation = wanted.generation;
                self.settle_open();
                Overdue::Abandoned(generation)
            }
            _ => Overdue::No,
        }
    }

    fn settle_open(&mut self) {
        if let Some((wanted, _)) = self.open.take() {
            self.settled = self.settled.max(wanted.generation);
        }
    }
}

#[cfg(test)]
mod tests {
    use lights_domain::{Brightness, Color, Kelvin};

    use super::*;

    fn wanted(generation: u64, at: SystemTime) -> Wanted {
        let state = LightState {
            on: generation.is_multiple_of(2),
            brightness: Brightness::MAX,
            color: Color::White(Kelvin::new(2700).unwrap()),
        };
        Wanted {
            state,
            generation,
            at,
        }
    }

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn a_matching_report_settles_a_sent_want() {
        let mut delivery = Delivery::default();
        let want = wanted(1, SystemTime::now());
        delivery.want(want);
        assert_eq!(delivery.unsent(), Some(want.state));
        delivery.sent(Instant::now());
        assert_eq!(delivery.settled(), 0, "writing proves nothing");
        assert_eq!(delivery.reported(|_| false), None);
        assert_eq!(delivery.reported(|s| *s == want.state), Some(1));
        assert_eq!(delivery.settled(), 1);
        assert_eq!(delivery.unsent(), None);
    }

    #[test]
    fn a_newer_want_supersedes() {
        let mut delivery = Delivery::default();
        let now = SystemTime::now();
        delivery.want(wanted(1, now));
        delivery.sent(Instant::now());
        delivery.want(wanted(2, now));
        assert_eq!(delivery.settled(), 1);
        assert_eq!(delivery.unsent(), Some(wanted(2, now).state));
        delivery.want(wanted(2, now));
        delivery.want(wanted(1, now));
        assert_eq!(delivery.settled(), 1, "repeats and older wants are ignored");
        assert_eq!(delivery.unsent(), Some(wanted(2, now).state));
    }

    #[test]
    fn written_into_a_dead_socket_then_stale_is_abandoned() {
        let at = SystemTime::now();
        let mut delivery = Delivery::default();
        delivery.want(wanted(3, at));
        delivery.sent(Instant::now());
        delivery.disconnected();
        assert_eq!(delivery.expire(at + secs(30)), None, "still fresh: resend");
        assert_eq!(delivery.unsent(), Some(wanted(3, at).state));
        assert_eq!(delivery.expiry(), Some(at + WANT_TTL));
        assert_eq!(delivery.expire(at + secs(31)), Some(3));
        assert_eq!(delivery.settled(), 3);
        assert_eq!(delivery.unsent(), None, "never sent once stale");
    }

    #[test]
    fn unconfirmed_is_requeried_then_abandoned() {
        let start = Instant::now();
        let mut delivery = Delivery::default();
        delivery.want(wanted(4, SystemTime::now()));
        delivery.sent(start);
        assert_eq!(delivery.deadline(), Some(start + CONFIRM_WITHIN));
        assert_eq!(delivery.overdue(start + secs(9)), Overdue::No);
        assert_eq!(delivery.overdue(start + secs(10)), Overdue::Requery);
        assert_eq!(delivery.deadline(), Some(start + secs(15)));
        assert_eq!(delivery.overdue(start + secs(14)), Overdue::No);
        assert_eq!(delivery.overdue(start + secs(15)), Overdue::Abandoned(4));
        assert_eq!(delivery.settled(), 4);
        assert_eq!(delivery.deadline(), None);
    }

    #[test]
    fn a_stale_want_is_never_sent() {
        let mut delivery = Delivery::default();
        delivery.want(wanted(5, SystemTime::now() - secs(3600)));
        assert_eq!(delivery.expire(SystemTime::now()), Some(5));
        assert_eq!(delivery.unsent(), None);
    }

    #[test]
    fn a_restart_does_not_replay_the_current_want() {
        let current = wanted(7, SystemTime::now());
        let mut delivery = Delivery::resume(5, Some(current));
        assert_eq!(delivery.settled(), 7);
        delivery.want(current);
        assert_eq!(delivery.unsent(), None);
        assert_eq!(Delivery::resume(5, None).settled(), 5);
    }
}
