//! Manual check on the Mac: advertise a throwaway `_lightstest._tcp`
//! service, change its TXT halfway through, then exit.
//!
//! ```text
//! advertise [seconds] [host-name lan]      e.g. 20 test.local. 192.0.2.0/24
//! dns-sd -B _lightstest._tcp
//! dns-sd -L "lights bonjour test" _lightstest._tcp
//! dns-sd -G v4 test.local.
//! ```
//!
//! Never point this at `_hap._tcp` or the bridge's real name.

use std::io;
use std::time::Duration;

use lights_bonjour::{HostPin, Service, Txt, advertise};
use lights_domain::Lan;
use tokio::sync::watch;

#[tokio::main(flavor = "current_thread")]
async fn main() -> io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let seconds: u64 = match args.first() {
        Some(text) => text.parse().map_err(io::Error::other)?,
        None => 20,
    };
    let service = Service {
        instance: "lights bonjour test".into(),
        service_type: "_lightstest._tcp".into(),
        port: 52_000,
        host: host_pin(args.get(1), args.get(2))?,
    };
    let (tx, rx) = watch::channel(txt(1));
    // Spawned, not awaited, to prove the future is `Send`.
    let task = tokio::spawn(advertise(service, rx));
    tokio::time::sleep(Duration::from_secs(seconds / 2)).await;
    tx.send_replace(txt(2));
    tokio::time::sleep(Duration::from_secs(seconds - seconds / 2)).await;
    if task.is_finished() {
        return task.await.map_err(io::Error::other)?;
    }
    task.abort();
    Ok(())
}

fn txt(generation: u32) -> Txt {
    vec![
        ("c#".into(), generation.to_string()),
        ("note".into(), "lights-bonjour example".into()),
    ]
}

fn host_pin(name: Option<&String>, lan: Option<&String>) -> io::Result<Option<HostPin>> {
    let (Some(hostname), Some(lan)) = (name, lan) else {
        return Ok(None);
    };
    Ok(Some(HostPin {
        hostname: hostname.clone(),
        lan: parse_lan(lan)?,
    }))
}

/// `a.b.c.d/n`, with no host bits set.
fn parse_lan(text: &str) -> io::Result<Lan> {
    let bad = || io::Error::new(io::ErrorKind::InvalidInput, format!("not a LAN: {text}"));
    let (network, prefix) = text.split_once('/').ok_or_else(bad)?;
    let network = network.parse().map_err(|_| bad())?;
    let prefix = prefix.parse().map_err(|_| bad())?;
    Lan::new(network, prefix).ok_or_else(bad)
}
