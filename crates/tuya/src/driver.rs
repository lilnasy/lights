//! Wiring: one discovery listener on UDP 6667 shared by every bulb, and one
//! [`BulbTask`] per bulb fed with that bulb's sightings.

use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use lights_domain::{DriverEnd, Lan};
use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::UdpSocket;
use tokio::sync::watch;
use tokio::task::JoinSet;

use crate::TuyaBulb;
use crate::bulb::BulbTask;
use crate::connection;
use crate::discovery::{self, Announcement};

/// Device id → where its bulb was last seen.
type Routes = HashMap<String, watch::Sender<Option<IpAddr>>>;

/// See [`crate::run`].
pub(crate) async fn run(lan: Lan, bulbs: Vec<(TuyaBulb, DriverEnd)>) -> io::Result<()> {
    let socket = discovery_socket()?;
    let mut routes = Routes::new();
    // Dropping the set (when `run` returns) stops every bulb task.
    let mut tasks = JoinSet::new();
    for (bulb, end) in bulbs {
        let (seen, sightings) = watch::channel(None);
        routes.insert(bulb.device_id.clone(), seen);
        tasks.spawn(BulbTask::new(bulb, end, sightings, connection::PORT).run());
    }
    listen(&socket, &routes, lan).await
}

/// UDP 6667 with SO_REUSEADDR and SO_REUSEPORT, so other listeners (tinytuya
/// scans, debugging tools) can share the broadcasts.
fn discovery_socket() -> io::Result<UdpSocket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_reuse_address(true)?;
    socket.set_reuse_port(true)?;
    socket.set_nonblocking(true)?;
    socket.bind(&SocketAddr::from((Ipv4Addr::UNSPECIFIED, discovery::PORT)).into())?;
    UdpSocket::from_std(std::net::UdpSocket::from(socket))
}

async fn listen(socket: &UdpSocket, routes: &Routes, lan: Lan) -> io::Result<()> {
    let mut buffer = [0u8; 2048];
    loop {
        match socket.recv_from(&mut buffer).await {
            Ok((len, from)) => {
                let datagram = buffer.get(..len).unwrap_or_default();
                if let Some(announcement) = admit(lan, from.ip(), datagram) {
                    route(announcement, routes);
                }
            }
            Err(error) if is_transient(&error) => {}
            Err(error) => return Err(error),
        }
    }
}

/// The announcement in `datagram`, if its sender and the address it names
/// are both on `lan`. Bulb tasks connect only to addresses admitted here.
/// The sender is checked first, so foreign datagrams are never decrypted.
fn admit(lan: Lan, source: IpAddr, datagram: &[u8]) -> Option<Announcement> {
    if !lan.contains(source) {
        return None;
    }
    discovery::decode(datagram).filter(|announcement| lan.contains(announcement.ip))
}

/// Hands an announcement to its bulb's task; other devices are ignored.
fn route(announcement: Announcement, routes: &Routes) {
    if let Some(seen) = routes.get(&announcement.device_id) {
        seen.send_replace(Some(announcement.ip));
    }
}

/// Errors a UDP receive can report without the socket being broken.
fn is_transient(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::Interrupted
            | io::ErrorKind::WouldBlock
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionRefused
            | io::ErrorKind::TimedOut
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vectors::{self, hex};

    /// The documentation network the synthetic broadcast's IP is on.
    fn home() -> Lan {
        Lan::new(Ipv4Addr::new(192, 0, 2, 0), 24).unwrap()
    }

    fn vector(name: &str) -> (Vec<u8>, IpAddr) {
        let case = &vectors::get()["discovery"][name];
        let ip = case["json"]["ip"].as_str().unwrap().parse().unwrap();
        (hex(&case["frame"]), ip)
    }

    #[test]
    fn admits_announcements_from_and_about_the_home_network() {
        let (frame, ip) = vector("broadcast");
        let announcement = admit(home(), ip, &frame).unwrap();
        assert_eq!(announcement.ip, ip);
        assert_eq!(admit(home(), ip, b"not a frame"), None);
    }

    #[test]
    fn drops_datagrams_from_outside_the_home_network() {
        let (frame, _) = vector("broadcast");
        assert!(
            discovery::decode(&frame).is_some(),
            "valid apart from the source"
        );
        let vpn_peer = IpAddr::from([100, 64, 0, 7]);
        assert_eq!(admit(home(), vpn_peer, &frame), None);
    }

    #[test]
    fn ignores_announcements_of_addresses_outside_the_home_network() {
        // Sent from inside, but names 198.51.100.7: never connect there.
        let (frame, named) = vector("padded");
        assert!(!home().contains(named));
        assert!(
            discovery::decode(&frame).is_some(),
            "valid apart from the address"
        );
        assert_eq!(admit(home(), IpAddr::from([192, 0, 2, 45]), &frame), None);
    }

    #[test]
    fn routes_announcements_by_device_id() {
        let ip = IpAddr::from([192, 0, 2, 10]);
        let (mine, my_sightings) = watch::channel(None);
        let (other, other_sightings) = watch::channel(None);
        let routes = Routes::from([
            ("fictionaldevice0000001".into(), mine),
            ("someone-else".into(), other),
        ]);
        let announcement = Announcement {
            device_id: "fictionaldevice0000001".into(),
            ip,
        };
        route(announcement, &routes);
        assert_eq!(*my_sightings.borrow(), Some(ip));
        assert_eq!(*other_sightings.borrow(), None);
    }

    #[test]
    fn transient_errors_do_not_stop_discovery() {
        assert!(is_transient(&io::ErrorKind::ConnectionReset.into()));
        assert!(!is_transient(&io::ErrorKind::PermissionDenied.into()));
    }
}
