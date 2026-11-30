//! A verified controller's `GET /characteristics` queries, `PUT
//! /characteristics` writes and `PUT /prepare` timed-write reservations,
//! against the real accessory database and the real backend: the example
//! home (`deploy/home.example.json`), `lights_core::homekit::HomeKit` and a
//! hub whose lights are online. So JSON value coercion, the HomeKit to
//! domain mapping and `Hub::apply` all run on fuzzed values.
//!
//! Input: newline-separated steps; a step's first byte picks its kind
//! (`'0'` query string, `'1'` write body, `'2'` prepare body; any byte works,
//! taken mod 3), the rest is the query or body. A query that is not UTF-8
//! is skipped: the HTTP layer refuses such a request head.
#![no_main]

use std::sync::{Arc, LazyLock};

use libfuzzer_sys::fuzz_target;
use lights_core::home::Home;
use lights_core::homekit::{self, HomeKit};
use lights_core::hub::Hub;
use lights_domain::{Brightness, Color, Kelvin, LightState, Observation, link};
use lights_fuzz::lines;
use lights_hap_server::fuzzing::{self, Step};

static HOME: LazyLock<Arc<Home>> = LazyLock::new(|| {
    let text = include_str!("../../deploy/home.example.json");
    Arc::new(Home::from_json(text).expect("the example home loads"))
});

fuzz_target!(|data: &[u8]| {
    let home = Arc::clone(&HOME);
    let state = LightState {
        on: true,
        brightness: Brightness::new(50).expect("50 %"),
        color: Color::White(Kelvin::new(2700).expect("2700 K")),
    };
    let (notify, _events) = tokio::sync::mpsc::channel(64);
    let mut drivers = Vec::new();
    let mut links = Vec::new();
    for light in home.lights() {
        let (hub_end, driver_end) = link();
        driver_end.observed.send_replace(Observation {
            online: true,
            state: Some(state),
            ..Observation::default()
        });
        drivers.push(driver_end);
        links.push((light.id().clone(), hub_end));
    }
    let backend = HomeKit::new(Hub::new(Arc::clone(&home), links, notify));
    let steps: Vec<Step> = lines(data).filter_map(step).collect();
    fuzzing::characteristics(homekit::accessories(&home), &backend, &steps);
});

fn step(line: &[u8]) -> Option<Step<'_>> {
    let (kind, rest) = line.split_first()?;
    Some(match kind % 3 {
        0 => Step::Read(std::str::from_utf8(rest).ok()?),
        1 => Step::Write(rest),
        _ => Step::Prepare(rest),
    })
}
