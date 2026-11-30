//! HomeKit mapping: the accessory database, and characteristic values ⇄
//! domain changes.
//!
//! Units: Brightness 0–100 % (0 means off), Hue 0–360 ° float, Saturation
//! 0–100 % float, ColorTemperature in mireds (`floor(1e6 / kelvin)`, the
//! range derived from each fixture's [`lights_domain::KelvinRange`]). In
//! white mode Hue/Saturation report [`lights_domain::color::kelvin_to_hs`],
//! as Home Assistant did.
//!
//! PUBLIC CONTRACT (the daemon depends on it; changes need the orchestrator):
//! [`accessories`], [`HomeKit`], [`HomeKit::new`], [`notifications`].

use std::collections::BTreeMap;
use std::sync::Arc;

use lights_domain::LightState;
use lights_hap_server::model::{Accessory, CharId, Source, Status, Value};
use lights_hap_server::{Backend, ConnectionId};

use crate::database;
use crate::home::{Fixture, Home, LightId};
use crate::hub::Hub;
use crate::mapping::{self, LightChar, Write};

/// The full accessory database: the bridge (with ProtocolInformation) and
/// one Lightbulb accessory per light, with the iids from `home`.
pub fn accessories(home: &Home) -> Vec<Accessory> {
    database::accessories(home)
}

/// Every live characteristic value of `light` in `state`, for notifications.
///
/// Also what HomeKit reads, so the two cannot drift. ColorTemperature is
/// absent in colour mode: HomeKit keeps the last white, as with HA.
pub fn notifications(light: &Fixture, state: &LightState) -> Vec<(CharId, Value)> {
    let accessory = light.accessory();
    LightChar::ALL
        .into_iter()
        .filter_map(|char| {
            let id = CharId {
                aid: accessory.aid(),
                iid: char.iid(accessory.lightbulb()),
            };
            Some((id, mapping::value(char, state)?))
        })
        .collect()
}

/// The [`Backend`] the HAP server calls.
#[derive(Debug)]
pub struct HomeKit {
    hub: Arc<Hub>,
    database: Vec<Accessory>,
}

impl HomeKit {
    /// The backend for `hub`'s home, whose state lives in `hub`.
    pub fn new(hub: Arc<Hub>) -> Self {
        let database = accessories(hub.home());
        Self { hub, database }
    }
}

impl Backend for HomeKit {
    fn read(&self, id: CharId) -> Result<Value, Status> {
        match self.locate(id)? {
            Target::Light(light, _) => self.hub.read(light.id(), id).ok_or(Status::Unreachable),
            Target::Fixed(value) => Ok(value.clone()),
            Target::Identify => Err(Status::WriteOnly),
        }
    }

    fn write(&self, writes: &[(CharId, Value)], origin: ConnectionId) -> Vec<Result<(), Status>> {
        let parsed: Vec<Result<Option<Parsed>, Status>> = writes
            .iter()
            .map(|(id, value)| self.parse(*id, value))
            .collect();
        let mut batches: BTreeMap<&LightId, Batch> = BTreeMap::new();
        for write in parsed.iter().flatten().flatten() {
            let batch = batches.entry(&write.light).or_default();
            batch.push((write.id, write.write));
        }
        let outcomes: BTreeMap<&LightId, Result<(), Status>> = batches
            .into_iter()
            .map(|(light, batch)| (light, self.apply(light, &batch, origin)))
            .collect();
        parsed
            .iter()
            .map(|write| match write {
                Ok(Some(write)) => outcomes.get(&write.light).copied().unwrap_or(Ok(())),
                Ok(None) => Ok(()),
                Err(status) => Err(*status),
            })
            .collect()
    }
}

impl HomeKit {
    /// One request's valid writes to one light, as one change.
    fn apply(
        &self,
        light: &LightId,
        batch: &[(CharId, Write)],
        origin: ConnectionId,
    ) -> Result<(), Status> {
        let writes: Vec<Write> = batch.iter().map(|(_, write)| *write).collect();
        let written: Vec<CharId> = batch.iter().map(|(id, _)| *id).collect();
        let current = self.hub.current(light);
        let change = mapping::complete_hs(mapping::change(&writes), current.as_ref());
        self.hub
            .apply_written(light, &change, Some(origin), &written)
            .map(|_| ())
            // Offline, or no driver at all: either way Home shows "No Response".
            .map_err(|_| Status::Unreachable)
    }

    /// Validate one write; `None` for Identify, which changes nothing here.
    fn parse(&self, id: CharId, value: &Value) -> Result<Option<Parsed>, Status> {
        match self.locate(id)? {
            Target::Light(light, char) => {
                let write = mapping::parse(char, value, light.kelvin())?;
                let light = light.id().clone();
                Ok(Some(Parsed { light, id, write }))
            }
            Target::Identify => Ok(None),
            Target::Fixed(_) => Err(Status::ReadOnly),
        }
    }

    fn locate(&self, id: CharId) -> Result<Target<'_>, Status> {
        if let Some(target) = self.light_target(id) {
            return Ok(target);
        }
        let char = self
            .database
            .iter()
            .filter(|accessory| accessory.aid == id.aid)
            .flat_map(|accessory| &accessory.services)
            .flat_map(|service| &service.characteristics)
            .find(|char| char.iid == id.iid)
            .ok_or(Status::NoSuchResource)?;
        match &char.value {
            Source::Fixed(value) => Ok(Target::Fixed(value)),
            Source::None => Ok(Target::Identify),
            Source::Live => Err(Status::NoSuchResource),
        }
    }

    fn light_target(&self, id: CharId) -> Option<Target<'_>> {
        let fixture = self.hub.home().by_aid(id.aid)?;
        let char = LightChar::of(fixture.accessory().lightbulb(), id.iid)?;
        Some(Target::Light(fixture, char))
    }
}

/// One light's share of a write request: which characteristics, as what.
type Batch = Vec<(CharId, Write)>;

/// A validated write to a light characteristic.
#[derive(Debug)]
struct Parsed {
    light: LightId,
    id: CharId,
    write: Write,
}

/// What a characteristic id refers to.
enum Target<'a> {
    /// A Lightbulb characteristic of a light.
    Light(&'a Fixture, LightChar),
    /// Identify: write-only.
    Identify,
    /// A constant: read-only.
    Fixed(&'a Value),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home::tests::light;
    use crate::hub::tests::{Rig, char_id, colour, desk, lit, white};
    use lights_hap_server::Notification;

    fn backend(rig: &Rig) -> HomeKit {
        HomeKit::new(Arc::clone(&rig.hub))
    }

    fn at(char: LightChar, value: Value) -> (CharId, Value) {
        (char_id(&desk(), char), value)
    }

    fn info(iid: u64) -> CharId {
        CharId {
            aid: light("desk-lamp").accessory().aid(),
            iid,
        }
    }

    #[test]
    fn one_request_is_one_change_and_spares_the_writer() {
        let mut rig = Rig::new();
        rig.observe(&desk(), true, Some(lit(40, white(2700))));
        rig.prime(&desk());
        let writes = [
            at(LightChar::Hue, Value::Float(120.0)),
            at(LightChar::Saturation, Value::Float(100.0)),
        ];
        assert_eq!(backend(&rig).write(&writes, 9), vec![Ok(()), Ok(())]);
        assert_eq!(rig.wanted(&desk()), Some(lit(40, colour(120, 100))));
        let event = |char, value, origin| Notification {
            id: char_id(&desk(), char),
            value,
            origin,
        };
        assert_eq!(
            rig.drain(),
            vec![
                // White to colour: HA forced brightness out to everyone.
                event(LightChar::Brightness, Value::Int(40), None),
                event(LightChar::Hue, Value::Float(120.0), Some(9)),
                event(LightChar::Saturation, Value::Float(100.0), Some(9)),
            ]
        );
    }

    #[test]
    fn brightness_zero_turns_off_and_others_turn_on() {
        let rig = Rig::new();
        rig.observe(&desk(), true, Some(lit(40, white(2700))));
        let homekit = backend(&rig);
        let zero = [at(LightChar::Brightness, Value::Int(0))];
        assert_eq!(homekit.write(&zero, 1), vec![Ok(())]);
        let off = LightState {
            on: false,
            ..lit(40, white(2700))
        };
        assert_eq!(rig.wanted(&desk()), Some(off));
        let warmer = [at(LightChar::ColorTemperature, Value::Int(454))];
        assert_eq!(homekit.write(&warmer, 1), vec![Ok(())]);
        assert_eq!(rig.wanted(&desk()), Some(lit(40, white(2202))));
    }

    #[test]
    fn lone_hue_keeps_the_saturation_home_shows() {
        let rig = Rig::new();
        rig.observe(&desk(), true, Some(lit(40, white(2700))));
        let hue = [at(LightChar::Hue, Value::Float(200.0))];
        assert_eq!(backend(&rig).write(&hue, 1), vec![Ok(())]);
        assert_eq!(rig.wanted(&desk()), Some(lit(40, colour(200, 66))));
    }

    #[test]
    fn each_write_gets_its_own_status() {
        let rig = Rig::new();
        rig.observe(&desk(), true, Some(lit(40, white(2700))));
        let writes = [
            (info(3), Value::String("Acme".into())),
            (info(99), Value::Bool(true)),
            (CharId { aid: 77, iid: 10 }, Value::Bool(true)),
            at(LightChar::Brightness, Value::String("x".into())),
            (info(2), Value::Bool(true)),
            at(LightChar::Brightness, Value::Int(70)),
        ];
        assert_eq!(
            backend(&rig).write(&writes, 1),
            vec![
                Err(Status::ReadOnly),
                Err(Status::NoSuchResource),
                Err(Status::NoSuchResource),
                Err(Status::InvalidValue),
                Ok(()),
                Ok(()),
            ]
        );
        assert_eq!(rig.wanted(&desk()), Some(lit(70, white(2700))));
    }

    #[test]
    fn offline_lights_are_unreachable() {
        let rig = Rig::new();
        rig.observe(&desk(), false, Some(lit(40, white(2700))));
        let homekit = backend(&rig);
        let on = at(LightChar::On, Value::Bool(true));
        assert_eq!(homekit.write(&[on], 1), vec![Err(Status::Unreachable)]);
        let read = homekit.read(char_id(&desk(), LightChar::On));
        assert_eq!(read, Err(Status::Unreachable));
        assert_eq!(rig.wanted(&desk()), None);
    }

    #[test]
    fn reads() {
        let mut rig = Rig::new();
        rig.observe(&desk(), true, Some(lit(40, white(2700))));
        rig.prime(&desk());
        let homekit = backend(&rig);
        let read = |char| homekit.read(char_id(&desk(), char));
        assert_eq!(read(LightChar::On), Ok(Value::Bool(true)));
        assert_eq!(read(LightChar::Brightness), Ok(Value::Int(40)));
        assert_eq!(read(LightChar::Hue), Ok(Value::Float(28.0)));
        assert_eq!(read(LightChar::ColorTemperature), Ok(Value::Int(370)));
        rig.observe(&desk(), true, Some(lit(40, colour(300, 90))));
        assert_eq!(read(LightChar::Hue), Ok(Value::Float(300.0)));
        assert_eq!(read(LightChar::ColorTemperature), Ok(Value::Int(370)));
        let model = Value::String("RGBW-1".into());
        assert_eq!(homekit.read(info(4)), Ok(model));
        assert_eq!(homekit.read(info(2)), Err(Status::WriteOnly));
        assert_eq!(homekit.read(info(1)), Err(Status::NoSuchResource));
        let version = CharId { aid: 1, iid: 9 };
        assert_eq!(homekit.read(version), Ok(Value::String("01.01.00".into())));
    }
}
