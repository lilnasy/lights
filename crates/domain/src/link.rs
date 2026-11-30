//! The channel pair between the hub and one bulb's driver.
//!
//! The hub publishes the full state it wants as a [`Wanted`]; only the newest
//! matters, so it is a `watch` value and publishing never blocks. The driver
//! applies it and publishes what it observes about the bulb, including which
//! wanted generation it has *settled* (delivered and confirmed, or given up
//! on). Until a want is settled the hub keeps showing it; once settled, the
//! hub believes the bulb's reported state again, even if it didn't change.
//! Drivers never decide what a light should be.

use std::net::IpAddr;
use std::time::{Duration, SystemTime};

use tokio::sync::watch;

use crate::light::LightState;

/// How long an undelivered want stays worth delivering. Older wants are
/// settled as abandoned: replaying "off" from an hour ago would undo a
/// power-cycle the user just did by hand.
pub const WANT_TTL: Duration = Duration::from_secs(30);

/// A state the hub wants a bulb to be in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Wanted {
    /// The full state to apply.
    pub state: LightState,
    /// Increases with every want for this light; never reused.
    pub generation: u64,
    /// When the hub decided it (not when a driver first saw it), so a
    /// restarted driver cannot mistake an old want for a fresh one.
    pub at: SystemTime,
}

impl Wanted {
    /// Still worth delivering at `now` (younger than [`WANT_TTL`]).
    pub fn is_fresh(&self, now: SystemTime) -> bool {
        now.duration_since(self.at)
            .map_or(true, |age| age <= WANT_TTL)
    }
}

/// What a driver currently knows about its bulb.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Observation {
    /// The bulb answered recently enough to be controlled.
    pub online: bool,
    /// The bulb's last reported state, if it ever reported one.
    pub state: Option<LightState>,
    /// The newest [`Wanted::generation`] the driver is finished with: the
    /// bulb confirmed it, or it was abandoned (stale, superseded, undeliverable).
    pub settled: u64,
    /// Where the bulb was last found on the LAN.
    pub address: Option<IpAddr>,
    /// When the bulb was last heard from.
    pub last_seen: Option<SystemTime>,
    /// One line on why the bulb is offline or degraded, for `lights doctor`.
    pub note: Option<String>,
}

/// The hub's side of a link.
#[derive(Debug)]
pub struct HubEnd {
    /// The newest want (`None` until the hub first wants something).
    pub want: watch::Sender<Option<Wanted>>,
    /// The driver's latest observation.
    pub observed: watch::Receiver<Observation>,
}

/// The driver's side of a link.
#[derive(Debug)]
pub struct DriverEnd {
    /// The newest want from the hub.
    pub want: watch::Receiver<Option<Wanted>>,
    /// Where the driver publishes observations.
    pub observed: watch::Sender<Observation>,
}

impl DriverEnd {
    /// Wait for the next want. `None` once the hub is gone. A want that is
    /// already stale when it arrives is still returned: the driver must
    /// settle it (as abandoned) so the hub stops showing it.
    pub async fn next_wanted(&mut self) -> Option<Wanted> {
        loop {
            self.want.changed().await.ok()?;
            if let Some(wanted) = *self.want.borrow_and_update() {
                return Some(wanted);
            }
        }
    }

    /// A second end on the same channels, for a restarted driver run. It
    /// does not see the current want as new: a restart must not replay it.
    pub fn fork(&self) -> Self {
        let mut want = self.want.clone();
        want.mark_unchanged();
        Self {
            want,
            observed: self.observed.clone(),
        }
    }
}

/// A connected hub/driver pair for one bulb.
pub fn link() -> (HubEnd, DriverEnd) {
    let (want_tx, want_rx) = watch::channel(None);
    let (observed_tx, observed_rx) = watch::channel(Observation::default());
    (
        HubEnd {
            want: want_tx,
            observed: observed_rx,
        },
        DriverEnd {
            want: want_rx,
            observed: observed_tx,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::light::{Brightness, Color, Kelvin};

    fn wanted(percent: u8, generation: u64) -> Wanted {
        let state = LightState {
            on: true,
            brightness: Brightness::new(percent).unwrap(),
            color: Color::White(Kelvin::new(2700).unwrap()),
        };
        Wanted {
            state,
            generation,
            at: SystemTime::now(),
        }
    }

    #[tokio::test]
    async fn driver_sees_only_the_newest_want() {
        let (hub, mut driver) = link();
        hub.want.send_replace(Some(wanted(10, 1)));
        hub.want.send_replace(Some(wanted(90, 2)));
        assert_eq!(driver.next_wanted().await.map(|w| w.generation), Some(2));
        drop(hub);
        assert_eq!(driver.next_wanted().await, None);
    }

    #[tokio::test]
    async fn a_fork_does_not_replay_the_current_want() {
        let (hub, driver) = link();
        hub.want.send_replace(Some(wanted(10, 1)));
        let mut restarted = driver.fork();
        hub.want.send_replace(Some(wanted(20, 2)));
        assert_eq!(restarted.next_wanted().await.map(|w| w.generation), Some(2));
    }

    #[test]
    fn wants_go_stale_after_the_ttl() {
        let mut old = wanted(10, 1);
        assert!(old.is_fresh(SystemTime::now()));
        old.at = SystemTime::now() - WANT_TTL - Duration::from_secs(1);
        assert!(!old.is_fresh(SystemTime::now()));
    }
}
