//! What the hub knows about one light, as plain data: the want the driver
//! has not settled yet, the bulb's observed state (and so which of them the
//! light is taken to be), and what HomeKit was last told, so only real
//! changes become notifications.

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime};

use lights_domain::{
    Brightness, Color, Hue, Kelvin, LightState, Observation, Saturation, WANT_TTL, Wanted,
};
use lights_hap_server::model::{CharId, Value};
use tokio::time::Instant;

use crate::home::Fixture;
use crate::homekit::notifications;
use crate::mapping::LightChar;

/// How long a want may stay unsettled before the bulb's report is believed
/// anyway: a full TTL for the driver to deliver or abandon it, and as much
/// again in margin. Covers a driver that never settles (lost, restarted).
pub const SETTLE_LIMIT: Duration = WANT_TTL.saturating_mul(2);

/// A want the driver has not settled yet.
#[derive(Clone, Copy, Debug)]
struct Pending {
    wanted: Wanted,
    /// The monotonic moment of [`Wanted::at`], so its age survives wall-clock
    /// jumps (and follows tokio's clock in tests).
    since: Instant,
}

impl Pending {
    /// The driver is finished with it, or it is past [`SETTLE_LIMIT`].
    fn is_settled(self, settled: u64, now: Instant) -> bool {
        settled >= self.wanted.generation
            || now.saturating_duration_since(self.since) > SETTLE_LIMIT
    }
}

/// Wanted, observed and shown state of one light.
#[derive(Debug)]
pub struct Record {
    fixture: Fixture,
    /// The last want's generation; the next one is one more.
    generation: u64,
    /// The newest want, until it is settled.
    pending: Option<Pending>,
    observed: Option<LightState>,
    shown: Shown,
}

impl Record {
    /// Nothing known yet; HomeKit holds HA's initial values.
    pub fn new(fixture: Fixture) -> Self {
        Self {
            shown: Shown::new(&fixture),
            fixture,
            generation: 0,
            pending: None,
            observed: None,
        }
    }

    /// The light this is the record of.
    pub fn fixture(&self) -> &Fixture {
        &self.fixture
    }

    /// Take in the driver's latest observation at `now`. Once the pending
    /// want is settled (confirmed, abandoned, or past [`SETTLE_LIMIT`]), the
    /// reported state is the truth again, even if it is the same as before:
    /// a lost command must not leave Home showing what never happened. Until
    /// then the want stands, so a report the driver made before applying it
    /// cannot undo a fresh write.
    pub fn notice(&mut self, observation: &Observation, now: Instant) {
        if observation.state.is_some() {
            self.observed = observation.state;
        }
        if self
            .pending
            .is_some_and(|pending| pending.is_settled(observation.settled, now))
        {
            self.pending = None;
        }
    }

    /// Record a newly wanted state, decided at `at` (`now` on the monotonic
    /// clock); returns it stamped with the next generation (the first is 1),
    /// for the driver.
    pub fn want(&mut self, state: LightState, at: SystemTime, now: Instant) -> Wanted {
        self.generation += 1;
        let wanted = Wanted {
            state,
            generation: self.generation,
            at,
        };
        self.pending = Some(Pending { wanted, since: now });
        wanted
    }

    /// What the light is taken to be: the unsettled want, else the observed
    /// state, else an unlit warm white.
    pub fn base(&self) -> LightState {
        self.pending
            .map(|pending| pending.wanted.state)
            .or(self.observed)
            .unwrap_or_else(|| self.default_state())
    }

    fn default_state(&self) -> LightState {
        let range = self.fixture.kelvin();
        let warm = Kelvin::new(2700).map_or(range.warmest, |kelvin| range.clamp(kelvin));
        LightState {
            on: false,
            brightness: Brightness::MAX,
            color: Color::White(warm),
        }
    }

    /// What HomeKit reads for `id` now: the value for [`Self::base`], or the
    /// last one shown where the state has none (temperature in colour mode).
    pub fn read(&self, id: CharId) -> Option<Value> {
        notifications(&self.fixture, &self.base())
            .into_iter()
            .find(|(char, _)| *char == id)
            .map(|(_, value)| value)
            .or_else(|| self.shown.values.get(&id).cloned())
    }

    /// Tell HomeKit about [`Self::base`]; returns the values to notify.
    pub fn show(&mut self) -> Vec<(CharId, Value)> {
        let state = self.base();
        self.shown.update(&self.fixture, &state)
    }
}

/// HA's `color_mode`: none while the light is off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    White,
    Colour,
}

impl Mode {
    fn of(state: &LightState) -> Option<Self> {
        let mode = match state.color {
            Color::White(_) => Self::White,
            Color::Hs { .. } => Self::Colour,
        };
        state.on.then_some(mode)
    }
}

/// What HomeKit was last told about one light's characteristics.
#[derive(Debug)]
struct Shown {
    values: BTreeMap<CharId, Value>,
    mode: Option<Mode>,
    on: CharId,
}

impl Shown {
    /// HA's initial values (type_lights.py:115-145): off, 100 %, hue 0,
    /// saturation 75, and the coolest white, which ColorTemperature keeps
    /// until a white is seen.
    fn new(fixture: &Fixture) -> Self {
        let accessory = fixture.accessory();
        let white = LightState {
            on: false,
            brightness: Brightness::MAX,
            color: Color::White(fixture.kelvin().coolest),
        };
        let colour = LightState {
            color: Color::Hs {
                hue: Hue::from_degrees(0.0),
                saturation: Saturation::from_percent(75.0),
            },
            ..white
        };
        let values = notifications(fixture, &white)
            .into_iter()
            .chain(notifications(fixture, &colour))
            .collect();
        let on = CharId {
            aid: accessory.aid(),
            iid: LightChar::On.iid(accessory.lightbulb()),
        };
        Self {
            values,
            mode: None,
            on,
        }
    }

    /// Record `state` as shown. Returns the values that changed and, when the
    /// colour mode changed, every value but On: HA forced those out so iOS
    /// redraws the colour (type_lights.py:278-279, 300-303, 316-317).
    fn update(&mut self, fixture: &Fixture, state: &LightState) -> Vec<(CharId, Value)> {
        let mode = Mode::of(state);
        let forced = mode.is_some() && mode != self.mode;
        self.mode = mode;
        let mut events = Vec::new();
        for (id, value) in notifications(fixture, state) {
            let changed = self.values.get(&id) != Some(&value);
            if changed || (forced && id != self.on) {
                events.push((id, value.clone()));
            }
            self.values.insert(id, value);
        }
        events
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home::tests::light;

    /// A WiZ light of the example home, 2200–6500 K.
    fn desk() -> Fixture {
        light("desk-lamp")
    }

    fn id(char: LightChar) -> CharId {
        let accessory = desk().accessory().clone();
        CharId {
            aid: accessory.aid(),
            iid: char.iid(accessory.lightbulb()),
        }
    }

    fn state(on: bool, percent: u8, color: Color) -> LightState {
        LightState {
            on,
            brightness: Brightness::new(percent).unwrap(),
            color,
        }
    }

    fn white(k: u16) -> Color {
        Color::White(Kelvin::new(k).unwrap())
    }

    fn colour(hue: u16, saturation: u8) -> Color {
        Color::Hs {
            hue: Hue::new(hue).unwrap(),
            saturation: Saturation::new(saturation).unwrap(),
        }
    }

    /// An online observation of `state` with wants up to `settled` finished.
    fn seen(state: LightState, settled: u64) -> Observation {
        Observation {
            online: true,
            state: Some(state),
            settled,
            ..Observation::default()
        }
    }

    /// An observation carrying only `state`, as the colour tests need.
    fn report(state: LightState) -> Observation {
        seen(state, 0)
    }

    fn want(record: &mut Record, state: LightState) -> u64 {
        record
            .want(state, SystemTime::now(), Instant::now())
            .generation
    }

    #[test]
    fn a_want_stands_until_settled() {
        let mut record = Record::new(desk());
        assert_eq!(record.base(), state(false, 100, white(2700)));
        let old = state(true, 40, white(2700));
        let wanted = state(true, 80, white(2700));
        record.notice(&seen(old, 0), Instant::now());
        assert_eq!(want(&mut record, wanted), 1);
        assert_eq!(record.base(), wanted);
        // Reports made before the driver finished cannot undo the write.
        record.notice(&seen(old, 0), Instant::now());
        record.notice(&Observation::default(), Instant::now());
        assert_eq!(record.base(), wanted);
        record.notice(&seen(state(true, 10, colour(0, 100)), 0), Instant::now());
        assert_eq!(record.base(), wanted);
    }

    #[test]
    fn a_lost_command_reverts_to_the_unchanged_observation() {
        let mut record = Record::new(desk());
        let old = state(true, 40, white(2700));
        record.notice(&seen(old, 0), Instant::now());
        let generation = want(&mut record, state(false, 40, white(2700)));
        record.notice(&seen(old, generation), Instant::now());
        assert_eq!(record.base(), old);
    }

    #[test]
    fn a_confirmed_command_stays() {
        let mut record = Record::new(desk());
        record.notice(&seen(state(true, 40, white(2700)), 0), Instant::now());
        let wanted = state(true, 90, colour(200, 50));
        let generation = want(&mut record, wanted);
        record.notice(&seen(wanted, generation), Instant::now());
        assert_eq!(record.base(), wanted);
    }

    #[test]
    fn settling_an_older_want_leaves_a_newer_one_standing() {
        let mut record = Record::new(desk());
        let first = state(true, 20, white(2700));
        let second = state(true, 60, white(2700));
        let one = want(&mut record, first);
        let two = want(&mut record, second);
        assert_eq!((one, two), (1, 2));
        record.notice(&seen(first, one), Instant::now());
        assert_eq!(record.base(), second);
        record.notice(&seen(first, two), Instant::now());
        assert_eq!(record.base(), first);
    }

    #[test]
    fn an_unsettled_want_lapses_after_twice_the_ttl() {
        assert_eq!(SETTLE_LIMIT, Duration::from_secs(60));
        let mut record = Record::new(desk());
        let old = state(true, 40, white(2700));
        let start = Instant::now();
        record.notice(&seen(old, 0), start);
        let wanted = state(true, 90, white(2700));
        record.want(wanted, SystemTime::now(), start);
        record.notice(&seen(old, 0), start + SETTLE_LIMIT);
        assert_eq!(record.base(), wanted);
        let lapsed = start + SETTLE_LIMIT + Duration::from_secs(1);
        record.notice(&seen(old, 0), lapsed);
        assert_eq!(record.base(), old);
    }

    #[test]
    fn only_changes_are_shown_and_mode_changes_force_colour() {
        let mut record = Record::new(desk());
        record.notice(&report(state(true, 100, white(6500))), Instant::now());
        // Lit for the first time: every value but On is forced out, On changed.
        let first: Vec<CharId> = record.show().into_iter().map(|(id, _)| id).collect();
        assert_eq!(first, LightChar::ALL.map(id).to_vec());
        assert!(record.show().is_empty());
        record.notice(&report(state(true, 50, white(6500))), Instant::now());
        assert_eq!(
            record.show(),
            vec![(id(LightChar::Brightness), Value::Int(50))]
        );
        record.notice(&report(state(true, 50, colour(120, 100))), Instant::now());
        assert_eq!(
            record.show(),
            vec![
                (id(LightChar::Brightness), Value::Int(50)),
                (id(LightChar::Hue), Value::Float(120.0)),
                (id(LightChar::Saturation), Value::Float(100.0)),
            ]
        );
        // Turning off changes only On.
        record.notice(&report(state(false, 50, colour(120, 100))), Instant::now());
        assert_eq!(record.show(), vec![(id(LightChar::On), Value::Bool(false))]);
    }

    #[test]
    fn temperature_keeps_the_last_white_in_colour_mode() {
        let mut record = Record::new(desk());
        let ct = id(LightChar::ColorTemperature);
        record.notice(&report(state(true, 50, colour(120, 100))), Instant::now());
        // Never seen a white: HA's initial coolest white.
        assert_eq!(record.read(ct), Some(Value::Int(153)));
        record.show();
        record.notice(&report(state(true, 50, white(2700))), Instant::now());
        assert_eq!(record.read(ct), Some(Value::Int(370)));
        record.show();
        record.notice(&report(state(true, 50, colour(10, 10))), Instant::now());
        assert_eq!(record.read(ct), Some(Value::Int(370)));
        assert_eq!(record.read(id(LightChar::Hue)), Some(Value::Float(10.0)));
    }
}
