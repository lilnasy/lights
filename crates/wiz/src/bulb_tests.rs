//! The per-bulb rules from `docs/research/wiz.md` ("Reliability") and the
//! hub link's settlement contract, driven with synthetic time. Messages are
//! the shapes pywizlight's fake bulb sends.

use std::net::Ipv4Addr;

use lights_domain::{Brightness, Color, Kelvin, KelvinRange};

use super::*;
use crate::inbound;

const STEP: Duration = Duration::from_millis(250);
const MAC: &str = "a8bb5006033d";

fn wiz_bulb() -> WizBulb {
    WizBulb {
        mac: MAC.parse().unwrap(),
        kelvin: KelvinRange {
            warmest: Kelvin::new(2200).unwrap(),
            coolest: Kelvin::new(6500).unwrap(),
        },
    }
}

fn ip(last: u8) -> IpAddr {
    IpAddr::V4(Ipv4Addr::new(192, 0, 2, last))
}

fn warm(percent: u8) -> LightState {
    LightState {
        on: true,
        brightness: Brightness::new(percent).unwrap(),
        color: Color::White(Kelvin::new(2700).unwrap()),
    }
}

fn kind(json: &str) -> Kind {
    inbound::parse(json.as_bytes()).unwrap().kind
}

fn hello() -> Kind {
    kind(r#"{"method":"registration","env":"pro","result":{"mac":"a8bb5006033d","success":true}}"#)
}

fn pilot(dimming: u8) -> Kind {
    kind(&format!(
        r#"{{"method":"getPilot","env":"pro","result":{{"mac":"{MAC}","state":true,"sceneId":0,"temp":2700,"dimming":{dimming}}}}}"#
    ))
}

fn applied() -> Kind {
    kind(r#"{"method":"setPilot","env":"pro","result":{"success":true}}"#)
}

fn dim(percent: u8) -> String {
    format!(r#"{{"method":"setPilot","params":{{"dimming":{percent},"state":true}}}}"#)
}

/// Datagrams sent, as `(seconds since start, payload)`.
type Sent = Vec<(f64, String)>;

/// A bulb, a hub that numbers its wants, and a clock that only moves forward.
struct Bench {
    tracker: Tracker,
    start: Instant,
    now: Instant,
    generation: u64,
}

impl Bench {
    fn new() -> Self {
        let start = Instant::now();
        Self {
            tracker: Tracker::new(wiz_bulb()),
            start,
            now: start,
            generation: 0,
        }
    }

    fn found() -> Self {
        let mut bench = Self::new();
        bench.hear(hello(), ip(10));
        bench
    }

    /// Found and reported at 40 % warm white.
    fn known() -> Self {
        let mut bench = Self::found();
        bench.hear(pilot(40), ip(10));
        bench
    }

    fn now(&self) -> Now {
        Now {
            mono: self.now,
            wall: SystemTime::UNIX_EPOCH + self.now.duration_since(self.start),
        }
    }

    fn hear(&mut self, kind: Kind, from: IpAddr) {
        let now = self.now();
        self.tracker.heard(kind, from, now);
    }

    /// The hub wants `state` now; returns its generation.
    fn want(&mut self, state: LightState) -> u64 {
        self.generation += 1;
        let now = self.now();
        let wanted = Wanted {
            state,
            generation: self.generation,
            at: now.wall,
        };
        self.tracker.want(wanted, now);
        self.generation
    }

    fn settled(&self) -> u64 {
        self.tracker.observation().settled
    }

    /// Step the clock to `until` (seconds since start), collecting datagrams
    /// as `(seconds, payload)` and the times of misses.
    fn run_until(&mut self, until: f64) -> (Sent, Vec<f64>) {
        let (mut sent, mut misses) = (Vec::new(), Vec::new());
        while self.now <= self.start + Duration::from_secs_f64(until) {
            let mut out = Vec::new();
            let missed = self.tracker.due(self.now(), &mut out);
            let at = self.now.duration_since(self.start).as_secs_f64();
            if missed {
                misses.push(at);
            }
            for datagram in out {
                assert_eq!(datagram.to, Target::Bulb(self.tracker.address().unwrap()));
                sent.push((at, String::from_utf8(datagram.payload).unwrap()));
            }
            self.now += STEP;
        }
        self.now -= STEP;
        (sent, misses)
    }
}

fn times(sent: &[(f64, String)], method: &str) -> Vec<f64> {
    sent.iter()
        .filter(|(_, payload)| payload.contains(method))
        .map(|(at, _)| *at)
        .collect()
}

const NONE: [f64; 0] = [];

#[test]
fn unfound_bulb_sends_nothing_and_abandons_the_want_when_stale() {
    let mut bench = Bench::new();
    let generation = bench.want(warm(50));
    let (sent, misses) = bench.run_until(30.0);
    assert!(sent.is_empty() && misses.is_empty());
    assert_eq!(bench.settled(), 0, "still fresh at 30 s");
    bench.run_until(30.25);
    assert_eq!(bench.settled(), generation);
    let seen = bench.tracker.observation();
    assert!(!seen.online);
    assert_eq!(seen.note.as_deref(), Some("not found by discovery yet"));
}

#[test]
fn found_bulb_is_registered_and_polled_at_once() {
    let mut bench = Bench::found();
    assert!(bench.tracker.take_register());
    assert!(!bench.tracker.take_register());
    let (sent, _) = bench.run_until(0.0);
    assert_eq!(
        sent,
        [(0.0, r#"{"method":"getPilot","params":{}}"#.to_owned())]
    );
    let seen = bench.tracker.observation();
    assert!(!seen.online, "a discovery reply is not an answer");
    assert_eq!(seen.address, Some(ip(10)));
    assert_eq!(
        seen.note.as_deref(),
        Some("found at 192.0.2.10, waiting for its first answer")
    );
}

#[test]
fn a_report_brings_it_online() {
    let mut bench = Bench::found();
    bench.run_until(0.5);
    bench.hear(pilot(40), ip(10));
    let seen = bench.tracker.observation();
    assert!(seen.online);
    assert_eq!(seen.state, Some(warm(40)));
    assert_eq!(seen.note, None);
    assert_eq!(
        seen.last_seen,
        Some(SystemTime::UNIX_EPOCH + Duration::from_millis(500))
    );
    let (sent, misses) = bench.run_until(5.0);
    assert!(sent.is_empty(), "answered polls stop: {sent:?}");
    assert!(misses.is_empty());
}

#[test]
fn polls_only_after_thirty_quiet_seconds() {
    let mut bench = Bench::known();
    bench.run_until(20.0);
    bench.hear(pilot(41), ip(10)); // a push at 20 s
    let (sent, _) = bench.run_until(49.0);
    assert!(sent.is_empty(), "{sent:?}");
    let (sent, _) = bench.run_until(50.0);
    assert_eq!(times(&sent, "getPilot"), [50.0]);
}

#[test]
fn offline_after_three_misses_about_ninety_seconds() {
    let mut bench = Bench::known();
    let (sent, misses) = bench.run_until(92.75);
    assert_eq!(times(&sent, "getPilot")[..4], [30.0, 30.75, 31.5, 32.25]);
    assert_eq!(misses, [33.0, 63.0]);
    assert!(bench.tracker.observation().online);
    let (_, misses) = bench.run_until(93.0);
    assert_eq!(misses, [93.0]);
    let seen = bench.tracker.observation();
    assert!(!seen.online);
    assert_eq!(seen.state, Some(warm(40)), "the last report is kept");
    assert_eq!(
        seen.note.as_deref(),
        Some("no answer from 192.0.2.10 (3 unanswered requests)")
    );
}

#[test]
fn deaf_bulbs_are_named() {
    let mut bench = Bench::found();
    bench.run_until(70.0);
    bench.hear(hello(), ip(10));
    let seen = bench.tracker.observation();
    assert!(!seen.online);
    assert_eq!(
        seen.note.as_deref(),
        Some("answers discovery at 192.0.2.10 but not requests (deaf)")
    );
}

#[test]
fn a_reply_stops_resending_but_only_a_report_settles() {
    let mut bench = Bench::known();
    bench.run_until(1.0);
    let generation = bench.want(warm(80));
    let (sent, _) = bench.run_until(1.75);
    assert_eq!(sent, [(1.0, dim(80)), (1.75, dim(80))]);
    bench.hear(applied(), ip(10));
    let (sent, _) = bench.run_until(2.0);
    assert_eq!(times(&sent, "setPilot"), NONE);
    assert_eq!(times(&sent, "getPilot"), [1.75], "state is read back");
    assert_eq!(bench.settled(), 0, "a reply alone settles nothing");
    bench.hear(pilot(80), ip(10));
    assert_eq!(bench.settled(), generation);
    let (sent, misses) = bench.run_until(10.0);
    assert!(sent.is_empty() && misses.is_empty(), "{sent:?}");
}

#[test]
fn a_late_reply_does_not_cancel_a_newer_want() {
    let mut bench = Bench::known();
    let first = bench.want(warm(30));
    let (sent, _) = bench.run_until(0.25);
    assert_eq!(sent, [(0.0, dim(30))]);
    let second = bench.want(warm(80));
    assert_eq!(bench.settled(), first, "superseded");
    let (sent, _) = bench.run_until(0.25);
    assert_eq!(sent, [(0.25, dim(80))]);
    // The reply to 30 % arrives; the 80 % datagram was lost.
    bench.hear(applied(), ip(10));
    let (sent, _) = bench.run_until(1.0);
    assert_eq!(times(&sent, "setPilot"), NONE);
    bench.hear(pilot(30), ip(10));
    assert_eq!(bench.settled(), first);
    let (sent, _) = bench.run_until(1.25);
    assert_eq!(times(&sent, "setPilot"), [1.0], "80 % is sent again");
    assert!(sent.contains(&(1.0, dim(80))));
    bench.hear(pilot(80), ip(10));
    assert_eq!(bench.settled(), second);
    assert_eq!(bench.tracker.observation().state, Some(warm(80)));
}

#[test]
fn a_matching_push_settles_a_want() {
    let mut bench = Bench::known();
    let generation = bench.want(warm(80));
    bench.run_until(0.0);
    bench.hear(pilot(80), ip(10));
    assert_eq!(bench.settled(), generation);
    let (sent, _) = bench.run_until(5.0);
    assert!(sent.is_empty(), "{sent:?}");
    assert_eq!(bench.tracker.observation().state, Some(warm(80)));
}

#[test]
fn a_failed_round_waits_for_the_bulb_then_retries() {
    let mut bench = Bench::known();
    bench.want(warm(80));
    let (sent, misses) = bench.run_until(10.0);
    assert_eq!(times(&sent, "setPilot"), [0.0, 0.75, 1.5, 2.25]);
    assert_eq!(misses, [3.0]);
    bench.hear(pilot(40), ip(10));
    let (sent, _) = bench.run_until(11.0);
    assert_eq!(times(&sent, "setPilot"), [10.0, 10.75]);
}

#[test]
fn three_failed_rounds_abandon_the_want() {
    let mut bench = Bench::known();
    let generation = bench.want(warm(80));
    for round in 0..3 {
        let start = f64::from(round) * 4.0;
        bench.run_until(start);
        bench.hear(pilot(40), ip(10));
        let (_, misses) = bench.run_until(start + 3.0);
        assert_eq!(misses, [start + 3.0], "round {round}");
    }
    assert_eq!(bench.settled(), generation);
    bench.hear(pilot(40), ip(10));
    let (sent, _) = bench.run_until(20.0);
    assert_eq!(times(&sent, "setPilot"), NONE);
}

#[test]
fn commands_follow_the_bulb_to_its_new_address() {
    let mut bench = Bench::known();
    bench.want(warm(80));
    bench.run_until(4.0);
    bench.hear(hello(), ip(23));
    assert!(bench.tracker.take_register());
    let (sent, _) = bench.run_until(4.25);
    assert_eq!(bench.tracker.address(), Some(ip(23)));
    assert_eq!(times(&sent, "setPilot"), [4.0]);
    assert_eq!(times(&sent, "getPilot"), [4.0]);
}

#[test]
fn stale_wants_are_settled_and_never_sent() {
    let mut bench = Bench::known();
    bench.run_until(40.0);
    bench.generation = 5;
    let now = bench.now();
    let old = Wanted {
        state: warm(80),
        generation: 6,
        at: now.wall - Duration::from_secs(31),
    };
    bench.tracker.want(old, now);
    assert_eq!(bench.settled(), 6);
    let (sent, _) = bench.run_until(45.0);
    assert_eq!(times(&sent, "setPilot"), NONE);
}

#[test]
fn parked_wants_are_abandoned_when_stale() {
    let mut bench = Bench::found();
    let generation = bench.want(warm(80));
    bench.run_until(30.0);
    assert_eq!(bench.settled(), 0);
    bench.run_until(30.25);
    assert_eq!(bench.settled(), generation);
    bench.hear(pilot(40), ip(10));
    let (sent, _) = bench.run_until(35.0);
    assert_eq!(times(&sent, "setPilot"), NONE);
}

#[test]
fn brightness_and_power_keep_a_running_scene() {
    let mut bench = Bench::known();
    let scene = r#"{"method":"syncPilot","env":"pro","params":{"mac":"a8bb5006033d","state":true,"sceneId":4,"r":0,"g":0,"b":255,"c":0,"w":0,"dimming":60}}"#;
    bench.hear(kind(scene), ip(10));
    let seen = bench.tracker.observation().state.unwrap();
    assert_eq!(
        seen.color,
        warm(40).color,
        "the colour from before the scene"
    );
    // The hub changes only brightness of what it was shown.
    bench.want(LightState {
        brightness: Brightness::new(30).unwrap(),
        ..seen
    });
    let (sent, _) = bench.run_until(0.0);
    assert_eq!(sent, [(0.0, dim(30))]);
    // Off from the wall app, then On from HomeKit.
    bench.hear(
        kind(&scene.replace(r#""state":true"#, r#""state":false"#)),
        ip(10),
    );
    bench.want(seen);
    let (sent, _) = bench.run_until(0.0);
    let on = r#"{"method":"setPilot","params":{"state":true}}"#;
    assert_eq!(sent, [(0.0, on.to_owned())]);
}

#[test]
fn a_reboot_asks_for_registration_and_state() {
    let mut bench = Bench::known();
    bench.tracker.take_register();
    bench.run_until(5.0);
    bench.hear(
        kind(r#"{"method":"firstBeat","env":"pro","params":{"mac":"a8bb5006033d"}}"#),
        ip(10),
    );
    assert!(bench.tracker.take_register());
    let (sent, _) = bench.run_until(5.25);
    assert_eq!(times(&sent, "getPilot"), [5.0]);
}

#[test]
fn refusals_abandon_the_want_and_explain() {
    let mut bench = Bench::known();
    let generation = bench.want(warm(80));
    bench.run_until(0.0);
    let refusal =
        r#"{"method":"setPilot","env":"pro","error":{"code":-32602,"message":"Invalid params"}}"#;
    bench.hear(kind(refusal), ip(10));
    assert_eq!(bench.settled(), generation);
    let (sent, _) = bench.run_until(5.0);
    assert_eq!(times(&sent, "setPilot"), NONE);
    let note = bench.tracker.observation().note.unwrap();
    assert_eq!(note, "bulb refused setPilot: Invalid params (code -32602)");
}

#[test]
fn send_failures_show_until_the_next_answer() {
    let mut bench = Bench::known();
    bench.tracker.send_failed("No route to host");
    let note = bench.tracker.observation().note.unwrap();
    assert_eq!(note, "sending failed: No route to host");
    bench.hear(pilot(40), ip(10));
    assert_eq!(bench.tracker.observation().note, None);
}

#[test]
fn release_forgets_a_reused_address() {
    let mut bench = Bench::found();
    bench.tracker.release(ip(11));
    assert_eq!(bench.tracker.address(), Some(ip(10)));
    bench.tracker.release(ip(10));
    assert_eq!(bench.tracker.address(), None);
    let (sent, misses) = bench.run_until(10.0);
    assert!(sent.is_empty() && misses.is_empty());
}
