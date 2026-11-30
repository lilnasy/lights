//! The socket loop end to end against a fake bulb on loopback that behaves
//! like pywizlight's `tests/fake_bulb.py`, on 127.0.0.2. The "LAN" is
//! 127.0.0.0/24: discovery broadcasts go to 127.0.0.255, where nothing listens
//! (as on the real Wi-Fi, which drops them), so the bulb can only be found by
//! the unicast sweep. Everything stays on loopback; nothing leaves the machine.

use std::sync::{Arc, Mutex};

use lights_domain::{Brightness, Color, Kelvin, KelvinRange, LightState, link};
use serde_json::{Value, json};

use super::*;
use crate::outbound::GET_SYSTEM_CONFIG;

const MAC: &str = "a8bb5006033d";

fn warm(percent: u8) -> LightState {
    LightState {
        on: true,
        brightness: Brightness::new(percent).unwrap(),
        color: Color::White(Kelvin::new(2700).unwrap()),
    }
}

/// Answer every request like the fake bulb, logging what arrived.
async fn fake_bulb(socket: UdpSocket, log: Arc<Mutex<Vec<String>>>) {
    let mut pilot =
        json!({"mac": MAC, "rssi": -60, "state": true, "sceneId": 0, "temp": 2700, "dimming": 40});
    let mut buffer = [0u8; 1024];
    loop {
        let (length, from) = socket.recv_from(&mut buffer).await.unwrap();
        let text = String::from_utf8(buffer[..length].to_vec()).unwrap();
        log.lock().unwrap().push(text.clone());
        let request: Value = serde_json::from_str(&text).unwrap();
        let reply = match request["method"].as_str().unwrap() {
            "registration" => {
                json!({"method": "registration", "env": "pro", "result": {"mac": MAC, "success": true}})
            }
            "getSystemConfig" => {
                json!({"method": "getSystemConfig", "env": "pro", "result": {"mac": MAC, "fwVersion": "1.25.0"}})
            }
            "getPilot" => json!({"method": "getPilot", "env": "pro", "result": pilot}),
            "setPilot" => {
                for (key, value) in request["params"].as_object().unwrap() {
                    pilot[key] = value.clone();
                }
                json!({"method": "setPilot", "env": "pro", "result": {"success": true}})
            }
            other => panic!("unexpected {other}"),
        };
        socket
            .send_to(reply.to_string().as_bytes(), from)
            .await
            .unwrap();
    }
}

/// A fake bulb at 127.0.0.2, logging into `log`; returns its address.
async fn spawn_fake_bulb(log: Arc<Mutex<Vec<String>>>) -> SocketAddr {
    let socket = UdpSocket::bind("127.0.0.2:0").await.unwrap();
    let address = socket.local_addr().unwrap();
    tokio::spawn(fake_bulb(socket, log));
    address
}

#[tokio::test]
async fn finds_reads_and_sets_a_bulb_that_broadcasts_miss() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let bulb_address = spawn_fake_bulb(log.clone()).await;
    let lan = Lan::new(Ipv4Addr::new(127, 0, 0, 0), 24).unwrap();
    let bulb = WizBulb {
        mac: MAC.parse().unwrap(),
        kelvin: KelvinRange {
            warmest: Kelvin::new(2200).unwrap(),
            coolest: Kelvin::new(6500).unwrap(),
        },
    };
    let (hub, end) = link();
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let driver = tokio::spawn(drive(socket, lan, bulb_address.port(), vec![(bulb, end)]));

    let mut observed = hub.observed.clone();
    let wait = Duration::from_secs(5);
    let online = time::timeout(wait, observed.wait_for(|seen| seen.online)).await;
    let seen = online.unwrap().unwrap().clone();
    assert_eq!(seen.state, Some(warm(40)));
    assert_eq!(seen.address, Some(bulb_address.ip()));
    assert_eq!(seen.note, None);

    let wanted = Wanted {
        state: warm(80),
        generation: 1,
        at: SystemTime::now(),
    };
    hub.want.send_replace(Some(wanted));
    let applied = observed.wait_for(|seen| seen.settled == 1);
    let settled = time::timeout(wait, applied).await.unwrap().unwrap().clone();
    assert_eq!(settled.state, Some(warm(80)));
    driver.abort();

    let log = log.lock().unwrap().clone();
    assert_eq!(log.first().map(String::as_bytes), Some(GET_SYSTEM_CONFIG));
    let registration = log
        .iter()
        .find(|text| text.contains(r#""register":true"#))
        .unwrap();
    assert!(
        registration.contains(r#""phoneIp":"127.0.0.1""#),
        "{registration}"
    );
    let set = r#"{"method":"setPilot","params":{"dimming":80,"state":true}}"#;
    assert_eq!(
        log.iter().filter(|text| *text == set).count(),
        1,
        "{log:#?}"
    );
}

#[test]
fn own_ip_is_the_route_toward_the_lan() {
    let loopback = SocketAddr::from((Ipv4Addr::LOCALHOST, 38899));
    assert_eq!(own_ip(loopback), Some(IpAddr::V4(Ipv4Addr::LOCALHOST)));
}

#[test]
fn phone_macs_differ_between_runs() {
    assert_ne!(phone_mac(), phone_mac());
}

#[test]
fn transient_errors_do_not_stop_the_driver() {
    assert!(is_transient(&io::Error::from(
        io::ErrorKind::ConnectionRefused
    )));
    assert!(!is_transient(&io::Error::from(
        io::ErrorKind::PermissionDenied
    )));
}
