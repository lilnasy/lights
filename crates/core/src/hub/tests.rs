//! Hub behaviour with real `lights_domain::link` pairs standing in for the
//! drivers: no sockets, no bulbs.

use std::time::{Duration, SystemTime};

use lights_domain::{Brightness, DriverEnd, Hue, Kelvin, Saturation, link};

use super::*;
use crate::home::tests::example;

/// A hub over every light in the example home, with the driver ends and the HomeKit queue.
pub(crate) struct Rig {
    pub hub: Arc<Hub>,
    pub drivers: BTreeMap<LightId, DriverEnd>,
    pub events: mpsc::Receiver<Notification>,
}

impl Rig {
    pub fn new() -> Self {
        let (notify, events) = mpsc::channel(64);
        let mut drivers = BTreeMap::new();
        let home = Arc::new(example());
        let links = home
            .lights()
            .iter()
            .map(|fixture| {
                let (hub, driver) = link();
                drivers.insert(fixture.id().clone(), driver);
                (fixture.id().clone(), hub)
            })
            .collect();
        Self {
            hub: Hub::new(home, links, notify),
            drivers,
            events,
        }
    }

    /// The driver reports `state`, reachable or not, settling nothing new.
    pub fn observe(&self, light: &LightId, online: bool, state: Option<LightState>) {
        self.drivers[light].observed.send_modify(|observation| {
            observation.online = online;
            observation.state = state;
        });
    }

    /// The driver is finished with wants up to `generation`; the bulb is in `state`.
    pub fn settle(&self, light: &LightId, state: LightState, generation: u64) {
        self.drivers[light].observed.send_replace(Observation {
            online: true,
            state: Some(state),
            settled: generation,
            ..Observation::default()
        });
    }

    /// What the driver was last asked for.
    pub fn wanted(&self, light: &LightId) -> Option<LightState> {
        self.drivers[light].want.borrow().map(|wanted| wanted.state)
    }

    /// The generation of the driver's newest want.
    pub fn generation(&self, light: &LightId) -> Option<u64> {
        self.drivers[light]
            .want
            .borrow()
            .map(|wanted| wanted.generation)
    }

    /// Show HomeKit the light's current values, discarding the notifications.
    pub fn prime(&mut self, light: &LightId) {
        self.hub.lights[light].online_record().unwrap().show();
        self.drain();
    }

    /// Every queued notification.
    pub fn drain(&mut self) -> Vec<Notification> {
        std::iter::from_fn(|| self.events.try_recv().ok()).collect()
    }

    /// The next notification, or `None` if nothing comes.
    async fn next(&mut self) -> Option<Notification> {
        tokio::time::timeout(Duration::from_secs(1), self.events.recv())
            .await
            .ok()
            .flatten()
    }
}

pub(crate) fn lit(percent: u8, color: Color) -> LightState {
    LightState {
        on: true,
        brightness: Brightness::new(percent).unwrap(),
        color,
    }
}

pub(crate) fn white(kelvin: u16) -> Color {
    Color::White(Kelvin::new(kelvin).unwrap())
}

pub(crate) fn colour(hue: u16, saturation: u8) -> Color {
    Color::Hs {
        hue: Hue::new(hue).unwrap(),
        saturation: Saturation::new(saturation).unwrap(),
    }
}

pub(crate) fn char_id(light: &LightId, char: LightChar) -> CharId {
    let home = example();
    let accessory = home.fixture(light).unwrap().accessory();
    CharId {
        aid: accessory.aid(),
        iid: char.iid(accessory.lightbulb()),
    }
}

fn event(light: &LightId, char: LightChar, value: Value, origin: Option<u64>) -> Notification {
    Notification {
        id: char_id(light, char),
        value,
        origin,
    }
}

/// A WiZ light of the example home, 2200–6500 K.
pub(crate) fn desk() -> LightId {
    LightId::new("desk-lamp").unwrap()
}

#[test]
fn apply_publishes_the_wanted_state_and_spares_the_writer() {
    let mut rig = Rig::new();
    rig.observe(&desk(), true, Some(lit(40, white(2700))));
    rig.prime(&desk());
    let change = Change {
        brightness: Brightness::new(60),
        ..Change::default()
    };
    let state = rig.hub.apply(&desk(), &change, Some(7)).unwrap();
    assert_eq!(state, lit(60, white(2700)));
    assert_eq!(rig.wanted(&desk()), Some(state));
    assert_eq!(rig.hub.current(&desk()), Some(state));
    let brightness = event(&desk(), LightChar::Brightness, Value::Int(60), Some(7));
    assert_eq!(rig.drain(), vec![brightness]);
}

#[test]
fn values_that_follow_from_a_write_reach_the_writer() {
    let mut rig = Rig::new();
    rig.observe(&desk(), true, Some(lit(40, colour(240, 100))));
    rig.prime(&desk());
    let change = Change {
        kelvin: Kelvin::new(2700),
        ..Change::default()
    };
    rig.hub.apply(&desk(), &change, Some(3)).unwrap();
    assert_eq!(
        rig.drain(),
        vec![
            event(&desk(), LightChar::Brightness, Value::Int(40), None),
            event(&desk(), LightChar::Hue, Value::Float(28.0), None),
            event(&desk(), LightChar::Saturation, Value::Float(66.0), None),
            event(
                &desk(),
                LightChar::ColorTemperature,
                Value::Int(370),
                Some(3)
            ),
        ]
    );
}

#[test]
fn offline_and_unknown_lights_refuse_changes() {
    let mut rig = Rig::new();
    let on = Change {
        on: Some(true),
        ..Change::default()
    };
    rig.observe(&desk(), false, Some(lit(40, white(2700))));
    assert_eq!(rig.hub.apply(&desk(), &on, None), Err(HubError::Offline));
    assert_eq!(rig.hub.current(&desk()), None);
    assert_eq!(rig.wanted(&desk()), None);
    assert!(rig.drain().is_empty());

    let (notify, _events) = mpsc::channel(1);
    let empty = Hub::new(Arc::new(example()), Vec::new(), notify);
    assert_eq!(empty.apply(&desk(), &on, None), Err(HubError::Unknown));
    assert_eq!(empty.current(&desk()), None);
}

#[test]
fn a_driver_that_has_gone_is_offline() {
    let mut rig = Rig::new();
    rig.observe(&desk(), true, Some(lit(40, white(2700))));
    assert!(rig.hub.current(&desk()).is_some());
    rig.drivers.remove(&desk());
    assert_eq!(rig.hub.current(&desk()), None);
}

fn dim_to(percent: u8) -> Change {
    Change {
        brightness: Brightness::new(percent),
        ..Change::default()
    }
}

#[tokio::test(start_paused = true)]
async fn a_lost_command_reverts_homekit_once_settled() {
    let mut rig = Rig::new();
    let old = lit(40, white(2700));
    rig.observe(&desk(), true, Some(old));
    tokio::spawn(Arc::clone(&rig.hub).run());
    for _ in LightChar::ALL {
        assert!(rig.next().await.is_some());
    }
    let wanted = rig.hub.apply(&desk(), &dim_to(10), Some(4)).unwrap();
    assert_eq!(rig.generation(&desk()), Some(1));
    let dimmed = event(&desk(), LightChar::Brightness, Value::Int(10), Some(4));
    assert_eq!(rig.next().await, Some(dimmed));
    // A report from before the driver finished does not undo the write.
    rig.observe(&desk(), true, Some(old));
    assert_eq!(rig.next().await, None);
    assert_eq!(rig.hub.current(&desk()), Some(wanted));
    // The command was lost: settled, and the bulb is still as it was.
    rig.settle(&desk(), old, 1);
    let reverted = event(&desk(), LightChar::Brightness, Value::Int(40), None);
    assert_eq!(rig.next().await, Some(reverted));
    assert_eq!(rig.next().await, None);
    assert_eq!(rig.hub.current(&desk()), Some(old));
}

#[tokio::test(start_paused = true)]
async fn a_confirmed_command_stays() {
    let mut rig = Rig::new();
    rig.observe(&desk(), true, Some(lit(40, white(2700))));
    rig.prime(&desk());
    tokio::spawn(Arc::clone(&rig.hub).run());
    let wanted = rig.hub.apply(&desk(), &dim_to(10), None).unwrap();
    rig.drain();
    rig.settle(&desk(), wanted, 1);
    assert_eq!(rig.next().await, None);
    assert_eq!(rig.hub.current(&desk()), Some(wanted));
}

#[test]
fn a_newer_want_outlives_an_older_settlement() {
    let rig = Rig::new();
    rig.observe(&desk(), true, Some(lit(40, white(2700))));
    let first = rig.hub.apply(&desk(), &dim_to(20), None).unwrap();
    let second = rig.hub.apply(&desk(), &dim_to(60), None).unwrap();
    assert_eq!(rig.generation(&desk()), Some(2));
    assert_eq!(rig.wanted(&desk()), Some(second));
    // The driver confirms the first just as the second arrives.
    rig.settle(&desk(), first, 1);
    assert_eq!(rig.hub.current(&desk()), Some(second));
    rig.settle(&desk(), first, 2);
    assert_eq!(rig.hub.current(&desk()), Some(first));
}

#[tokio::test(start_paused = true)]
async fn a_want_never_settled_lapses_and_homekit_reverts() {
    let mut rig = Rig::new();
    let old = lit(40, white(2700));
    rig.observe(&desk(), true, Some(old));
    rig.prime(&desk());
    tokio::spawn(Arc::clone(&rig.hub).run());
    let wanted = rig.hub.apply(&desk(), &dim_to(10), None).unwrap();
    rig.drain();
    // The driver never settles it and nothing else happens.
    tokio::time::sleep(Duration::from_secs(59)).await;
    assert_eq!(rig.hub.current(&desk()), Some(wanted));
    assert!(rig.drain().is_empty());
    // Past twice the TTL; the next 10 s re-check reverts HomeKit.
    tokio::time::sleep(Duration::from_secs(12)).await;
    let reverted = event(&desk(), LightChar::Brightness, Value::Int(40), None);
    assert_eq!(rig.drain(), vec![reverted]);
    assert_eq!(rig.hub.current(&desk()), Some(old));
    let read = rig
        .hub
        .read(&desk(), char_id(&desk(), LightChar::Brightness));
    assert_eq!(read, Some(Value::Int(40)));
}
#[tokio::test(start_paused = true)]
async fn observations_notify_homekit() {
    let mut rig = Rig::new();
    let light = &LightId::new("hall-light").unwrap();
    rig.observe(light, true, Some(lit(40, white(2700))));
    tokio::spawn(Arc::clone(&rig.hub).run());
    // First sight of a lit bulb: every value goes out.
    for char in LightChar::ALL {
        assert_eq!(rig.next().await.map(|n| n.id), Some(char_id(light, char)));
    }
    rig.observe(light, true, Some(lit(70, white(2700))));
    let brighter = event(light, LightChar::Brightness, Value::Int(70), None);
    assert_eq!(rig.next().await, Some(brighter));
    // Going offline changes no value, so nothing is sent.
    rig.observe(light, false, Some(lit(70, white(2700))));
    assert_eq!(rig.next().await, None);
    // Back with a colour: what changed, plus brightness for the mode change.
    rig.observe(light, true, Some(lit(70, colour(0, 100))));
    assert_eq!(
        [rig.next().await, rig.next().await, rig.next().await],
        [
            Some(event(light, LightChar::Brightness, Value::Int(70), None)),
            Some(event(light, LightChar::Hue, Value::Float(0.0), None)),
            Some(event(
                light,
                LightChar::Saturation,
                Value::Float(100.0),
                None
            )),
        ]
    );
    assert_eq!(rig.next().await, None);
}

#[test]
fn reports_describe_every_light() {
    let rig = Rig::new();
    let seen = SystemTime::now() - Duration::from_secs(5);
    rig.drivers[&LightId::new("reading-lamp").unwrap()]
        .observed
        .send_replace(Observation {
            online: true,
            state: Some(lit(30, colour(30, 50))),
            address: Some([192, 0, 2, 20].into()),
            last_seen: Some(seen),
            settled: 0,
            note: None,
        });
    rig.observe(
        &LightId::new("hall-light").unwrap(),
        false,
        Some(lit(55, white(2700))),
    );
    let reports = rig.hub.reports();
    let slugs: Vec<&str> = reports.iter().map(|r| r.light.as_str()).collect();
    assert_eq!(slugs, ["reading-lamp", "desk-lamp", "hall-light"]);
    let lamp = &reports[0];
    assert_eq!(lamp.name, "Reading Lamp");
    assert!(lamp.online && lamp.on);
    assert_eq!(
        (lamp.brightness, lamp.color.as_str()),
        (30, "hue 30 sat 50")
    );
    assert_eq!(lamp.address.as_deref(), Some("192.0.2.20"));
    assert_eq!(lamp.seen_seconds_ago, Some(5));
    let hall = &reports[2];
    assert!(!hall.online);
    assert_eq!((hall.brightness, hall.color.as_str()), (55, "2700K"));

    let (notify, _events) = mpsc::channel(1);
    let unlinked = Hub::new(Arc::new(example()), Vec::new(), notify).reports();
    assert_eq!(unlinked.len(), 3);
    assert!(unlinked.iter().all(|r| !r.online && r.note.is_some()));
}
