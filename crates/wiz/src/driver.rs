//! The socket loop: one UDP socket for every bulb. It only moves bytes and
//! time between the network, the hub links and the pure [`Fleet`].

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lights_domain::{DriverEnd, Lan, Mac, Wanted};
use tokio::net::UdpSocket;
use tokio::task::JoinSet;
use tokio::time::{self, Instant, MissedTickBehavior};

use crate::WizBulb;
use crate::bulb::Now;
use crate::fleet::Fleet;
use crate::outbound::{Datagram, Target};

/// How often timers are checked; retries are 750 ms apart, so this is fine-grained enough.
const TICK: Duration = Duration::from_millis(250);
/// Bulb messages are a few hundred bytes.
const MAX_DATAGRAM: usize = 4096;

/// Drive `bulbs` on `lan` through `socket` until a receive error that is
/// not transient. Bulbs listen on `bulb_port`.
pub(crate) async fn drive(
    socket: UdpSocket,
    lan: Lan,
    bulb_port: u16,
    bulbs: Vec<(WizBulb, DriverEnd)>,
) -> io::Result<()> {
    let broadcast = SocketAddr::from((lan.broadcast(), bulb_port));
    let wiz_bulbs = bulbs.iter().map(|(bulb, _)| *bulb);
    let mut fleet = Fleet::new(wiz_bulbs, phone_mac(), lan, now().mono);
    let ends: Vec<DriverEnd> = bulbs.into_iter().map(|(_, end)| end).collect();
    let mut wants = wait_for_wants(&ends);
    let mut tick = time::interval(TICK);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut buffer = vec![0u8; MAX_DATAGRAM];
    loop {
        let wake = fleet.next_wake();
        tokio::select! {
            received = socket.recv_from(&mut buffer) => {
                let (length, from) = match received {
                    Ok(received) => received,
                    Err(error) if is_transient(&error) => continue,
                    Err(error) => return Err(error),
                };
                fleet.heard(from.ip(), buffer.get(..length).unwrap_or_default(), now());
            }
            Some(Ok((index, Some(wanted), end))) = wants.join_next() => {
                fleet.want(index, wanted, now());
                wants.spawn(next_want(index, end));
            }
            _ = tick.tick() => {}
            () = wake_at(wake) => {}
        }
        let datagrams = fleet.due(now(), || own_ip(broadcast));
        send_all(&socket, broadcast, bulb_port, &mut fleet, datagrams).await;
        publish(&fleet, &ends);
    }
}

/// A bulb's index, its next want (`None` once the hub is gone) and its link.
type NextWant = (usize, Option<Wanted>, DriverEnd);

/// One task per bulb waiting for the hub's next want.
fn wait_for_wants(ends: &[DriverEnd]) -> JoinSet<NextWant> {
    let mut wants = JoinSet::new();
    for (index, end) in ends.iter().enumerate() {
        // The waiting task gets its own handle on the link; `ends` keeps
        // publishing observations. A clone, not `fork`: it sees exactly what
        // the caller's end would (a restart passes a forked end).
        let waiter = DriverEnd {
            want: end.want.clone(),
            observed: end.observed.clone(),
        };
        wants.spawn(next_want(index, waiter));
    }
    wants
}

/// Sleep until `wake`, or forever without one.
async fn wake_at(wake: Option<std::time::Instant>) {
    match wake {
        Some(at) => time::sleep_until(Instant::from_std(at)).await,
        None => std::future::pending().await,
    }
}

/// The hub's next want for bulb `index`; the link comes back with it
/// so the next wait can start. `None` once the hub has dropped the link.
async fn next_want(index: usize, mut end: DriverEnd) -> NextWant {
    let wanted = end.next_wanted().await;
    (index, wanted, end)
}

async fn send_all(
    socket: &UdpSocket,
    broadcast: SocketAddr,
    bulb_port: u16,
    fleet: &mut Fleet,
    datagrams: Vec<Datagram>,
) {
    for datagram in datagrams {
        let to = match datagram.to {
            Target::Broadcast => broadcast,
            Target::Bulb(ip) => SocketAddr::new(ip, bulb_port),
        };
        // A failed send (Wi-Fi down, no route) is the bulb's problem, not the
        // socket's: note it and keep going.
        if let Err(error) = socket.send_to(&datagram.payload, to).await {
            fleet.send_failed(datagram.to, &error.to_string());
        }
    }
}

fn publish(fleet: &Fleet, ends: &[DriverEnd]) {
    for (index, end) in ends.iter().enumerate() {
        let Some(seen) = fleet.observation(index) else {
            continue;
        };
        end.observed.send_if_modified(|current| {
            let changed = *current != seen;
            if changed {
                *current = seen;
            }
            changed
        });
    }
}

fn now() -> Now {
    Now {
        mono: Instant::now().into_std(),
        wall: SystemTime::now(),
    }
}

/// Errors that say something about one peer or a passing network hiccup,
/// not about our socket.
fn is_transient(error: &io::Error) -> bool {
    use io::ErrorKind as Kind;
    matches!(
        error.kind(),
        Kind::ConnectionRefused
            | Kind::ConnectionReset
            | Kind::Interrupted
            | Kind::WouldBlock
            | Kind::TimedOut
            | Kind::HostUnreachable
            | Kind::NetworkUnreachable
            | Kind::NetworkDown
    )
}

/// Our address on the bulbs' LAN: the source address the OS would use to
/// reach `toward`. Connecting a UDP socket sends nothing.
fn own_ip(toward: SocketAddr) -> Option<IpAddr> {
    let socket = std::net::UdpSocket::bind(unspecified(toward)).ok()?;
    socket.set_broadcast(true).ok()?;
    socket.connect(toward).ok()?;
    let ip = socket.local_addr().ok()?.ip();
    (!ip.is_unspecified()).then_some(ip)
}

/// Any local address of the same family as `peer`.
pub(crate) fn unspecified(peer: SocketAddr) -> SocketAddr {
    match peer {
        SocketAddr::V4(_) => SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)),
        SocketAddr::V6(_) => SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0)),
    }
}

/// The MAC we register under: random per process, like pywizlight's
/// `generate_mac`. `RandomState` is seeded from the OS, so no extra crate.
fn phone_mac() -> Mac {
    let mut hasher = RandomState::new().build_hasher();
    let since_epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    hasher.write_u128(since_epoch.as_nanos());
    let [_, _, a, b, c, d, e, f] = hasher.finish().to_be_bytes();
    Mac::from_bytes([a, b, c, d, e, f])
}

#[cfg(test)]
#[path = "driver_tests.rs"]
mod tests;
