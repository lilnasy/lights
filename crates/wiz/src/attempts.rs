//! Retry timing for one request over lossy Wi-Fi: a few copies of the same
//! datagram over a short window, stopping as soon as the caller has its answer
//! (the caller simply drops the [`Attempts`]).

use std::time::{Duration, Instant};

/// Copies of a request sent before giving up.
const SENDS: u32 = 4;
/// Time between copies: sends at 0, 0.75, 1.5 and 2.25 s.
const GAP: Duration = Duration::from_millis(750);
/// How long an exchange may stay unanswered before it counts as a miss.
const WINDOW: Duration = Duration::from_secs(3);

/// The progress of one request/answer exchange.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Attempts {
    started: Instant,
    sent: u32,
}

impl Attempts {
    /// An exchange starting `now`, nothing sent yet.
    pub fn new(now: Instant) -> Self {
        Self {
            started: now,
            sent: 0,
        }
    }

    /// Whether another copy is due at `now`; counts it as sent when it is.
    pub fn send_due(&mut self, now: Instant) -> bool {
        let due = self.sent < SENDS && now >= self.next_send();
        if due {
            self.sent += 1;
        }
        due
    }

    /// Whether the exchange went unanswered.
    pub fn expired(&self, now: Instant) -> bool {
        now >= self.deadline()
    }

    /// When something next happens: the next copy, or the end of the window.
    pub fn next_wake(&self) -> Instant {
        if self.sent < SENDS {
            self.next_send()
        } else {
            self.deadline()
        }
    }

    fn next_send(&self) -> Instant {
        self.started + GAP * self.sent
    }

    fn deadline(&self) -> Instant {
        self.started + WINDOW
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn four_copies_then_a_miss_at_three_seconds() {
        let start = Instant::now();
        let at = |millis| start + Duration::from_millis(millis);
        let mut attempts = Attempts::new(start);
        let sent: Vec<u64> = (0..=3000)
            .step_by(250)
            .filter(|&millis| attempts.send_due(at(millis)))
            .collect();
        assert_eq!(sent, [0, 750, 1500, 2250]);
        assert!(!attempts.expired(at(2999)));
        assert!(attempts.expired(at(3000)));
        assert_eq!(attempts.next_wake(), at(3000));
    }

    #[test]
    fn next_wake_is_the_next_copy() {
        let start = Instant::now();
        let mut attempts = Attempts::new(start);
        assert_eq!(attempts.next_wake(), start);
        assert!(attempts.send_due(start));
        assert_eq!(attempts.next_wake(), start + GAP);
        assert!(!attempts.send_due(start + GAP / 2));
    }
}
