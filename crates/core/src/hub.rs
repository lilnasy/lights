//! The hub: the single owner of every light's state.
//!
//! Changes arrive from HomeKit writes and the CLI as [`Change`]s; the hub
//! folds each into the light's wanted [`LightState`], hands it to the driver,
//! and tells HomeKit (except the connection that wrote it). Driver
//! observations update what HomeKit and the CLI see.
//!
//! PUBLIC CONTRACT (the daemon depends on it; changes need the orchestrator):
//! [`Hub`], [`Hub::new`], [`Hub::apply`], [`Hub::current`], [`Hub::reports`],
//! [`Hub::run`], [`Hub::home`], [`HubError`].

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use lights_domain::{Change, Color, HubEnd, LightState, Observation, Wanted};
use lights_hap_server::model::{CharId, Value};
use lights_hap_server::{ConnectionId, Notification};
use tokio::sync::mpsc::{self, PermitIterator};
use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio::time::{self, Instant, MissedTickBehavior};

use crate::control::LightReport;
use crate::home::{Fixture, Home, LightId};
use crate::mapping::LightChar;
use crate::record::Record;

/// How often each light is re-checked with no observation to prompt it, so
/// a want past [`crate::record::SETTLE_LIMIT`] still gives way.
const RECHECK: Duration = Duration::from_secs(10);

/// Why a change was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HubError {
    /// The bulb is not answering; HomeKit shows "No Response".
    Offline,
    /// The light has no driver link.
    Unknown,
}

/// Every light's state.
#[derive(Debug)]
pub struct Hub {
    home: Arc<Home>,
    lights: BTreeMap<LightId, Slot>,
    notify: mpsc::Sender<Notification>,
}

/// One light: its driver link and what the hub knows about it.
#[derive(Debug)]
struct Slot {
    want: watch::Sender<Option<Wanted>>,
    observed: watch::Receiver<Observation>,
    record: Mutex<Record>,
}

impl Slot {
    /// The driver's latest observation. A driver that has gone away cannot
    /// reach its bulb, whatever it last said.
    fn observation(&self) -> Observation {
        let mut observation = self.observed.borrow().clone();
        observation.online &= self.observed.has_changed().is_ok();
        observation
    }

    /// The record, brought up to date with the driver's latest observation.
    /// The observation is read under the lock, so a slow caller never feeds
    /// the record an older one after a newer. Never held across an await.
    fn record(&self) -> (MutexGuard<'_, Record>, Observation) {
        let mut record = self.record.lock().unwrap_or_else(PoisonError::into_inner);
        let observation = self.observation();
        record.notice(&observation, Instant::now());
        (record, observation)
    }

    /// The record while the bulb is online; `None` while it is offline.
    fn online_record(&self) -> Option<MutexGuard<'_, Record>> {
        let (record, observation) = self.record();
        observation.online.then_some(record)
    }
}

impl Hub {
    /// A hub over `home`'s lights, one driver link each; links for lights
    /// the home doesn't have are dropped. HomeKit notifications go to `notify`.
    pub fn new(
        home: Arc<Home>,
        links: Vec<(LightId, HubEnd)>,
        notify: mpsc::Sender<Notification>,
    ) -> Arc<Self> {
        let lights = links
            .into_iter()
            .filter_map(|(light, end)| {
                let slot = Slot {
                    want: end.want,
                    observed: end.observed,
                    record: Mutex::new(Record::new(home.fixture(&light)?.clone())),
                };
                Some((light, slot))
            })
            .collect();
        Arc::new(Self {
            home,
            lights,
            notify,
        })
    }

    /// The home this hub serves.
    pub fn home(&self) -> &Home {
        &self.home
    }

    /// Apply `change` to `light`. Never blocks: the driver gets the newest
    /// wanted state, HomeKit is notified (except `origin`). Returns the new
    /// wanted state.
    pub fn apply(
        &self,
        light: &LightId,
        change: &Change,
        origin: Option<ConnectionId>,
    ) -> Result<LightState, HubError> {
        let fixture = self.home.fixture(light).ok_or(HubError::Unknown)?;
        self.apply_written(light, change, origin, &written_by(fixture, change))
    }

    /// [`Self::apply`] for a HomeKit write: `origin` is spared notifications
    /// only for the characteristics in `written`, as pyhap spared a writer
    /// only the characteristic it wrote (characteristic.py:387-389). Values
    /// that follow from the write (hue after a temperature, On after a
    /// brightness) still reach it.
    pub(crate) fn apply_written(
        &self,
        light: &LightId,
        change: &Change,
        origin: Option<ConnectionId>,
        written: &[CharId],
    ) -> Result<LightState, HubError> {
        let slot = self.lights.get(light).ok_or(HubError::Unknown)?;
        let mut record = slot.online_record().ok_or(HubError::Offline)?;
        let state = record.base().apply(change, record.fixture().kelvin());
        let wanted = record.want(state, SystemTime::now(), Instant::now());
        // Under the record's lock, so concurrent writers publish and notify
        // in generation order.
        slot.want.send_replace(Some(wanted));
        for (id, value) in record.show() {
            let origin = origin.filter(|_| written.contains(&id));
            // A full queue only delays HomeKit until its next read.
            let _ = self.notify.try_send(Notification { id, value, origin });
        }
        Ok(state)
    }

    /// What HomeKit should read: `None` while the bulb is offline.
    pub fn current(&self, light: &LightId) -> Option<LightState> {
        Some(self.lights.get(light)?.online_record()?.base())
    }

    /// The value HomeKit reads for `id` of `light`: `None` while offline.
    pub(crate) fn read(&self, light: &LightId, id: CharId) -> Option<Value> {
        self.lights.get(light)?.online_record()?.read(id)
    }

    /// Every light, for `lights status`.
    pub fn reports(&self) -> Vec<LightReport> {
        self.home
            .lights()
            .iter()
            .map(|fixture| match self.lights.get(fixture.id()) {
                Some(slot) => report(fixture, slot),
                None => unlinked(fixture),
            })
            .collect()
    }

    /// Follow every driver's observations until the process ends, notifying
    /// HomeKit of changes in what it would read. A light stops being
    /// followed when its driver goes (it then reads as offline), and all
    /// stop if HomeKit's notification queue is closed.
    pub async fn run(self: Arc<Self>) {
        let mut followers = JoinSet::new();
        for light in self.lights.keys().cloned() {
            followers.spawn(Arc::clone(&self).follow(light));
        }
        while followers.join_next().await.is_some() {}
    }

    /// Notify HomeKit after each observation of `light` until its driver goes.
    async fn follow(self: Arc<Self>, light: LightId) {
        let Some(slot) = self.lights.get(&light) else {
            return;
        };
        let mut observed = slot.observed.clone();
        let mut recheck = time::interval_at(Instant::now() + RECHECK, RECHECK);
        recheck.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let room = LightChar::ALL.len().min(self.notify.max_capacity());
        loop {
            // Reserve first, so values go out under the record's lock, in
            // order with writes, and nothing waits while it is held.
            let Ok(permits) = self.notify.reserve_many(room).await else {
                return;
            };
            self.show_observed(slot, permits);
            // A new observation, or time passing (an unsettled want lapsing).
            let driver_gone = tokio::select! {
                changed = observed.changed() => changed.is_err(),
                _ = recheck.tick() => false,
            };
            if driver_gone {
                return;
            }
        }
    }

    /// Notify HomeKit of what changed in `slot`'s values. An offline bulb's
    /// values are unchanged, only unreadable: HA sent nothing either
    /// (accessories.py:546-549).
    fn show_observed(&self, slot: &Slot, permits: PermitIterator<'_, Notification>) {
        let Some(mut record) = slot.online_record() else {
            return;
        };
        let mut events = record.show().into_iter().map(|(id, value)| Notification {
            id,
            value,
            origin: None,
        });
        for (permit, event) in permits.zip(&mut events) {
            permit.send(event);
        }
        for event in events {
            let _ = self.notify.try_send(event);
        }
    }
}

/// The characteristics a [`Change`] sets directly.
fn written_by(fixture: &Fixture, change: &Change) -> Vec<CharId> {
    let accessory = fixture.accessory();
    [
        (LightChar::On, change.on.is_some()),
        (LightChar::Brightness, change.brightness.is_some()),
        (LightChar::Hue, change.hue.is_some()),
        (LightChar::Saturation, change.saturation.is_some()),
        (LightChar::ColorTemperature, change.kelvin.is_some()),
    ]
    .into_iter()
    .filter(|(_, set)| *set)
    .map(|(char, _)| CharId {
        aid: accessory.aid(),
        iid: char.iid(accessory.lightbulb()),
    })
    .collect()
}

fn report(fixture: &Fixture, slot: &Slot) -> LightReport {
    let (record, observation) = slot.record();
    let state = record.base();
    drop(record);
    let seen = observation
        .last_seen
        .and_then(|seen| SystemTime::now().duration_since(seen).ok());
    LightReport {
        light: fixture.id().to_string(),
        name: fixture.name().to_owned(),
        online: observation.online,
        on: state.on,
        brightness: state.brightness.percent(),
        color: describe(state.color),
        address: observation.address.map(|address| address.to_string()),
        seen_seconds_ago: seen.map(|elapsed| elapsed.as_secs()),
        note: observation.note,
    }
}

fn unlinked(fixture: &Fixture) -> LightReport {
    let state = Record::new(fixture.clone()).base();
    LightReport {
        light: fixture.id().to_string(),
        name: fixture.name().to_owned(),
        online: false,
        on: state.on,
        brightness: state.brightness.percent(),
        color: describe(state.color),
        address: None,
        seen_seconds_ago: None,
        note: Some("no driver".to_owned()),
    }
}

/// `2700K` or `hue 30 sat 50`.
fn describe(color: Color) -> String {
    match color {
        Color::White(kelvin) => format!("{}K", kelvin.get()),
        Color::Hs { hue, saturation } => {
            format!("hue {} sat {}", hue.degrees(), saturation.percent())
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
