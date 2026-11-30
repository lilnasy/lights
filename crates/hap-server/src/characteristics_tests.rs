//! Read/write/prepare semantics against a fake backend. Expected statuses
//! follow pyhap's `accessory_driver.py` and the HAP status table.

use std::sync::Mutex;

use serde_json::{Value as Json, json};

use super::*;
use crate::http::ContentType;
use crate::model::{Accessory, Constraints, Format, Perms, Service, Source};

const AID: u64 = 2;

fn id(iid: u64) -> CharId {
    CharId { aid: AID, iid }
}

fn characteristic(iid: u64, kind: &'static str, format: Format, perms: &str) -> Characteristic {
    Characteristic {
        iid,
        kind,
        format,
        perms: Perms {
            read: perms.contains('r'),
            write: perms.contains('w'),
            events: perms.contains('e'),
        },
        constraints: Constraints::default(),
        value: if perms.contains('r') {
            Source::Live
        } else {
            Source::None
        },
    }
}

fn database() -> Database {
    let mut brightness = characteristic(11, "8", Format::Int, "rwe");
    brightness.constraints = Constraints {
        min: Some(0.0),
        max: Some(100.0),
        step: Some(1.0),
        unit: Some("percentage"),
    };
    let mut name = characteristic(3, "23", Format::String, "r");
    name.value = Source::Fixed(Value::String("Lamp".into()));
    Database::new(vec![Accessory {
        aid: AID,
        services: vec![
            Service {
                iid: 1,
                kind: "3E",
                characteristics: vec![characteristic(2, IDENTIFY, Format::Bool, "w"), name],
            },
            Service {
                iid: 9,
                kind: "43",
                characteristics: vec![
                    characteristic(10, "25", Format::Bool, "rwe"),
                    brightness,
                    characteristic(12, "13", Format::Float, "rwe"),
                ],
            },
        ],
    }])
}

/// One backend write call: its values and origin.
type Call = (Vec<(CharId, Value)>, ConnectionId);

/// On reads `true`, Brightness is unreachable; writes to Hue fail busy.
#[derive(Default)]
struct Fake {
    writes: Mutex<Vec<Call>>,
    identified: Mutex<Vec<Aid>>,
}

impl Backend for Fake {
    fn read(&self, id: CharId) -> Result<Value, Status> {
        match id.iid {
            10 => Ok(Value::Bool(true)),
            12 => Ok(Value::Float(44.0)),
            _ => Err(Status::Unreachable),
        }
    }
    fn write(&self, writes: &[(CharId, Value)], origin: ConnectionId) -> Vec<Result<(), Status>> {
        self.writes.lock().unwrap().push((writes.to_vec(), origin));
        let result = |(id, _): &(CharId, Value)| {
            if id.iid == 12 {
                Err(Status::Busy)
            } else {
                Ok(())
            }
        };
        writes.iter().map(result).collect()
    }
    fn identify(&self, aid: Aid) {
        self.identified.lock().unwrap().push(aid);
    }
}

struct Harness {
    db: Database,
    backend: Fake,
    subscriptions: Subscriptions,
    prepared: PreparedWrites,
}

impl Harness {
    fn new() -> Self {
        Self {
            db: database(),
            backend: Fake::default(),
            subscriptions: Subscriptions::default(),
            prepared: PreparedWrites::default(),
        }
    }

    fn context(&self) -> Context<'_> {
        Context {
            db: &self.db,
            backend: &self.backend,
            connection: 42,
        }
    }

    fn read(&self, query: &str) -> (HttpStatus, Json) {
        decode(read(&self.context(), &self.subscriptions, query))
    }

    fn write(&mut self, body: Json) -> (HttpStatus, Json) {
        let context = Context {
            db: &self.db,
            backend: &self.backend,
            connection: 42,
        };
        let body = body.to_string();
        decode(write(
            &context,
            &mut self.subscriptions,
            &mut self.prepared,
            body.as_bytes(),
        ))
    }

    fn writes(&self) -> Vec<Call> {
        self.backend.writes.lock().unwrap().clone()
    }
}

fn decode(response: Response) -> (HttpStatus, Json) {
    match response.body {
        Some((ContentType::HapJson, body)) => {
            (response.status, serde_json::from_slice(&body).unwrap())
        }
        None => (response.status, Json::Null),
        Some(other) => panic!("unexpected body {other:?}"),
    }
}

#[test]
fn reads_succeed_with_200_and_fail_with_207() {
    let harness = Harness::new();
    assert_eq!(
        harness.read("id=2.10,2.3"),
        (
            HttpStatus::OK,
            json!({"characteristics": [
                {"aid": 2, "iid": 10, "value": true},
                {"aid": 2, "iid": 3, "value": "Lamp"},
            ]})
        )
    );
    assert_eq!(
        harness.read("id=2.10,2.11,2.2,9.9"),
        (
            HttpStatus::MULTI_STATUS,
            json!({"characteristics": [
                {"aid": 2, "iid": 10, "status": 0, "value": true},
                {"aid": 2, "iid": 11, "status": -70402},
                {"aid": 2, "iid": 2, "status": -70405},
                {"aid": 9, "iid": 9, "status": -70409},
            ]})
        )
    );
    assert_eq!(
        harness.read("id=2.x"),
        (HttpStatus::BAD_REQUEST, json!({"status": -70410}))
    );
}

#[test]
fn ev_flag_reports_this_connections_subscription() {
    let mut harness = Harness::new();
    harness.subscriptions.set(id(10), true);
    let (_, body) = harness.read("id=2.10,2.12&ev=1");
    assert_eq!(body["characteristics"][0]["ev"], json!(true));
    assert_eq!(body["characteristics"][1]["ev"], json!(false));
}

#[test]
fn one_request_is_one_backend_write() {
    let mut harness = Harness::new();
    let response = harness.write(json!({"characteristics": [
        {"aid": 2, "iid": 10, "value": 1},
        {"aid": 2, "iid": 11, "value": 50.5},
    ]}));
    assert_eq!(response, (HttpStatus::NO_CONTENT, Json::Null));
    assert_eq!(
        harness.writes(),
        vec![(
            vec![(id(10), Value::Bool(true)), (id(11), Value::Int(50))],
            42
        )]
    );
}

#[test]
fn failures_get_a_status_per_entry() {
    let mut harness = Harness::new();
    let response = harness.write(json!({"characteristics": [
        {"aid": 2, "iid": 10, "value": false},
        {"aid": 2, "iid": 12, "value": 30},
        {"aid": 2, "iid": 3, "value": "Other"},
        {"aid": 2, "iid": 11, "value": "bright"},
        {"aid": 2, "iid": 99, "value": 1},
        {"aid": 2, "iid": 3, "ev": true},
    ]}));
    assert_eq!(
        response,
        (
            HttpStatus::MULTI_STATUS,
            json!({"characteristics": [
                {"aid": 2, "iid": 10, "status": 0},
                {"aid": 2, "iid": 12, "status": -70403},
                {"aid": 2, "iid": 3, "status": -70404},
                {"aid": 2, "iid": 11, "status": -70410},
                {"aid": 2, "iid": 99, "status": -70409},
                {"aid": 2, "iid": 3, "status": -70406},
            ]})
        )
    );
    assert_eq!(
        harness.writes(),
        vec![(
            vec![(id(10), Value::Bool(false)), (id(12), Value::Float(30.0))],
            42
        )]
    );
}

#[test]
fn subscriptions_alone_never_reach_the_backend() {
    let mut harness = Harness::new();
    let response = harness.write(json!({"characteristics": [
        {"aid": 2, "iid": 10, "ev": true},
        {"aid": 2, "iid": 11, "ev": true},
    ]}));
    assert_eq!(response.0, HttpStatus::NO_CONTENT);
    assert!(harness.subscriptions.contains(id(10)));
    assert!(harness.subscriptions.contains(id(11)));
    harness.write(json!({"characteristics": [{"aid": 2, "iid": 10, "ev": false}]}));
    assert!(!harness.subscriptions.contains(id(10)));
    assert!(harness.writes().is_empty());
}

#[test]
fn identify_goes_to_the_backend_identify() {
    let mut harness = Harness::new();
    let response = harness.write(json!({"characteristics": [{"aid": 2, "iid": 2, "value": true}]}));
    assert_eq!(response.0, HttpStatus::NO_CONTENT);
    assert_eq!(*harness.backend.identified.lock().unwrap(), vec![AID]);
    assert!(harness.writes().is_empty());
}

#[test]
fn timed_writes_need_a_live_reservation() {
    let mut harness = Harness::new();
    let prepared = prepare(&mut harness.prepared, br#"{"ttl": 2500, "pid": 777}"#);
    assert_eq!(decode(prepared), (HttpStatus::OK, json!({"status": 0})));
    let timed = json!({"characteristics": [{"aid": 2, "iid": 10, "value": true}], "pid": 777});
    assert_eq!(harness.write(timed.clone()).0, HttpStatus::NO_CONTENT);
    assert_eq!(harness.writes().len(), 1);

    // The reservation was used up: the same pid now fails without writing.
    assert_eq!(
        harness.write(timed),
        (
            HttpStatus::MULTI_STATUS,
            json!({"characteristics": [{"aid": 2, "iid": 10, "status": -70410}]})
        )
    );
    assert_eq!(harness.writes().len(), 1);
    assert_eq!(
        decode(prepare(&mut harness.prepared, b"{\"pid\": 1}")),
        (HttpStatus::OK, json!({"status": -70410}))
    );
}

#[test]
fn malformed_write_bodies_are_400() {
    let mut harness = Harness::new();
    for body in [
        json!({}),
        json!({"characteristics": [{"iid": 1}]}),
        json!([1]),
    ] {
        assert_eq!(
            harness.write(body),
            (HttpStatus::BAD_REQUEST, json!({"status": -70410}))
        );
    }
}
