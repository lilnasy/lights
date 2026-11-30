//! Keep a subsystem running: a failure is logged and the subsystem retried
//! with exponential backoff. Nothing here ever ends the daemon.

use std::future::Future;
use std::io;
use std::time::{Duration, Instant};

use crate::log;

const FIRST_DELAY: Duration = Duration::from_secs(1);
const MAX_DELAY: Duration = Duration::from_secs(60);
/// A run this long was healthy: the next failure starts the backoff afresh.
const HEALTHY_RUN: Duration = Duration::from_secs(120);

/// Delays between restarts: 1 s, 2 s, 4 s ... 60 s.
#[derive(Debug)]
pub struct Backoff {
    next: Duration,
}

impl Default for Backoff {
    fn default() -> Self {
        Self { next: FIRST_DELAY }
    }
}

impl Backoff {
    /// How long to wait after a run that lasted `ran`.
    pub fn after(&mut self, ran: Duration) -> Duration {
        if ran >= HEALTHY_RUN {
            self.next = FIRST_DELAY;
        }
        let delay = self.next;
        self.next = (self.next * 2).min(MAX_DELAY);
        delay
    }
}

/// Run `attempt` forever, restarting it whenever it ends.
pub async fn supervise<F, Fut>(name: &str, mut attempt: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = io::Result<()>>,
{
    let mut backoff = Backoff::default();
    loop {
        log::event(name, "starting");
        let started = Instant::now();
        let outcome = attempt().await;
        let delay = backoff.after(started.elapsed());
        let why = match outcome {
            Ok(()) => "stopped".to_owned(),
            Err(e) => format!("failed: {e}"),
        };
        log::event(name, format!("{why}; restarting in {}s", delay.as_secs()));
        tokio::time::sleep(delay).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doubles_up_to_a_minute_and_resets_after_a_healthy_run() {
        let mut backoff = Backoff::default();
        let quick = Duration::from_millis(10);
        let delays: Vec<u64> = (0..8).map(|_| backoff.after(quick).as_secs()).collect();
        assert_eq!(delays, [1, 2, 4, 8, 16, 32, 60, 60]);
        assert_eq!(backoff.after(HEALTHY_RUN).as_secs(), 1);
        assert_eq!(backoff.after(quick).as_secs(), 2);
    }
}
