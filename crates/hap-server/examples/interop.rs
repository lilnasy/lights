//! A throwaway HAP bridge with one in-memory lamp, for interop runs against
//! a real controller (aiohomekit). Never touches real bulbs and never uses
//! the real bridge identity. See `tests/interop/README.md`.
//!
//! ```text
//! cargo run -p lights-hap-server --example interop -- 127.0.0.1:51900 /tmp/lights-interop
//! ```

use std::collections::HashMap;
use std::io::{self, Write};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use lights_domain::Lan;
use lights_hap_pairing::{Identity, Store};
use lights_hap_server::model::{
    Accessory, CharId, Characteristic, Constraints, Format, Perms, Service, Source, Status, Value,
};
use lights_hap_server::{Backend, Bridge, Channels, ConnectionId, Notification, Stats, serve};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};

const LAMP: u64 = 2;

#[tokio::main(flavor = "current_thread")]
async fn main() -> io::Result<()> {
    let mut args = std::env::args().skip(1);
    let address = args.next().unwrap_or_else(|| "127.0.0.1:51900".to_owned());
    let directory = PathBuf::from(
        args.next()
            .unwrap_or_else(|| "/tmp/lights-interop".to_owned()),
    );
    std::fs::create_dir_all(&directory)?;
    let store_path = directory.join("hap.json");
    let store = load_or_create(&store_path)?;
    let identity = &store.identity;
    say(&format!(
        "device id {}, setup code {}, listening on {address}",
        identity.device_id, identity.setup_code
    ));

    let (notify, notifications) = mpsc::channel(64);
    let (txt, mut txt_changes) = watch::channel(Vec::new());
    let (stats, _) = watch::channel(Stats::default());
    tokio::spawn(async move {
        while txt_changes.changed().await.is_ok() {
            say(&format!("txt {:?}", *txt_changes.borrow_and_update()));
        }
    });
    // The controller runs on this host and connects over loopback.
    let lan = Lan::new(Ipv4Addr::new(127, 0, 0, 0), 8).ok_or(io::ErrorKind::InvalidInput)?;
    let bridge = Bridge {
        accessories: vec![bridge_accessory(), lamp_accessory()],
        store,
        store_path,
        model: "Lights Interop".to_owned(),
        category: 2,
        backend: Arc::new(Lamp::new(notify)),
        lan,
    };
    let listener = TcpListener::bind(&address).await?;
    let channels = Channels {
        notifications,
        txt,
        stats,
    };
    serve(listener, bridge, channels).await
}

fn say(line: &str) {
    let _ = writeln!(io::stdout(), "{line}");
}

/// The saved throwaway identity, or a fresh one (saved for the next run).
fn load_or_create(path: &Path) -> io::Result<Store> {
    if path.exists() {
        return Store::load(path);
    }
    let store = Store {
        identity: Identity::generate()?,
        pairings: Vec::new(),
        config_number: 1,
        config_hash: String::new(),
    };
    store.save(path)?;
    Ok(store)
}

const READ: Perms = Perms {
    read: true,
    write: false,
    events: false,
};
const CONTROL: Perms = Perms {
    read: true,
    write: true,
    events: true,
};

fn text(iid: u64, kind: &'static str, value: &str) -> Characteristic {
    Characteristic {
        iid,
        kind,
        format: Format::String,
        perms: READ,
        constraints: Constraints::default(),
        value: Source::Fixed(Value::String(value.to_owned())),
    }
}

fn information(name: &str) -> Service {
    let identify = Characteristic {
        iid: 2,
        kind: "14",
        format: Format::Bool,
        perms: Perms {
            read: false,
            write: true,
            events: false,
        },
        constraints: Constraints::default(),
        value: Source::None,
    };
    Service {
        iid: 1,
        kind: "3E",
        characteristics: vec![
            identify,
            text(3, "20", "lights"),
            text(4, "21", "Interop"),
            text(5, "23", name),
            text(6, "30", name),
            text(7, "52", "0.1.0"),
        ],
    }
}

fn bridge_accessory() -> Accessory {
    let mut version = text(9, "37", "01.01.00");
    version.perms.events = true;
    let protocol = Service {
        iid: 8,
        kind: "A2",
        characteristics: vec![version],
    };
    Accessory {
        aid: 1,
        services: vec![information("Lights Interop"), protocol],
    }
}

fn control(iid: u64, kind: &'static str, format: Format, range: (f64, f64)) -> Characteristic {
    let unit = match kind {
        "8" | "2F" => Some("percentage"),
        "13" => Some("arcdegrees"),
        _ => None,
    };
    Characteristic {
        iid,
        kind,
        format,
        perms: CONTROL,
        constraints: Constraints {
            min: Some(range.0),
            max: Some(range.1),
            step: Some(1.0),
            unit,
        },
        value: Source::Live,
    }
}

fn lamp_accessory() -> Accessory {
    let mut on = control(10, "25", Format::Bool, (0.0, 1.0));
    on.constraints = Constraints::default();
    let lightbulb = Service {
        iid: 9,
        kind: "43",
        characteristics: vec![
            on,
            control(11, "8", Format::Int, (0.0, 100.0)),
            control(12, "13", Format::Float, (0.0, 360.0)),
            control(13, "2F", Format::Float, (0.0, 100.0)),
            control(14, "CE", Format::Uint32, (153.0, 454.0)),
        ],
    };
    Accessory {
        aid: LAMP,
        services: vec![information("Interop Lamp"), lightbulb],
    }
}

/// The lamp's state in memory; every write is echoed as a notification.
struct Lamp {
    values: Mutex<HashMap<CharId, Value>>,
    notify: mpsc::Sender<Notification>,
}

impl Lamp {
    fn new(notify: mpsc::Sender<Notification>) -> Self {
        let initial = [
            (10, Value::Bool(false)),
            (11, Value::Int(100)),
            (12, Value::Float(0.0)),
            (13, Value::Float(0.0)),
            (14, Value::Int(370)),
        ];
        let values = initial
            .into_iter()
            .map(|(iid, value)| (CharId { aid: LAMP, iid }, value))
            .collect();
        Self {
            values: Mutex::new(values),
            notify,
        }
    }
}

impl Backend for Lamp {
    fn read(&self, id: CharId) -> Result<Value, Status> {
        let values = self.values.lock().unwrap_or_else(PoisonError::into_inner);
        values.get(&id).cloned().ok_or(Status::NoSuchResource)
    }

    fn write(&self, writes: &[(CharId, Value)], origin: ConnectionId) -> Vec<Result<(), Status>> {
        say(&format!("write from connection {origin}: {writes:?}"));
        let mut values = self.values.lock().unwrap_or_else(PoisonError::into_inner);
        for (id, value) in writes {
            values.insert(*id, value.clone());
            let _ = self.notify.try_send(Notification {
                id: *id,
                value: value.clone(),
                origin: Some(origin),
            });
        }
        vec![Ok(()); writes.len()]
    }

    fn identify(&self, aid: u64) {
        say(&format!("identify accessory {aid}"));
    }
}
