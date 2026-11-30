//! Discovery, push registration and routing across bulbs, with synthetic time.
//! Reply shapes are pywizlight's fake bulb's (`tests/fake_bulb.py`).

use std::net::Ipv4Addr;
use std::time::SystemTime;

use lights_domain::{Brightness, Color, Kelvin, KelvinRange, LightState};

use super::*;
use crate::outbound::{DISCOVERY, GET_SYSTEM_CONFIG};

const A: &str = "a8bb5006033d";
const B: &str = "a8bb50dc0e5f";
const APPLIED: &str = r#"{"method":"setPilot","env":"pro","result":{"success":true}}"#;

fn ip(last: u8) -> IpAddr {
    IpAddr::V4(Ipv4Addr::new(192, 0, 2, last))
}

fn phone() -> Option<IpAddr> {
    Some(ip(20))
}

fn hello(mac: &str) -> String {
    format!(r#"{{"method":"registration","env":"pro","result":{{"mac":"{mac}","success":true}}}}"#)
}

fn pilot(mac: &str) -> String {
    format!(
        r#"{{"method":"getPilot","env":"pro","result":{{"mac":"{mac}","state":true,"sceneId":0,"temp":2700,"dimming":40}}}}"#
    )
}

/// The LAN of the tests: 192.0.2.0/24.
fn lan() -> Lan {
    Lan::new(Ipv4Addr::new(192, 0, 2, 0), 24).unwrap()
}

struct Bench {
    fleet: Fleet,
    start: Instant,
    /// Sweep datagrams, kept apart: `(seconds, host)`.
    swept: Vec<(f64, IpAddr)>,
}

impl Bench {
    fn new(macs: &[&str]) -> Self {
        let start = Instant::now();
        let bulbs = macs.iter().map(|mac| WizBulb {
            mac: mac.parse().unwrap(),
            kelvin: KelvinRange {
                warmest: Kelvin::new(2200).unwrap(),
                coolest: Kelvin::new(6500).unwrap(),
            },
        });
        let fleet = Fleet::new(bulbs, "0123456789ab".parse().unwrap(), lan(), start);
        Self {
            fleet,
            start,
            swept: Vec::new(),
        }
    }

    fn at(&self, seconds: f64) -> Instant {
        self.start + Duration::from_secs_f64(seconds)
    }

    fn now(&self, seconds: f64) -> Now {
        Now {
            mono: self.at(seconds),
            wall: SystemTime::UNIX_EPOCH + Duration::from_secs_f64(seconds),
        }
    }

    fn hear(&mut self, seconds: f64, from: IpAddr, json: &str) {
        let now = self.now(seconds);
        self.fleet.heard(from, json.as_bytes(), now);
    }

    /// What is due at `seconds`, except sweep datagrams, which go to `swept`.
    fn due(&mut self, seconds: f64) -> Vec<(Target, String)> {
        let mut sent = Vec::new();
        for datagram in self.fleet.due(self.now(seconds), phone) {
            match datagram.to {
                Target::Bulb(host) if datagram.payload == GET_SYSTEM_CONFIG => {
                    self.swept.push((seconds, host));
                }
                to => sent.push((to, String::from_utf8(datagram.payload).unwrap())),
            }
        }
        sent
    }

    /// When sweeps began (192.0.2.1 probed), stepping 10 ms from `from` to
    /// `to` seconds; `answer` replies for bulb A at .10 whenever it is polled.
    fn sweep_starts(&mut self, from: f64, to: f64, answer: bool) -> Vec<f64> {
        self.swept.clear();
        let steps = ((to - from) * 100.0).round() as u32;
        for step in 0..=steps {
            let at = from + f64::from(step) / 100.0;
            let polled = self
                .due(at)
                .iter()
                .any(|(_, text)| text.contains("getPilot"));
            if answer && polled {
                self.hear(at, ip(10), &pilot(A));
            }
        }
        let first = ip(1);
        let starts = self.swept.iter().filter(|(_, host)| *host == first);
        starts.map(|(at, _)| (at * 100.0).round() / 100.0).collect()
    }

    /// Every datagram from `from` to `to` seconds, in 250 ms steps.
    fn run(&mut self, from: f64, to: f64) -> Vec<(f64, Target, String)> {
        let steps = ((to - from) / 0.25).round() as u32;
        let mut sent = Vec::new();
        for step in 0..=steps {
            let at = from + f64::from(step) * 0.25;
            sent.extend(self.due(at).into_iter().map(|(to, text)| (at, to, text)));
        }
        sent
    }
}

fn register_to(last: u8) -> String {
    format!(
        r#"{{"params":{{"phoneIp":"192.0.2.{last}","register":true,"phoneMac":"0123456789ab"}},"method":"registration"}}"#
    )
}

fn to_bulbs(sent: Vec<(Target, String)>) -> Vec<(Target, String)> {
    sent.into_iter()
        .filter(|(to, _)| *to != Target::Broadcast)
        .collect()
}

fn broadcasts(sent: &[(f64, Target, String)]) -> Vec<f64> {
    let discovery = String::from_utf8(DISCOVERY.to_vec()).unwrap();
    sent.iter()
        .filter(|(_, to, text)| *to == Target::Broadcast && *text == discovery)
        .map(|(at, _, _)| *at)
        .collect()
}

#[test]
fn discovery_bursts_every_thirty_seconds() {
    let mut bench = Bench::new(&[A]);
    let sent = bench.run(0.0, 70.0);
    assert_eq!(
        broadcasts(&sent),
        [0.0, 1.0, 2.0, 32.0, 33.0, 34.0, 64.0, 65.0, 66.0]
    );
    assert_eq!(sent.len(), 9, "nothing else while the bulb is unknown");
}

#[test]
fn a_discovered_bulb_is_registered_and_polled() {
    let mut bench = Bench::new(&[A]);
    bench.due(0.0);
    bench.hear(0.1, ip(10), &hello(A));
    let get_pilot = r#"{"method":"getPilot","params":{}}"#.to_owned();
    assert_eq!(
        bench.due(0.25),
        [
            (Target::Bulb(ip(10)), register_to(20)),
            (Target::Bulb(ip(10)), get_pilot)
        ]
    );
    bench.hear(0.3, ip(10), &pilot(A));
    let seen = bench.fleet.observation(0).unwrap();
    assert!(seen.online);
    assert_eq!(seen.address, Some(ip(10)));
    assert_eq!(
        seen.state.map(|state| state.brightness),
        Brightness::new(40)
    );
}

#[test]
fn registration_renews_every_twenty_seconds_with_a_fresh_address() {
    let mut bench = Bench::new(&[A]);
    bench.hear(0.0, ip(10), &hello(A));
    bench.due(0.0);
    bench.hear(0.0, ip(10), &pilot(A));
    for step in 1..80 {
        let now = bench.now(f64::from(step) * 0.25);
        let sent = bench.fleet.due(now, || panic!("address re-checked early"));
        let unicast = sent.iter().filter(|d| d.payload != GET_SYSTEM_CONFIG);
        assert!(
            unicast.clone().all(|d| d.to == Target::Broadcast),
            "{sent:?}"
        );
    }
    let mut sent = bench.fleet.due(bench.now(20.0), || Some(ip(21)));
    sent.retain(|d| d.payload != GET_SYSTEM_CONFIG);
    assert_eq!(
        sent,
        [Datagram {
            to: Target::Bulb(ip(10)),
            payload: register_to(21).into_bytes()
        }]
    );
}

#[test]
fn replies_without_a_mac_go_to_the_bulb_at_that_address() {
    let mut bench = Bench::new(&[A, B]);
    bench.hear(0.0, ip(10), &hello(A));
    bench.hear(0.0, ip(11), &hello(B));
    bench.hear(0.0, ip(10), &pilot(A));
    bench.hear(0.0, ip(11), &pilot(B));
    bench.due(0.0);
    let red = LightState {
        on: true,
        brightness: Brightness::MAX,
        color: Color::White(Kelvin::new(2700).unwrap()),
    };
    let wanted = Wanted {
        state: red,
        generation: 1,
        at: bench.now(1.0).wall,
    };
    bench.fleet.want(1, wanted, bench.now(1.0));
    bench.fleet.want(0, wanted, bench.now(1.0));
    let set = r#"{"method":"setPilot","params":{"dimming":100,"state":true}}"#;
    let sent = to_bulbs(bench.due(1.0));
    assert_eq!(
        sent,
        [
            (Target::Bulb(ip(10)), set.to_owned()),
            (Target::Bulb(ip(11)), set.to_owned())
        ]
    );
    bench.hear(1.1, ip(11), APPLIED);
    let sent = bench.run(1.25, 1.75);
    let to_b: Vec<_> = sent
        .iter()
        .filter(|(_, to, _)| *to == Target::Bulb(ip(11)))
        .collect();
    let to_a: Vec<_> = sent
        .iter()
        .filter(|(_, to, _)| *to == Target::Bulb(ip(10)))
        .collect();
    assert_eq!(to_b.len(), 1, "only B's refresh poll: {to_b:?}");
    assert!(to_b[0].2.contains("getPilot"));
    assert_eq!(to_a.len(), 1, "A still retries: {to_a:?}");
    assert!(to_a[0].2.contains("setPilot"));
    bench.hear(
        1.8,
        ip(11),
        &pilot(B).replace(r#""dimming":40"#, r#""dimming":100"#),
    );
    assert_eq!(bench.fleet.observation(1).unwrap().settled, 1);
    assert_eq!(bench.fleet.observation(0).unwrap().settled, 0);
}

#[test]
fn a_stranger_at_an_old_address_takes_it_over() {
    let mut bench = Bench::new(&[A]);
    bench.hear(0.0, ip(10), &hello(A));
    bench.hear(5.0, ip(10), &hello("a8bb50ffffff"));
    assert_eq!(bench.fleet.observation(0).unwrap().address, None);
    // A MAC-less reply from there is no longer taken for A's.
    bench.hear(5.0, ip(10), APPLIED);
    assert_eq!(
        bench.fleet.observation(0).unwrap().last_seen,
        Some(SystemTime::UNIX_EPOCH)
    );
}

#[test]
fn a_reused_address_moves_to_its_new_owner() {
    let mut bench = Bench::new(&[A, B]);
    bench.hear(0.0, ip(10), &hello(A));
    bench.hear(5.0, ip(10), &hello(B));
    assert_eq!(bench.fleet.observation(0).unwrap().address, None);
    assert_eq!(bench.fleet.observation(1).unwrap().address, Some(ip(10)));
}

#[test]
fn strangers_and_junk_are_ignored() {
    let mut bench = Bench::new(&[A]);
    bench.due(0.0);
    bench.hear(0.1, ip(30), &hello("a8bb50ffffff"));
    bench.hear(0.1, ip(31), "test");
    bench.hear(0.1, ip(32), APPLIED);
    assert!(bench.due(0.25).is_empty());
    assert_eq!(
        bench.fleet.observation(0).unwrap(),
        Bench::new(&[A]).fleet.observation(0).unwrap()
    );
    assert_eq!(bench.fleet.observation(1), None);
}

#[test]
fn a_miss_rediscovers_at_once() {
    let mut bench = Bench::new(&[A]);
    bench.due(0.0);
    bench.hear(0.1, ip(10), &hello(A));
    let sent = bench.run(0.25, 40.0);
    assert_eq!(
        broadcasts(&sent),
        [1.0, 2.0, 3.25, 4.25, 5.25, 33.25, 34.25, 35.25]
    );
}

#[test]
fn send_failures_are_noted_on_the_right_bulb() {
    let mut bench = Bench::new(&[A, B]);
    bench.hear(0.0, ip(10), &hello(A));
    bench.hear(0.0, ip(10), &pilot(A));
    bench
        .fleet
        .send_failed(Target::Bulb(ip(10)), "No route to host");
    bench
        .fleet
        .send_failed(Target::Broadcast, "Permission denied");
    let a = bench.fleet.observation(0).unwrap().note.unwrap();
    let b = bench.fleet.observation(1).unwrap().note.unwrap();
    assert_eq!(a, "sending failed: No route to host");
    assert_eq!(
        b,
        "not found by discovery yet; sending failed: Permission denied"
    );
}

fn system_config(mac: &str) -> String {
    format!(
        r#"{{"method":"getSystemConfig","env":"pro","result":{{"mac":"{mac}","homeId":653906,"moduleName":"ESP01_SHRGB_03","fwVersion":"1.25.0"}}}}"#
    )
}

#[test]
fn a_sweep_finds_bulbs_that_broadcasts_miss() {
    let mut bench = Bench::new(&[A]);
    assert_eq!(bench.sweep_starts(0.0, 3.0, false), [0.0]);
    assert_eq!(bench.swept.len(), 253, "192.0.2.1-254 but us");
    assert!(bench.swept.iter().all(|(_, host)| *host != ip(20)));
    bench.hear(3.0, ip(10), &system_config(A));
    let get_pilot = r#"{"method":"getPilot","params":{}}"#.to_owned();
    assert_eq!(
        bench.due(3.01),
        [
            (Target::Bulb(ip(10)), register_to(20)),
            (Target::Bulb(ip(10)), get_pilot)
        ]
    );
}

#[test]
fn sweeps_pace_the_socket_loop() {
    let mut bench = Bench::new(&[A]);
    bench.due(0.0);
    assert_eq!(bench.fleet.next_wake(), Some(bench.at(0.01)));
}

#[test]
fn sweeps_every_thirty_seconds_until_every_bulb_answers() {
    let mut bench = Bench::new(&[A, B]);
    bench.hear(0.0, ip(10), &hello(A));
    bench.hear(0.0, ip(10), &pilot(A));
    let starts = bench.sweep_starts(0.0, 65.0, true);
    assert_eq!(starts, [0.0, 30.0, 60.0], "B is still unfound");
    let mut bench = Bench::new(&[A]);
    bench.hear(0.0, ip(10), &hello(A));
    bench.hear(0.0, ip(10), &pilot(A));
    assert_eq!(
        bench.sweep_starts(0.0, 65.0, true),
        [0.0],
        "next one at 300 s"
    );
}

#[test]
fn a_miss_sweeps_at_once_even_when_all_answered() {
    let mut bench = Bench::new(&[A]);
    bench.hear(0.0, ip(10), &hello(A));
    bench.hear(0.0, ip(10), &pilot(A));
    assert_eq!(bench.sweep_starts(0.0, 40.0, false), [0.0, 33.0]);
}

#[test]
fn datagrams_from_outside_the_lan_are_dropped_unread() {
    let mut bench = Bench::new(&[A]);
    bench.due(0.0);
    let stranger = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 5));
    bench.hear(0.1, stranger, &hello(A));
    bench.hear(0.1, stranger, &pilot(A));
    assert!(bench.due(0.25).is_empty(), "nothing goes to {stranger}");
    assert_eq!(
        bench.fleet.observation(0),
        Bench::new(&[A]).fleet.observation(0)
    );
}

#[test]
fn an_own_address_outside_the_lan_is_never_registered() {
    let mut bench = Bench::new(&[A]);
    bench.hear(0.0, ip(10), &hello(A));
    let elsewhere = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 7));
    let sent = bench.fleet.due(bench.now(0.0), || Some(elsewhere));
    assert!(
        sent.iter()
            .all(|d| !String::from_utf8_lossy(&d.payload).contains("register\":true"))
    );
    assert!(sent.iter().any(|d| d.payload == crate::outbound::GET_PILOT));
}
