//! Repair this Mac's hardware-address (ARP) entry for a bulb it has lost.
//!
//! Once the Mac's entry for a bulb is gone it may fail to resolve the bulb
//! again, and every send fails until an entry is set by hand. So every
//! [`CHECK_EVERY`], for each offline light recently heard at an address on
//! the home LAN, the task reads the Mac's entry for that address and, when
//! there is none or it never resolved, sets a temporary one for the light's
//! MAC. An entry naming another device is never replaced. macOS only.

mod arp;
mod command;

use std::io;
use std::net::{IpAddr, Ipv4Addr};
use std::time::{Duration, Instant, SystemTime};

use lights_core::home::{Lan, LightId};
use lights_domain::{Mac, Observation};
use tokio::sync::watch;
use tokio::time::{self, MissedTickBehavior};

use crate::log;
use arp::Entry;

/// How often each light is checked.
const CHECK_EVERY: Duration = Duration::from_secs(15);

/// At most one read (and install) per light this often.
const ATTEMPT_GAP: Duration = Duration::from_secs(60);

/// How recently the light must have been heard at its address: soon enough
/// that DHCP has not yet given the address to another device, and late
/// enough that a bulb marked offline (within about a minute) still gets its
/// entry back.
const RECENT: Duration = Duration::from_secs(5 * 60);

/// A light whose entry the task looks after.
#[derive(Debug)]
pub struct Watched {
    /// Its command-line name, for the log.
    pub light: LightId,
    /// Its hardware address, from `home.json`.
    pub mac: Mac,
    /// Its driver's observations: whether it answers, and where it was.
    pub observed: watch::Receiver<Observation>,
}

/// This Mac's neighbour table; the tests use a fake.
trait Table {
    /// The entry for `ip`; an error when it cannot be read or understood.
    async fn entry(&self, ip: Ipv4Addr) -> io::Result<Entry>;
    /// Replace the entry for `ip` with a temporary one for `mac`.
    async fn install(&self, ip: Ipv4Addr, mac: Mac) -> io::Result<()>;
}

/// Look after `lights`' entries on `lan` for as long as the daemon runs.
pub async fn repair(lights: &[Watched], lan: Lan) {
    if !cfg!(target_os = "macos") {
        log::event(
            "neighbours",
            "hardware-address entries are repaired on macOS only",
        );
        return;
    }
    let mut last_attempts = vec![None; lights.len()];
    let mut every = time::interval(CHECK_EVERY);
    every.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        every.tick().await;
        for (light, last_attempt) in lights.iter().zip(&mut last_attempts) {
            if let Some(line) = check(&command::Arp, light, lan, last_attempt).await {
                log::event("light", format!("{}: {line}", light.light));
            }
        }
    }
}

/// One check of `light`: what is worth a log line, if anything.
async fn check(
    table: &impl Table,
    light: &Watched,
    lan: Lan,
    last_attempt: &mut Option<Instant>,
) -> Option<String> {
    let ip = candidate(&light.observed.borrow(), lan, SystemTime::now())?;
    let now = Instant::now();
    if last_attempt.is_some_and(|at| now.saturating_duration_since(at) < ATTEMPT_GAP) {
        return None;
    }
    *last_attempt = Some(now);
    match act(table, ip, light.mac).await {
        Ok(done) => done,
        Err(e) => Some(format!(
            "cannot repair this Mac's hardware-address entry for {ip}: {e}"
        )),
    }
}

/// Set a temporary entry for `ip` to `mac` when there is none or it never
/// resolved; leave any complete entry alone.
async fn act(table: &impl Table, ip: Ipv4Addr, mac: Mac) -> io::Result<Option<String>> {
    match table.entry(ip).await? {
        Entry::Absent | Entry::Incomplete => {
            table.install(ip, mac).await?;
            Ok(Some(format!(
                "set this Mac's hardware-address entry for {ip}"
            )))
        }
        Entry::Complete(found) if found == mac => Ok(None),
        Entry::Complete(other) => Ok(Some(format!(
            "{ip} is held by {other}, not {mac}; left this Mac's entry alone"
        ))),
    }
}

/// The address whose entry may need repairing: the light is offline and
/// was heard at a host address of `lan` within [`RECENT`]. A `last_seen` in
/// the future (the clock was set back) counts as just now.
fn candidate(observation: &Observation, lan: Lan, now: SystemTime) -> Option<Ipv4Addr> {
    if observation.online {
        return None;
    }
    let IpAddr::V4(ip) = observation.address?.to_canonical() else {
        return None;
    };
    let ago = now
        .duration_since(observation.last_seen?)
        .unwrap_or_default();
    let host = lan.contains(ip.into()) && ip != lan.network() && ip != lan.broadcast();
    (host && ago <= RECENT).then_some(ip)
}

#[cfg(test)]
mod tests;
