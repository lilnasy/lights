//! A fake bulb on localhost, built from the same pure layers (each already
//! checked against tinytuya), so `bulb_tests` can drive a [`BulbTask`] end
//! to end: sighting → connect → handshake → query → control → push.

use std::net::{IpAddr, Ipv4Addr};
use std::time::{Duration, SystemTime};

use lights_domain::{
    Brightness, Color, HubEnd, Kelvin, KelvinRange, LightState, Observation, Wanted, link,
};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::time::timeout;

use crate::TuyaBulb;
use crate::bulb::BulbTask;
use crate::crypto::{self, Key};
use crate::frame::{self, Command, Frame};
use crate::session::Handshake;

/// The dummy local key both sides use.
pub(crate) const LOCAL_KEY: [u8; 16] = *b"dummy-key-16byte";
/// The fake bulb's white range.
pub(crate) const RANGE: KelvinRange = KelvinRange {
    warmest: Kelvin::new(2700).unwrap(),
    coolest: Kelvin::new(6500).unwrap(),
};
/// Where the fake bulb listens.
pub(crate) const LOCALHOST: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

/// What the fake bulb reports at first: on, 50 %, 3650 K.
pub(crate) const WARM: LightState = LightState {
    on: true,
    brightness: Brightness::new(50).unwrap(),
    color: Color::White(Kelvin::new(3650).unwrap()),
};

/// The bulb side of one connection.
pub(crate) struct Peer {
    stream: TcpStream,
    key: Key,
    inbox: Vec<u8>,
    seqno: u32,
}

impl Peer {
    /// Reads one frame's bytes without decrypting them.
    pub(crate) async fn read_raw(&mut self) -> Vec<u8> {
        loop {
            if let Some(bytes) = frame::split_next(&mut self.inbox).unwrap() {
                return bytes;
            }
            let read = self.stream.read_buf(&mut self.inbox).await.unwrap();
            assert!(read > 0, "client hung up");
        }
    }

    async fn read(&mut self) -> Frame {
        let bytes = self.read_raw().await;
        frame::open(&self.key, &bytes).unwrap()
    }

    /// Sends a payload behind return code 0, as bulbs do.
    pub(crate) async fn write(&mut self, command: Command, body: &[u8]) {
        self.seqno += 1;
        let payload = [&[0, 0, 0, 0][..], body].concat();
        let frame = Frame {
            seqno: self.seqno,
            command,
            payload,
        };
        let bytes = frame::seal(&self.key, &frame, crypto::random().unwrap()).unwrap();
        self.stream.write_all(&bytes).await.unwrap();
    }

    /// Answers the client's handshake and switches to the session key.
    pub(crate) async fn accept_handshake(&mut self) {
        let start = self.read().await;
        assert_eq!(start.command, Command::SESSION_START);
        let local_nonce: [u8; 16] = start.payload.try_into().unwrap();
        let remote_nonce = [9u8; 16];
        let proof = crypto::mac(&self.key, &local_nonce).unwrap();
        let response = [&remote_nonce[..], &proof].concat();
        self.write(Command::SESSION_RESPONSE, &response).await;
        let finish = self.read().await;
        assert_eq!(finish.command, Command::SESSION_FINISH);
        crypto::verify_mac(&self.key, &remote_nonce, &finish.payload).unwrap();
        let established = Handshake::new(self.key.clone(), local_nonce)
            .finish(&response)
            .unwrap();
        self.key = established.session_key;
    }

    /// Reads until a frame with `command` arrives (skipping heartbeats).
    pub(crate) async fn expect(&mut self, command: Command) -> Frame {
        loop {
            let frame = self.read().await;
            if frame.command == command {
                return frame;
            }
        }
    }

    /// The data points of the next control frame.
    pub(crate) async fn expect_control(&mut self) -> Map<String, Value> {
        let control = self.expect(Command::CONTROL).await;
        assert!(control.payload.starts_with(b"3.5\0"));
        let body: Value = serde_json::from_slice(&control.payload[15..]).unwrap();
        assert_eq!(body["protocol"], 5);
        body["data"]["dps"].as_object().unwrap().clone()
    }

    /// Pushes a status report (command 8), as a bulb does after a change.
    pub(crate) async fn push(&mut self, dps: &Map<String, Value>) {
        let json = json!({"protocol": 4, "data": {"dps": dps}}).to_string();
        let body = [&b"3.5"[..], &[0; 12], json.as_bytes()].concat();
        self.write(Command::STATUS, &body).await;
    }

    /// Answers the client's opening query with [`WARM`].
    pub(crate) async fn answer_query(&mut self) {
        self.expect(Command::QUERY).await;
        let status = json!({"dps": {"20": true, "21": "white", "22": 500, "23": 250}});
        self.write(Command::QUERY, status.to_string().as_bytes())
            .await;
    }
}

/// Accepts the client's next connection; the bulb holds `key`.
pub(crate) async fn accept(listener: &TcpListener, key: [u8; 16]) -> Peer {
    let (stream, _) = listener.accept().await.unwrap();
    Peer {
        stream,
        key: Key::new(key),
        inbox: Vec::new(),
        seqno: 0,
    }
}

/// A fake bulb that has completed the handshake and reported [`WARM`].
pub(crate) async fn connected(listener: &TcpListener, hub: &mut HubEnd) -> Peer {
    let mut peer = accept(listener, LOCAL_KEY).await;
    peer.accept_handshake().await;
    peer.answer_query().await;
    wait_for(hub, |o| o.state == Some(WARM)).await;
    peer
}

/// The first observation satisfying `what`, within 10 s.
pub(crate) async fn wait_for(hub: &mut HubEnd, what: impl Fn(&Observation) -> bool) -> Observation {
    let wait = async {
        loop {
            if what(&hub.observed.borrow_and_update()) {
                return hub.observed.borrow().clone();
            }
            hub.observed.changed().await.unwrap();
        }
    };
    timeout(Duration::from_secs(10), wait)
        .await
        .expect("observation never came")
}

/// A listener for the fake bulb on an ephemeral localhost port.
pub(crate) async fn listen() -> (TcpListener, u16) {
    let listener = TcpListener::bind((LOCALHOST, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    (listener, port)
}

/// A bulb task connecting to `port`, already told the bulb is on localhost.
pub(crate) fn start(port: u16) -> (HubEnd, watch::Sender<Option<IpAddr>>) {
    let (hub, end) = link();
    let (seen, sightings) = watch::channel(Some(LOCALHOST));
    let bulb = TuyaBulb {
        device_id: "dummydeviceid000000001".into(),
        local_key: LOCAL_KEY,
        kelvin: RANGE,
    };
    tokio::spawn(BulbTask::new(bulb, end, sightings, port).run());
    (hub, seen)
}

/// A want decided `age` ago.
pub(crate) fn want(state: LightState, generation: u64, age: Duration) -> Wanted {
    Wanted {
        state,
        generation,
        at: SystemTime::now() - age,
    }
}
