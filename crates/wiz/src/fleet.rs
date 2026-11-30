//! All WiZ bulbs behind one socket: routes each datagram to its bulb, and
//! decides what to send when (discovery, push registration, polls, commands).
//! Pure: the socket loop in `driver` feeds it datagrams and the time.

use std::net::IpAddr;
use std::time::{Duration, Instant};

use lights_domain::{Lan, Mac, Observation, Wanted};

use crate::WizBulb;
use crate::bulb::{Now, Tracker};
use crate::discovery::Discovery;
use crate::inbound;
use crate::outbound::{self, Datagram, Target};

/// Push registrations lapse on the bulb; pywizlight renews them this often.
const REGISTER_EVERY: Duration = Duration::from_secs(20);

/// Every WiZ bulb in the home.
#[derive(Debug)]
pub(crate) struct Fleet {
    trackers: Vec<Tracker>,
    lan: Lan,
    discovery: Discovery,
    next_register: Instant,
    /// Our LAN address as bulbs should push to it; re-checked every round.
    phone_ip: Option<IpAddr>,
    /// Who we say we are when registering; fixed for the process.
    phone_mac: Mac,
}

impl Fleet {
    /// `bulbs`, none found yet, on `lan`; discovery and registration start
    /// at `now`.
    pub fn new(
        bulbs: impl IntoIterator<Item = WizBulb>,
        phone_mac: Mac,
        lan: Lan,
        now: Instant,
    ) -> Self {
        Self {
            trackers: bulbs.into_iter().map(Tracker::new).collect(),
            lan,
            discovery: Discovery::new(lan, now),
            next_register: now,
            phone_ip: None,
            phone_mac,
        }
    }

    /// The hub wants bulb `index` to be `wanted`.
    pub fn want(&mut self, index: usize, wanted: Wanted, now: Now) {
        if let Some(tracker) = self.trackers.get_mut(index) {
            tracker.want(wanted, now);
        }
    }

    /// A datagram arrived from `from`; it is read only if `from` is on the
    /// [`Lan`].
    pub fn heard(&mut self, from: IpAddr, datagram: &[u8], now: Now) {
        if !self.lan.contains(from) {
            return;
        }
        let Some(message) = inbound::parse(datagram) else {
            return;
        };
        // Replies to setPilot carry no MAC: the sender's address names the bulb.
        let index = match message.mac {
            Some(mac) => self.trackers.iter().position(|t| t.mac() == mac),
            None => self.trackers.iter().position(|t| t.address() == Some(from)),
        };
        // Whoever sent this owns `from` now, even a bulb we do not drive: any
        // other tracker that had it is stale, or its replies would be misrouted.
        for (other, tracker) in self.trackers.iter_mut().enumerate() {
            if Some(other) == index {
                tracker.heard(message.kind.clone(), from, now);
            } else {
                tracker.release(from);
            }
        }
    }

    /// Everything to send at `now`. `phone_ip` finds our own LAN address; it
    /// is asked once per registration round, so a DHCP change is picked up.
    pub fn due(&mut self, now: Now, phone_ip: impl FnOnce() -> Option<IpAddr>) -> Vec<Datagram> {
        let mut out = Vec::new();
        let round = now.mono >= self.next_register;
        if round {
            self.next_register = now.mono + REGISTER_EVERY;
            // Bulbs can push to us only on the LAN.
            self.phone_ip = phone_ip().filter(|ip| self.lan.contains(*ip));
        }
        let registration = self
            .phone_ip
            .map(|ip| outbound::register(ip, self.phone_mac));
        let mut missed = false;
        for tracker in &mut self.trackers {
            let register = tracker.take_register() || round;
            if let (true, Some(address), Some(payload)) =
                (register, tracker.address(), &registration)
            {
                out.push(Datagram {
                    to: Target::Bulb(address),
                    payload: payload.clone(),
                });
            }
            missed |= tracker.due(now, &mut out);
        }
        if missed {
            self.discovery.hurry(now.mono);
        }
        let all_online = self.trackers.iter().all(Tracker::is_online);
        out.extend(self.discovery.due(now.mono, all_online, self.phone_ip));
        out
    }

    /// When `due` next has something to send sooner than the socket loop's
    /// regular tick (a discovery sweep is paced at 10 ms).
    pub fn next_wake(&self) -> Option<Instant> {
        self.discovery.next_wake()
    }

    /// Sending to `to` failed with `reason`.
    pub fn send_failed(&mut self, to: Target, reason: &str) {
        for tracker in &mut self.trackers {
            let affected = match to {
                Target::Bulb(address) => tracker.address() == Some(address),
                Target::Broadcast => tracker.address().is_none(),
            };
            if affected {
                tracker.send_failed(reason);
            }
        }
    }

    /// What bulb `index` looks like now.
    pub fn observation(&self, index: usize) -> Option<Observation> {
        self.trackers.get(index).map(Tracker::observation)
    }
}

#[cfg(test)]
#[path = "fleet_tests.rs"]
mod tests;
