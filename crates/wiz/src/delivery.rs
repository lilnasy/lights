//! One wanted state on its way to a bulb, until it is settled.
//!
//! A delivery is a few *rounds*; each round sends the same `setPilot` a few
//! times ([`Attempts`]). A `setPilot` reply only ends the round: replies carry
//! no id, so a late one may answer an older command. The delivery is settled
//! only by a reported state that matches what was sent, or abandoned when it
//! goes stale, is superseded, or runs out of rounds. Pure: time is passed in.

use std::time::{Instant, SystemTime};

use lights_domain::{KelvinRange, LightState, Wanted};

use crate::attempts::Attempts;
use crate::inbound::PilotFields;
use crate::mapping;
use crate::outbound::Setting;

/// Rounds before a want is abandoned as undeliverable.
const MAX_ROUNDS: u8 = 3;

/// What a delivery needs done now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    /// Nothing.
    Idle,
    /// Send this.
    Send(Setting),
    /// The round went unanswered; `exhausted` when it was the last one.
    Missed {
        /// No rounds left: abandon the want.
        exhausted: bool,
    },
    /// Out of rounds without confirmation: abandon the want.
    Abandon,
}

/// A want being delivered.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Delivery {
    wanted: Wanted,
    /// What the latest round sent; reports are checked against it.
    sent: Option<Setting>,
    round: Option<Attempts>,
    rounds: u8,
    /// Start a new round as soon as the bulb can be reached.
    ready: bool,
}

impl Delivery {
    /// Start delivering `wanted`.
    pub fn new(wanted: Wanted) -> Self {
        Self {
            wanted,
            sent: None,
            round: None,
            rounds: 0,
            ready: true,
        }
    }

    /// The hub's generation for this want.
    pub fn generation(&self) -> u64 {
        self.wanted.generation
    }

    /// Still worth delivering at `now`.
    pub fn is_fresh(&self, now: SystemTime) -> bool {
        self.wanted.is_fresh(now)
    }

    /// Whether `pilot` shows the latest round's setting took effect.
    pub fn is_confirmed_by(&self, pilot: &PilotFields) -> bool {
        self.sent.is_some_and(|sent| sent.is_confirmed_by(pilot))
    }

    /// The bulb can be reached again (new address, reboot): try again.
    pub fn retry(&mut self) {
        self.ready = true;
    }

    /// The bulb answered something: a stopped delivery tries again (if it
    /// still needs to, the answer did not confirm it).
    pub fn retry_when_idle(&mut self) {
        self.ready |= self.round.is_none();
    }

    /// A `setPilot` reply arrived: stop resending and wait for a report.
    pub fn replied(&mut self) {
        self.round = None;
        self.ready = false;
    }

    /// The bulb's address is gone: stop the round until it is found.
    pub fn pause(&mut self) {
        self.round = None;
    }

    /// Advance to `now`. A new round's setting is worked out from `reported`,
    /// the bulb's latest known state, so only what differs is sent.
    pub fn step(&mut self, now: Instant, reported: Option<LightState>, range: KelvinRange) -> Step {
        if self.round.is_none() && self.ready {
            if self.rounds >= MAX_ROUNDS {
                return Step::Abandon;
            }
            self.sent = Some(mapping::setting(self.wanted.state, reported, range));
            self.round = Some(Attempts::new(now));
            self.rounds += 1;
            self.ready = false;
        }
        let (Some(round), Some(sent)) = (&mut self.round, self.sent) else {
            return Step::Idle;
        };
        if round.expired(now) {
            self.round = None;
            let exhausted = self.rounds >= MAX_ROUNDS;
            return Step::Missed { exhausted };
        }
        if round.send_due(now) {
            Step::Send(sent)
        } else {
            Step::Idle
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use lights_domain::{Brightness, Color, Kelvin};

    use super::*;
    use crate::outbound::Dimming;

    const RANGE: KelvinRange = KelvinRange {
        warmest: kelvin(2200),
        coolest: kelvin(6500),
    };

    const fn kelvin(value: u16) -> Kelvin {
        match Kelvin::new(value) {
            Some(kelvin) => kelvin,
            None => panic!(),
        }
    }

    fn warm(percent: u8) -> LightState {
        LightState {
            on: true,
            brightness: Brightness::new(percent).unwrap(),
            color: Color::White(kelvin(2700)),
        }
    }

    fn delivery(percent: u8) -> Delivery {
        Delivery::new(Wanted {
            state: warm(percent),
            generation: 7,
            at: SystemTime::UNIX_EPOCH,
        })
    }

    fn reported(percent: u8) -> PilotFields {
        PilotFields {
            state: Some(true),
            dimming: Some(f64::from(percent)),
            temp: Some(2700.0),
            ..PilotFields::default()
        }
    }

    /// Steps every 250 ms from `start` for `seconds`, keeping what happened.
    fn run(delivery: &mut Delivery, start: Instant, seconds: u64) -> Vec<Step> {
        (0..=seconds * 4)
            .map(|quarter| start + Duration::from_millis(quarter * 250))
            .map(|now| delivery.step(now, Some(warm(40)), RANGE))
            .filter(|step| *step != Step::Idle)
            .collect()
    }

    #[test]
    fn sends_only_what_changed_and_settles_on_a_matching_report() {
        let mut delivery = delivery(80);
        let start = Instant::now();
        let dim = Step::Send(Setting::Dim {
            dimming: Dimming::from(Brightness::new(80).unwrap()),
        });
        assert_eq!(delivery.step(start, Some(warm(40)), RANGE), dim);
        assert!(!delivery.is_confirmed_by(&reported(40)));
        assert!(delivery.is_confirmed_by(&reported(80)));
    }

    #[test]
    fn three_unanswered_rounds_then_abandon() {
        let mut delivery = delivery(80);
        let start = Instant::now();
        let first = run(&mut delivery, start, 3);
        assert_eq!(first.len(), 5, "{first:?}");
        assert_eq!(first[4], Step::Missed { exhausted: false });
        delivery.retry_when_idle();
        run(&mut delivery, start + Duration::from_secs(10), 3);
        delivery.retry();
        let last = run(&mut delivery, start + Duration::from_secs(20), 3);
        assert_eq!(last.last(), Some(&Step::Missed { exhausted: true }));
        delivery.retry();
        assert_eq!(
            delivery.step(start + Duration::from_secs(30), None, RANGE),
            Step::Abandon
        );
    }

    #[test]
    fn a_reply_ends_the_round_but_waits_for_a_report() {
        let mut delivery = delivery(80);
        let start = Instant::now();
        delivery.step(start, None, RANGE);
        delivery.replied();
        assert!(
            run(&mut delivery, start, 10).is_empty(),
            "no resend, no miss"
        );
        delivery.retry_when_idle();
        let later = start + Duration::from_secs(11);
        assert!(matches!(
            delivery.step(later, Some(warm(40)), RANGE),
            Step::Send(_)
        ));
    }

    #[test]
    fn a_paused_delivery_waits_for_the_bulb() {
        let mut delivery = delivery(80);
        let start = Instant::now();
        delivery.step(start, None, RANGE);
        delivery.pause();
        assert!(run(&mut delivery, start, 5).is_empty());
        delivery.retry();
        assert!(matches!(delivery.step(start, None, RANGE), Step::Send(_)));
        assert_eq!(delivery.generation(), 7);
    }
}
