//! Philips WiZ bulbs over their local UDP JSON protocol (port 38899).
//!
//! Spec: `docs/research/wiz.md`. One task drives every WiZ bulb on the home
//! [`Lan`] through a single socket bound to UDP 38900: discovery keyed by
//! MAC, push registration (`syncPilot`, `firstBeat`), polling as a fallback,
//! and `setPilot` commands with retries.
//!
//! Inside: `inbound` and `outbound` are the wire format, `mapping` turns
//! pilots into domain states and back (Home Assistant parity), `bulb` tracks
//! one bulb, `delivery` one want until it is settled, `discovery` finds
//! bulbs (broadcasts plus a unicast sweep), and `fleet` ties them together;
//! all of these are pure, with time passed in. `driver` is the socket loop
//! and `probe` the one-off `getPilot` behind [`get_pilot`].
//!
//! PUBLIC CONTRACT (other crates depend on it; changes need the orchestrator):
//! [`WizBulb`], [`run`], [`Pilot`], [`get_pilot`].

mod attempts;
mod bulb;
mod delivery;
mod discovery;
mod driver;
mod fleet;
#[cfg(fuzzing)]
#[doc(hidden)]
pub mod fuzzing;
mod inbound;
mod mapping;
mod outbound;
mod probe;

use std::io;
use std::net::{Ipv4Addr, SocketAddr};

use lights_domain::{DriverEnd, KelvinRange, Lan, LightState, Mac};
use tokio::net::UdpSocket;

use crate::outbound::{BULB_PORT, PUSH_PORT};

/// One WiZ bulb in the home.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WizBulb {
    /// Its hardware address; the only stable identity.
    pub mac: Mac,
    /// The white range it can produce.
    pub kelvin: KelvinRange,
}

/// Drive every WiZ bulb on the home network `lan` until the process ends.
///
/// Each bulb's [`DriverEnd`] receives wanted states and publishes
/// observations. Returns only on an unrecoverable socket error.
pub async fn run(lan: Lan, bulbs: Vec<(WizBulb, DriverEnd)>) -> io::Result<()> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, PUSH_PORT)).await?;
    socket.set_broadcast(true)?;
    driver::drive(socket, lan, BULB_PORT, bulbs).await
}

/// A bulb's reply to `getPilot`, decoded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pilot {
    /// The bulb's MAC.
    pub mac: Mac,
    /// Its state, mapped into the domain.
    pub state: LightState,
    /// Signal strength in dBm, if reported.
    pub rssi: Option<i32>,
}

/// Ask one bulb for its state (diagnostics: `lights wiz-probe <ip>`).
pub async fn get_pilot(bulb: SocketAddr) -> io::Result<Pilot> {
    probe::get_pilot(bulb).await
}
