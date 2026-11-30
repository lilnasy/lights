//! Finding bulbs by MAC: a broadcast burst plus a unicast sweep.
//!
//! Some routers don't pass broadcasts to the bulbs, so discovery also sends
//! `getSystemConfig` to each host around us, which bulbs answer by unicast.
//! Replies carry `result.mac` and are handled like broadcast replies.
//!
//! The sweep covers the [`Lan`], but no more of it than the /24 holding our
//! own address: at one host per 10 ms, a /16 would take 11 minutes.
//!
//! Pure: time is passed in, datagrams are returned.

use std::collections::VecDeque;
use std::net::{IpAddr, Ipv4Addr};
use std::time::{Duration, Instant};

use lights_domain::Lan;

use crate::outbound::{DISCOVERY, Datagram, GET_SYSTEM_CONFIG, Target};

/// Regular broadcast rounds.
const BROADCAST_EVERY: Duration = Duration::from_secs(30);
/// Broadcasts per round, one per second (pywizlight rebroadcasts every
/// second while discovering).
const BURST: u8 = 3;
const BURST_GAP: Duration = Duration::from_secs(1);
/// Sweeps while any bulb is unfound or offline.
const SWEEP_EVERY: Duration = Duration::from_secs(30);
/// Sweeps while every bulb answers: a safety net for address changes.
const SWEEP_IDLE_EVERY: Duration = Duration::from_secs(300);
/// Between sweep datagrams: a /24 takes about 2.5 s and never goes out as
/// one burst.
const SWEEP_GAP: Duration = Duration::from_millis(10);

/// When and where to look for bulbs.
#[derive(Debug)]
pub(crate) struct Discovery {
    broadcasts: Broadcasts,
    sweep: Sweep,
}

impl Discovery {
    /// Discovery on `lan`, starting at `now`.
    pub fn new(lan: Lan, now: Instant) -> Self {
        Self {
            broadcasts: Broadcasts {
                next: now,
                left: BURST,
            },
            sweep: Sweep {
                lan,
                queue: VecDeque::new(),
                next_send: now,
                last_start: None,
                requested: false,
            },
        }
    }

    /// A bulb just went unanswered: look for it now.
    pub fn hurry(&mut self, now: Instant) {
        self.broadcasts.hurry(now);
        self.sweep.hurry();
    }

    /// What to send at `now`. `all_online` slows sweeping to the idle
    /// cadence; `own` is our LAN address, which places the sweep.
    pub fn due(&mut self, now: Instant, all_online: bool, own: Option<IpAddr>) -> Vec<Datagram> {
        let mut out = Vec::new();
        if self.broadcasts.due(now) {
            out.push(Datagram {
                to: Target::Broadcast,
                payload: DISCOVERY.to_vec(),
            });
        }
        out.extend(self.sweep.due(now, all_online, own));
        out
    }

    /// When the next sweep datagram is due, while a sweep runs: sooner than
    /// the socket loop's regular tick.
    pub fn next_wake(&self) -> Option<Instant> {
        (!self.sweep.queue.is_empty()).then_some(self.sweep.next_send)
    }
}

/// The hosts of `lan` in the /24 around `own`, except `own`. Without our
/// own address there is no telling where to sweep, so nothing is.
fn targets(lan: Lan, own: Option<IpAddr>) -> VecDeque<Ipv4Addr> {
    let Some(IpAddr::V4(own)) = own else {
        return VecDeque::new();
    };
    let around = Lan::new(Ipv4Addr::from(u32::from(own) & 0xffff_ff00), 24);
    let swept = around.and_then(|around| overlap(lan, around));
    let hosts = swept.into_iter().flat_map(Lan::hosts);
    hosts.filter(|ip| *ip != own).collect()
}

/// The addresses two networks share: the narrower one, if the wider holds it.
fn overlap(a: Lan, b: Lan) -> Option<Lan> {
    let (narrow, wide) = if a.prefix() >= b.prefix() {
        (a, b)
    } else {
        (b, a)
    };
    wide.contains(narrow.network().into()).then_some(narrow)
}

#[derive(Debug)]
struct Broadcasts {
    next: Instant,
    left: u8,
}

impl Broadcasts {
    /// Start a burst now, unless one is already under way.
    fn hurry(&mut self, now: Instant) {
        if self.left == BURST {
            self.next = self.next.min(now);
        }
    }

    fn due(&mut self, now: Instant) -> bool {
        if now < self.next {
            return false;
        }
        self.left = self.left.saturating_sub(1);
        if self.left == 0 {
            self.left = BURST;
            self.next = now + BROADCAST_EVERY;
        } else {
            self.next = now + BURST_GAP;
        }
        true
    }
}

#[derive(Debug)]
struct Sweep {
    lan: Lan,
    /// Hosts still to probe in the running sweep; empty when idle.
    queue: VecDeque<Ipv4Addr>,
    next_send: Instant,
    last_start: Option<Instant>,
    requested: bool,
}

impl Sweep {
    fn hurry(&mut self) {
        // A running sweep already covers the bulb.
        self.requested |= self.queue.is_empty();
    }

    fn due(&mut self, now: Instant, all_online: bool, own: Option<IpAddr>) -> Option<Datagram> {
        if self.queue.is_empty() && self.should_start(now, all_online) {
            self.requested = false;
            self.last_start = Some(now);
            self.queue = targets(self.lan, own);
        }
        if now < self.next_send {
            return None;
        }
        let host = self.queue.pop_front()?;
        self.next_send = now + SWEEP_GAP;
        Some(Datagram {
            to: Target::Bulb(IpAddr::V4(host)),
            payload: GET_SYSTEM_CONFIG.to_vec(),
        })
    }

    fn should_start(&self, now: Instant, all_online: bool) -> bool {
        let every = if all_online {
            SWEEP_IDLE_EVERY
        } else {
            SWEEP_EVERY
        };
        self.requested
            || self
                .last_start
                .is_none_or(|at| now.duration_since(at) >= every)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home() -> Lan {
        Lan::new(Ipv4Addr::new(192, 0, 2, 0), 24).unwrap()
    }

    const OWN: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 20));

    fn bulb(octets: [u8; 4]) -> Target {
        Target::Bulb(IpAddr::from(octets))
    }

    /// Every datagram from `from` to `to` seconds, calling `due` each
    /// millisecond, as `(millisecond, datagram)`.
    fn run(
        discovery: &mut Discovery,
        start: Instant,
        from: u64,
        to: u64,
        online: bool,
    ) -> Vec<(u64, Datagram)> {
        (from * 1000..=to * 1000)
            .flat_map(|ms| {
                let now = start + Duration::from_millis(ms);
                discovery
                    .due(now, online, Some(OWN))
                    .into_iter()
                    .map(move |d| (ms, d))
            })
            .collect()
    }

    fn sweep_starts(sent: &[(u64, Datagram)]) -> Vec<u64> {
        sent.iter()
            .filter(|(_, d)| d.to == bulb([192, 0, 2, 1]))
            .map(|(ms, _)| *ms)
            .collect()
    }

    #[test]
    fn a_sweep_covers_the_slash_24_but_us_at_a_steady_pace() {
        let start = Instant::now();
        let mut discovery = Discovery::new(home(), start);
        let sent = run(&mut discovery, start, 0, 3, false);
        let swept: Vec<_> = sent
            .iter()
            .filter(|(_, d)| d.payload == GET_SYSTEM_CONFIG)
            .collect();
        assert_eq!(swept.len(), 253);
        assert_eq!(swept[0].1.to, bulb([192, 0, 2, 1]));
        assert_eq!(swept[252].1.to, bulb([192, 0, 2, 254]));
        assert!(swept.iter().all(|(_, d)| d.to != Target::Bulb(OWN)));
        assert!(
            swept.windows(2).all(|pair| pair[1].0 - pair[0].0 >= 10),
            "paced"
        );
        assert_eq!(swept[252].0, 2520);
        let broadcasts: Vec<_> = sent
            .iter()
            .filter(|(_, d)| d.to == Target::Broadcast)
            .map(|(ms, _)| *ms)
            .collect();
        assert_eq!(broadcasts, [0, 1000, 2000]);
    }

    #[test]
    fn next_wake_paces_the_socket_loop() {
        let start = Instant::now();
        let mut discovery = Discovery::new(home(), start);
        assert_eq!(discovery.due(start, false, Some(OWN)).len(), 2);
        assert_eq!(discovery.next_wake(), Some(start + SWEEP_GAP));
        run(&mut discovery, start, 0, 3, false);
        assert_eq!(discovery.next_wake(), None, "idle between sweeps");
    }

    #[test]
    fn sweeps_every_thirty_seconds_until_all_answer_then_every_five_minutes() {
        let start = Instant::now();
        let mut discovery = Discovery::new(home(), start);
        let sent = run(&mut discovery, start, 0, 65, false);
        assert_eq!(sweep_starts(&sent), [0, 30_000, 60_000]);
        let sent = run(&mut discovery, start, 66, 400, true);
        assert_eq!(sweep_starts(&sent), [360_000]);
    }

    #[test]
    fn a_miss_sweeps_at_once_unless_a_sweep_is_running() {
        let start = Instant::now();
        let mut discovery = Discovery::new(home(), start);
        run(&mut discovery, start, 0, 10, true);
        discovery.hurry(start + Duration::from_secs(10));
        let sent = run(&mut discovery, start, 10, 12, true);
        assert_eq!(sweep_starts(&sent), [10_000]);
        discovery.hurry(start + Duration::from_secs(12));
        let sent = run(&mut discovery, start, 12, 20, true);
        assert_eq!(sweep_starts(&sent), [] as [u64; 0]);
    }

    /// Where the first sweep of `lan` goes when our address is `own`.
    fn first_sweep(lan: Lan, own: Option<IpAddr>) -> Vec<Target> {
        let start = Instant::now();
        let mut discovery = Discovery::new(lan, start);
        let sent = (0..300).flat_map(|step| discovery.due(start + SWEEP_GAP * step, false, own));
        let probes = sent.filter(|d| d.payload == GET_SYSTEM_CONFIG);
        probes.map(|d| d.to).collect()
    }

    #[test]
    fn a_wide_lan_is_swept_only_in_our_slash_24() {
        let wide = Lan::new(Ipv4Addr::new(198, 51, 0, 0), 16).unwrap();
        let own = IpAddr::from([198, 51, 100, 20]);
        let probes = first_sweep(wide, Some(own));
        assert_eq!(probes.len(), 253, "198.51.100.1-254 but us");
        assert_eq!(probes.first(), Some(&bulb([198, 51, 100, 1])));
        assert_eq!(probes.last(), Some(&bulb([198, 51, 100, 254])));
        assert!(!probes.contains(&Target::Bulb(own)));
        assert!(first_sweep(wide, Some(OWN)).is_empty(), "we are not on it");
    }

    #[test]
    fn a_narrow_lan_is_swept_whole() {
        let tiny = Lan::new(Ipv4Addr::new(192, 0, 2, 16), 30).unwrap();
        let probes = first_sweep(tiny, Some(OWN));
        assert_eq!(probes, [bulb([192, 0, 2, 17]), bulb([192, 0, 2, 18])]);
    }

    #[test]
    fn without_our_address_only_broadcasts_go_out() {
        assert!(first_sweep(home(), None).is_empty());
        let start = Instant::now();
        let sent = Discovery::new(home(), start).due(start, false, None);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].to, Target::Broadcast);
    }
}
