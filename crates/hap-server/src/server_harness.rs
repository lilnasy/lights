//! Harness for the in-process integration tests: a fake pairer, a fake
//! lamp backend, a server on an ephemeral port and a minimal HAP client.

use std::collections::HashMap;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lights_domain::Lan;
use lights_hap_pairing::{Controller, Identity, Pairing, PairingsReply, SetupReply, Store};
use serde_json::Value as Json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};
use tokio::time::timeout;

use crate::connection::Limits;
use crate::model::{Accessory, CharId, Constraints, Format, Perms, Service, Source, Status, Value};
use crate::pairing::{Hooks, Pairer, Upgrade, VerifyStep};
use crate::transport::tests::{ClearFrames, frame, unframe};
use crate::{Backend, Bridge, Channels, ConnectionId, Notification, Stats, Txt, server};

pub(super) const A: &str = "AAAAAAAA-1111-2222-3333-444444444444";
pub(super) const B: &str = "BBBBBBBB-1111-2222-3333-444444444444";
pub(super) const WAIT: Duration = Duration::from_secs(2);

/// `setup:<id>` pairs `<id>` as admin; `verify:<id>` verifies a paired id;
/// `remove:<id>` removes a pairing (admins only).
pub(super) struct FakePairer;

impl Pairer for FakePairer {
    fn setup(&mut self, store: &mut Store, body: &[u8]) -> SetupReply {
        let id = String::from_utf8_lossy(body)
            .strip_prefix("setup:")
            .map(str::to_owned);
        let Some(id) = id else {
            // Any other body stands for an M1 or M3: a step that pairs nobody.
            return SetupReply {
                response: b"M2".to_vec(),
                paired: false,
            };
        };
        store.pairings.push(Pairing {
            id,
            public_key: [1; 32],
            admin: true,
        });
        SetupReply {
            response: b"M6".to_vec(),
            paired: true,
        }
    }

    fn verify(&mut self, store: &Store, body: &[u8]) -> VerifyStep {
        let text = String::from_utf8_lossy(body);
        let pairing = store
            .pairings
            .iter()
            .find(|p| Some(p.id.as_str()) == text.strip_prefix("verify:"));
        VerifyStep {
            response: b"M4".to_vec(),
            upgrade: pairing.map(|p| Upgrade {
                framing: Box::new(ClearFrames),
                controller: Controller {
                    id: p.id.clone(),
                    admin: p.admin,
                },
            }),
        }
    }

    fn pairings(
        &mut self,
        store: &mut Store,
        controller: &Controller,
        body: &[u8],
    ) -> PairingsReply {
        let text = String::from_utf8_lossy(body);
        let target = text
            .strip_prefix("remove:")
            .filter(|_| controller.admin)
            .map(str::to_owned);
        let removed: Vec<String> = target.into_iter().collect();
        store.pairings.retain(|p| !removed.contains(&p.id));
        PairingsReply {
            response: b"M2".to_vec(),
            changed: !removed.is_empty(),
            removed,
        }
    }
}

/// One backend write call.
pub(super) type Batch = Vec<(CharId, Value)>;
/// Each save: `c#` and pairing count.
pub(super) type Saves = Arc<Mutex<Vec<(u32, usize)>>>;

/// A lamp at aid 2: On (10) and Brightness (11). Writes notify with origin.
pub(super) struct Lamp {
    values: Mutex<HashMap<CharId, Value>>,
    pub(super) writes: Mutex<Vec<Batch>>,
    pub(super) identified: Mutex<Vec<u64>>,
    pub(super) notify: mpsc::Sender<Notification>,
}

impl Backend for Lamp {
    fn read(&self, id: CharId) -> Result<Value, Status> {
        self.values
            .lock()
            .unwrap()
            .get(&id)
            .cloned()
            .ok_or(Status::Unreachable)
    }
    fn write(&self, writes: &[(CharId, Value)], origin: ConnectionId) -> Vec<Result<(), Status>> {
        self.writes.lock().unwrap().push(writes.to_vec());
        for (id, value) in writes {
            self.values.lock().unwrap().insert(*id, value.clone());
            let change = Notification {
                id: *id,
                value: value.clone(),
                origin: Some(origin),
            };
            self.notify.try_send(change).unwrap();
        }
        vec![Ok(()); writes.len()]
    }
    fn identify(&self, aid: u64) {
        self.identified.lock().unwrap().push(aid);
    }
}

pub(super) fn live(iid: u64, kind: &'static str, format: Format) -> crate::model::Characteristic {
    crate::model::Characteristic {
        iid,
        kind,
        format,
        perms: Perms {
            read: true,
            write: true,
            events: true,
        },
        constraints: Constraints::default(),
        value: Source::Live,
    }
}

pub(super) fn accessories() -> Vec<Accessory> {
    vec![Accessory {
        aid: 2,
        services: vec![Service {
            iid: 9,
            kind: "43",
            characteristics: vec![live(10, "25", Format::Bool), live(11, "8", Format::Int)],
        }],
    }]
}

pub(super) fn store(paired: &[&str]) -> Store {
    let identity = Identity::from_seed(
        "0E:4A:21:9C:5D:77".into(),
        [9; 32],
        "111-22-333".into(),
        "ABCD".into(),
    );
    let pairing = |id: &&str| Pairing {
        id: (*id).to_owned(),
        public_key: [1; 32],
        admin: true,
    };
    Store {
        identity,
        pairings: paired.iter().map(pairing).collect(),
        config_number: 7,
        config_hash: String::new(),
    }
}

pub(super) struct Server {
    address: SocketAddr,
    pub(super) lamp: Arc<Lamp>,
    pub(super) notify: mpsc::Sender<Notification>,
    pub(super) txt: watch::Receiver<Txt>,
    pub(super) stats: watch::Receiver<Stats>,
    pub(super) saves: Saves,
    /// While set, every store save fails with "disk full".
    pub(super) fail_saves: Arc<AtomicBool>,
}

/// The fake pairer, and a persist hook that logs saves or fails on demand.
fn hooks(saves: Saves, fail: Arc<AtomicBool>, limits: Limits) -> Hooks {
    Hooks {
        limits,
        new_pairer: Box::new(|| Box::new(FakePairer)),
        persist: Box::new(move |s: &Store| {
            if fail.load(Ordering::SeqCst) {
                return Err(io::Error::other("disk full"));
            }
            let save = (s.config_number, s.pairings.len());
            saves.lock().unwrap().push(save);
            Ok(())
        }),
    }
}

/// The LAN test clients connect from.
pub(super) fn loopback() -> Lan {
    Lan::new(Ipv4Addr::new(127, 0, 0, 0), 8).unwrap()
}

pub(super) async fn start(store: Store) -> Server {
    start_with(store, Limits::default(), loopback()).await
}

/// A server with custom connection timing, serving `lan`.
pub(super) async fn start_with(store: Store, limits: Limits, lan: Lan) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (notify, notifications) = mpsc::channel(64);
    let (txt_tx, txt) = watch::channel(Txt::new());
    let (stats_tx, stats) = watch::channel(Stats::default());
    let values = HashMap::from([(CharId { aid: 2, iid: 10 }, Value::Bool(true))]);
    let lamp = Arc::new(Lamp {
        values: Mutex::new(values),
        writes: Mutex::default(),
        identified: Mutex::default(),
        notify: notify.clone(),
    });
    let saves = Arc::new(Mutex::new(Vec::new()));
    let fail_saves = Arc::new(AtomicBool::new(false));
    let hooks = hooks(Arc::clone(&saves), Arc::clone(&fail_saves), limits);
    let bridge = Bridge {
        accessories: accessories(),
        store,
        store_path: PathBuf::from("/nonexistent/hap.json"),
        model: "Test Bridge".into(),
        category: 2,
        backend: lamp.clone(),
        lan,
    };
    let channels = Channels {
        notifications,
        txt: txt_tx,
        stats: stats_tx,
    };
    tokio::spawn(server::serve_with(listener, bridge, channels, hooks));
    Server {
        address,
        lamp,
        notify,
        txt,
        stats,
        saves,
        fail_saves,
    }
}

/// One response or event: its start line and body.
#[derive(Debug)]
pub(super) struct Message {
    pub(super) start: String,
    pub(super) body: Vec<u8>,
}

impl Message {
    pub(super) fn json(&self) -> Json {
        serde_json::from_slice(&self.body).unwrap()
    }
}

pub(super) struct Client {
    pub(super) stream: TcpStream,
    framed: bool,
    wire: Vec<u8>,
    plain: Vec<u8>,
}

impl Client {
    pub(super) async fn connect(server: &Server) -> Self {
        let stream = TcpStream::connect(server.address).await.unwrap();
        Self {
            stream,
            framed: false,
            wire: Vec::new(),
            plain: Vec::new(),
        }
    }

    pub(super) async fn send(&mut self, method: &str, path: &str, body: &[u8]) {
        let mut raw = format!(
            "{method} {path} HTTP/1.1\r\nHost: test\r\nContent-Length: {}\r\n\r\n",
            body.len()
        )
        .into_bytes();
        raw.extend(body);
        let bytes = if self.framed { frame(&raw) } else { raw };
        self.stream.write_all(&bytes).await.unwrap();
    }

    fn take_message(&mut self) -> Option<Message> {
        let end = self.plain.windows(4).position(|w| w == b"\r\n\r\n")?;
        let head = String::from_utf8(self.plain[..end].to_vec()).unwrap();
        let length = head
            .lines()
            .find_map(|l| l.strip_prefix("Content-Length: "))
            .map_or(0, |n| n.parse().unwrap());
        if self.plain.len() < end + 4 + length {
            return None;
        }
        let body = self.plain[end + 4..end + 4 + length].to_vec();
        self.plain.drain(..end + 4 + length);
        let start = head.lines().next().unwrap().to_owned();
        Some(Message { start, body })
    }

    /// The next message, or `None` once the server closed the connection.
    pub(super) async fn next(&mut self) -> Option<Message> {
        loop {
            if let Some(message) = self.take_message() {
                return Some(message);
            }
            let mut chunk = [0; 4096];
            let count = timeout(WAIT, self.stream.read(&mut chunk))
                .await
                .expect("server silent")
                .ok()?;
            if count == 0 {
                return None;
            }
            self.wire.extend(&chunk[..count]);
            if self.framed {
                self.plain
                    .extend(unframe(&mut self.wire).unwrap().unwrap_or_default());
            } else {
                self.plain.append(&mut self.wire);
            }
        }
    }

    pub(super) async fn request(&mut self, method: &str, path: &str, body: &[u8]) -> Message {
        self.send(method, path, body).await;
        self.next().await.expect("connection closed")
    }

    pub(super) async fn verify(&mut self, id: &str) {
        let m4 = self
            .request("POST", "/pair-verify", format!("verify:{id}").as_bytes())
            .await;
        assert_eq!(
            (m4.start.as_str(), m4.body.as_slice()),
            ("HTTP/1.1 200 OK", &b"M4"[..])
        );
        self.upgrade();
    }

    /// Like the server: bytes already read past M4 are frames.
    pub(super) fn upgrade(&mut self) {
        self.framed = true;
        let mut early = std::mem::take(&mut self.plain);
        early.append(&mut self.wire);
        self.wire = early;
        self.plain
            .extend(unframe(&mut self.wire).unwrap().unwrap_or_default());
    }

    pub(super) async fn put(&mut self, body: Json) -> Message {
        self.request("PUT", "/characteristics", body.to_string().as_bytes())
            .await
    }

    pub(super) async fn quiet(&mut self) -> bool {
        timeout(Duration::from_millis(150), self.next())
            .await
            .is_err()
    }
}

pub(super) fn txt_value(txt: &Txt, key: &str) -> String {
    txt.iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.clone())
        .unwrap()
}
