//! One bulb, as the driver knows it: where it is, whether it answers, what it
//! last reported, and the wanted state being delivered to it. Pure: time is
//! passed in and datagrams are returned, so every rule here is unit-tested.

use std::net::IpAddr;
use std::time::{Duration, Instant, SystemTime};

use lights_domain::{LightState, Mac, Observation, Wanted};

use crate::WizBulb;
use crate::attempts::Attempts;
use crate::delivery::{Delivery, Step};
use crate::inbound::{Kind, PilotFields};
use crate::mapping::Report;
use crate::outbound::{Datagram, GET_PILOT, Target};

/// Poll when the bulb has not reported its light for this long.
const POLL_AFTER: Duration = Duration::from_secs(30);
/// Consecutive unanswered exchanges before the bulb counts as offline (~90 s
/// of polling at [`POLL_AFTER`]).
const OFFLINE_AFTER: u8 = 3;

/// The current time: monotonic for timers, wall-clock for observations.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Now {
    /// For timers.
    pub mono: Instant,
    /// For `Observation::last_seen` and the freshness of wants.
    pub wall: SystemTime,
}

/// Everything the driver tracks about one bulb.
#[derive(Debug)]
pub(crate) struct Tracker {
    bulb: WizBulb,
    address: Option<IpAddr>,
    state: Option<LightState>,
    last_seen: Option<SystemTime>,
    last_report: Option<Instant>,
    last_poll: Option<Instant>,
    poll: Option<Attempts>,
    command: Option<Delivery>,
    /// The newest want generation that is confirmed or abandoned.
    settled: u64,
    misses: u8,
    online: bool,
    /// It answered discovery since it last answered a unicast request.
    hello_since_answer: bool,
    trouble: Option<String>,
    refresh: bool,
    register: bool,
}

impl Tracker {
    /// A bulb not found yet.
    pub fn new(bulb: WizBulb) -> Self {
        Self {
            bulb,
            address: None,
            state: None,
            last_seen: None,
            last_report: None,
            last_poll: None,
            poll: None,
            command: None,
            settled: 0,
            misses: 0,
            online: false,
            hello_since_answer: false,
            trouble: None,
            refresh: false,
            register: false,
        }
    }

    /// Its hardware address.
    pub fn mac(&self) -> Mac {
        self.bulb.mac
    }

    /// Whether it answers well enough to be controlled.
    pub fn is_online(&self) -> bool {
        self.online
    }

    /// Where it was last found.
    pub fn address(&self) -> Option<IpAddr> {
        self.address
    }

    /// The hub wants `wanted`: deliver it, abandoning any older want. A want
    /// that is already stale is settled at once and never sent.
    pub fn want(&mut self, wanted: Wanted, now: Now) {
        self.finish();
        if wanted.is_fresh(now.wall) {
            self.command = Some(Delivery::new(wanted));
        } else {
            self.settled = self.settled.max(wanted.generation);
        }
    }

    /// The bulb sent `kind` from `from`.
    pub fn heard(&mut self, kind: Kind, from: IpAddr, now: Now) {
        self.last_seen = Some(now.wall);
        self.relocate(from);
        match kind {
            Kind::Pilot(pilot) => self.reported(&pilot, now.mono),
            Kind::Hello { booted } => self.hello(booted),
            Kind::Applied => self.applied(),
            Kind::Refused { method, reason } => self.refused(method.as_deref(), &reason),
        }
    }

    /// Another bulb now answers at `address`; this one is elsewhere.
    pub fn release(&mut self, address: IpAddr) {
        if self.address == Some(address) {
            self.address = None;
            self.poll = None;
            if let Some(delivery) = &mut self.command {
                delivery.pause();
            }
        }
    }

    /// Whether it needs a push registration now (new address, or rebooted).
    pub fn take_register(&mut self) -> bool {
        std::mem::take(&mut self.register)
    }

    /// Something could not be sent to it.
    pub fn send_failed(&mut self, reason: &str) {
        self.trouble = Some(format!("sending failed: {reason}"));
    }

    /// Datagrams due at `now` go to `out`; true when an exchange just went
    /// unanswered (the bulb may have moved: time to rediscover).
    pub fn due(&mut self, now: Now, out: &mut Vec<Datagram>) -> bool {
        if self
            .command
            .is_some_and(|delivery| !delivery.is_fresh(now.wall))
        {
            self.finish();
        }
        let Some(address) = self.address else {
            return false;
        };
        let to = Target::Bulb(address);
        let missed_poll = self.poll_due(now.mono, to, out);
        let missed_command = self.command_due(now.mono, to, out);
        missed_poll || missed_command
    }

    /// What to tell the hub.
    pub fn observation(&self) -> Observation {
        Observation {
            online: self.online,
            state: self.state,
            settled: self.settled,
            address: self.address,
            last_seen: self.last_seen,
            note: self.note(),
        }
    }

    fn relocate(&mut self, from: IpAddr) {
        if self.address == Some(from) {
            return;
        }
        self.address = Some(from);
        self.register = true;
        self.refresh = true;
        if let Some(delivery) = &mut self.command {
            delivery.retry();
        }
    }

    /// The want being delivered is confirmed or abandoned.
    fn finish(&mut self) {
        if let Some(delivery) = self.command.take() {
            self.settled = self.settled.max(delivery.generation());
        }
    }

    /// It answered a unicast request or pushed to us: it is reachable.
    fn answered(&mut self) {
        self.misses = 0;
        self.online = true;
        self.hello_since_answer = false;
        self.trouble = None;
        if let Some(delivery) = &mut self.command {
            delivery.retry_when_idle();
        }
    }

    fn reported(&mut self, pilot: &PilotFields, now: Instant) {
        self.answered();
        self.state = Some(Report::from_pilot(pilot).state(self.state));
        self.last_report = Some(now);
        self.poll = None;
        self.refresh = false;
        if self
            .command
            .is_some_and(|delivery| delivery.is_confirmed_by(pilot))
        {
            self.finish();
        }
    }

    /// Discovery replies prove the bulb is there, not that it hears unicast,
    /// so they do not reset misses.
    fn hello(&mut self, booted: bool) {
        self.hello_since_answer = true;
        if booted {
            self.register = true;
            self.refresh = true;
            if let Some(delivery) = &mut self.command {
                delivery.retry();
            }
        }
    }

    /// A `setPilot` reply, possibly to an older command: stop resending and
    /// read the state back; the report settles or restarts the delivery.
    fn applied(&mut self) {
        self.answered();
        self.refresh = true;
        if let Some(delivery) = &mut self.command {
            delivery.replied();
        }
    }

    /// A refused `setPilot` cannot be delivered: abandon it.
    fn refused(&mut self, method: Option<&str>, reason: &str) {
        self.answered();
        if method.is_none_or(|method| method == "setPilot") {
            self.finish();
        }
        let method = method.unwrap_or("a request");
        self.trouble = Some(format!("bulb refused {method}: {reason}"));
    }

    fn poll_due(&mut self, now: Instant, to: Target, out: &mut Vec<Datagram>) -> bool {
        if self.poll.is_none() && self.should_poll(now) {
            self.poll = Some(Attempts::new(now));
            self.last_poll = Some(now);
            self.refresh = false;
        }
        let Some(poll) = &mut self.poll else {
            return false;
        };
        if poll.expired(now) {
            self.poll = None;
            self.miss();
            return true;
        }
        if poll.send_due(now) {
            out.push(Datagram {
                to,
                payload: GET_PILOT.to_vec(),
            });
        }
        false
    }

    fn should_poll(&self, now: Instant) -> bool {
        let stale = |at: Option<Instant>| at.is_none_or(|at| now.duration_since(at) >= POLL_AFTER);
        self.refresh || (stale(self.last_report) && stale(self.last_poll))
    }

    fn command_due(&mut self, now: Instant, to: Target, out: &mut Vec<Datagram>) -> bool {
        let Some(delivery) = &mut self.command else {
            return false;
        };
        match delivery.step(now, self.state, self.bulb.kelvin) {
            Step::Idle => false,
            Step::Send(setting) => {
                out.push(Datagram {
                    to,
                    payload: setting.request(),
                });
                false
            }
            Step::Missed { exhausted } => {
                if exhausted {
                    self.finish();
                }
                self.miss();
                true
            }
            Step::Abandon => {
                self.finish();
                false
            }
        }
    }

    fn miss(&mut self) {
        self.misses = self.misses.saturating_add(1);
        if self.misses >= OFFLINE_AFTER {
            self.online = false;
        }
    }

    fn note(&self) -> Option<String> {
        let status = match self.address {
            Some(ip) => self.status(ip),
            None => Some("not found by discovery yet".to_owned()),
        };
        match (status, &self.trouble) {
            (Some(status), Some(trouble)) => Some(format!("{status}; {trouble}")),
            (status, trouble) => status.or_else(|| trouble.clone()),
        }
    }

    fn status(&self, ip: IpAddr) -> Option<String> {
        let misses = self.misses;
        if self.online {
            (misses > 0).then(|| format!("{misses} unanswered request(s) to {ip}"))
        } else if misses == 0 {
            Some(format!("found at {ip}, waiting for its first answer"))
        } else if self.hello_since_answer {
            Some(format!("answers discovery at {ip} but not requests (deaf)"))
        } else {
            Some(format!(
                "no answer from {ip} ({misses} unanswered requests)"
            ))
        }
    }
}

#[cfg(test)]
#[path = "bulb_tests.rs"]
mod tests;
