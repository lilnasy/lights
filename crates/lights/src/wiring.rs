//! One hub⇄driver link per fixture, and the driver ends each driver run gets.
//!
//! The drivers' `run` functions consume their [`DriverEnd`]s, but a driver
//! that fails is restarted. So the daemon keeps the original ends and hands
//! each run a [`DriverEnd::fork`] on the same channels: it publishes into the
//! same observation but does not replay the current want, so a restart
//! never undoes what was done to a bulb by hand meanwhile.

use lights_core::home::{Hardware, Home, LightId};
use lights_domain::{DriverEnd, HubEnd, KelvinRange, Mac, link};
use lights_tuya::TuyaBulb;
use lights_wiz::WizBulb;

use crate::mode::Mode;
use crate::neighbours::Watched;
use crate::secrets::Secrets;

/// A Tuya light whose local key comes from `secrets.json` at each run.
#[derive(Debug)]
pub struct TuyaLight {
    /// Tuya `gwId`.
    pub device_id: String,
    /// Its white range.
    pub kelvin: KelvinRange,
    /// The original driver end.
    pub end: DriverEnd,
}

/// Every link, split by who drives it.
#[derive(Debug)]
pub struct Wiring {
    /// The hub's ends.
    pub hub: Vec<(LightId, HubEnd)>,
    /// WiZ bulbs and their original driver ends.
    pub wiz: Vec<(WizBulb, DriverEnd)>,
    /// Tuya lights.
    pub tuya: Vec<TuyaLight>,
    /// Every light's MAC and observations, for repairing this Mac's
    /// hardware-address entries.
    pub neighbours: Vec<Watched>,
}

/// Link every light in `home`.
pub fn wire(home: &Home) -> Wiring {
    let mut wiring = Wiring {
        hub: Vec::new(),
        wiz: Vec::new(),
        tuya: Vec::new(),
        neighbours: Vec::new(),
    };
    for fixture in home.lights() {
        let (hub_end, end) = link();
        wiring.hub.push((fixture.id().clone(), hub_end));
        wiring.neighbours.push(Watched {
            light: fixture.id().clone(),
            mac: mac(fixture.hardware()),
            observed: end.observed.subscribe(),
        });
        let kelvin = fixture.kelvin();
        match fixture.hardware() {
            Hardware::Wiz { mac } => wiring.wiz.push((WizBulb { mac: *mac, kelvin }, end)),
            Hardware::Tuya { device_id, .. } => wiring.tuya.push(TuyaLight {
                device_id: device_id.clone(),
                kelvin,
                end,
            }),
        }
    }
    wiring
}

/// The MAC `home.json` gives a light, whatever its kind.
fn mac(hardware: &Hardware) -> Mac {
    match hardware {
        Hardware::Wiz { mac } | Hardware::Tuya { mac, .. } => *mac,
    }
}

/// Forks of every WiZ end, for one driver run.
pub fn wiz_run(bulbs: &[(WizBulb, DriverEnd)]) -> Vec<(WizBulb, DriverEnd)> {
    bulbs
        .iter()
        .map(|(bulb, end)| (*bulb, end.fork()))
        .collect()
}

/// What one Tuya driver run drives.
pub type TuyaRun = Vec<(TuyaBulb, DriverEnd)>;

/// Tuya bulbs for one driver run. A light without a key in `secrets` is
/// marked offline with the reason and left out; `Err` when none remain.
pub fn tuya_run(lights: &[TuyaLight], secrets: &Secrets) -> Result<TuyaRun, String> {
    let mut bulbs = Vec::new();
    for light in lights {
        match secrets.tuya_key(&light.device_id) {
            Some(key) => bulbs.push((
                TuyaBulb {
                    device_id: light.device_id.clone(),
                    local_key: key.bytes(),
                    kelvin: light.kelvin,
                },
                light.end.fork(),
            )),
            None => mark_offline(
                &light.end,
                "no local key in secrets.json (add it, or run lights import-ha)",
            ),
        }
    }
    if bulbs.is_empty() {
        return Err("no Tuya light has a local key in secrets.json".into());
    }
    Ok(bulbs)
}

/// Say why the lights `mode` does not drive stay offline.
pub fn mark_undriven(wiring: &Wiring, mode: Mode) {
    let why = format!("not driven in {mode} mode");
    if !mode.drives_wiz() {
        wiring
            .wiz
            .iter()
            .for_each(|(_, end)| mark_offline(end, &why));
    }
    if !mode.drives_tuya() {
        wiring
            .tuya
            .iter()
            .for_each(|light| mark_offline(&light.end, &why));
    }
}

/// Record that the driver for `end` is not running, and why.
pub fn mark_offline(end: &DriverEnd, why: &str) {
    end.observed.send_modify(|observation| {
        observation.online = false;
        observation.note = Some(why.to_owned());
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::example;
    use crate::secrets::LocalKey;

    /// The example home: reading-lamp, desk-lamp (WiZ), hall-light (Tuya).
    fn wire() -> Wiring {
        super::wire(&example::home())
    }

    /// The example's Tuya light, in the hub's ends.
    const HALL: usize = 2;

    #[test]
    fn every_light_is_linked_once() {
        let wiring = wire();
        let slugs: Vec<&str> = wiring.hub.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(slugs, ["reading-lamp", "desk-lamp", "hall-light"]);
        assert_eq!(wiring.wiz.len(), 2);
        assert_eq!(wiring.tuya.len(), 1);
        assert_eq!(wiring.tuya[0].device_id, example::TUYA_DEVICE);
    }

    #[test]
    fn every_light_is_watched_with_its_mac() {
        let wiring = wire();
        let watched: Vec<(&str, String)> = wiring
            .neighbours
            .iter()
            .map(|watched| (watched.light.as_str(), watched.mac.to_string()))
            .collect();
        let expected = [
            ("reading-lamp", "02:00:00:00:00:01"),
            ("desk-lamp", "02:00:00:00:00:02"),
            ("hall-light", "02:00:00:00:00:03"),
        ];
        assert_eq!(watched, expected.map(|(slug, mac)| (slug, mac.to_owned())));
        wiring.tuya[0].end.observed.send_modify(|o| o.online = true);
        assert!(wiring.neighbours[HALL].observed.borrow().online);
    }

    #[test]
    fn a_missing_key_marks_the_light_offline() {
        let wiring = wire();
        let error = tuya_run(&wiring.tuya, &Secrets::default()).unwrap_err();
        assert!(error.contains("local key"));
        let (_, hub_end) = &wiring.hub[HALL];
        let note = hub_end.observed.borrow().note.clone().unwrap();
        assert!(note.contains("secrets.json"), "{note}");
    }

    #[test]
    fn drivers_mode_leaves_only_tuya_undriven() {
        let wiring = wire();
        mark_undriven(&wiring, Mode::Drivers);
        let note = |index: usize| wiring.hub[index].1.observed.borrow().note.clone();
        assert_eq!(note(0), None);
        assert_eq!(note(HALL).as_deref(), Some("not driven in drivers mode"));
        mark_undriven(&wiring, Mode::Standby);
        assert_eq!(note(0).as_deref(), Some("not driven in standby mode"));
    }

    #[test]
    fn a_restarted_run_does_not_replay_the_current_want() {
        use lights_domain::{Brightness, Color, Kelvin, LightState, Wanted};
        let wiring = wire();
        let state = LightState {
            on: false,
            brightness: Brightness::MAX,
            color: Color::White(Kelvin::new(2700).unwrap()),
        };
        let wanted = Wanted {
            state,
            generation: 1,
            at: std::time::SystemTime::now(),
        };
        wiring.hub[0].1.want.send_replace(Some(wanted));
        let run = wiz_run(&wiring.wiz);
        assert!(!run[0].1.want.has_changed().unwrap());
        assert_eq!(*run[0].1.want.borrow(), Some(wanted));
    }

    #[test]
    fn keyed_lights_get_forked_ends() {
        let wiring = wire();
        let mut secrets = Secrets::default();
        let device = &wiring.tuya[0].device_id;
        secrets.set_tuya_key(device, LocalKey::parse("0123456789abcdef").unwrap());
        let bulbs = tuya_run(&wiring.tuya, &secrets).unwrap();
        assert_eq!(bulbs[0].0.local_key, *b"0123456789abcdef");
        bulbs[0].1.observed.send_modify(|o| o.online = true);
        assert!(wiring.hub[HALL].1.observed.borrow().online);
    }
}
