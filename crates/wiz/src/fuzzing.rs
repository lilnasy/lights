//! Entry points for the fuzz targets in `fuzz/`, compiled only with
//! `--cfg fuzzing` (cargo-fuzz sets it). Each drives the pure layers the way
//! the socket loop does; nothing is sent.

use std::net::IpAddr;
use std::time::{Duration, Instant, SystemTime};

use lights_domain::{Lan, Mac, Wanted};

use crate::WizBulb;
use crate::bulb::Now;
use crate::fleet::Fleet;
use crate::inbound::{self, Inbound, Kind};
use crate::mapping::Report;

/// Decode one datagram as the fleet does, and read any pilot it carries as
/// a bulb with no earlier state would.
pub fn datagram(bytes: &[u8]) {
    if let Some(Inbound {
        kind: Kind::Pilot(fields),
        ..
    }) = inbound::parse(bytes)
    {
        let _ = Report::from_pilot(&fields).state(None);
    }
}

/// Who the fleet registers as with the bulbs.
#[derive(Clone, Copy, Debug)]
pub struct Phone {
    /// Our MAC.
    pub mac: Mac,
    /// Our LAN address.
    pub ip: IpAddr,
}

/// One datagram of a [`fleet`] script.
#[derive(Clone, Copy, Debug)]
pub struct Datagram<'a> {
    /// When it arrives, as time since the start.
    pub at: Duration,
    /// Who sent it.
    pub from: IpAddr,
    /// What it says.
    pub bytes: &'a [u8],
}

/// Run a fleet of `bulbs` on `lan` that wants `wanted` for each bulb, and
/// hand it `script`. After each datagram, everything due is computed and
/// every bulb's observation read.
pub fn fleet(
    bulbs: Vec<WizBulb>,
    lan: Lan,
    phone: Phone,
    wanted: Option<Wanted>,
    script: &[Datagram<'_>],
) {
    let (start, epoch) = (Instant::now(), SystemTime::now());
    let at = |offset: Duration| Now {
        mono: start.checked_add(offset).unwrap_or(start),
        wall: epoch.checked_add(offset).unwrap_or(epoch),
    };
    let count = bulbs.len();
    let mut fleet = Fleet::new(bulbs, phone.mac, lan, start);
    if let Some(wanted) = wanted {
        for index in 0..count {
            fleet.want(index, wanted, at(Duration::ZERO));
        }
    }
    for datagram in script {
        let now = at(datagram.at);
        fleet.heard(datagram.from, datagram.bytes, now);
        let _ = fleet.due(now, || Some(phone.ip));
        let _ = fleet.next_wake();
        for index in 0..count {
            let _ = fleet.observation(index);
        }
    }
}
